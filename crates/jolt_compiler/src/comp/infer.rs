/*
 * Copyright (c) 1999, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
//! Rust port of OpenJDK javac 25.0.3 `comp/Infer.java` and `comp/InferenceContext.java`.
//!
//! Implements JLS §18 type inference: `InferenceContext` with `UndetVar` bounds
//! (`Lower`, `Eq`, `Upper`, `Throws`), bounded worklist bound incorporation
//! (including JLS §18.3.1 parameterized supertype projections), Tarjan-SCC
//! dependency-ordered `GraphSolver`, method & functional-interface instantiation,
//! and nested poly-expression inference propagation.

#![expect(
    dead_code,
    reason = "complete 1:1 javac Infer.java and InferenceContext.java API"
)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::code::{
    BoundKind, InferenceBound, SymId, TypeData, TypeId, TypeKind, TypeMetadata, TypeTag,
    UndetVarData, flags, types,
};
use crate::comp::deferred_attr::{DeferredAttrContext, DeferredAttrMode};
use crate::comp::resolve;
use crate::context::CompilerContext;

/// Hard bound on incorporation worklist iterations to preserve linear/bounded complexity.
const MAX_INCORPORATION_STEPS: usize = 256;
/// Hard bound on GraphSolver iterations.
const MAX_SOLVE_STEPS: usize = 128;
/// Hard bound on total type nodes in a single inferred invocation type to guard against
/// exponential type-argument expansion (e.g. `duplicate(duplicate(...))` producing `Pair<Pair<...>>`).
const MAX_INFERRED_TYPE_NODES: usize = 1024;

/// Return true if the total number of type nodes reachable from `root` exceeds `limit`.
fn type_node_count_exceeds(ctx: &CompilerContext<'_>, root: TypeId, limit: usize) -> bool {
    let mut stack = vec![root];
    let mut count = 0usize;
    while let Some(ty) = stack.pop() {
        count += 1;
        if count > limit {
            return true;
        }
        match &ctx.types[ty].kind {
            TypeKind::Class(c) => {
                for &ta in &c.typarams_field {
                    stack.push(ta);
                }
                if ctx.types[c.outer_field].tag != TypeTag::None {
                    stack.push(c.outer_field);
                }
                if c.is_union {
                    for &a in &c.alternatives {
                        stack.push(a);
                    }
                }
                if c.is_intersection {
                    if let Some(st) = c.supertype_field {
                        stack.push(st);
                    }
                    if let Some(intfs) = &c.interfaces_field {
                        for &i in intfs {
                            stack.push(i);
                        }
                    }
                }
            }
            TypeKind::Array { elemtype } => stack.push(*elemtype),
            TypeKind::Wildcard { ty: inner, .. } => stack.push(*inner),
            TypeKind::Method(m) => {
                for &a in &m.argtypes {
                    stack.push(a);
                }
                stack.push(m.restype);
            }
            TypeKind::ForAll { qtype, .. } => stack.push(*qtype),
            _ => {}
        }
    }
    false
}

thread_local! {
    /// Stack of local `UndetVar`s owned by currently active enclosing `instantiate_method` calls.
    ///
    /// When a deeply nested poly expression (e.g. `Collections.unmodifiableSet(new HashSet<>(Arrays.asList(...)))`)
    /// adopts an outer `UndetVar` `?E` whose bounds reference an enclosing grandparent variable `T`
    /// (`?T`), consulting this stack allows transitive adoption of `?T` so `do_incorporation` sees
    /// `?T` as an inference variable rather than an unrelated rigid `TypeVar`.
    static ACTIVE_UNDETS: RefCell<Vec<TypeId>> = const { RefCell::new(Vec::new()) };
}

struct ActiveUndetsGuard {
    prev_len: usize,
}

impl ActiveUndetsGuard {
    fn push(undets: &[TypeId]) -> Self {
        let prev_len = ACTIVE_UNDETS.with(|stack| {
            let mut s = stack.borrow_mut();
            let prev = s.len();
            s.extend_from_slice(undets);
            prev
        });
        Self { prev_len }
    }
}

impl Drop for ActiveUndetsGuard {
    fn drop(&mut self) {
        ACTIVE_UNDETS.with(|stack| {
            stack.borrow_mut().truncate(self.prev_len);
        });
    }
}

/// Transitively expand `outer_undets` with any active enclosing `UndetVar`s referenced in the
/// bounds of already-adopted `outer_undets`.
fn expand_active_outer_undets(
    ctx: &CompilerContext<'_>,
    local_undets: &[TypeId],
    outer_undets: &mut Vec<TypeId>,
) {
    if outer_undets.is_empty() {
        return;
    }
    let mut active_snapshot: Vec<(TypeId, TypeId)> = ACTIVE_UNDETS.with(|stack| {
        stack
            .borrow()
            .iter()
            .filter_map(|&u| match &ctx.types[u].kind {
                TypeKind::UndetVar(d) if d.inst.is_none() => Some((u, d.qtype)),
                _ => None,
            })
            .collect()
    });
    for u in crate::comp::deferred_attr::active_parent_frame_undets() {
        if let TypeKind::UndetVar(d) = &ctx.types[u].kind
            && d.inst.is_none()
            && !active_snapshot.iter().any(|&(existing, _)| existing == u)
        {
            active_snapshot.push((u, d.qtype));
        }
    }
    if active_snapshot.is_empty() {
        return;
    }
    let mut cursor = 0;
    while cursor < outer_undets.len() {
        let ou = outer_undets[cursor];
        cursor += 1;
        let bounds: Vec<TypeId> = match &ctx.types[ou].kind {
            TypeKind::UndetVar(d) => d
                .lower
                .iter()
                .chain(d.eq.iter())
                .chain(d.upper.iter())
                .copied()
                .collect(),
            _ => continue,
        };
        for &(au, aq) in &active_snapshot {
            if local_undets.contains(&au) || outer_undets.contains(&au) {
                continue;
            }
            if bounds.iter().any(|&b| types::contains(ctx, b, aq)) {
                outer_undets.push(au);
            }
        }
    }
}

fn format_bounds_list(ctx: &CompilerContext<'_>, bounds: &[TypeId]) -> String {
    bounds
        .iter()
        .map(|&t| resolve::format_type_name(ctx, t))
        .collect::<Vec<_>>()
        .join(",")
}

fn format_bound_fragment(
    ctx: &CompilerContext<'_>,
    kind: InferenceBound,
    bounds: &[TypeId],
) -> String {
    let key = match kind {
        InferenceBound::Eq => "compiler.misc.eq.bounds",
        InferenceBound::Lower => "compiler.misc.lower.bounds",
        InferenceBound::Upper | InferenceBound::Throws => "compiler.misc.upper.bounds",
    };
    format!("({key}: {})", format_bounds_list(ctx, bounds))
}

fn format_incompatible_bounds(
    ctx: &CompilerContext<'_>,
    qtype: TypeId,
    ib1: InferenceBound,
    b1: &[TypeId],
    ib2: InferenceBound,
    b2: &[TypeId],
) -> String {
    format!(
        "(compiler.misc.incompatible.bounds: {}, {}, {})",
        resolve::format_type_name(ctx, qtype),
        format_bound_fragment(ctx, ib1, b1),
        format_bound_fragment(ctx, ib2, b2),
    )
}

/// Failure during type inference, bound incorporation, or bound verification (`Infer.InferenceException`).
#[derive(Debug, Clone)]
pub(crate) struct InferenceException {
    pub(crate) key: &'static str,
    pub(crate) message: String,
}

impl InferenceException {
    pub(crate) fn new(key: &'static str, message: impl Into<String>) -> Self {
        Self {
            key,
            message: message.into(),
        }
    }
}

/// Inference context holding all inference variables and their `UndetVar` handles
/// (`com.sun.tools.javac.comp.InferenceContext`).
#[derive(Debug, Clone, Default)]
pub(crate) struct InferenceContext {
    /// Original type variable `TypeId`s (`inferencevars`).
    pub(crate) inferencevars: Vec<TypeId>,
    /// Corresponding `TypeKind::UndetVar` `TypeId`s (`undetvars`).
    pub(crate) undetvars: Vec<TypeId>,
    /// Whether an unchecked conversion occurred during applicability/inference.
    pub(crate) unchecked: bool,
}

impl InferenceContext {
    /// Empty inference context (`Infer.emptyContext`).
    pub(crate) fn empty() -> Self {
        Self::default()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.inferencevars.is_empty()
    }

    /// Create an `InferenceContext` allocating a fresh `UndetVar` for every type variable in `tvars`
    /// (`new InferenceContext(infer, tvars)`).
    pub(crate) fn new(ctx: &mut CompilerContext<'_>, tvars: &[TypeId]) -> Self {
        let mut ic = Self {
            inferencevars: Vec::with_capacity(tvars.len()),
            undetvars: Vec::with_capacity(tvars.len()),
            unchecked: false,
        };
        for &tv in tvars {
            ic.add_var(ctx, tv);
        }
        ic
    }

    /// Add a single type variable `tvar` as a fresh `UndetVar` with its declared upper bounds.
    pub(crate) fn add_var(&mut self, ctx: &mut CompilerContext<'_>, tvar: TypeId) -> TypeId {
        if let Some(pos) = self
            .inferencevars
            .iter()
            .position(|&v| types::is_same_tvar(ctx, v, tvar))
        {
            return self.undetvars[pos];
        }
        let declared_bounds = types::get_bounds(ctx, tvar);
        let mut upper = Vec::with_capacity(declared_bounds.len().max(1));
        for b in declared_bounds {
            if b != tvar {
                upper.push(b);
            }
        }
        if upper.is_empty() {
            upper.push(ctx.symtab.object_type);
        }
        let declared_bounds_count = upper.len();
        let tsym = ctx.types[tvar].tsym;
        let undet = ctx.types.alloc(TypeData {
            tag: TypeTag::UndetVar,
            tsym,
            metadata: TypeMetadata::default(),
            kind: TypeKind::UndetVar(UndetVarData {
                qtype: tvar,
                lower: Vec::new(),
                eq: Vec::new(),
                upper,
                throws_bounds: Vec::new(),
                inst: None,
                declared_bounds_count,
                is_throws: false,
            }),
        });
        self.inferencevars.push(tvar);
        self.undetvars.push(undet);
        undet
    }

    /// Mark an inference variable as a `throws` inference variable (JLS §18.1.3 / §18.4).
    pub(crate) fn mark_throws_var(&self, ctx: &mut CompilerContext<'_>, tvar: TypeId) {
        if let Some(u) = self.undet_for(tvar)
            && let TypeKind::UndetVar(ref mut data) = ctx.types[u].kind
        {
            data.is_throws = true;
        }
    }

    /// Find the `UndetVar` corresponding to inference variable `tvar` (if owned by this context).
    pub(crate) fn undet_for(&self, tvar: TypeId) -> Option<TypeId> {
        self.inferencevars
            .iter()
            .position(|&v| v == tvar)
            .map(|i| self.undetvars[i])
    }

    /// Map occurrences of `inferencevars` in `ty` to their `UndetVar`s (or instantiated types if
    /// already solved) (`InferenceContext.asUndetVar`).
    pub(crate) fn as_undet_var(&self, ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
        if self.inferencevars.is_empty() {
            return ty;
        }
        match &ctx.types[ty].kind {
            TypeKind::TypeVar { .. } => {
                let ty_sym = ctx.types[ty].tsym;
                if let Some(idx) = self
                    .inferencevars
                    .iter()
                    .position(|&v| v == ty || (ty_sym.is_some() && ctx.types[v].tsym == ty_sym))
                {
                    let u = self.undetvars[idx];
                    return match &ctx.types[u].kind {
                        TypeKind::UndetVar(data) => data.inst.unwrap_or(u),
                        _ => u,
                    };
                }
                return ty;
            }
            TypeKind::Class(c)
                if c.typarams_field.is_empty()
                    && ctx.types[c.outer_field].tag == TypeTag::None
                    && !c.is_union
                    && !c.is_intersection =>
            {
                return ty;
            }
            TypeKind::Primitive
            | TypeKind::Bottom
            | TypeKind::Void
            | TypeKind::NoType
            | TypeKind::Error { .. } => {
                return ty;
            }
            _ => {}
        }
        let targets: Vec<TypeId> = self
            .undetvars
            .iter()
            .map(|&u| match &ctx.types[u].kind {
                TypeKind::UndetVar(data) => data.inst.unwrap_or(u),
                _ => u,
            })
            .collect();
        types::subst(ctx, ty, &self.inferencevars, &targets)
    }

    /// Map `as_undet_var` across a slice of types (`InferenceContext.asUndetVars`).
    pub(crate) fn as_undet_vars(
        &self,
        ctx: &mut CompilerContext<'_>,
        tys: &[TypeId],
    ) -> Vec<TypeId> {
        tys.iter().map(|&t| self.as_undet_var(ctx, t)).collect()
    }

    /// Substitute solved inference variables into `ty`, leaving unsolved ones as their `qtype`
    /// (`InferenceContext.asInstType`).
    pub(crate) fn as_inst_type(&self, ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
        if self.inferencevars.is_empty() {
            return ty;
        }
        let inst = self.inst_types(ctx);
        types::subst(ctx, ty, &self.inferencevars, &inst)
    }

    /// Substitute solved inference variables across a slice of types (`InferenceContext.asInstTypes`).
    pub(crate) fn as_inst_types(
        &self,
        ctx: &mut CompilerContext<'_>,
        tys: &[TypeId],
    ) -> Vec<TypeId> {
        if self.inferencevars.is_empty() {
            return tys.to_vec();
        }
        let inst = self.inst_types(ctx);
        types::subst_list(ctx, tys, &self.inferencevars, &inst)
    }

    /// Return the current instantiation for each variable in `inferencevars` (or its `qtype` if unsolved).
    pub(crate) fn inst_types(&self, ctx: &CompilerContext<'_>) -> Vec<TypeId> {
        self.undetvars
            .iter()
            .zip(self.inferencevars.iter())
            .map(|(&u, &q)| match &ctx.types[u].kind {
                TypeKind::UndetVar(data) => data.inst.unwrap_or(q),
                _ => q,
            })
            .collect()
    }

    /// Return all unsolved inference variables (`InferenceContext.restvars`).
    pub(crate) fn restvars(&self, ctx: &CompilerContext<'_>) -> Vec<TypeId> {
        self.undetvars
            .iter()
            .zip(self.inferencevars.iter())
            .filter_map(|(&u, &q)| match &ctx.types[u].kind {
                TypeKind::UndetVar(data) if data.inst.is_none() => Some(q),
                _ => None,
            })
            .collect()
    }

    /// Return all unsolved `UndetVar` handles.
    pub(crate) fn unsolved_undetvars(&self, ctx: &CompilerContext<'_>) -> Vec<TypeId> {
        self.undetvars
            .iter()
            .copied()
            .filter(|&u| matches!(&ctx.types[u].kind, TypeKind::UndetVar(d) if d.inst.is_none()))
            .collect()
    }

    /// Return true if `ty` contains any unsolved inference variable of this context
    /// (`InferenceContext.free(Type)`).
    pub(crate) fn free(&self, ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
        let rest = self.restvars(ctx);
        !rest.is_empty() && types::contains_any(ctx, ty, &rest)
    }

    /// Return true if any type in `tys` contains an unsolved inference variable of this context
    /// (`InferenceContext.free(List<Type>)`).
    pub(crate) fn free_list(&self, ctx: &CompilerContext<'_>, tys: &[TypeId]) -> bool {
        let rest = self.restvars(ctx);
        !rest.is_empty() && types::list_contains_any(ctx, tys, &rest)
    }

    /// Adopt an existing `UndetVar` from an outer `InferenceContext` (sharing the same `TypeId`)
    /// so nested poly-expression inference can incorporate bounds bidirectionally without treating
    /// outer inference variables as rigid `Object`-bounded type variables.
    pub(crate) fn adopt_undet_var(&mut self, ctx: &CompilerContext<'_>, undet_id: TypeId) {
        let qtype = match &ctx.types[undet_id].kind {
            TypeKind::UndetVar(d) => d.qtype,
            _ => return,
        };
        if !self.inferencevars.contains(&qtype) && !self.undetvars.contains(&undet_id) {
            self.inferencevars.push(qtype);
            self.undetvars.push(undet_id);
        }
    }

    /// Return true if `tvar` is an inference variable owned by (or adopted into) this context.
    pub(crate) fn is_var(&self, tvar: TypeId) -> bool {
        self.inferencevars.contains(&tvar)
    }

    /// Return true if `tvar` (assumed unsolved in `self`) already has at least one proper bound
    /// (an `Eq` or `Lower` bound not mentioning any unsolved var, or a non-`Object` proper `Upper`
    /// bound).
    pub(crate) fn has_proper_bounds(&self, ctx: &mut CompilerContext<'_>, tvar: TypeId) -> bool {
        let Some(u) = self.undet_for(tvar) else {
            return false;
        };
        let rest = self.restvars(ctx);
        let (lowers, eqs, uppers) = match &ctx.types[u].kind {
            TypeKind::UndetVar(d) => {
                if d.inst.is_some() {
                    return true;
                }
                (d.lower.clone(), d.eq.clone(), d.upper.clone())
            }
            _ => return false,
        };
        if self
            .as_inst_types(ctx, &eqs)
            .into_iter()
            .any(|t| ctx.types[t].tag != TypeTag::Bot && !types::contains_any(ctx, t, &rest))
        {
            return true;
        }
        if self
            .as_inst_types(ctx, &lowers)
            .into_iter()
            .any(|t| ctx.types[t].tag != TypeTag::Bot && !types::contains_any(ctx, t, &rest))
        {
            return true;
        }
        let obj_sym = ctx.types[ctx.symtab.object_type].tsym;
        self.as_inst_types(ctx, &uppers).into_iter().any(|t| {
            !(types::contains_any(ctx, t, &rest)
                || (ctx.types[t].tag == TypeTag::Class
                    && !types::is_compound(ctx, t)
                    && ctx.types[t].tsym == obj_sym))
        })
    }

    /// Compute the transitive dependency closure of `start_vars` among unsolved variables of `self`
    /// (used by `DeferredAttrContext::can_influence`, matching javac `InferenceGraph.Node.closure`).
    pub(crate) fn dependency_closure(
        &self,
        ctx: &CompilerContext<'_>,
        start_vars: &[TypeId],
    ) -> Vec<TypeId> {
        let n = self.undetvars.len();
        if n == 0 || start_vars.is_empty() {
            return Vec::new();
        }
        let mut is_unsolved = vec![false; n];
        for (i, &u) in self.undetvars.iter().enumerate() {
            if matches!(&ctx.types[u].kind, TypeKind::UndetVar(d) if d.inst.is_none()) {
                is_unsolved[i] = true;
            }
        }
        let mut deps: Vec<Vec<usize>> = vec![Vec::new(); n];
        for i in 0..n {
            if !is_unsolved[i] {
                continue;
            }
            let u = self.undetvars[i];
            let all_bounds = match &ctx.types[u].kind {
                TypeKind::UndetVar(d) => {
                    let mut b = Vec::with_capacity(d.lower.len() + d.eq.len() + d.upper.len());
                    b.extend_from_slice(&d.lower);
                    b.extend_from_slice(&d.eq);
                    b.extend_from_slice(&d.upper);
                    b
                }
                _ => continue,
            };
            for (j, &unsolved) in is_unsolved.iter().enumerate() {
                if j != i && unsolved {
                    let qj = self.inferencevars[j];
                    if all_bounds.iter().any(|&b| types::contains(ctx, b, qj)) {
                        deps[i].push(j);
                    }
                }
            }
        }
        let mut visited = vec![false; n];
        let mut stack = Vec::new();
        for &sv in start_vars {
            if let Some(idx) = self.inferencevars.iter().position(|&v| v == sv)
                && is_unsolved[idx]
            {
                stack.push(idx);
            }
        }
        let mut out = Vec::new();
        while let Some(cur) = stack.pop() {
            if !visited[cur] && is_unsolved[cur] {
                visited[cur] = true;
                out.push(self.inferencevars[cur]);
                for &d in &deps[cur] {
                    if !visited[d] {
                        stack.push(d);
                    }
                }
            }
        }
        out
    }

    /// Return the subset of `vars` that are still unsolved in this context, or if `vars` contains
    /// types containing inference vars, return all unsolved inference vars mentioned by `vars`
    /// (`InferenceContext.min`).
    pub(crate) fn min_var(&self, ctx: &CompilerContext<'_>, vars: &[TypeId]) -> Vec<TypeId> {
        let rest = self.restvars(ctx);
        rest.into_iter()
            .filter(|&v| vars.iter().any(|&t| types::contains(ctx, t, v)))
            .collect()
    }

    /// Copy/merge this inference context's variables and their current `UndetVar`s into `other`
    /// (`InferenceContext.dupTo` / `save`/`restore` merge for nested poly expressions).
    pub(crate) fn dup_to(&self, ctx: &mut CompilerContext<'_>, other: &mut InferenceContext) {
        for (&iv, &uv) in self.inferencevars.iter().zip(self.undetvars.iter()) {
            if !other.inferencevars.contains(&iv) {
                let cloned_data = ctx.types[uv].clone();
                let new_uv = ctx.types.alloc(cloned_data);
                other.inferencevars.push(iv);
                other.undetvars.push(new_uv);
            }
        }
        if self.unchecked {
            other.unchecked = true;
        }
    }

    /// Save a snapshot of all `UndetVarData` bounds/instantiations for speculative rollback.
    pub(crate) fn save(&self, ctx: &CompilerContext<'_>) -> Vec<UndetVarData> {
        self.undetvars
            .iter()
            .map(|&u| match &ctx.types[u].kind {
                TypeKind::UndetVar(d) => d.clone(),
                _ => UndetVarData {
                    qtype: u,
                    lower: Vec::new(),
                    eq: Vec::new(),
                    upper: Vec::new(),
                    throws_bounds: Vec::new(),
                    inst: None,
                    declared_bounds_count: 0,
                    is_throws: false,
                },
            })
            .collect()
    }

    /// Restore a snapshot saved via `save()`.
    pub(crate) fn restore(&self, ctx: &mut CompilerContext<'_>, saved: Vec<UndetVarData>) {
        for (&u, data) in self.undetvars.iter().zip(saved) {
            if let TypeKind::UndetVar(ref mut target) = ctx.types[u].kind {
                *target = data;
            }
        }
    }

    /// Add a bound to `undet_id`, returning `true` if the bound was genuinely new.
    pub(crate) fn add_bound(
        &self,
        ctx: &mut CompilerContext<'_>,
        undet_id: TypeId,
        kind: InferenceBound,
        raw_bound: TypeId,
    ) -> bool {
        let qtype = match &ctx.types[undet_id].kind {
            TypeKind::UndetVar(d) => d.qtype,
            _ => return false,
        };
        // Normalize UndetVar references inside bound back to their qtype / inst
        let bound = normalize_bound(ctx, raw_bound);
        if types::is_same_tvar(ctx, bound, qtype)
            || bound == undet_id
            || ctx.types[bound].tag == TypeTag::Error
        {
            return false;
        }
        // Null (`Bot`) is ignored as a Lower bound unless no other lower bound exists; in javac
        // `addBound` skips Bot for Lower/Upper/Eq except when explicitly needed.
        if ctx.types[bound].tag == TypeTag::Bot && kind != InferenceBound::Eq {
            return false;
        }
        // Box primitive bounds (inference variables can only be instantiated to reference types)
        let bound = if types::is_primitive(ctx, bound) {
            types::boxed_type_or_type(ctx, bound)
        } else {
            bound
        };
        let existing = match &ctx.types[undet_id].kind {
            TypeKind::UndetVar(d) => {
                let bounds = d.bounds(kind);
                if bounds.contains(&bound) {
                    return false;
                }
                // Fast check for simple TypeVar/non-generic Class bounds without cloning
                let bound_is_tvar = ctx.types[bound].tag == TypeTag::TypeVar;
                if bound_is_tvar {
                    if bounds.iter().any(|&prev| {
                        ctx.types[prev].tag == TypeTag::TypeVar
                            && types::is_same_tvar(ctx, prev, bound)
                    }) {
                        return false;
                    }
                    // No need to check full is_same_type against non-TypeVar bounds
                    None
                } else {
                    Some(bounds.to_vec())
                }
            }
            _ => return false,
        };
        if let Some(existing) = existing {
            for prev in existing {
                if prev == bound || types::is_same_type(ctx, prev, bound) {
                    return false;
                }
            }
        }
        if let TypeKind::UndetVar(ref mut d) = ctx.types[undet_id].kind {
            d.bounds_mut(kind).push(bound);
            return true;
        }
        false
    }

    /// Prepend an upper bound (used for return-target upper bounds so they precede declared
    /// upper bounds, matching OpenJDK `UndetVar.addBound` list prepending order).
    fn prepend_upper_bound(
        &self,
        ctx: &mut CompilerContext<'_>,
        undet_id: TypeId,
        raw_bound: TypeId,
    ) -> bool {
        let qtype = match &ctx.types[undet_id].kind {
            TypeKind::UndetVar(d) => d.qtype,
            _ => return false,
        };
        let bound = normalize_bound(ctx, raw_bound);
        if types::is_same_tvar(ctx, bound, qtype)
            || bound == undet_id
            || ctx.types[bound].tag == TypeTag::Error
            || ctx.types[bound].tag == TypeTag::Bot
        {
            return false;
        }
        let bound = if types::is_primitive(ctx, bound) {
            types::boxed_type_or_type(ctx, bound)
        } else {
            bound
        };
        let existing = match &ctx.types[undet_id].kind {
            TypeKind::UndetVar(d) => d.upper.clone(),
            _ => return false,
        };
        for prev in existing {
            if prev == bound || types::is_same_type(ctx, prev, bound) {
                return false;
            }
        }
        if let TypeKind::UndetVar(ref mut d) = ctx.types[undet_id].kind {
            d.upper.insert(0, bound);
            return true;
        }
        false
    }

    /// Total bound count across all `UndetVar`s (used to detect fixed-point convergence).
    fn total_bounds(&self, ctx: &CompilerContext<'_>) -> usize {
        self.undetvars
            .iter()
            .map(|&u| match &ctx.types[u].kind {
                TypeKind::UndetVar(d) => {
                    d.lower.len() + d.eq.len() + d.upper.len() + d.throws_bounds.len()
                }
                _ => 0,
            })
            .sum()
    }

    /// Bounded worklist bound incorporation (`Infer.doIncorporation`, JLS §18.3).
    ///
    /// Propagates:
    /// 1. Symmetry between inference variables (`alpha = beta`, `alpha <: beta`).
    /// 2. Transitivity across `Eq`/`Eq`, `Eq`/`Upper`, `Lower`/`Eq`, `Lower`/`Upper`.
    /// 3. Parameterized supertype projections (JLS §18.3.1): when two upper/eq bounds share a
    ///    common generic supertype `C<A1..>` and `C<B1..>`, enforces `Ai = Bi`.
    pub(crate) fn do_incorporation(
        &mut self,
        ctx: &mut CompilerContext<'_>,
    ) -> Result<(), InferenceException> {
        if self.undetvars.is_empty() {
            return Ok(());
        }
        let n = self.undetvars.len();
        let mut seen_lowers = vec![0usize; n];
        let mut seen_eqs = vec![0usize; n];
        let mut seen_uppers = vec![0usize; n];
        let mut seen_inst = vec![false; n];
        // Fast O(1) lookup tables for large inference contexts (`n > 8`) so inter-variable
        // transitivity does not perform O(n) linear scans per `(lower, upper)` pair.
        let use_fast_maps = n > 8;
        let mut var_to_target: HashMap<TypeId, TypeId> = if use_fast_maps {
            HashMap::with_capacity(n)
        } else {
            HashMap::new()
        };
        let mut sym_to_target: HashMap<SymId, TypeId> = if use_fast_maps {
            HashMap::with_capacity(n)
        } else {
            HashMap::new()
        };
        let mut undet_to_idx: HashMap<TypeId, usize> = if use_fast_maps {
            HashMap::with_capacity(n)
        } else {
            HashMap::new()
        };
        let mut upper_sets: Vec<HashSet<TypeId>> = Vec::new();
        let mut lower_sets: Vec<HashSet<TypeId>> = Vec::new();
        if use_fast_maps {
            upper_sets.reserve(n);
            lower_sets.reserve(n);
            for (i, (&v, &u)) in self
                .inferencevars
                .iter()
                .zip(self.undetvars.iter())
                .enumerate()
            {
                let target = match &ctx.types[u].kind {
                    TypeKind::UndetVar(d) => {
                        upper_sets.push(d.upper.iter().copied().collect());
                        lower_sets.push(d.lower.iter().copied().collect());
                        d.inst.unwrap_or(u)
                    }
                    _ => {
                        upper_sets.push(HashSet::new());
                        lower_sets.push(HashSet::new());
                        u
                    }
                };
                var_to_target.insert(v, target);
                if let Some(tsym) = ctx.types[v].tsym {
                    sym_to_target.entry(tsym).or_insert(target);
                }
                undet_to_idx.insert(u, i);
            }
        }
        for _step in 0..MAX_INCORPORATION_STEPS {
            let before = self.total_bounds(ctx);

            // Step 1: Symmetrize inter-variable bounds and check instantiated vars
            for idx in 0..self.undetvars.len() {
                let u = self.undetvars[idx];
                let (q, inst, lowers_len, eqs_len, uppers_len, declared_bounds_count) =
                    match &ctx.types[u].kind {
                        TypeKind::UndetVar(d) => (
                            d.qtype,
                            d.inst,
                            d.lower.len(),
                            d.eq.len(),
                            d.upper.len(),
                            d.declared_bounds_count,
                        ),
                        _ => continue,
                    };

                let prev_l = seen_lowers[idx];
                let prev_e = seen_eqs[idx];
                let prev_u = seen_uppers[idx];
                if lowers_len == prev_l
                    && eqs_len == prev_e
                    && uppers_len == prev_u
                    && (inst.is_none() || seen_inst[idx])
                {
                    continue;
                }

                let (lowers, eqs, uppers) = match &ctx.types[u].kind {
                    TypeKind::UndetVar(d) => (d.lower.clone(), d.eq.clone(), d.upper.clone()),
                    _ => continue,
                };
                seen_lowers[idx] = lowers_len;
                seen_eqs[idx] = eqs_len;
                seen_uppers[idx] = uppers_len;

                // If `u` is already instantiated to `t`, propagate `t` into all (or newly added) bounds of `u`.
                if let Some(t) = inst {
                    let check_all = !seen_inst[idx];
                    seen_inst[idx] = true;
                    let l_start = if check_all { 0 } else { prev_l };
                    let e_start = if check_all { 0 } else { prev_e };
                    let u_start = if check_all { 0 } else { prev_u };
                    for &l in &lowers[l_start..] {
                        let l_u = self.as_undet_var(ctx, l);
                        let t_u = self.as_undet_var(ctx, t);
                        let mut warn = false;
                        if !types::is_subtype_unchecked(ctx, l_u, t_u, &mut warn) {
                            return Err(InferenceException::new(
                                "compiler.misc.infer.no.conforming.instance.exists",
                                "inferred type does not conform to lower bound",
                            ));
                        }
                        if warn {
                            self.unchecked = true;
                        }
                    }
                    for &e in &eqs[e_start..] {
                        let e_u = self.as_undet_var(ctx, e);
                        let t_u = self.as_undet_var(ctx, t);
                        if !types::is_same_type(ctx, e_u, t_u) {
                            return Err(InferenceException::new(
                                "compiler.misc.infer.no.conforming.instance.exists",
                                "inferred type does not conform to equality bound",
                            ));
                        }
                    }
                    for &up in &uppers[u_start..] {
                        let up_u = self.as_undet_var(ctx, up);
                        let t_u = self.as_undet_var(ctx, t);
                        let mut warn = false;
                        if !types::is_subtype_unchecked(ctx, t_u, up_u, &mut warn) {
                            return Err(InferenceException::new(
                                "compiler.misc.infer.no.conforming.instance.exists",
                                "inferred type does not conform to upper bound",
                            ));
                        }
                        if warn {
                            self.unchecked = true;
                        }
                    }
                    continue;
                }

                // Symmetrize newly added direct variable-to-variable bounds
                for &e in &eqs[prev_e..] {
                    if let Some(other_u) = self.undet_for(e)
                        && other_u != u
                    {
                        self.add_bound(ctx, other_u, InferenceBound::Eq, q);
                    }
                }
                for &l in &lowers[prev_l..] {
                    if let Some(other_u) = self.undet_for(l)
                        && other_u != u
                    {
                        self.add_bound(ctx, other_u, InferenceBound::Upper, q);
                    }
                }
                for &up in &uppers[prev_u..] {
                    if let Some(other_u) = self.undet_for(up)
                        && other_u != u
                    {
                        self.add_bound(ctx, other_u, InferenceBound::Lower, q);
                    }
                }

                // Step 2: Pairwise transitivity reductions on `u` (only pairs with >= 1 new bound)
                // Eq x Eq => isSameType
                if eqs_len > prev_e {
                    for i in 0..eqs.len() {
                        let j_start = (i + 1).max(prev_e);
                        for j in j_start..eqs.len() {
                            let s = self.as_undet_var(ctx, eqs[i]);
                            let t = self.as_undet_var(ctx, eqs[j]);
                            if !types::is_same_type(ctx, s, t) {
                                let frag = format!(
                                    "(compiler.misc.incompatible.eq.bounds: {}, {})",
                                    resolve::format_type_name(ctx, q),
                                    format_bounds_list(ctx, &eqs),
                                );
                                return Err(InferenceException::new(
                                    "compiler.misc.incompatible.eq.bounds",
                                    frag,
                                ));
                            }
                        }
                    }
                }

                // Eq x Upper => Eq <: Upper
                if eqs_len > prev_e || uppers_len > prev_u {
                    for (ei, &e) in eqs.iter().enumerate() {
                        let u_start = if ei < prev_e { prev_u } else { 0 };
                        for &up in &uppers[u_start..] {
                            if e == up {
                                continue;
                            }
                            let s = self.as_undet_var(ctx, e);
                            let t = self.as_undet_var(ctx, up);
                            let mut warn = false;
                            let ok = types::is_subtype_unchecked(ctx, s, t, &mut warn);
                            if warn {
                                self.unchecked = true;
                            }
                            if !ok {
                                let frag = format_incompatible_bounds(
                                    ctx,
                                    q,
                                    InferenceBound::Eq,
                                    &eqs,
                                    InferenceBound::Upper,
                                    &uppers,
                                );
                                return Err(InferenceException::new(
                                    "compiler.misc.incompatible.bounds",
                                    frag,
                                ));
                            }
                        }
                    }
                }

                // Lower x Eq => Lower <: Eq
                if lowers_len > prev_l || eqs_len > prev_e {
                    for (li, &l) in lowers.iter().enumerate() {
                        let e_start = if li < prev_l { prev_e } else { 0 };
                        for &e in &eqs[e_start..] {
                            if l == e {
                                continue;
                            }
                            let s = self.as_undet_var(ctx, l);
                            let t = self.as_undet_var(ctx, e);
                            let mut warn = false;
                            let ok = types::is_subtype_unchecked(ctx, s, t, &mut warn);
                            if warn {
                                self.unchecked = true;
                            }
                            if !ok {
                                let frag = format_incompatible_bounds(
                                    ctx,
                                    q,
                                    InferenceBound::Eq,
                                    &eqs,
                                    InferenceBound::Lower,
                                    &lowers,
                                );
                                return Err(InferenceException::new(
                                    "compiler.misc.incompatible.bounds",
                                    frag,
                                ));
                            }
                        }
                    }
                }

                // Lower x Upper => Lower <: Upper
                if lowers_len > prev_l || uppers_len > prev_u {
                    for (li, &l) in lowers.iter().enumerate() {
                        let u_start = if li < prev_l { prev_u } else { 0 };
                        let s_fast = if use_fast_maps && ctx.types[l].tag == TypeTag::TypeVar {
                            var_to_target
                                .get(&l)
                                .copied()
                                .or_else(|| {
                                    ctx.types[l]
                                        .tsym
                                        .and_then(|sym| sym_to_target.get(&sym).copied())
                                })
                                .unwrap_or(l)
                        } else {
                            self.as_undet_var(ctx, l)
                        };
                        let s_is_undet = ctx.types[s_fast].tag == TypeTag::UndetVar;
                        let s_idx = if use_fast_maps && s_is_undet {
                            undet_to_idx.get(&s_fast).copied()
                        } else {
                            None
                        };
                        for &up in &uppers[u_start..] {
                            if l == up {
                                continue;
                            }
                            let t = if use_fast_maps && ctx.types[up].tag == TypeTag::TypeVar {
                                var_to_target
                                    .get(&up)
                                    .copied()
                                    .or_else(|| {
                                        ctx.types[up]
                                            .tsym
                                            .and_then(|sym| sym_to_target.get(&sym).copied())
                                    })
                                    .unwrap_or(up)
                            } else {
                                self.as_undet_var(ctx, up)
                            };
                            if s_is_undet && ctx.types[t].tag == TypeTag::UndetVar {
                                if let Some(si) = s_idx {
                                    if upper_sets[si].insert(up) {
                                        self.add_bound(ctx, s_fast, InferenceBound::Upper, up);
                                    }
                                } else {
                                    self.add_bound(ctx, s_fast, InferenceBound::Upper, up);
                                }
                                if let Some(&ti) =
                                    use_fast_maps.then(|| undet_to_idx.get(&t)).flatten()
                                {
                                    if lower_sets[ti].insert(l) {
                                        self.add_bound(ctx, t, InferenceBound::Lower, l);
                                    }
                                } else {
                                    self.add_bound(ctx, t, InferenceBound::Lower, l);
                                }
                                continue;
                            }
                            if s_is_undet
                                && let Some(si) = s_idx
                                && t == up
                                && matches!(
                                    &ctx.types[up].kind,
                                    TypeKind::Class(c)
                                        if c.typarams_field.is_empty()
                                            && !c.is_union
                                            && !c.is_intersection
                                )
                                && !types::is_raw(ctx, up)
                                && upper_sets[si].contains(&up)
                            {
                                continue;
                            }
                            let mut warn = false;
                            let ok = types::is_subtype_unchecked(ctx, s_fast, t, &mut warn);
                            if ok
                                && !warn
                                && s_is_undet
                                && t == up
                                && let Some(si) = s_idx
                            {
                                upper_sets[si].insert(up);
                            }
                            if warn {
                                self.unchecked = true;
                            }
                            if !ok {
                                // If `uppers` includes a return-target upper bound (added via
                                // `incorporate_return_constraint`, so `uppers.len() > declared_bounds_count`)
                                // and all proper lower bounds conform to the declared upper bounds,
                                // report `inferred.do.not.conform.to.upper.bounds` against `lub(lowers)`
                                // (1:1 with OpenJDK `Infer.reportInstError` / `needsEagerInstantiation`).
                                if eqs.is_empty() && uppers.len() > declared_bounds_count {
                                    let rest = self.restvars(ctx);
                                    let proper_lowers: Vec<TypeId> = self
                                        .as_inst_types(ctx, &lowers)
                                        .into_iter()
                                        .filter(|&lt| {
                                            ctx.types[lt].tag != TypeTag::Bot
                                                && !types::contains_any(ctx, lt, &rest)
                                        })
                                        .collect();
                                    let decl_uppers =
                                        &uppers[uppers.len() - declared_bounds_count..];
                                    let decl_ok = !proper_lowers.is_empty()
                                        && proper_lowers.iter().all(|&pl| {
                                            decl_uppers.iter().all(|&du| {
                                                let du_u = self.as_undet_var(ctx, du);
                                                let mut w = false;
                                                types::is_subtype_unchecked(ctx, pl, du_u, &mut w)
                                            })
                                        });
                                    if decl_ok {
                                        let inst_ty = if proper_lowers.len() == 1 {
                                            proper_lowers[0]
                                        } else {
                                            types::lub(ctx, &proper_lowers)
                                        };
                                        let frag = format!(
                                            "(compiler.misc.inferred.do.not.conform.to.upper.bounds: {}, {})",
                                            resolve::format_type_name(ctx, inst_ty),
                                            format_bounds_list(ctx, &uppers),
                                        );
                                        return Err(InferenceException::new(
                                            "compiler.misc.inferred.do.not.conform.to.upper.bounds",
                                            frag,
                                        ));
                                    }
                                }
                                let frag = format_incompatible_bounds(
                                    ctx,
                                    q,
                                    InferenceBound::Upper,
                                    &uppers,
                                    InferenceBound::Lower,
                                    &lowers,
                                );
                                return Err(InferenceException::new(
                                    "compiler.misc.incompatible.bounds",
                                    frag,
                                ));
                            }
                        }
                    }
                }

                // Step 3: JLS §18.3.1 parameterized supertype projections among Upper bounds
                if uppers_len > prev_u && uppers.len() >= 2 {
                    self.incorporate_upper_bound_projections(ctx, &uppers, prev_u)?;
                }
            }

            let after = self.total_bounds(ctx);
            if after == before {
                break;
            }
        }
        Ok(())
    }

    /// JLS §18.3.1: If `S` and `T` are upper bounds of the same inference variable and both have
    /// parameterized supertypes `C<A1..An>` and `C<B1..Bn>`, reduce `Ai = Bi` for non-wildcard args.
    fn incorporate_upper_bound_projections(
        &self,
        ctx: &mut CompilerContext<'_>,
        uppers: &[TypeId],
        prev_u: usize,
    ) -> Result<(), InferenceException> {
        let obj_sym = ctx.types[ctx.symtab.object_type].tsym;
        let is_proj_class = |ctx: &CompilerContext<'_>, ty: TypeId| -> bool {
            ctx.types[ty].tag == TypeTag::Class && ctx.types[ty].tsym != obj_sym
        };
        // Only run if at least one newly added upper bound is a non-Object class type
        if !uppers[prev_u..].iter().any(|&t| is_proj_class(ctx, t)) {
            return Ok(());
        }
        let class_count = uppers.iter().filter(|&&t| is_proj_class(ctx, t)).count();
        if class_count < 2 {
            return Ok(());
        }
        for i in 0..uppers.len() {
            let s = uppers[i];
            if !is_proj_class(ctx, s) {
                continue;
            }
            let j_start = (i + 1).max(prev_u);
            if !uppers[j_start..].iter().any(|&t| is_proj_class(ctx, t)) {
                continue;
            }
            let s_closure = types::closure(ctx, s);
            for &t in &uppers[j_start..] {
                if !is_proj_class(ctx, t) {
                    continue;
                }
                for &sup_s in &s_closure {
                    let Some(sym) = ctx.types[sup_s].tsym else {
                        continue;
                    };
                    if !types::is_parameterized(ctx, sup_s) {
                        continue;
                    }
                    let Some(sup_t) = types::as_super(ctx, t, sym) else {
                        continue;
                    };
                    if !types::is_parameterized(ctx, sup_t) {
                        continue;
                    }
                    let args_s = types::type_args(ctx, sup_s);
                    let args_t = types::type_args(ctx, sup_t);
                    if args_s.len() != args_t.len() {
                        continue;
                    }
                    for (&a, &b) in args_s.iter().zip(args_t.iter()) {
                        if ctx.types[a].tag == TypeTag::Wildcard
                            || ctx.types[b].tag == TypeTag::Wildcard
                        {
                            continue;
                        }
                        let au = self.as_undet_var(ctx, a);
                        let bu = self.as_undet_var(ctx, b);
                        if !types::is_same_type(ctx, au, bu) {
                            return Err(InferenceException::new(
                                "compiler.misc.infer.no.conforming.instance.exists",
                                "incompatible upper bound type arguments",
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Full JLS §18.4 / javac `GraphSolver` resolution of all unsolved inference variables.
    pub(crate) fn solve(
        &mut self,
        ctx: &mut CompilerContext<'_>,
    ) -> Result<(), InferenceException> {
        let all_vars = self.inferencevars.clone();
        self.solve_subset(ctx, &all_vars)
    }

    /// Solve the transitive dependency closure of `target_vars` (used both by `solve()` and
    /// `DeferredAttrContext::complete` to instantiate input variables of stuck poly expressions).
    pub(crate) fn solve_subset(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        target_vars: &[TypeId],
    ) -> Result<(), InferenceException> {
        self.solve_subset_excluding(ctx, target_vars, &[])
    }

    /// Solve `target_vars` without prematurely instantiating any `UndetVar` listed in `excluded_undets`
    /// (used when solving local variables of a nested poly call while leaving adopted outer
    /// inference variables unsolved for the enclosing call).
    pub(crate) fn solve_subset_excluding(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        target_vars: &[TypeId],
        excluded_undets: &[TypeId],
    ) -> Result<(), InferenceException> {
        if self.undetvars.is_empty() || target_vars.is_empty() {
            return Ok(());
        }
        self.do_incorporation(ctx)?;

        // JLS §18.5.2.2: solve the entire dependency closure of `target_vars`, so if a multi-var
        // SCC like `{T, U}` (with `U <: T`) commits `T` first and leaves `U` for the next step,
        // `U` is still solved before `solve_subset_excluding` returns.
        let mut work_targets = self.dependency_closure(ctx, target_vars);
        for &tv in target_vars {
            if !work_targets.contains(&tv) {
                work_targets.push(tv);
            }
        }

        for _step in 0..MAX_SOLVE_STEPS {
            // Collect unsolved vars that are reachable from `work_targets`
            let unsolved = self.unsolved_undetvars(ctx);
            if unsolved.is_empty() {
                break;
            }
            let target_indices: Vec<usize> = self
                .inferencevars
                .iter()
                .enumerate()
                .filter_map(|(i, v)| {
                    let u = self.undetvars[i];
                    if work_targets.contains(v)
                        && unsolved.contains(&u)
                        && !excluded_undets.contains(&u)
                    {
                        Some(i)
                    } else {
                        None
                    }
                })
                .collect();
            if target_indices.is_empty() {
                break;
            }

            // Build dependency graph among all solvable unsolved vars in `self`
            let n = self.undetvars.len();
            let mut is_unsolved = vec![false; n];
            for (i, &u) in self.undetvars.iter().enumerate() {
                if !excluded_undets.contains(&u)
                    && matches!(&ctx.types[u].kind, TypeKind::UndetVar(d) if d.inst.is_none())
                {
                    is_unsolved[i] = true;
                }
            }

            let mut deps: Vec<Vec<usize>> = vec![Vec::new(); n];
            for i in 0..n {
                if !is_unsolved[i] {
                    continue;
                }
                let u = self.undetvars[i];
                let all_bounds = match &ctx.types[u].kind {
                    TypeKind::UndetVar(d) => {
                        let mut b = Vec::new();
                        b.extend_from_slice(&d.lower);
                        b.extend_from_slice(&d.eq);
                        b.extend_from_slice(&d.upper);
                        b
                    }
                    _ => continue,
                };
                for (j, &unsolved) in is_unsolved.iter().enumerate() {
                    if j != i && unsolved {
                        let qj = self.inferencevars[j];
                        if all_bounds.iter().any(|&b| types::contains(ctx, b, qj)) {
                            deps[i].push(j);
                        }
                    }
                }
            }

            // Compute reachable set from `target_indices`
            let mut reachable = vec![false; n];
            let mut stack = target_indices;
            while let Some(cur) = stack.pop() {
                if !reachable[cur] && is_unsolved[cur] {
                    reachable[cur] = true;
                    for &d in &deps[cur] {
                        if !reachable[d] {
                            stack.push(d);
                        }
                    }
                }
            }

            // Find strongly connected components of the reachable subgraph (Tarjan's algorithm)
            let sccs = tarjan_sccs(n, &reachable, &deps);
            if sccs.is_empty() {
                break;
            }

            // Pick a leaf SCC (one with no outgoing dependency to another unsolved SCC).
            // Tarjan emits SCCs in reverse topological order, so the first SCC is always a leaf!
            let leaf = &sccs[0];

            // Instantiate all variables in the leaf SCC
            self.instantiate_scc(ctx, leaf, excluded_undets)?;

            // Propagate newly instantiated values into remaining bounds and re-incorporate
            self.substitute_instantiated_into_bounds(ctx);
            self.do_incorporation(ctx)?;
        }
        Ok(())
    }

    /// Instantiate a leaf SCC of unsolved inference variables per JLS §18.4.
    fn instantiate_scc(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        scc: &[usize],
        excluded_undets: &[TypeId],
    ) -> Result<(), InferenceException> {
        let rest_vars: Vec<TypeId> = self.restvars(ctx);
        let outer_qtypes: Vec<TypeId> = excluded_undets
            .iter()
            .filter_map(|&u| match &ctx.types[u].kind {
                TypeKind::UndetVar(d) if d.inst.is_none() => Some(d.qtype),
                _ => None,
            })
            .collect();

        // Any adopted outer `UndetVar` (in `excluded_undets`) that already has a proper `Eq`
        // bound (e.g. `V2 = V` from an enclosing diamond target `FutureCombiner<V>`) provides a
        // grounded equality target for local variables whose `Eq` bounds reference it (like
        // `E = ListenableFuture<? extends V2>` in `ImmutableList.copyOf(futures)`).
        let mut outer_eq_from: Vec<TypeId> = Vec::new();
        let mut outer_eq_to: Vec<TypeId> = Vec::new();
        for &ou in excluded_undets {
            let (q, eqs) = match &ctx.types[ou].kind {
                TypeKind::UndetVar(d) if d.inst.is_none() => (d.qtype, d.eq.clone()),
                _ => continue,
            };
            let inst_outer_eqs = self.as_inst_types(ctx, &eqs);
            if let Some(&eq_ty) = inst_outer_eqs.iter().find(|&&t| {
                ctx.types[t].tag != TypeTag::Bot
                    && ctx.types[t].tag != TypeTag::Error
                    && !types::contains_any(ctx, t, &rest_vars)
            }) {
                outer_eq_from.push(q);
                outer_eq_to.push(eq_ty);
            }
        }

        // First try proper Eq / Lower / Throws / Upper bounds for each var in the SCC
        let mut chosen: Vec<Option<TypeId>> = vec![None; scc.len()];
        for (pos, &idx) in scc.iter().enumerate() {
            let u = self.undetvars[idx];
            let (lowers, eqs, uppers, is_throws) = match &ctx.types[u].kind {
                TypeKind::UndetVar(d) => {
                    (d.lower.clone(), d.eq.clone(), d.upper.clone(), d.is_throws)
                }
                _ => continue,
            };

            let inst_eqs = self.as_inst_types(ctx, &eqs);
            let grounded_eqs = if outer_eq_from.is_empty() {
                inst_eqs.clone()
            } else {
                types::subst_list(ctx, &inst_eqs, &outer_eq_from, &outer_eq_to)
            };
            let proper_eqs: Vec<TypeId> = grounded_eqs
                .iter()
                .copied()
                .filter(|&t| !types::contains_any(ctx, t, &rest_vars))
                .collect();

            if let Some(&eq_ty) = proper_eqs
                .iter()
                .find(|&&t| ctx.types[t].tag != TypeTag::Bot)
                .or_else(|| proper_eqs.first())
            {
                let inst_ty = if ctx.types[eq_ty].tag == TypeTag::Bot {
                    ctx.symtab.object_type
                } else {
                    eq_ty
                };
                chosen[pos] = Some(inst_ty);
                continue;
            }

            let inst_lowers = self.as_inst_types(ctx, &lowers);
            let grounded_lowers = if outer_eq_from.is_empty() {
                inst_lowers
            } else {
                types::subst_list(ctx, &inst_lowers, &outer_eq_from, &outer_eq_to)
            };
            let proper_lowers: Vec<TypeId> = grounded_lowers
                .into_iter()
                .filter(|&t| {
                    ctx.types[t].tag != TypeTag::Bot && !types::contains_any(ctx, t, &rest_vars)
                })
                .collect();

            if !proper_lowers.is_empty() {
                let lub_ty = if proper_lowers.len() == 1 {
                    proper_lowers[0]
                } else {
                    types::lub(ctx, &proper_lowers)
                };
                if ctx.types[lub_ty].tag != TypeTag::Error && ctx.types[lub_ty].tag != TypeTag::Bot
                {
                    chosen[pos] = Some(lub_ty);
                    continue;
                }
            }

            let inst_uppers = self.as_inst_types(ctx, &uppers);
            let grounded_uppers = if outer_eq_from.is_empty() {
                inst_uppers
            } else {
                types::subst_list(ctx, &inst_uppers, &outer_eq_from, &outer_eq_to)
            };
            let all_uppers_proper = grounded_uppers
                .iter()
                .all(|&t| !types::contains_any(ctx, t, &rest_vars));
            let proper_uppers: Vec<TypeId> = grounded_uppers
                .iter()
                .copied()
                .filter(|&t| !types::contains_any(ctx, t, &rest_vars))
                .collect();

            // JLS §18.4: open throws inference variable with no proper lower bounds defaults to RuntimeException
            if is_throws {
                let rt = ctx.symtab.runtime_exception_type;
                let fits_uppers = proper_uppers
                    .iter()
                    .all(|&up| types::is_subtype(ctx, rt, up));
                if fits_uppers {
                    chosen[pos] = Some(rt);
                    continue;
                }
            }

            // If this local variable has no proper Eq/Lower bounds, check if it is equated to an
            // unsolved outer inference variable `R` (with trivial Object upper bound) or bounded
            // above by an outer type `outer_up` that satisfies all of its proper upper bounds
            // (e.g. `show(i, relay(null))` / `bounded(l, nil())` where `U <: T <: Number`).
            if !outer_qtypes.is_empty() {
                let obj_sym = ctx.types[ctx.symtab.object_type].tsym;
                let only_trivial_upper = all_uppers_proper
                    && proper_uppers.iter().all(|&up| {
                        ctx.types[up].tag == TypeTag::Class
                            && !types::is_compound(ctx, up)
                            && ctx.types[up].tsym == obj_sym
                    });
                if only_trivial_upper
                    && let Some(&outer_eq) = inst_eqs.iter().find(|&&t| outer_qtypes.contains(&t))
                {
                    chosen[pos] = Some(outer_eq);
                    continue;
                }
                let local_rest_vars: Vec<TypeId> = rest_vars
                    .iter()
                    .copied()
                    .filter(|v| !outer_qtypes.contains(v))
                    .collect();
                let outer_satisfies =
                    |ctx: &mut CompilerContext<'_>, cand: TypeId, up: TypeId| -> bool {
                        if types::is_subtype_no_capture(ctx, cand, up) {
                            return true;
                        }
                        if let Some(cu) = self.undet_for(cand)
                            && let TypeKind::UndetVar(d) = &ctx.types[cu].kind
                        {
                            let cu_uppers = d.upper.clone();
                            return cu_uppers
                                .iter()
                                .any(|&u| types::is_subtype_no_capture(ctx, u, up));
                        }
                        false
                    };
                if let Some(&outer_up) = grounded_uppers.iter().find(|&&t| {
                    (outer_qtypes.contains(&t)
                        || (types::contains_any(ctx, t, &outer_qtypes)
                            && !types::contains_any(ctx, t, &local_rest_vars)))
                        && proper_uppers.iter().all(|&up| outer_satisfies(ctx, t, up))
                }) {
                    chosen[pos] = Some(outer_up);
                    continue;
                }
            }

            // Only pick from `proper_uppers` when ALL upper bounds are proper; if any upper bound
            // is cyclic/F-bounded (e.g. `U extends Comparable<? super U>` where `get_bounds` yields
            // `[Object, Comparable<? super U>]`), fall through to the F-bounded handler below!
            if all_uppers_proper && !proper_uppers.is_empty() {
                let glb_ty = if proper_uppers.len() == 1 {
                    proper_uppers[0]
                } else {
                    types::glb(ctx, &proper_uppers)
                };
                if ctx.types[glb_ty].tag == TypeTag::Error {
                    if !proper_uppers
                        .iter()
                        .any(|&u| ctx.types[u].tag == TypeTag::Error)
                    {
                        return Err(InferenceException::new(
                            "compiler.misc.infer.no.conforming.instance.exists",
                            "incompatible upper bounds: cannot form greatest lower bound",
                        ));
                    }
                } else {
                    chosen[pos] = Some(glb_ty);
                    continue;
                }
            }
        }

        // Handle cyclic / F-bounded SCCs where no proper upper bound existed (e.g. `T extends Node<T>`,
        // `T extends Comparable<? super T>`, or mutual cycles `A extends Node<B>, B extends Node<A>`).
        // Per JLS §18.4, allocate a fresh type variable `Z_i` for each remaining var in the SCC and
        // instantiate its upper bound to `glb([Z_k/α_k] U_i)`.
        let cyclic_positions: Vec<(usize, usize)> = scc
            .iter()
            .enumerate()
            .filter_map(|(pos, &idx)| chosen[pos].is_none().then_some((pos, idx)))
            .collect();
        if !cyclic_positions.is_empty() && chosen.iter().all(Option::is_none) {
            let scc_qtypes: Vec<TypeId> = cyclic_positions
                .iter()
                .map(|&(_, idx)| self.inferencevars[idx])
                .collect();
            let mut fresh_zs: Vec<TypeId> = Vec::with_capacity(cyclic_positions.len());
            for &(_, idx) in &cyclic_positions {
                let q = self.inferencevars[idx];
                let qname = ctx.types[q]
                    .tsym
                    .map_or(ctx.names.empty, |s| ctx.syms[s].name);
                let zsym = ctx.syms.alloc(crate::code::SymData {
                    kind: crate::code::Kind::Typ,
                    flags: crate::code::flags::SYNTHETIC,
                    name: qname,
                    owner: None,
                    ty: ctx.symtab.no_type,
                    erasure_field: None,
                    completer: crate::code::Completer::None,
                    metadata: crate::code::SymbolMetadata::default(),
                    detail: crate::code::SymKind::TypeVariable,
                });
                let zty = ctx.types.alloc(crate::code::TypeData {
                    tag: TypeTag::TypeVar,
                    tsym: Some(zsym),
                    metadata: Default::default(),
                    kind: TypeKind::TypeVar {
                        bound: Some(ctx.symtab.object_type),
                        lower: ctx.symtab.bot_type,
                    },
                });
                ctx.syms[zsym].ty = zty;
                fresh_zs.push(zty);
            }
            for (k, &(pos, idx)) in cyclic_positions.iter().enumerate() {
                let u = self.undetvars[idx];
                let uppers = match &ctx.types[u].kind {
                    TypeKind::UndetVar(d) => d.upper.clone(),
                    _ => Vec::new(),
                };
                if uppers.is_empty() {
                    chosen[pos] = Some(ctx.symtab.object_type);
                    continue;
                }
                let mut subst_uppers = Vec::with_capacity(uppers.len());
                let mut had_err_input = false;
                for up in uppers {
                    let up_inst = self.as_inst_type(ctx, up);
                    if ctx.types[up_inst].tag == TypeTag::Error {
                        had_err_input = true;
                        continue;
                    }
                    let up_z = types::subst(ctx, up_inst, &scc_qtypes, &fresh_zs);
                    subst_uppers.push(up_z);
                }
                let bound_ty = if subst_uppers.is_empty() {
                    ctx.symtab.object_type
                } else if subst_uppers.len() == 1 {
                    subst_uppers[0]
                } else {
                    types::glb(ctx, &subst_uppers)
                };
                if ctx.types[bound_ty].tag == TypeTag::Error && !had_err_input {
                    return Err(InferenceException::new(
                        "compiler.misc.infer.no.conforming.instance.exists",
                        "incompatible upper bounds: cannot form greatest lower bound",
                    ));
                }
                let zty = fresh_zs[k];
                if let TypeKind::TypeVar { ref mut bound, .. } = ctx.types[zty].kind {
                    *bound = Some(bound_ty);
                }
                chosen[pos] = Some(zty);
            }
        }

        // Commit instantiations (if only a subset of the SCC was chosen, leave the rest unsolved
        // so the next iteration of `solve_subset_excluding` re-evaluates their bounds with the
        // newly solved variables instead of defaulting them to `Object`).
        let any_chosen = chosen.iter().any(Option::is_some);
        for (pos, &idx) in scc.iter().enumerate() {
            let u = self.undetvars[idx];
            let Some(inst) =
                chosen[pos].or_else(|| (!any_chosen).then_some(ctx.symtab.object_type))
            else {
                continue;
            };
            if let TypeKind::UndetVar(ref mut d) = ctx.types[u].kind {
                d.inst = Some(inst);
            }
        }

        Ok(())
    }

    /// Replace newly solved variables inside remaining unsolved bounds so they become proper.
    fn substitute_instantiated_into_bounds(&self, ctx: &mut CompilerContext<'_>) {
        let inst = self.inst_types(ctx);
        for &u in &self.undetvars {
            let (is_unsolved, lower, eq, upper) = match &ctx.types[u].kind {
                TypeKind::UndetVar(d) => (
                    d.inst.is_none(),
                    d.lower.clone(),
                    d.eq.clone(),
                    d.upper.clone(),
                ),
                _ => continue,
            };
            if !is_unsolved {
                continue;
            }
            let new_lower = types::subst_list(ctx, &lower, &self.inferencevars, &inst);
            let new_eq = types::subst_list(ctx, &eq, &self.inferencevars, &inst);
            let new_upper = types::subst_list(ctx, &upper, &self.inferencevars, &inst);
            if let TypeKind::UndetVar(ref mut d) = ctx.types[u].kind {
                d.lower = new_lower;
                d.eq = new_eq;
                d.upper = new_upper;
            }
        }
    }

    /// Verify that all instantiated inference variables satisfy all of their bounds
    /// (`Infer.checkBounds`).
    pub(crate) fn check_bounds(
        &self,
        ctx: &mut CompilerContext<'_>,
    ) -> Result<(), InferenceException> {
        let unsolved_qtypes = self.restvars(ctx);
        for &u in &self.undetvars {
            let (inst, lowers, eqs, uppers) = match &ctx.types[u].kind {
                TypeKind::UndetVar(d) => (d.inst, d.lower.clone(), d.eq.clone(), d.upper.clone()),
                _ => continue,
            };
            let Some(t) = inst else {
                continue;
            };
            if ctx.types[t].tag == TypeTag::Error || types::contains_any(ctx, t, &unsolved_qtypes) {
                continue;
            }
            for &l in &lowers {
                let l_inst = self.as_inst_type(ctx, l);
                if ctx.types[l_inst].tag == TypeTag::Bot
                    || ctx.types[l_inst].tag == TypeTag::Error
                    || types::contains_any(ctx, l_inst, &unsolved_qtypes)
                {
                    continue;
                }
                let mut warn = false;
                if !types::is_subtype_unchecked(ctx, l_inst, t, &mut warn) {
                    return Err(InferenceException::new(
                        "compiler.misc.infer.no.conforming.instance.exists",
                        "inferred type does not conform to lower bound",
                    ));
                }
            }
            for &e in &eqs {
                let e_inst = self.as_inst_type(ctx, e);
                if ctx.types[e_inst].tag == TypeTag::Bot
                    || ctx.types[e_inst].tag == TypeTag::Error
                    || types::contains_any(ctx, e_inst, &unsolved_qtypes)
                {
                    continue;
                }
                if !types::is_same_type(ctx, e_inst, t) {
                    return Err(InferenceException::new(
                        "compiler.misc.infer.no.conforming.instance.exists",
                        "inferred type does not conform to equality bound",
                    ));
                }
            }
            for &up in &uppers {
                let up_inst = self.as_inst_type(ctx, up);
                if ctx.types[up_inst].tag == TypeTag::Error
                    || types::contains_any(ctx, up_inst, &unsolved_qtypes)
                {
                    continue;
                }
                let mut warn = false;
                if !types::is_subtype_unchecked(ctx, t, up_inst, &mut warn) {
                    return Err(InferenceException::new(
                        "compiler.misc.infer.no.conforming.instance.exists",
                        "inferred type does not conform to upper bound",
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Normalize any `UndetVar` inside `ty` to its `inst` or `qtype`.
fn normalize_bound(ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
    types::map_undet_to_typevar(ctx, ty, 0)
}

/// Tarjan's SCC algorithm over the `reachable` subset of `0..n`.
/// Returns SCCs in reverse topological order (leaf SCCs first).
pub(crate) fn tarjan_sccs(n: usize, reachable: &[bool], deps: &[Vec<usize>]) -> Vec<Vec<usize>> {
    struct State<'a> {
        reachable: &'a [bool],
        deps: &'a [Vec<usize>],
        index: usize,
        indices: Vec<Option<usize>>,
        lowlink: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        sccs: Vec<Vec<usize>>,
    }

    fn strongconnect(v: usize, st: &mut State<'_>) {
        st.indices[v] = Some(st.index);
        st.lowlink[v] = st.index;
        st.index += 1;
        st.stack.push(v);
        st.on_stack[v] = true;

        let neighbors = st.deps[v].clone();
        for w in neighbors {
            if !st.reachable[w] {
                continue;
            }
            if st.indices[w].is_none() {
                strongconnect(w, st);
                st.lowlink[v] = st.lowlink[v].min(st.lowlink[w]);
            } else if st.on_stack[w] {
                st.lowlink[v] = st.lowlink[v].min(st.indices[w].unwrap_or(usize::MAX));
            }
        }

        if st.lowlink[v] == st.indices[v].unwrap_or(usize::MAX) {
            let mut scc = Vec::new();
            while let Some(w) = st.stack.pop() {
                st.on_stack[w] = false;
                scc.push(w);
                if w == v {
                    break;
                }
            }
            st.sccs.push(scc);
        }
    }

    let mut st = State {
        reachable,
        deps,
        index: 0,
        indices: vec![None; n],
        lowlink: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        sccs: Vec::new(),
    };

    for (v, &is_reachable) in reachable.iter().enumerate().take(n) {
        if is_reachable && st.indices[v].is_none() {
            strongconnect(v, &mut st);
        }
    }

    st.sccs
}

// ============================================================================
// High-level `Infer.java` entry points
// ============================================================================

/// Check a single invocation argument `actual` against formal parameter `formal` during inference
/// (`Infer.checkStructuralInvocationArg` / `Resolve.MethodCheck`).
///
/// Handles:
/// - `Deferred` types (recorded into `deferred_ctx` if present, otherwise accepted during applicability)
/// - Strict (`allow_boxing == false`) vs loose boxing (`allow_boxing == true`)
/// - `UndetVar` bound recording via `types::is_subtype_unchecked` / `types::is_convertible`
pub(crate) fn check_structural_invocation_arg(
    ctx: &mut CompilerContext<'_>,
    actual: TypeId,
    formal: TypeId,
    allow_boxing: bool,
    inf_ctx: &mut InferenceContext,
    warn: &mut bool,
) -> bool {
    if ctx.types[actual].tag == TypeTag::Error || ctx.types[formal].tag == TypeTag::Error {
        return true;
    }
    if ctx.types[actual].tag == TypeTag::Deferred {
        // Deferred poly arguments are checked during DeferredAttrContext::complete
        return true;
    }
    let formal_u = inf_ctx.as_undet_var(ctx, formal);
    let actual_u = inf_ctx.as_undet_var(ctx, actual);

    // 1:1 with OpenJDK `Resolve.MethodResultInfo.check` / `U(found)`:
    // unwrap captured type variables to their upper bound (unless `found == pt` or `found` is
    // `pt`'s capture lower bound) and capture the resulting wildcard-parameterized type so
    // `CAP#1 extends Class<? extends B>` matches `Class<T>` with `T = CAP#2 extends B`.
    let lower_f = types::cvar_lower_bound(ctx, formal_u);
    let keep_actual = actual_u == formal_u
        || types::is_same_tvar(ctx, actual_u, formal_u)
        || (lower_f != formal_u
            && (actual_u == lower_f || types::is_same_tvar(ctx, actual_u, lower_f)));
    let actual_u = if keep_actual {
        actual_u
    } else {
        let u_res = types::cvar_upper_bound(ctx, actual_u);
        if u_res != actual_u {
            types::capture(ctx, u_res)
        } else {
            actual_u
        }
    };

    // Handle Bot (`null`) argument against UndetVar: valid (reference type), no non-null lower bound
    if ctx.types[actual_u].tag == TypeTag::Bot {
        return !types::is_primitive(ctx, formal_u);
    }

    if allow_boxing {
        // Loose invocation context (JLS §5.3): boxing/unboxing + widening + unchecked
        if types::is_primitive(ctx, actual_u) && ctx.types[formal_u].tag == TypeTag::UndetVar {
            let boxed = types::boxed_type_or_type(ctx, actual_u);
            inf_ctx.add_bound(ctx, formal_u, InferenceBound::Lower, boxed);
            return true;
        }
        types::is_convertible(ctx, actual_u, formal_u, warn)
    } else {
        // Strict invocation context (JLS §5.3): no boxing/unboxing
        if types::is_primitive(ctx, actual_u) != types::is_primitive(ctx, formal_u) {
            return false;
        }
        types::is_subtype_unchecked(ctx, actual_u, formal_u, warn)
    }
}

/// Instantiate a generic (`ForAll`) method type against argument types, optional explicit type
/// arguments, and optional target type `pt` (`Infer.instantiateMethod`).
///
/// Returns `(instantiated_method_type, inference_context)`.
/// If `deferred_ctx` is provided and has deferred poly arguments, completes deferred attribution
/// in dependency order before finalizing the return type.
#[expect(
    clippy::too_many_arguments,
    reason = "matches javac Infer.instantiateMethod signature"
)]
pub(crate) fn instantiate_method(
    ctx: &mut CompilerContext<'_>,
    forall_ty: TypeId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    pt: Option<TypeId>,
    allow_boxing: bool,
    use_varargs: bool,
    mut deferred_ctx: Option<&mut DeferredAttrContext>,
    outer_inf: Option<&mut InferenceContext>,
) -> Result<(TypeId, InferenceContext), InferenceException> {
    if ctx.log.has_unsupported() {
        return Err(InferenceException::new(
            "compiler.misc.infer.no.conforming.instance.exists",
            "nested invocation type expansion exceeds supported limit",
        ));
    }
    let (tvars, qtype) = match ctx.types[forall_ty].kind.clone() {
        TypeKind::ForAll { tvars, qtype } => (tvars, qtype),
        _ => return Ok((forall_ty, InferenceContext::empty())),
    };

    // Case 1: Explicit type arguments provided
    if !typeargtypes.is_empty() {
        return instantiate_method_explicit(
            ctx,
            &tvars,
            qtype,
            argtypes,
            typeargtypes,
            allow_boxing,
            use_varargs,
            deferred_ctx,
        );
    }

    // Case 2: Type inference
    // Create fresh instances of the method/diamond type variables (1:1 with OpenJDK
    // `Resolve.rawInstantiate` line 619 `types.newInstances(pmt.tvars)`) so recursive generic
    // calls (`beansOfTypeIncludingAncestors(pbf, type)`) and diamond constructors inside the
    // same generic class (`new InstantDeserializer<>(this, dtf)`) never collide with the
    // enclosing rigid type variable `T` appearing in `argtypes` or `pt`!
    let fresh_tvars = types::new_instances(ctx, &tvars);
    let fresh_qtype = types::subst(ctx, qtype, &tvars, &fresh_tvars);
    if let Some(dctx) = deferred_ctx.as_deref_mut() {
        for node in &mut dctx.nodes {
            node.formal_type = types::subst(ctx, node.formal_type, &tvars, &fresh_tvars);
        }
    }
    let mut inf_ctx = InferenceContext::new(ctx, &fresh_tvars);
    let local_undets = inf_ctx.undetvars.clone();

    // Discover and adopt any outer `UndetVar`s appearing in `pt` (or `argtypes`), plus any
    // active enclosing `UndetVar`s transitively referenced in their bounds, so deeply nested
    // poly invocations incorporate bounds bidirectionally with enclosing calls.
    let mut outer_undets: Vec<TypeId> = Vec::new();
    if let Some(target_pt) = pt {
        types::collect_undet_vars(ctx, target_pt, &mut outer_undets);
    }
    for &arg_ty in argtypes {
        types::collect_undet_vars(ctx, arg_ty, &mut outer_undets);
    }
    outer_undets.retain(|u| !inf_ctx.undetvars.contains(u));
    expand_active_outer_undets(ctx, &local_undets, &mut outer_undets);

    let outer_saved: Vec<(TypeId, UndetVarData)> = outer_undets
        .iter()
        .filter_map(|&u| match &ctx.types[u].kind {
            TypeKind::UndetVar(d) => Some((u, d.clone())),
            _ => None,
        })
        .collect();
    for &ou in &outer_undets {
        inf_ctx.adopt_undet_var(ctx, ou);
    }

    let _active_guard = ActiveUndetsGuard::push(&local_undets);
    let result = instantiate_method_inferred(
        ctx,
        &fresh_tvars,
        fresh_qtype,
        argtypes,
        pt,
        allow_boxing,
        use_varargs,
        deferred_ctx,
        outer_inf,
        &outer_undets,
        &mut inf_ctx,
    );

    match result {
        Ok(inst_mt) => {
            // Restore adopted outer `UndetVar`s before returning `inst_mt`: the inner call has
            // already read the outer bounds to solve its local type variables, and the enclosing
            // call's `incorporate_deferred_result` / `check_assignable` will immediately constrain
            // the outer `UndetVar`s from `inst_mt` ONCE (avoiding duplicate wildcard captures
            // `#CAP1 != #CAP2` on wildcard return types like `Collector<T, ?, C>`!).
            for (u, data) in outer_saved {
                if let TypeKind::UndetVar(ref mut target) = ctx.types[u].kind {
                    *target = data;
                }
            }
            Ok((inst_mt, inf_ctx))
        }
        Err(err) => {
            // Roll back any bounds speculatively added to adopted outer `UndetVar`s on failure.
            for (u, data) in outer_saved {
                if let TypeKind::UndetVar(ref mut target) = ctx.types[u].kind {
                    *target = data;
                }
            }
            Err(err)
        }
    }
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "explicit typeargs helper for instantiate_method"
)]
fn instantiate_method_explicit(
    ctx: &mut CompilerContext<'_>,
    tvars: &[TypeId],
    qtype: TypeId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    allow_boxing: bool,
    use_varargs: bool,
    deferred_ctx: Option<&mut DeferredAttrContext>,
) -> Result<(TypeId, InferenceContext), InferenceException> {
    if typeargtypes.len() != tvars.len() {
        return Err(InferenceException::new(
            "compiler.misc.wrong.number.type.args",
            format!(
                "wrong number of type arguments; required {}, found {}",
                tvars.len(),
                typeargtypes.len()
            ),
        ));
    }
    for (&tv, &ta) in tvars.iter().zip(typeargtypes.iter()) {
        if ctx.types[ta].tag == TypeTag::Error {
            continue;
        }
        for b in types::get_bounds(ctx, tv) {
            let inst_b = types::subst(ctx, b, tvars, typeargtypes);
            let mut warn = false;
            if !types::is_subtype_unchecked(ctx, ta, inst_b, &mut warn) {
                return Err(InferenceException::new(
                    "compiler.misc.inferred.do.not.conform.to.upper.bounds",
                    "explicit type argument does not conform to declared bound",
                ));
            }
        }
    }
    let inst_mt = types::subst(ctx, qtype, tvars, typeargtypes);
    let mut ic = InferenceContext::empty();
    if !check_args_against_method(ctx, inst_mt, argtypes, allow_boxing, use_varargs, &mut ic) {
        return Err(InferenceException::new(
            "compiler.misc.arg.length.mismatch",
            "actual arguments do not conform to formal parameters",
        ));
    }
    if let Some(dctx) = deferred_ctx {
        for node in &mut dctx.nodes {
            node.formal_type = types::subst(ctx, node.formal_type, tvars, typeargtypes);
        }
        dctx.complete(ctx, &mut ic)?;
    }
    Ok((inst_mt, ic))
}

#[inline(never)]
fn report_upper_bound_error_or_err(
    ctx: &mut CompilerContext<'_>,
    qtype: TypeId,
    check_call_pos: Option<crate::util::Pos>,
    e: InferenceException,
) -> Result<TypeId, InferenceException> {
    if e.key == "compiler.misc.inferred.do.not.conform.to.upper.bounds"
        && let Some(cpos) = check_call_pos
    {
        ctx.log.error(
            cpos,
            "compiler.err.prob.found.req",
            vec![e.message.clone()],
            format!("incompatible types: {}", e.message),
        );
        return Ok(ctx.types.alloc_method(
            types::param_types(ctx, qtype),
            ctx.symtab.err_type,
            Vec::new(),
            ctx.symtab.method_class,
        ));
    }
    Err(e)
}

#[expect(
    clippy::too_many_arguments,
    reason = "helper for instantiate_method Case 2 with rollback on error"
)]
fn instantiate_method_inferred(
    ctx: &mut CompilerContext<'_>,
    local_tvars: &[TypeId],
    qtype: TypeId,
    argtypes: &[TypeId],
    pt: Option<TypeId>,
    allow_boxing: bool,
    use_varargs: bool,
    mut deferred_ctx: Option<&mut DeferredAttrContext>,
    outer_inf: Option<&mut InferenceContext>,
    outer_undets: &[TypeId],
    inf_ctx: &mut InferenceContext,
) -> Result<TypeId, InferenceException> {
    let thrown = types::thrown_types(ctx, qtype);
    for &tv in local_tvars {
        if thrown.iter().any(|&th| types::contains(ctx, th, tv)) {
            inf_ctx.mark_throws_var(ctx, tv);
        }
    }

    if !check_args_against_method(ctx, qtype, argtypes, allow_boxing, use_varargs, inf_ctx) {
        return Err(InferenceException::new(
            "compiler.misc.infer.no.conforming.instance.exists",
            "actual arguments do not conform to formal parameters",
        ));
    }

    inf_ctx.do_incorporation(ctx)?;

    let check_call_pos = deferred_ctx.as_deref().and_then(|dctx| {
        if dctx.mode == DeferredAttrMode::Check {
            dctx.nodes
                .first()
                .map(|n| ctx.trees[ctx.envs[n.env].tree].pos)
        } else {
            None
        }
    });

    let target_is_primitive = pt.is_some_and(|t| types::is_primitive(ctx, t));
    if !target_is_primitive
        && let Some(target_pt) = pt
        && let Err(e) = incorporate_return_constraint(ctx, qtype, target_pt, inf_ctx)
    {
        return report_upper_bound_error_or_err(ctx, qtype, check_call_pos, e);
    }

    if let Some(dctx) = deferred_ctx.as_deref_mut()
        && let Err(e) = dctx.complete_with_context(ctx, inf_ctx, pt.is_some(), outer_undets)
    {
        return report_upper_bound_error_or_err(ctx, qtype, check_call_pos, e);
    }

    // JLS §18.5.2.1: when target type `pt` is primitive, incorporate the return constraint AFTER
    // deferred arguments (e.g. lambdas) have contributed bounds to the return inference variable,
    // so a wrapper lower bound like `Integer` can unbox and widen to `long` without conflicting with `Long`.
    if target_is_primitive
        && let Some(target_pt) = pt
        && let Err(e) = incorporate_return_constraint(ctx, qtype, target_pt, inf_ctx)
    {
        return report_upper_bound_error_or_err(ctx, qtype, check_call_pos, e);
    }

    if let Err(e) = inf_ctx.do_incorporation(ctx) {
        return report_upper_bound_error_or_err(ctx, qtype, check_call_pos, e);
    }

    // If nested inside an outer inference context (poly invocation as argument of outer generic call),
    // merge unsolved variables into the outer context so outer constraints can solve them too.
    if let Some(outer) = outer_inf {
        inf_ctx.dup_to(ctx, outer);
        return Ok(inf_ctx.as_inst_type(ctx, qtype));
    }

    // OpenJDK `Infer.instantiateMethod` lines 195-216 (`shouldPropagate`):
    // When this poly invocation is checked against an enclosing generic invocation's target type
    // containing unsolved outer `UndetVar`s, propagate unsolved local inference variables up to
    // the enclosing `InferenceContext` instead of prematurely solving unconstrained variables
    // (such as `K, V` in `HashMapSupplier.asSupplier()`) to `Object`.
    if !inf_ctx.unchecked
        && !outer_undets.is_empty()
        && let Some(target_pt) = pt
        && should_propagate(ctx, qtype, target_pt, inf_ctx, outer_undets)
    {
        let local_pairs: Vec<(TypeId, TypeId)> = inf_ctx
            .inferencevars
            .iter()
            .copied()
            .zip(inf_ctx.undetvars.iter().copied())
            .filter(|&(_, u)| !outer_undets.contains(&u))
            .collect();
        if !local_pairs.is_empty()
            && crate::comp::deferred_attr::try_propagate_vars_to_parent(outer_undets, &local_pairs)
        {
            return Ok(inf_ctx.as_inst_type(ctx, qtype));
        }
    }

    // Solve all local inference variables (leaving any adopted outer `UndetVar`s unsolved so the
    // enclosing invocation can continue collecting bounds on them).
    let all_local: Vec<TypeId> = inf_ctx
        .inferencevars
        .iter()
        .zip(inf_ctx.undetvars.iter())
        .filter_map(|(&v, &u)| (!outer_undets.contains(&u)).then_some(v))
        .collect();
    inf_ctx.solve_subset_excluding(ctx, &all_local, outer_undets)?;
    inf_ctx.check_bounds(ctx)?;

    // In Check mode, patch attributed deferred AST nodes (lambdas, method refs, nested poly exprs)
    // with their final solved target/inferred types.
    if let Some(dctx) = deferred_ctx
        && dctx.mode == DeferredAttrMode::Check
    {
        dctx.patch_resolved_nodes(ctx, inf_ctx);
    }

    let inst_mt = inf_ctx.as_inst_type(ctx, qtype);
    // JLS §18.5.1 / §18.5.2.1: after solving inference variables, re-verify non-deferred,
    // non-captured actual arguments against the solved formal parameter types so solutions that
    // violate strict type-argument containment (e.g. `order(Enum[], Comparator<Enum<?>>)` solving
    // `T = raw Enum`, where `Comparator<Enum<?>>` is NOT convertible to `Comparator<? super Enum>`)
    // are rejected even though top-level unchecked subtyping `Enum <: Enum<?>` held during incorporation.
    if !argtypes.is_empty() && outer_undets.is_empty() {
        let formals = types::param_types(ctx, inst_mt);
        let check_pair = |ctx: &mut CompilerContext<'_>, actual: TypeId, formal: TypeId| -> bool {
            if matches!(
                ctx.types[actual].tag,
                TypeTag::Error | TypeTag::Deferred | TypeTag::Bot
            ) || matches!(ctx.types[actual].kind, TypeKind::Captured { .. })
                || ctx.types[formal].tag == TypeTag::Error
                || types::all_params(ctx, actual)
                    .iter()
                    .any(|&a| ctx.types[a].tag == TypeTag::Wildcard)
                || types::all_params(ctx, formal)
                    .iter()
                    .any(|&a| types::is_captured(ctx, a))
            {
                return true;
            }
            let mut w = false;
            if allow_boxing {
                types::is_convertible(ctx, actual, formal, &mut w)
            } else {
                types::is_subtype_unchecked(ctx, actual, formal, &mut w)
            }
        };
        let post_ok = if use_varargs && !formals.is_empty() {
            let fixed = formals.len() - 1;
            let va_elem = types::elemtype(ctx, formals[fixed]);
            argtypes.len() >= fixed
                && (0..fixed).all(|i| check_pair(ctx, argtypes[i], formals[i]))
                && va_elem
                    .is_some_and(|ve| argtypes[fixed..].iter().all(|&a| check_pair(ctx, a, ve)))
        } else {
            argtypes.len() == formals.len()
                && argtypes
                    .iter()
                    .zip(formals.iter())
                    .all(|(&a, &f)| check_pair(ctx, a, f))
        };
        if !post_ok {
            return Err(InferenceException::new(
                "compiler.misc.infer.no.conforming.instance.exists",
                "actual arguments do not conform to instantiated formal parameter types",
            ));
        }
    }
    if type_node_count_exceeds(ctx, inst_mt, MAX_INFERRED_TYPE_NODES) {
        let pos = check_call_pos.unwrap_or(0);
        ctx.log.unsupported(
            pos,
            "nested invocation type expansion exceeds supported limit",
        );
        return Err(InferenceException::new(
            "compiler.misc.infer.no.conforming.instance.exists",
            "nested invocation type expansion exceeds supported limit",
        ));
    }
    // JLS §15.12.2.6 / OpenJDK `Infer.java:333`: if unchecked conversion was required for
    // applicability/inference, erase the return type and thrown types of the invocation type!
    if inf_ctx.unchecked
        && let TypeKind::Method(m) = ctx.types[inst_mt].kind.clone()
    {
        let erased_ret = types::erasure(ctx, m.restype);
        let erased_thrown = types::erasure_list(ctx, &m.thrown);
        let erased_mt = ctx.types.alloc_method(
            m.argtypes,
            erased_ret,
            erased_thrown,
            ctx.symtab.method_class,
        );
        return Ok(erased_mt);
    }
    Ok(inst_mt)
}

/// OpenJDK `Infer.shouldPropagate` (JLS §18.5.2.1): return true when a nested poly call's
/// return type contains unsolved local inference variables and does not require eager instantiation
/// against `target_pt`.
fn should_propagate(
    ctx: &mut CompilerContext<'_>,
    qtype: TypeId,
    target_pt: TypeId,
    inf_ctx: &InferenceContext,
    outer_undets: &[TypeId],
) -> bool {
    let restype = types::return_type(ctx, qtype);
    if restype == ctx.symtab.no_type || ctx.types[restype].tag == TypeTag::Void {
        return false;
    }
    let unsolved_local: Vec<(TypeId, TypeId)> = inf_ctx
        .inferencevars
        .iter()
        .copied()
        .zip(inf_ctx.undetvars.iter().copied())
        .filter(|&(_, u)| {
            !outer_undets.contains(&u)
                && matches!(&ctx.types[u].kind, TypeKind::UndetVar(d) if d.inst.is_none())
        })
        .collect();
    if !unsolved_local
        .iter()
        .any(|&(v, _)| types::contains(ctx, restype, v))
    {
        return false;
    }
    if let Some(&(_, ret_u)) = unsolved_local.iter().find(|&&(v, _)| v == restype)
        && needs_eager_instantiation(ctx, ret_u, target_pt, inf_ctx)
    {
        return false;
    }
    true
}

/// OpenJDK `Infer.needsEagerInstantiation` (JLS §18.5.2.1): check whether a bare return inference
/// variable `from_undet` must be instantiated eagerly against target `to` rather than propagated.
fn needs_eager_instantiation(
    ctx: &mut CompilerContext<'_>,
    from_undet: TypeId,
    to: TypeId,
    inf_ctx: &InferenceContext,
) -> bool {
    let (lowers, eqs, uppers) = match &ctx.types[from_undet].kind {
        TypeKind::UndetVar(d) => (d.lower.clone(), d.eq.clone(), d.upper.clone()),
        _ => return false,
    };
    if types::is_primitive(ctx, to) {
        return lowers
            .iter()
            .chain(eqs.iter())
            .chain(uppers.iter())
            .any(|&b| types::unboxed_type(ctx, b) != ctx.symtab.no_type);
    }

    let to_has_wildcards = types::type_args(ctx, to)
        .iter()
        .any(|&a| ctx.types[a].tag == TypeTag::Wildcard);
    if !to_has_wildcards {
        // (i) EQ or LOWER bound is wildcard-parameterized
        for &b in eqs.iter().chain(lowers.iter()) {
            if types::type_args(ctx, b)
                .iter()
                .any(|&a| ctx.types[a].tag == TypeTag::Wildcard)
            {
                return true;
            }
        }
        // (ii) Two distinct proper LOWER bounds have different parameterizations of a common supertype
        let rest = inf_ctx.restvars(ctx);
        for (i, &s1) in lowers.iter().enumerate() {
            if types::contains_any(ctx, s1, &rest) {
                continue;
            }
            for &s2 in &lowers[i + 1..] {
                if s1 == s2 || types::contains_any(ctx, s2, &rest) {
                    continue;
                }
                if let Some(tsym1) = ctx.types[s1].tsym
                    && let Some(sup2) = types::as_super(ctx, s2, tsym1)
                    && !types::is_same_type(ctx, s1, sup2)
                    && !types::is_raw(ctx, s1)
                    && !types::is_raw(ctx, sup2)
                {
                    return true;
                }
                if let Some(tsym2) = ctx.types[s2].tsym
                    && let Some(sup1) = types::as_super(ctx, s1, tsym2)
                    && !types::is_same_type(ctx, s2, sup1)
                    && !types::is_raw(ctx, s2)
                    && !types::is_raw(ctx, sup1)
                {
                    return true;
                }
            }
        }
    }

    // Target is parameterized G<...> and EQ/LOWER bound has raw supertype G
    if types::is_parameterized(ctx, to)
        && let Some(to_tsym) = ctx.types[to].tsym
    {
        for &b in eqs.iter().chain(lowers.iter()) {
            if let Some(sup) = types::as_super(ctx, b, to_tsym)
                && types::is_raw(ctx, sup)
            {
                return true;
            }
        }
    }

    false
}

/// Incorporate the expected target type `pt` against the method's return type (JLS §18.5.2.1).
pub(crate) fn incorporate_return_constraint(
    ctx: &mut CompilerContext<'_>,
    qtype: TypeId,
    pt: TypeId,
    inf_ctx: &mut InferenceContext,
) -> Result<(), InferenceException> {
    if pt == ctx.symtab.no_type
        || pt == ctx.symtab.unknown_type
        || ctx.types[pt].tag == TypeTag::Void
        || ctx.types[pt].tag == TypeTag::Error
        || ctx.types[pt].tag == TypeTag::None
    {
        return Ok(());
    }
    let restype = types::return_type(ctx, qtype);
    if restype == ctx.symtab.no_type || ctx.types[restype].tag == TypeTag::Void {
        return Ok(());
    }

    // Unchecked conversion bypasses return-type inference constraints per JLS §18.5.2.1
    if inf_ctx.unchecked {
        return Ok(());
    }

    let restype_u = inf_ctx.as_undet_var(ctx, restype);
    // JLS §18.5.2.1: if `R` is an inference variable `α` and `pt` is primitive, do NOT add
    // `α <: box(pt)` when `α` already has a proper primitive-wrapper bound (e.g. `Integer`
    // unboxing to `int` and widening to `long` in `long wide = identity(42)`).
    if types::is_primitive(ctx, pt) && ctx.types[restype_u].tag == TypeTag::UndetVar {
        let bounds: Vec<TypeId> = if let TypeKind::UndetVar(ref d) = ctx.types[restype_u].kind {
            d.lower
                .iter()
                .chain(d.eq.iter())
                .chain(d.upper.iter())
                .chain(d.inst.iter())
                .copied()
                .collect()
        } else {
            Vec::new()
        };
        let has_wrapper_bound = bounds
            .into_iter()
            .any(|b| types::unboxed_type(ctx, b) != ctx.symtab.no_type);
        if has_wrapper_bound {
            return Ok(());
        }
    }
    let target = if types::is_primitive(ctx, pt) && !types::is_primitive(ctx, restype_u) {
        types::boxed_type_or_type(ctx, pt)
    } else {
        pt
    };

    // Capture return type if parameterized before subtyping (or record upper bound directly on UndetVar)
    if ctx.types[restype_u].tag == TypeTag::UndetVar {
        // JLS §18.5.2.1 / JDK-8039214: when a nested poly call's return inference variable `α`
        // already has proper lower/eq bounds whose solution is a wildcard-parameterized type
        // (e.g. `first(List<Item<?>>)` -> `Item<?>`, or `choose(Cell<Integer>, Cell<Long>)` ->
        // `Cell<? extends Number & Comparable<...>>`), and the outer target `target` is a
        // parameterized type containing outer inference variables (e.g. `Item<X>`, `Cell<N>`),
        // capture the inferred result BEFORE constraining against `target` so `X`/`N` can be
        // inferred to the capture variable rather than forcing incompatible equality bounds!
        let mut handled_via_capture = false;
        if ctx.types[target].tag == TypeTag::Class
            && types::is_parameterized(ctx, target)
            && types::contains_undet_var(ctx, target)
        {
            let rest = inf_ctx.restvars(ctx);
            let (eqs, lowers) = match &ctx.types[restype_u].kind {
                TypeKind::UndetVar(d) => (d.eq.clone(), d.lower.clone()),
                _ => (Vec::new(), Vec::new()),
            };
            let proper_eq = eqs.iter().copied().find(|&t| {
                ctx.types[t].tag != TypeTag::Bot
                    && ctx.types[t].tag != TypeTag::Error
                    && !types::contains_any(ctx, t, &rest)
            });
            let proper_lowers: Vec<TypeId> = lowers
                .into_iter()
                .filter(|&t| {
                    ctx.types[t].tag != TypeTag::Bot
                        && ctx.types[t].tag != TypeTag::Error
                        && !types::contains_any(ctx, t, &rest)
                })
                .collect();
            let candidate = proper_eq.or_else(|| {
                if proper_lowers.is_empty() {
                    None
                } else if proper_lowers.len() == 1 {
                    Some(proper_lowers[0])
                } else {
                    Some(types::lub(ctx, &proper_lowers))
                }
            });
            if let Some(cand) = candidate
                && ctx.types[cand].tag == TypeTag::Class
                && types::all_params(ctx, cand)
                    .iter()
                    .any(|&a| ctx.types[a].tag == TypeTag::Wildcard)
            {
                let captured = types::capture(ctx, cand);
                let mut warn = false;
                if types::is_subtype_unchecked(ctx, captured, target, &mut warn) {
                    if warn {
                        inf_ctx.unchecked = true;
                    }
                    handled_via_capture = true;
                }
            }
        }
        if !handled_via_capture {
            inf_ctx.prepend_upper_bound(ctx, restype_u, target);
        }
    } else {
        let mut warn = false;
        let ok = types::is_convertible(ctx, restype_u, target, &mut warn);
        if warn {
            inf_ctx.unchecked = true;
        }
        if !ok && !inf_ctx.free(ctx, restype) {
            // If restype has no inference vars, return compatibility will be checked by Attr::check
            return Ok(());
        }
    }
    inf_ctx.do_incorporation(ctx)?;
    Ok(())
}

/// Check `argtypes` against `mtype`'s formal parameter types (handling fixed arity & varargs).
fn check_args_against_method(
    ctx: &mut CompilerContext<'_>,
    mtype: TypeId,
    argtypes: &[TypeId],
    allow_boxing: bool,
    use_varargs: bool,
    inf_ctx: &mut InferenceContext,
) -> bool {
    let formals = types::param_types(ctx, mtype);
    if !use_varargs {
        if formals.len() != argtypes.len() {
            return false;
        }
        for (&actual, &formal) in argtypes.iter().zip(formals.iter()) {
            let mut warn = false;
            if !check_structural_invocation_arg(
                ctx,
                actual,
                formal,
                allow_boxing,
                inf_ctx,
                &mut warn,
            ) {
                return false;
            }
            if warn {
                inf_ctx.unchecked = true;
            }
        }
        true
    } else {
        if formals.is_empty() || argtypes.len() + 1 < formals.len() {
            return false;
        }
        let fixed_len = formals.len() - 1;
        let varargs_param = formals[fixed_len];
        let Some(varargs_elem) = types::elemtype(ctx, varargs_param) else {
            return false;
        };
        for (&actual, &formal) in argtypes[..fixed_len]
            .iter()
            .zip(formals[..fixed_len].iter())
        {
            let mut warn = false;
            if !check_structural_invocation_arg(
                ctx,
                actual,
                formal,
                allow_boxing,
                inf_ctx,
                &mut warn,
            ) {
                return false;
            }
            if warn {
                inf_ctx.unchecked = true;
            }
        }
        for &actual in &argtypes[fixed_len..] {
            let mut warn = false;
            if !check_structural_invocation_arg(
                ctx,
                actual,
                varargs_elem,
                allow_boxing,
                inf_ctx,
                &mut warn,
            ) {
                return false;
            }
            if warn {
                inf_ctx.unchecked = true;
            }
        }
        true
    }
}

/// Ground a functional interface target type for a lambda expression or method reference
/// (`Infer.instantiateFunctionalInterface`, JLS §9.9 / §18.5.3).
///
/// Given target type `target` (possibly parameterized with wildcards, an intersection type,
/// or a raw functional interface) and optional explicit lambda parameter types `explicit_param_types`,
/// returns the grounded functional interface type whose descriptor can be extracted via
/// `types::find_descriptor_type`.
#[inline(never)]
fn functional_intf_err(
    ctx: &CompilerContext<'_>,
    err: &types::FunctionalIntfError,
) -> InferenceException {
    let frag = crate::comp::resolve::format_functional_intf_error(ctx, err);
    InferenceException::new("compiler.misc.not.a.functional.intf", frag)
}

pub(crate) fn instantiate_functional_interface(
    ctx: &mut CompilerContext<'_>,
    target: TypeId,
    explicit_param_types: Option<&[TypeId]>,
) -> Result<TypeId, InferenceException> {
    if ctx.types[target].tag == TypeTag::Error {
        return Ok(target);
    }

    // Handle intersection target types like `(Serializable & Function<String, Integer>)`:
    // match OpenJDK `Attr.java` (lines 3340-3361): every explicit component must be `Object`
    // or a non-annotation, non-sealed interface; ground wildcards on each component and mark the
    // rebuilt intersection symbol with `INTERFACE` so `find_descriptor_type` extracts the SAM.
    if types::is_intersection(ctx, target) {
        let obj_sym = ctx.types[ctx.symtab.object_type].tsym;
        let explicit_comps = types::intersection_explicit_components(ctx, target);
        if explicit_comps.is_empty() {
            return Err(InferenceException::new(
                "compiler.misc.not.a.functional.intf",
                "target type of lambda conversion is not a functional interface",
            ));
        }
        let mut grounded_comps = Vec::with_capacity(explicit_comps.len());
        for comp in explicit_comps {
            let Some(csym) = ctx.types[comp].tsym else {
                return Err(InferenceException::new(
                    "compiler.misc.not.a.functional.intf",
                    "target type of lambda conversion is not a functional interface",
                ));
            };
            if Some(csym) != obj_sym {
                let cf = types::flags_complete(ctx, csym);
                if (cf & flags::INTERFACE) == 0
                    || (cf & flags::ANNOTATION) != 0
                    || (cf & flags::SEALED) != 0
                {
                    return Err(InferenceException::new(
                        "compiler.misc.not.a.functional.intf",
                        "target type of lambda conversion is not a functional interface",
                    ));
                }
            }
            let grounded_c = if explicit_param_types.is_some() {
                instantiate_functional_interface(ctx, comp, explicit_param_types)
                    .unwrap_or_else(|_| types::remove_wildcards(ctx, comp))
            } else {
                types::remove_wildcards(ctx, comp)
            };
            grounded_comps.push(grounded_c);
        }
        let rebuilt = types::make_intersection_type(ctx, grounded_comps);
        if let Some(sym) = ctx.types[rebuilt].tsym {
            ctx.syms[sym].flags |= flags::INTERFACE;
        }
        match types::find_descriptor_type_result(ctx, rebuilt) {
            Ok(_) => return Ok(rebuilt),
            Err(err) => return Err(functional_intf_err(ctx, &err)),
        }
    }

    let Some(tsym) = ctx.types[target].tsym else {
        return Err(functional_intf_err(
            ctx,
            &types::FunctionalIntfError::NotInterfaceType(target),
        ));
    };

    if let Err(err) = types::find_descriptor_info_result(ctx, tsym) {
        return Err(functional_intf_err(ctx, &err));
    }

    // If `target` has wildcards and we have explicit lambda parameter types (JLS §18.5.3),
    // infer the wildcard arguments using the explicit parameter types!
    let targs = types::type_args(ctx, target);
    let has_wildcards = targs.iter().any(|&a| ctx.types[a].tag == TypeTag::Wildcard);

    if has_wildcards
        && let Some(explicit_params) = explicit_param_types
        && !explicit_params.is_empty()
        && !types::contains_undet_var(ctx, target)
        && let Some(desc_sym) = types::find_descriptor_symbol(ctx, tsym)
    {
        let decl_ty = ctx.syms[tsym].ty;
        let formals = types::type_args(ctx, decl_ty);
        if formals.len() == targs.len() {
            let mut inf_ctx = InferenceContext::new(ctx, &formals);
            for (&f, &a) in formals.iter().zip(targs.iter()) {
                let u = inf_ctx.undet_for(f).unwrap();
                match ctx.types[a].kind {
                    TypeKind::Wildcard {
                        ty: w_ty,
                        kind: BoundKind::Extends,
                        ..
                    } => {
                        inf_ctx.add_bound(ctx, u, InferenceBound::Upper, w_ty);
                    }
                    TypeKind::Wildcard {
                        ty: w_ty,
                        kind: BoundKind::Super,
                        ..
                    } => {
                        inf_ctx.add_bound(ctx, u, InferenceBound::Lower, w_ty);
                    }
                    TypeKind::Wildcard {
                        kind: BoundKind::Unbound,
                        ..
                    } => {}
                    _ => {
                        inf_ctx.add_bound(ctx, u, InferenceBound::Eq, a);
                    }
                }
            }

            let desc_mt = types::member_type(ctx, decl_ty, desc_sym);
            let desc_params = types::param_types(ctx, desc_mt);
            if desc_params.len() == explicit_params.len() {
                for (&dp, &ep) in desc_params.iter().zip(explicit_params.iter()) {
                    let dp_u = inf_ctx.as_undet_var(ctx, dp);
                    if !types::is_same_type(ctx, dp_u, ep) {
                        // Fall back to standard wildcard removal
                        return Ok(types::remove_wildcards(ctx, target));
                    }
                }
                if inf_ctx.do_incorporation(ctx).is_ok() && inf_ctx.solve(ctx).is_ok() {
                    let grounded = inf_ctx.as_inst_type(ctx, decl_ty);
                    if types::find_descriptor_type(ctx, grounded).is_some() {
                        return Ok(grounded);
                    }
                }
            }
        }
    }

    // Standard non-wildcard parameterization (JLS §9.9)
    let grounded = types::remove_wildcards(ctx, target);
    if types::find_descriptor_type(ctx, grounded).is_none() {
        return Err(InferenceException::new(
            "compiler.misc.not.a.functional.intf",
            "cannot ground functional interface target type",
        ));
    }
    Ok(grounded)
}

/// Build the synthetic signature-polymorphic method type for calls to `@PolymorphicSignature`
/// methods such as `MethodHandle.invoke` / `MethodHandle.invokeExact` (JLS §15.12.3).
pub(crate) fn instantiate_polymorphic_signature_call(
    ctx: &mut CompilerContext<'_>,
    msym: crate::code::SymId,
    argtypes: &[TypeId],
    pt: TypeId,
) -> TypeId {
    let thrown = types::thrown_types(ctx, ctx.syms[msym].ty);
    let orig_ret = types::return_type(ctx, ctx.syms[msym].ty);
    let restype = if (ctx.syms[msym].flags & flags::SIGNATURE_POLYMORPHIC) != 0
        && !types::is_same_type(ctx, orig_ret, ctx.symtab.object_type)
    {
        // JLS §15.12.3: a `@PolymorphicSignature` method whose declared return type is not
        // `java.lang.Object` (e.g. `void` on `VarHandle.setRelease`, `boolean` on
        // `VarHandle.compareAndSet`) has a fixed return type rather than a polymorphic one.
        orig_ret
    } else if pt == ctx.symtab.no_type
        || pt == ctx.symtab.unknown_type
        || ctx.types[pt].tag == TypeTag::None
        || ctx.types[pt].tag == TypeTag::Error
    {
        ctx.symtab.object_type
    } else {
        pt
    };
    let erased_args: Vec<TypeId> = argtypes
        .iter()
        .map(|&a| {
            if ctx.types[a].tag == TypeTag::Bot {
                // JLS §15.12.3 / `Infer.instantiatePolymorphicSignatureInstance`:
                // `null` argument to a `@PolymorphicSignature` method has descriptor `Ljava/lang/Void;`.
                ctx.symtab.boxed_void_type
            } else {
                types::erasure(ctx, a)
            }
        })
        .collect();
    ctx.types
        .alloc_method(erased_args, restype, thrown, ctx.symtab.method_class)
}
