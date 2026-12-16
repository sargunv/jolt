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
//! Rust port of OpenJDK javac 25.0.3 `comp/Lower.java`.
//!
//! Performs final AST lowering before bytecode generation (`Gen`) and
//! serialization (`ClassWriter`):
//! - Flattens nested/local/anonymous `ClassDecl`s into `Vec<TreeId>` in javac's
//!   exact `translated` order and populates `NestHost`/`NestMembers`.
//! - Synthesizes `this$0`, `val$x` capture fields, synthetic constructor params
//!   and pre-`super()` field initializations, outer-`this`/captured-var rewrites,
//!   and `access$NNN` bridges for `Outer.super.m()` / cross-package protected access.
//! - Lowers `enum` classes (`$VALUES`, `$values()`, `values()`, `valueOf(String)`,
//!   `(String, int)` constructor params, enum switches with direct ordinal or
//!   `$SwitchMap$` synthetic helper class).
//! - Lowers `String` switches into two-stage `hashCode()` + `equals()` + index switch.
//! - Synthesizes `record` `ObjectMethods.bootstrap` `invokedynamic` bodies for
//!   `equals`/`hashCode`/`toString`, canonical/compact constructor field assignments,
//!   and accessor returns.
//! - Lowers enhanced `for` loops (array & `Iterable`), `try`-with-resources,
//!   `assert` (`$assertionsDisabled`), primitive `.class` (`Integer.TYPE`),
//!   varargs array packing, boxing/unboxing conversions, boxed compound assignments
//!   and `++`/`--` (saving unstable operands in temporaries), and multi-label switches.

use std::cell::RefCell;

use hashbrown::{HashMap, HashSet};

thread_local! {
    /// Per-class pruned constant trees collected during `Lower` (`Lower.prunedTree`),
    /// consumed by `Gen.generateReferencesToPrunedTree` to populate constant-pool class refs.
    static PRUNED_TREES: RefCell<HashMap<SymId, Vec<TreeId>>> = RefCell::new(HashMap::new());
}

/// Take the pruned constant trees recorded by `Lower` for `csym` (`Lower.prunedTree`).
pub(crate) fn take_pruned_trees(csym: SymId) -> Vec<TreeId> {
    PRUNED_TREES.with(|map| map.borrow_mut().remove(&csym).unwrap_or_default())
}

/// Closing position of a statement tree (`TreeInfo.endPos`, `TreeInfo.java:506-523`).
pub(crate) fn tree_end_pos(ctx: &CompilerContext<'_>, tree: TreeId) -> Pos {
    Lower::tree_end_pos(ctx, tree)
}

use crate::code::{
    BootstrapStaticArg, ClassSymData, Completer, ConstValue, DynamicMeta, Kind, MethodSymData,
    SymData, SymId, SymKind, TypeId, TypeKind, TypeTag, VarSymData, flags, types,
};
use crate::comp::check;
use crate::comp::env::EnvId;
use crate::comp::operators;
use crate::context::CompilerContext;
use crate::jvm::class_file::{REF_GETFIELD, REF_INVOKESTATIC};
use crate::tree::{
    AssignOp, BinaryOp, CaseKind, PolyKind, TreeId, TreeKind, TreeNode, UnaryOp, tree_info,
};
use crate::util::{NameId, Pos};

/// Entry point called by `JavaCompiler.desugar` (`Lower.translateTopLevelClass`).
pub(crate) fn translate_toplevel_class(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    _env: EnvId,
) -> Vec<TreeId> {
    // Local/anonymous classes are lowered as part of their enclosing top-level class;
    // skip if `desugar_env` visited a local class dependency early so it is never lowered twice.
    if let TreeKind::ClassDecl {
        sym: Some(csym), ..
    } = ctx.trees[tree].kind
        && ctx.syms[csym]
            .owner
            .is_some_and(|o| matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var))
    {
        return Vec::new();
    }
    let mut lower = Lower::new();
    lower.translate_top_level(ctx, tree)
}

/// Synthetic capture & outer-this metadata for an inner/local/anonymous class.
#[derive(Debug, Clone, Default)]
struct ClassCaptureInfo {
    /// `final Outer this$0` field (if non-static inner/local/anonymous class with enclosing instance).
    this_field: Option<SymId>,
    /// Enclosing class symbol that `this$0` points to.
    encl_class: Option<SymId>,
    /// Captured outer local variables `(orig_local_sym, val$x_field_sym)` in declaration order.
    captured_fields: Vec<(SymId, SymId)>,
    /// Lookup from `orig_local_sym` -> `val$x_field_sym`.
    captured_map: HashMap<SymId, SymId>,
}

/// Synthetic constructor parameters synthesized by `Lower::lower_ctor_params`.
struct CtorSynthParams {
    enum_params: Option<(SymId, SymId)>,
    this_param: Option<(SymId, SymId)>,
    cap_params: Vec<(SymId, SymId)>,
}

/// Per-class state maintained while lowering a class body.
struct ClassLowerState {
    class_sym: SymId,
    class_pos: Pos,
    access_pos: Pos,
    capture: ClassCaptureInfo,
    assertions_disabled: Option<SymId>,
    has_access_methods: bool,
    prepended_defs: Vec<TreeId>,
    added_defs: Vec<TreeId>,
    /// Active constructor's synthetic `this$0` parameter (used directly inside constructors
    /// without marking the class's `this$0` field as used, matching `Lower.outerThisStack`).
    ctor_this_param: Option<SymId>,
    /// Active constructor's synthetic `val$x` parameters (`orig_local_sym -> val$x_param_sym`),
    /// matching `Lower.proxies` inside constructors.
    ctor_val_params: HashMap<SymId, SymId>,
    /// Constructors calling `super(...)` that need `this$0` initialization or null-check
    /// once we know whether the `this$0` field is actually stored:
    /// `(body_block, insert_idx, pos, this_param_sym)`.
    ctors_needing_outer_this: Vec<(TreeId, usize, Pos, SymId)>,
    /// Unlowered synthetic `lambda$*` methods owned by this class (`lambda_sym -> (kept_defs_slot, decl_tree)`),
    /// lowered on demand at their `invokedynamic` call site to match OpenJDK's `Lower`-before-`LambdaToMethod` order.
    pending_lambdas: HashMap<SymId, (usize, TreeId)>,
    /// Completed `(kept_defs_slot, lowered_tree)` pairs produced by on-demand lambda lowering.
    lowered_lambdas: Vec<(usize, TreeId)>,
}

struct Lower {
    /// Final flattened list of lowered `ClassDecl`s in javac's `translated` order.
    translated: Vec<TreeId>,
    /// Outermost toplevel class symbol (the `NestHost` for Java 11+ nestmates).
    outermost_class: Option<SymId>,
    /// Enum constants in declaration order for enums defined within `outermost_class`
    /// (`Lower.enumNamesFor` / `CompileTimeEnumMapping`).
    enum_constants_map: HashMap<SymId, Vec<NameId>>,
    /// Synthetic `this$0` fields actually referenced outside constructors (`!NOOUTERTHIS`).
    used_this_fields: HashSet<SymId>,
    /// Source positions of local/anonymous classes entered into `trans_local` so
    /// `NestMembers` order matches javac's `Lower`-before-`LambdaToMethod` traversal.
    trans_local_pos: HashMap<SymId, Pos>,
    /// Stack of enclosing classes being lowered.
    class_stack: Vec<ClassLowerState>,
    /// Current method symbol (for owning synthetic locals).
    current_method: Option<SymId>,
    /// Synthetic `$SwitchMap$` helper class (lazy-created once per outermost class if needed).
    switch_map_class: Option<SwitchMapClass>,
    /// Synthetic `$assertionsDisabled` holder class for interfaces (`Lower.assertionsDisabledClassCache`):
    /// `(class_sym, class_tree, assertions_disabled_field_sym)`.
    assertions_disabled_class: Option<(SymId, TreeId, Option<SymId>)>,
    /// Counter for synthetic local variables.
    temp_counter: u32,
    /// Map from `EnhancedForLoop` `TreeId` -> lowered `ForLoop` `TreeId` for rewriting `break`/`continue` targets.
    target_remap: HashMap<TreeId, TreeId>,
    /// Pre-analyzed capture metadata indexed by inner/local/anon class symbol so `NewClass` sites
    /// know exact synthetic constructor arguments before/after visiting the class body.
    class_captures: HashMap<SymId, ClassCaptureInfo>,
    /// Current expected return type (for boxing/unboxing `return` expressions).
    current_return_type: Option<TypeId>,
    /// Stack of expected switch expression result types (for boxing/unboxing `yield` expressions).
    switch_expr_types: Vec<TypeId>,
    /// Whether the currently lowered member/initializer is in a static context (so anonymous
    /// classes inside `static Object x = new Object() {}` do not capture `this$0`).
    in_static_context: bool,
    /// Per-toplevel-class access method sequence number (`Lower.accessed.length()`).
    access_counter: u32,
    /// Cached access methods when `sym.owner == acc_owner`: `(sym, acc_owner, acode) -> accessor`.
    access_cache: HashMap<(SymId, SymId, i32), SymId>,
    /// Per-class pruned constant trees (`Lower.prunedTree`), in visit order (reversed by `Gen`).
    pruned_trees: HashMap<SymId, Vec<TreeId>>,
}

struct SwitchMapEntry {
    enum_sym: SymId,
    map_field: SymId,
    pos: Pos,
    next_idx: i32,
    values: Vec<(SymId, i32)>,
}

struct SwitchMapClass {
    class_sym: SymId,
    class_tree: TreeId,
    /// Per-enum switch mapping entries in insertion order (`Lower.enumSwitchMap`).
    entries: Vec<SwitchMapEntry>,
}

impl Lower {
    fn new() -> Self {
        Self {
            translated: Vec::new(),
            outermost_class: None,
            enum_constants_map: HashMap::new(),
            used_this_fields: HashSet::new(),
            trans_local_pos: HashMap::new(),
            class_stack: Vec::new(),
            current_method: None,
            switch_map_class: None,
            assertions_disabled_class: None,
            temp_counter: 0,
            target_remap: HashMap::new(),
            class_captures: HashMap::new(),
            current_return_type: None,
            switch_expr_types: Vec::new(),
            in_static_context: false,
            access_counter: 0,
            access_cache: HashMap::new(),
            pruned_trees: HashMap::new(),
        }
    }

    fn add_pruned_info(&mut self, csym: SymId, tree: TreeId) {
        self.pruned_trees.entry(csym).or_default().push(tree);
    }

    fn lower_pending_lambda_for_call(&mut self, ctx: &mut CompilerContext<'_>, msym: SymId) {
        let targets: Vec<SymId> = if let SymKind::Method(ref m) = ctx.syms[msym].detail
            && let Some(ref dm) = m.dynamic
        {
            dm.static_args
                .iter()
                .filter_map(|arg| match *arg {
                    BootstrapStaticArg::MethodHandle { sym, .. } => Some(sym),
                    _ => None,
                })
                .collect()
        } else {
            return;
        };
        for target_sym in targets {
            let pending = self
                .class_stack
                .last_mut()
                .and_then(|st| st.pending_lambdas.remove(&target_sym));
            if let Some((slot, ldef)) = pending {
                let prev_method = self.current_method;
                let prev_ret = self.current_return_type;
                let prev_static = self.in_static_context;
                let lowered = self.translate(ctx, ldef, None);
                self.current_method = prev_method;
                self.current_return_type = prev_ret;
                self.in_static_context = prev_static;
                if let Some(st) = self.class_stack.last_mut() {
                    st.lowered_lambdas.push((slot, lowered));
                }
            }
        }
    }

    fn no_class_def_in(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
        let mut stack = vec![tree];
        while let Some(cur) = stack.pop() {
            match &ctx.trees[cur].kind {
                TreeKind::ClassDecl { .. } => return false,
                TreeKind::Block { stats, .. } => stack.extend(stats.iter().copied()),
                TreeKind::If {
                    cond,
                    thenpart,
                    elsepart,
                } => {
                    stack.push(*cond);
                    stack.push(*thenpart);
                    if let Some(e) = *elsepart {
                        stack.push(e);
                    }
                }
                TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
                    stack.push(*cond);
                    stack.push(*body);
                }
                TreeKind::ForLoop {
                    init,
                    cond,
                    step,
                    body,
                } => {
                    stack.extend(init.iter().copied());
                    if let Some(c) = *cond {
                        stack.push(c);
                    }
                    stack.extend(step.iter().copied());
                    stack.push(*body);
                }
                TreeKind::EnhancedForLoop { var, expr, body } => {
                    stack.push(*var);
                    stack.push(*expr);
                    stack.push(*body);
                }
                TreeKind::LabeledStatement { body, .. } | TreeKind::Catch { body, .. } => {
                    stack.push(*body);
                }
                TreeKind::Synchronized { lock, body } => {
                    stack.push(*lock);
                    stack.push(*body);
                }
                TreeKind::Try {
                    resources,
                    body,
                    catchers,
                    finalizer,
                    ..
                } => {
                    stack.extend(resources.iter().copied());
                    stack.push(*body);
                    stack.extend(catchers.iter().copied());
                    if let Some(f) = *finalizer {
                        stack.push(f);
                    }
                }
                TreeKind::Switch {
                    selector, cases, ..
                }
                | TreeKind::SwitchExpression {
                    selector, cases, ..
                } => {
                    stack.push(*selector);
                    stack.extend(cases.iter().copied());
                }
                TreeKind::Case {
                    labels,
                    guard,
                    stats,
                    ..
                } => {
                    stack.extend(labels.iter().copied());
                    if let Some(g) = *guard {
                        stack.push(g);
                    }
                    stack.extend(stats.iter().copied());
                }
                TreeKind::VarDecl { init: Some(e), .. }
                | TreeKind::Exec { expr: e }
                | TreeKind::Throw { expr: e }
                | TreeKind::Return { expr: Some(e) }
                | TreeKind::Yield { value: e, .. }
                | TreeKind::Parens { expr: e }
                | TreeKind::TypeCast { expr: e, .. }
                | TreeKind::Unary { arg: e, .. }
                | TreeKind::InstanceOf { expr: e, .. }
                | TreeKind::Select { selected: e, .. }
                | TreeKind::ConstantCaseLabel { expr: e } => stack.push(*e),
                TreeKind::Binary { lhs, rhs, .. }
                | TreeKind::Assign { lhs, rhs }
                | TreeKind::AssignOp { lhs, rhs, .. }
                | TreeKind::Indexed {
                    indexed: lhs,
                    index: rhs,
                } => {
                    stack.push(*lhs);
                    stack.push(*rhs);
                }
                TreeKind::Conditional {
                    cond,
                    truepart,
                    falsepart,
                    ..
                } => {
                    stack.push(*cond);
                    stack.push(*truepart);
                    stack.push(*falsepart);
                }
                TreeKind::Apply { meth, args, .. } => {
                    stack.push(*meth);
                    stack.extend(args.iter().copied());
                }
                TreeKind::NewClass {
                    encl, args, def, ..
                } => {
                    if let Some(e) = *encl {
                        stack.push(e);
                    }
                    stack.extend(args.iter().copied());
                    if let Some(d) = *def {
                        stack.push(d);
                    }
                }
                TreeKind::NewArray { dims, elems, .. } => {
                    stack.extend(dims.iter().copied());
                    if let Some(es) = elems {
                        stack.extend(es.iter().copied());
                    }
                }
                TreeKind::LetExpr { defs, expr } => {
                    stack.extend(defs.iter().copied());
                    stack.push(*expr);
                }
                TreeKind::Assert { cond, detail } => {
                    stack.push(*cond);
                    if let Some(d) = *detail {
                        stack.push(d);
                    }
                }
                TreeKind::Lambda { body, .. } => stack.push(*body),
                TreeKind::MemberReference { expr, .. } => stack.push(*expr),
                _ => {}
            }
        }
        true
    }

    fn make_const_lit(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        ty: TypeId,
        cv: ConstValue,
    ) -> TreeId {
        let tag = ctx.types[ty].tag;
        let cty = if ctx.types[ty].metadata.const_value.is_some() {
            ty
        } else {
            ctx.types.alloc_const(ty, cv.clone())
        };
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(cty),
            kind: TreeKind::Literal {
                typetag: tag,
                value: Some(cv),
            },
        })
    }

    /// Propagate checked exceptions thrown by instance field initializers and instance
    /// initializer blocks onto an anonymous class's constructor (`Flow.FlowAnalyzer.visitClassDef`).
    fn propagate_anon_init_throws(ctx: &mut CompilerContext<'_>, defs: &[TreeId]) {
        let mut ctor_syms: Vec<SymId> = Vec::new();
        for &def in defs {
            if let TreeKind::MethodDecl {
                name,
                sym: Some(msym),
                ..
            } = ctx.trees[def].kind
                && name == ctx.names.init
            {
                ctor_syms.push(msym);
            }
        }
        if ctor_syms.is_empty() {
            return;
        }
        let mut extra_thrown: Vec<TypeId> = Vec::new();
        let caught: Vec<TypeId> = Vec::new();
        for &def in defs {
            match ctx.trees[def].kind {
                TreeKind::VarDecl {
                    init: Some(init_e),
                    sym: Some(vsym),
                    ..
                } if !ctx.syms[vsym].is_static() => {
                    Self::collect_thrown_in_tree(ctx, init_e, &caught, &mut extra_thrown);
                }
                TreeKind::Block { flags: bflags, .. } if (bflags & flags::STATIC) == 0 => {
                    Self::collect_thrown_in_tree(ctx, def, &caught, &mut extra_thrown);
                }
                _ => {}
            }
        }
        if extra_thrown.is_empty() {
            return;
        }
        for msym in ctor_syms {
            let orig_ty = ctx.syms[msym].ty;
            let mut merged: Vec<TypeId> = types::thrown_types(ctx, orig_ty)
                .into_iter()
                .map(|t| types::erasure(ctx, t))
                .collect();
            let orig_len = merged.len();
            for &et in &extra_thrown {
                Self::incl_thrown(ctx, et, &mut merged);
            }
            if merged.len() == orig_len {
                continue;
            }
            let updated_ty = match ctx.types[orig_ty].kind.clone() {
                TypeKind::Method(mt) => ctx.types.alloc_method(
                    mt.argtypes,
                    mt.restype,
                    merged.clone(),
                    ctx.symtab.method_class,
                ),
                TypeKind::ForAll { tvars, qtype } => {
                    let new_q = if let TypeKind::Method(mt) = ctx.types[qtype].kind.clone() {
                        ctx.types.alloc_method(
                            mt.argtypes,
                            mt.restype,
                            merged.clone(),
                            ctx.symtab.method_class,
                        )
                    } else {
                        qtype
                    };
                    ctx.types.alloc_forall(tvars, new_q)
                }
                _ => orig_ty,
            };
            ctx.syms[msym].ty = updated_ty;
            if let Some(ef) = ctx.syms[msym].erasure_field
                && let TypeKind::Method(mt) = ctx.types[ef].kind.clone()
            {
                let new_ef = ctx.types.alloc_method(
                    mt.argtypes,
                    mt.restype,
                    merged,
                    ctx.symtab.method_class,
                );
                ctx.syms[msym].erasure_field = Some(new_ef);
            }
        }
    }

    fn incl_thrown(ctx: &mut CompilerContext<'_>, ty: TypeId, out: &mut Vec<TypeId>) {
        let et = types::erasure(ctx, ty);
        if ctx.types[et].tag != TypeTag::Class {
            return;
        }
        if types::is_subtype(ctx, et, ctx.symtab.runtime_exception_type)
            || types::is_subtype(ctx, et, ctx.symtab.error_type)
            || !types::is_subtype(ctx, et, ctx.symtab.throwable_type)
        {
            return;
        }
        if out
            .iter()
            .any(|&existing| types::is_subtype(ctx, et, existing))
        {
            return;
        }
        out.retain(|&existing| !types::is_subtype(ctx, existing, et));
        out.push(et);
    }

    fn mark_thrown_checked(
        ctx: &mut CompilerContext<'_>,
        ty: TypeId,
        caught: &[TypeId],
        out: &mut Vec<TypeId>,
    ) {
        let et = types::erasure(ctx, ty);
        if caught.iter().any(|&c| types::is_subtype(ctx, et, c)) {
            return;
        }
        Self::incl_thrown(ctx, et, out);
    }

    fn collect_thrown_in_tree(
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        caught: &[TypeId],
        out: &mut Vec<TypeId>,
    ) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl { .. }
            | TreeKind::Lambda { .. }
            | TreeKind::MemberReference { .. } => {}
            TreeKind::Apply { meth, args, .. } => {
                Self::collect_thrown_in_tree(ctx, meth, caught, out);
                for a in args {
                    Self::collect_thrown_in_tree(ctx, a, caught, out);
                }
                let mty = ctx.trees[meth]
                    .ty
                    .filter(|&t| matches!(ctx.types[t].tag, TypeTag::Method | TypeTag::ForAll))
                    .or_else(|| tree_info::symbol(&ctx.trees, meth).map(|s| ctx.syms[s].ty));
                if let Some(mty) = mty {
                    for tt in types::thrown_types(ctx, mty) {
                        Self::mark_thrown_checked(ctx, tt, caught, out);
                    }
                }
            }
            TreeKind::NewClass {
                encl,
                args,
                constructor,
                constructor_type,
                def,
                ..
            } => {
                if let Some(e) = encl {
                    Self::collect_thrown_in_tree(ctx, e, caught, out);
                }
                for a in args {
                    Self::collect_thrown_in_tree(ctx, a, caught, out);
                }
                let cty = constructor_type
                    .filter(|&t| matches!(ctx.types[t].tag, TypeTag::Method | TypeTag::ForAll))
                    .or_else(|| constructor.map(|c| ctx.syms[c].ty));
                if let Some(cty) = cty {
                    for tt in types::thrown_types(ctx, cty) {
                        Self::mark_thrown_checked(ctx, tt, caught, out);
                    }
                }
                if let Some(d) = def
                    && let TreeKind::ClassDecl {
                        defs: ref adefs, ..
                    } = ctx.trees[d].kind.clone()
                {
                    for &ad in adefs {
                        match ctx.trees[ad].kind {
                            TreeKind::VarDecl {
                                init: Some(ie),
                                sym: Some(vsym),
                                ..
                            } if !ctx.syms[vsym].is_static() => {
                                Self::collect_thrown_in_tree(ctx, ie, caught, out);
                            }
                            TreeKind::Block { flags: bf, .. } if (bf & flags::STATIC) == 0 => {
                                Self::collect_thrown_in_tree(ctx, ad, caught, out);
                            }
                            _ => {}
                        }
                    }
                }
            }
            TreeKind::Throw { expr } => {
                Self::collect_thrown_in_tree(ctx, expr, caught, out);
                if let Some(ety) = ctx.trees[expr].ty {
                    Self::mark_thrown_checked(ctx, ety, caught, out);
                }
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                let mut inner_caught: Vec<TypeId> = caught.to_vec();
                for &c in &catchers {
                    if let TreeKind::Catch { param, .. } = ctx.trees[c].kind
                        && let TreeKind::VarDecl {
                            vartype, sym: psym, ..
                        } = ctx.trees[param].kind
                    {
                        if let Some(vt) = vartype
                            && let TreeKind::TypeUnion { ref alternatives } =
                                ctx.trees[vt].kind.clone()
                        {
                            for &alt in alternatives {
                                if let Some(aty) = ctx.trees[alt].ty {
                                    inner_caught.push(types::erasure(ctx, aty));
                                }
                            }
                        } else if let Some(ps) = psym {
                            inner_caught.push(types::erasure(ctx, ctx.syms[ps].ty));
                        }
                    }
                }
                for r in resources {
                    Self::collect_thrown_in_tree(ctx, r, &inner_caught, out);
                    if let Some(rty) = ctx.trees[r].ty {
                        let erased_rty = types::erasure(ctx, rty);
                        let close_sym = Self::lookup_method(
                            ctx,
                            erased_rty,
                            ctx.names.close,
                            &[],
                            ctx.symtab.void_type,
                            false,
                        );
                        if close_sym != ctx.symtab.no_symbol {
                            for tt in types::thrown_types(ctx, ctx.syms[close_sym].ty) {
                                Self::mark_thrown_checked(ctx, tt, &inner_caught, out);
                            }
                        }
                    }
                }
                Self::collect_thrown_in_tree(ctx, body, &inner_caught, out);
                for c in catchers {
                    if let TreeKind::Catch { body: cb, .. } = ctx.trees[c].kind {
                        Self::collect_thrown_in_tree(ctx, cb, caught, out);
                    }
                }
                if let Some(f) = finalizer {
                    Self::collect_thrown_in_tree(ctx, f, caught, out);
                }
            }
            TreeKind::Block { stats, .. } => {
                for s in stats {
                    Self::collect_thrown_in_tree(ctx, s, caught, out);
                }
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                Self::collect_thrown_in_tree(ctx, cond, caught, out);
                Self::collect_thrown_in_tree(ctx, thenpart, caught, out);
                if let Some(e) = elsepart {
                    Self::collect_thrown_in_tree(ctx, e, caught, out);
                }
            }
            TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
                Self::collect_thrown_in_tree(ctx, cond, caught, out);
                Self::collect_thrown_in_tree(ctx, body, caught, out);
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                for s in init {
                    Self::collect_thrown_in_tree(ctx, s, caught, out);
                }
                if let Some(c) = cond {
                    Self::collect_thrown_in_tree(ctx, c, caught, out);
                }
                for s in step {
                    Self::collect_thrown_in_tree(ctx, s, caught, out);
                }
                Self::collect_thrown_in_tree(ctx, body, caught, out);
            }
            TreeKind::EnhancedForLoop { expr, body, .. } => {
                Self::collect_thrown_in_tree(ctx, expr, caught, out);
                Self::collect_thrown_in_tree(ctx, body, caught, out);
            }
            TreeKind::LabeledStatement { body, .. } => {
                Self::collect_thrown_in_tree(ctx, body, caught, out);
            }
            TreeKind::Synchronized { lock, body } => {
                Self::collect_thrown_in_tree(ctx, lock, caught, out);
                Self::collect_thrown_in_tree(ctx, body, caught, out);
            }
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                Self::collect_thrown_in_tree(ctx, selector, caught, out);
                for c in cases {
                    Self::collect_thrown_in_tree(ctx, c, caught, out);
                }
            }
            TreeKind::Case { guard, stats, .. } => {
                if let Some(g) = guard {
                    Self::collect_thrown_in_tree(ctx, g, caught, out);
                }
                for s in stats {
                    Self::collect_thrown_in_tree(ctx, s, caught, out);
                }
            }
            TreeKind::VarDecl { init: Some(e), .. }
            | TreeKind::Exec { expr: e }
            | TreeKind::Return { expr: Some(e) }
            | TreeKind::Yield { value: e, .. }
            | TreeKind::Parens { expr: e }
            | TreeKind::TypeCast { expr: e, .. }
            | TreeKind::Unary { arg: e, .. }
            | TreeKind::InstanceOf { expr: e, .. }
            | TreeKind::Select { selected: e, .. } => {
                Self::collect_thrown_in_tree(ctx, e, caught, out);
            }
            TreeKind::Binary { lhs, rhs, .. }
            | TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Indexed {
                indexed: lhs,
                index: rhs,
            } => {
                Self::collect_thrown_in_tree(ctx, lhs, caught, out);
                Self::collect_thrown_in_tree(ctx, rhs, caught, out);
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                Self::collect_thrown_in_tree(ctx, cond, caught, out);
                Self::collect_thrown_in_tree(ctx, truepart, caught, out);
                Self::collect_thrown_in_tree(ctx, falsepart, caught, out);
            }
            TreeKind::NewArray { dims, elems, .. } => {
                for d in dims {
                    Self::collect_thrown_in_tree(ctx, d, caught, out);
                }
                if let Some(es) = elems {
                    for e in es {
                        Self::collect_thrown_in_tree(ctx, e, caught, out);
                    }
                }
            }
            TreeKind::LetExpr { defs, expr } => {
                for d in defs {
                    Self::collect_thrown_in_tree(ctx, d, caught, out);
                }
                Self::collect_thrown_in_tree(ctx, expr, caught, out);
            }
            TreeKind::Assert { cond, detail } => {
                Self::collect_thrown_in_tree(ctx, cond, caught, out);
                if let Some(d) = detail {
                    Self::collect_thrown_in_tree(ctx, d, caught, out);
                }
            }
            _ => {}
        }
    }

    fn collect_enum_constants(&mut self, ctx: &CompilerContext<'_>, root: TreeId) {
        let mut stack = vec![root];
        while let Some(tree) = stack.pop() {
            match &ctx.trees[tree].kind {
                TreeKind::ClassDecl {
                    defs,
                    sym: Some(csym),
                    ..
                } => {
                    let csym = *csym;
                    if ctx.syms[csym].is_enum() && ctx.syms[csym].name != ctx.names.empty {
                        let mut names = Vec::new();
                        for &def in defs {
                            if let TreeKind::VarDecl {
                                name,
                                sym: Some(vsym),
                                ..
                            } = ctx.trees[def].kind
                                && (ctx.syms[vsym].flags & flags::ENUM) != 0
                            {
                                names.push(name);
                            }
                        }
                        self.enum_constants_map.insert(csym, names);
                    }
                    stack.extend(defs.iter().rev().copied());
                }
                TreeKind::ClassDecl { defs, .. } => stack.extend(defs.iter().rev().copied()),
                TreeKind::MethodDecl { body: Some(b), .. } => stack.push(*b),
                TreeKind::Block { stats, .. } => stack.extend(stats.iter().rev().copied()),
                TreeKind::VarDecl { init: Some(e), .. } => stack.push(*e),
                TreeKind::If {
                    cond,
                    thenpart,
                    elsepart,
                } => {
                    if let Some(el) = *elsepart {
                        stack.push(el);
                    }
                    stack.push(*thenpart);
                    stack.push(*cond);
                }
                TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { cond, body } => {
                    stack.push(*body);
                    stack.push(*cond);
                }
                TreeKind::ForLoop {
                    init,
                    cond,
                    step,
                    body,
                } => {
                    stack.push(*body);
                    stack.extend(step.iter().rev().copied());
                    if let Some(c) = *cond {
                        stack.push(c);
                    }
                    stack.extend(init.iter().rev().copied());
                }
                TreeKind::EnhancedForLoop { expr, body, .. } => {
                    stack.push(*body);
                    stack.push(*expr);
                }
                TreeKind::LabeledStatement { body, .. } | TreeKind::Synchronized { body, .. } => {
                    stack.push(*body);
                }
                TreeKind::Switch {
                    selector, cases, ..
                }
                | TreeKind::SwitchExpression {
                    selector, cases, ..
                } => {
                    stack.extend(cases.iter().rev().copied());
                    stack.push(*selector);
                }
                TreeKind::Case { stats, .. } => stack.extend(stats.iter().rev().copied()),
                TreeKind::Try {
                    resources,
                    body,
                    catchers,
                    finalizer,
                    ..
                } => {
                    if let Some(f) = *finalizer {
                        stack.push(f);
                    }
                    stack.extend(catchers.iter().rev().copied());
                    stack.push(*body);
                    stack.extend(resources.iter().rev().copied());
                }
                TreeKind::Catch { body, .. } => stack.push(*body),
                TreeKind::Exec { expr }
                | TreeKind::Yield { value: expr, .. }
                | TreeKind::Throw { expr }
                | TreeKind::Parens { expr } => stack.push(*expr),
                TreeKind::Return { expr: Some(e) } => stack.push(*e),
                TreeKind::NewClass {
                    encl, args, def, ..
                } => {
                    if let Some(d) = *def {
                        stack.push(d);
                    }
                    stack.extend(args.iter().rev().copied());
                    if let Some(e) = *encl {
                        stack.push(e);
                    }
                }
                TreeKind::Lambda { body, .. } => stack.push(*body),
                TreeKind::Apply { meth, args, .. } => {
                    stack.extend(args.iter().rev().copied());
                    stack.push(*meth);
                }
                TreeKind::Assign { lhs, rhs } | TreeKind::AssignOp { lhs, rhs, .. } => {
                    stack.push(*rhs);
                    stack.push(*lhs);
                }
                TreeKind::Conditional {
                    cond,
                    truepart,
                    falsepart,
                    ..
                } => {
                    stack.push(*falsepart);
                    stack.push(*truepart);
                    stack.push(*cond);
                }
                _ => {}
            }
        }
    }

    fn translate_top_level(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> Vec<TreeId> {
        if matches!(
            ctx.trees[tree].kind,
            TreeKind::PackageDecl { .. } | TreeKind::ModuleDecl { .. }
        ) {
            return vec![tree];
        }
        if let TreeKind::ClassDecl {
            sym: Some(csym), ..
        } = ctx.trees[tree].kind
        {
            self.outermost_class = Some(csym);
        }
        self.collect_enum_constants(ctx, tree);
        let _ = self.lower_class_decl(ctx, tree);

        // Finalize synthetic `$SwitchMap$` helper class if any external enum switches needed it.
        // Matches `Lower.RuntimeEnumMapping.translate()`: each enum's `(VarDef, static Block)` is
        // prepended to `owner.defs` in insertion order, so the final order is reverse insertion
        // order with each field immediately followed by its static initializer block, all at `entry.pos`.
        if let Some(smc) = self.switch_map_class.take() {
            let sm_cls_sym = smc.class_sym;
            let int_ty = ctx.symtab.int_type;
            let int_arr = types::make_array_type(ctx, int_ty);
            let mut defs: Vec<TreeId> = Vec::new();
            for entry in smc.entries.into_iter().rev() {
                let pos = entry.pos;
                let enum_ty = types::erasure(ctx, ctx.syms[entry.enum_sym].ty);
                let enum_arr = types::make_array_type(ctx, enum_ty);
                let values_sym =
                    Self::lookup_method(ctx, enum_ty, ctx.names.values, &[], enum_arr, true);
                let enum_t = Self::make_type_tree(ctx, pos, enum_ty);
                let values_call = Self::make_call(ctx, pos, enum_t, values_sym, Vec::new());
                let len_sel = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(int_ty),
                    kind: TreeKind::Select {
                        selected: values_call,
                        name: ctx.names.length,
                        sym: Some(ctx.symtab.length_var),
                    },
                });
                let int_t = Self::make_type_tree(ctx, pos, int_ty);
                let new_int_arr = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(int_arr),
                    kind: TreeKind::NewArray {
                        elemtype: Some(int_t),
                        dims: vec![len_sel],
                        annotations: Vec::new(),
                        dim_annotations: Vec::new(),
                        elems: None,
                    },
                });
                let fdecl = Self::make_var_decl(ctx, pos, entry.map_field, Some(new_int_arr));
                defs.push(fdecl);

                if !entry.values.is_empty() {
                    let ord_sym =
                        Self::lookup_method(ctx, enum_ty, ctx.names.ordinal, &[], int_ty, false);
                    let mut stmts: Vec<TreeId> = Vec::with_capacity(entry.values.len());
                    for (const_sym, val) in entry.values {
                        let enum_t = Self::make_type_tree(ctx, pos, enum_ty);
                        let const_sel = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(enum_ty),
                            kind: TreeKind::Select {
                                selected: enum_t,
                                name: ctx.syms[const_sym].name,
                                sym: Some(const_sym),
                            },
                        });
                        let c_ord = Self::make_call(ctx, pos, const_sel, ord_sym, Vec::new());
                        let arr_ref = Self::make_ident(ctx, pos, entry.map_field);
                        let lhs = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(int_ty),
                            kind: TreeKind::Indexed {
                                indexed: arr_ref,
                                index: c_ord,
                            },
                        });
                        let val_lit = Self::make_int_lit(ctx, pos, val);
                        let asg = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(int_ty),
                            kind: TreeKind::Assign { lhs, rhs: val_lit },
                        });
                        let exec_asg = ctx
                            .trees
                            .alloc(TreeNode::new(pos, TreeKind::Exec { expr: asg }));
                        let try_body = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: None,
                            kind: TreeKind::Block {
                                flags: 0,
                                stats: vec![exec_asg],
                                endpos: pos,
                            },
                        });
                        let ex_sym = ctx.syms.alloc(SymData {
                            kind: Kind::Var,
                            flags: flags::PARAMETER,
                            name: ctx.names.ex,
                            owner: Some(sm_cls_sym),
                            ty: ctx.symtab.no_such_field_error_type,
                            erasure_field: Some(ctx.symtab.no_such_field_error_type),
                            completer: Completer::None,
                            metadata: Default::default(),
                            detail: SymKind::Var(VarSymData {
                                pos,
                                ..Default::default()
                            }),
                        });
                        let ex_param = Self::make_var_decl(ctx, pos, ex_sym, None);
                        let catch_body = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: None,
                            kind: TreeKind::Block {
                                flags: 0,
                                stats: Vec::new(),
                                endpos: pos,
                            },
                        });
                        let catcher = ctx.trees.alloc(TreeNode::new(
                            pos,
                            TreeKind::Catch {
                                param: ex_param,
                                body: catch_body,
                            },
                        ));
                        let try_stmt = ctx.trees.alloc(TreeNode::new(
                            pos,
                            TreeKind::Try {
                                resources: Vec::new(),
                                body: try_body,
                                catchers: vec![catcher],
                                finalizer: None,
                                finally_can_complete_normally: false,
                            },
                        ));
                        stmts.push(try_stmt);
                    }
                    let sblock = ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: None,
                        kind: TreeKind::Block {
                            flags: flags::STATIC,
                            stats: stmts,
                            endpos: pos,
                        },
                    });
                    defs.push(sblock);
                }
            }
            if let TreeKind::ClassDecl {
                defs: ref mut ds, ..
            } = ctx.trees[smc.class_tree].kind
            {
                *ds = defs;
            }
            self.register_nest_member(ctx, smc.class_sym, ctx.trees[smc.class_tree].pos);
            self.translated.push(smc.class_tree);
        }

        if let Some((ad_cls_sym, ad_cls_tree, _)) = self.assertions_disabled_class.take() {
            self.register_nest_member(ctx, ad_cls_sym, ctx.trees[ad_cls_tree].pos);
            self.translated.push(ad_cls_tree);
        }

        std::mem::take(&mut self.translated)
    }

    fn current_class_sym(&self, ctx: &CompilerContext<'_>) -> SymId {
        self.class_stack
            .last()
            .map_or(ctx.symtab.no_symbol, |s| s.class_sym)
    }

    fn fresh_name(&mut self, ctx: &mut CompilerContext<'_>, prefix: &str) -> NameId {
        let id = self.temp_counter;
        self.temp_counter += 1;
        ctx.names.from_str(&format!("{prefix}${id}"))
    }

    fn register_nest_member(&mut self, ctx: &mut CompilerContext<'_>, member: SymId, pos: Pos) {
        let Some(host) = self.outermost_class else {
            return;
        };
        if member == host {
            return;
        }
        if let SymKind::Class(ref mut c) = ctx.syms[member].detail {
            c.nest_host = Some(host);
        }
        // Match `Lower.visitClassDef`: prepend directly/indirectly local classes (and synthetic
        // helper classes not entered in a class's `members_field`) onto their immediately
        // enclosing class's `trans_local` list so `ClassWriter.listNested` emits `NestMembers`
        // in exact javac order (descending source pos, matching `Lower` before `LambdaToMethod`).
        let owner = ctx.syms[member].owner;
        let in_owner_members = owner.is_some_and(|o| {
            ctx.syms[o].kind == Kind::Typ
                && match &ctx.syms[o].detail {
                    SymKind::Class(c) => c.members_field.is_some_and(|sc| {
                        ctx.scopes
                            .get_symbols_by_name(sc, ctx.syms[member].name)
                            .contains(&member)
                    }),
                    _ => false,
                }
        });
        if !in_owner_members {
            let mut cur = owner;
            let mut encl_cls = None;
            for _ in 0..64 {
                let Some(s) = cur else { break };
                if ctx.syms[s].kind == Kind::Typ {
                    encl_cls = Some(s);
                    break;
                }
                cur = ctx.syms[s].owner;
            }
            let target_encl = encl_cls.unwrap_or(host);
            self.trans_local_pos.insert(member, pos);
            if let SymKind::Class(ref mut ec) = ctx.syms[target_encl].detail {
                let tl = ec.trans_local.get_or_insert_with(Vec::new);
                if !tl.contains(&member) {
                    let insert_idx = tl
                        .iter()
                        .position(|s| self.trans_local_pos.get(s).copied().unwrap_or(0) <= pos)
                        .unwrap_or(tl.len());
                    tl.insert(insert_idx, member);
                }
            }
        }
    }

    // ========================================================================
    // AST & Symbol builders
    // ========================================================================

    fn make_type_tree(ctx: &mut CompilerContext<'_>, pos: Pos, ty: TypeId) -> TreeId {
        match ctx.types[ty].kind {
            TypeKind::Primitive | TypeKind::Void => {
                let tag = ctx.types[ty].tag;
                ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ty),
                    kind: TreeKind::TypeIdent { typetag: tag },
                })
            }
            TypeKind::Array { elemtype } => {
                let et = Self::make_type_tree(ctx, pos, elemtype);
                ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ty),
                    kind: TreeKind::TypeArray { elemtype: et },
                })
            }
            _ => {
                let sym = ctx.types[ty].tsym;
                let name = sym.map_or(ctx.names.empty, |s| ctx.syms[s].name);
                ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ty),
                    kind: TreeKind::Ident { name, sym },
                })
            }
        }
    }

    fn make_ident(ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) -> TreeId {
        let ty = types::erasure(ctx, ctx.syms[sym].ty);
        let name = ctx.syms[sym].name;
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::Ident {
                name,
                sym: Some(sym),
            },
        })
    }

    fn make_this(ctx: &mut CompilerContext<'_>, pos: Pos, class_sym: SymId) -> TreeId {
        let ty = types::erasure(ctx, ctx.syms[class_sym].ty);
        let this_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::FINAL | flags::HASINIT,
            name: ctx.names._this,
            owner: Some(class_sym),
            ty,
            erasure_field: Some(ty),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                pos,
                ..Default::default()
            }),
        });
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::Ident {
                name: ctx.names._this,
                sym: Some(this_sym),
            },
        })
    }

    fn make_int_lit(ctx: &mut CompilerContext<'_>, pos: Pos, val: i32) -> TreeId {
        let ty = ctx
            .types
            .alloc_const(ctx.symtab.int_type, ConstValue::Int(val));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::Literal {
                typetag: TypeTag::Int,
                value: Some(ConstValue::Int(val)),
            },
        })
    }

    fn make_byte_lit(ctx: &mut CompilerContext<'_>, pos: Pos, val: i32) -> TreeId {
        let ty = ctx
            .types
            .alloc_const(ctx.symtab.byte_type, ConstValue::Int(val));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::Literal {
                typetag: TypeTag::Byte,
                value: Some(ConstValue::Int(val)),
            },
        })
    }

    fn make_string_lit(ctx: &mut CompilerContext<'_>, pos: Pos, s: String) -> TreeId {
        Self::make_string_const_lit(ctx, pos, ConstValue::String(s))
    }

    fn make_string_const_lit(ctx: &mut CompilerContext<'_>, pos: Pos, cv: ConstValue) -> TreeId {
        let ty = ctx.types.alloc_const(ctx.symtab.string_type, cv.clone());
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::Literal {
                typetag: TypeTag::Class,
                value: Some(cv),
            },
        })
    }

    fn make_null_lit(ctx: &mut CompilerContext<'_>, pos: Pos) -> TreeId {
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ctx.symtab.bot_type),
            kind: TreeKind::Literal {
                typetag: TypeTag::Bot,
                value: None,
            },
        })
    }

    fn make_local_var(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        name: NameId,
        ty: TypeId,
        extra_flags: u64,
    ) -> SymId {
        let owner = self.current_method.unwrap_or_else(|| {
            let cls = self.current_class_sym(ctx);
            ctx.syms.alloc(SymData {
                kind: Kind::Mth,
                flags: flags::BLOCK,
                name: ctx.names.empty,
                owner: Some(cls),
                ty: ctx.symtab.no_type,
                erasure_field: None,
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Method(MethodSymData::default()),
            })
        });
        ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::SYNTHETIC | extra_flags,
            name,
            owner: Some(owner),
            ty,
            erasure_field: Some(ty),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                pos,
                ..Default::default()
            }),
        })
    }

    fn make_var_decl(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        vsym: SymId,
        init: Option<TreeId>,
    ) -> TreeId {
        let vflags = ctx.syms[vsym].flags;
        let vty = types::erasure(ctx, ctx.syms[vsym].ty);
        let vname = ctx.syms[vsym].name;
        let mods = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Modifiers {
                flags: vflags,
                annotations: Vec::new(),
            },
        ));
        let vtype = Self::make_type_tree(ctx, pos, vty);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(vty),
            kind: TreeKind::VarDecl {
                mods,
                name: vname,
                nameexpr: None,
                vartype: Some(vtype),
                init,
                sym: Some(vsym),
            },
        })
    }

    fn make_binary(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        op: BinaryOp,
        lhs: TreeId,
        rhs: TreeId,
    ) -> TreeId {
        let lty = ctx.trees[lhs].ty.unwrap_or(ctx.symtab.int_type);
        let rty = ctx.trees[rhs].ty.unwrap_or(ctx.symtab.int_type);
        let op_sym = operators::resolve_binary(ctx, pos, op, lty, rty);
        let r_ty = types::return_type(ctx, ctx.syms[op_sym].ty);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(r_ty),
            kind: TreeKind::Binary {
                op,
                lhs,
                rhs,
                operator: Some(op_sym),
            },
        })
    }

    fn make_unary(ctx: &mut CompilerContext<'_>, pos: Pos, op: UnaryOp, arg: TreeId) -> TreeId {
        let aty = ctx.trees[arg].ty.unwrap_or(ctx.symtab.int_type);
        let op_sym = operators::resolve_unary(ctx, pos, op, aty);
        let r_ty = if op == UnaryOp::NullChk {
            aty
        } else {
            types::return_type(ctx, ctx.syms[op_sym].ty)
        };
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(r_ty),
            kind: TreeKind::Unary {
                op,
                arg,
                operator: Some(op_sym),
            },
        })
    }

    fn make_cast(ctx: &mut CompilerContext<'_>, pos: Pos, expr: TreeId, target: TypeId) -> TreeId {
        let ety = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
        if types::is_same_type(ctx, ety, target) {
            return expr;
        }
        let clazz = Self::make_type_tree(ctx, pos, target);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(target),
            kind: TreeKind::TypeCast { clazz, expr },
        })
    }

    /// Match `Lower.visitIterableForeachLoop` -> `lookupMethod(pos, names.iterator, tree.expr.type, nil)`:
    /// resolve `iterator()` on the receiver's erased type, skipping bridge/synthetic methods
    /// and preferring class declarations and more specific covariant return types (e.g.
    /// `ImmutableCollection.iterator() -> UnmodifiableIterator` over `Iterable.iterator() -> Iterator`).
    fn lookup_iterator_method(
        ctx: &mut CompilerContext<'_>,
        recv_ty: TypeId,
        iter_ty: TypeId,
    ) -> SymId {
        if let Some(csym) = ctx.types[recv_ty].tsym {
            ctx.complete(csym);
            let members = types::members_closure_symbols(ctx, recv_ty, false);
            let mut best: Option<(SymId, TypeId, bool)> = None;
            for msym in members {
                if ctx.syms[msym].kind != Kind::Mth
                    || ctx.syms[msym].name != ctx.names.iterator
                    || ctx.syms[msym].is_static()
                    || (ctx.syms[msym].flags & (flags::SYNTHETIC | flags::BRIDGE | flags::PRIVATE))
                        != 0
                {
                    continue;
                }
                if !types::param_types(ctx, ctx.syms[msym].ty).is_empty() {
                    continue;
                }
                let ret = types::erasure(ctx, types::return_type(ctx, ctx.syms[msym].ty));
                let is_class_member = ctx.syms[msym]
                    .owner
                    .is_some_and(|o| !ctx.syms[o].is_interface());
                match best {
                    None => best = Some((msym, ret, is_class_member)),
                    Some((_, best_ret, best_is_class)) => {
                        let more_specific_ret = !types::is_same_type(ctx, ret, best_ret)
                            && types::is_subtype(ctx, ret, best_ret);
                        let same_ret_better_owner = types::is_same_type(ctx, ret, best_ret)
                            && is_class_member
                            && !best_is_class;
                        if more_specific_ret || same_ret_better_owner {
                            best = Some((msym, ret, is_class_member));
                        }
                    }
                }
            }
            if let Some((msym, _, _)) = best {
                return msym;
            }
        }
        Self::lookup_method(ctx, recv_ty, ctx.names.iterator, &[], iter_ty, false)
    }

    fn lookup_method(
        ctx: &mut CompilerContext<'_>,
        owner_ty: TypeId,
        name: NameId,
        param_tys: &[TypeId],
        ret_ty: TypeId,
        is_static: bool,
    ) -> SymId {
        if let Some(csym) = ctx.types[owner_ty].tsym {
            ctx.complete(csym);
            let members = types::members_closure_symbols(ctx, owner_ty, false);
            for msym in members {
                if ctx.syms[msym].kind == Kind::Mth
                    && ctx.syms[msym].name == name
                    && ctx.syms[msym].is_static() == is_static
                {
                    let p = types::param_types(ctx, ctx.syms[msym].ty);
                    if p.len() == param_tys.len()
                        && p.iter().zip(param_tys.iter()).all(|(&a, &b)| {
                            let ea = types::erasure(ctx, a);
                            let eb = types::erasure(ctx, b);
                            types::is_same_type(ctx, ea, eb)
                        })
                    {
                        return msym;
                    }
                }
            }
            let mtype = ctx.types.alloc_method(
                param_tys.to_vec(),
                ret_ty,
                Vec::new(),
                ctx.symtab.method_class,
            );
            return ctx.syms.alloc(SymData {
                kind: Kind::Mth,
                flags: flags::PUBLIC | if is_static { flags::STATIC } else { 0 },
                name,
                owner: Some(csym),
                ty: mtype,
                erasure_field: Some(mtype),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Method(MethodSymData::default()),
            });
        }
        ctx.symtab.no_symbol
    }

    fn make_call(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        receiver: TreeId,
        msym: SymId,
        args: Vec<TreeId>,
    ) -> TreeId {
        let mty = types::erasure(ctx, ctx.syms[msym].ty);
        let rty = types::return_type(ctx, mty);
        let sel = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(mty),
            kind: TreeKind::Select {
                selected: receiver,
                name: ctx.syms[msym].name,
                sym: Some(msym),
            },
        });
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(rty),
            kind: TreeKind::Apply {
                typeargs: Vec::new(),
                meth: sel,
                args,
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        })
    }

    // ========================================================================
    // Boxing / Unboxing (`Lower.boxIfNeeded` / `unbox`)
    // ========================================================================

    fn unbox_method_name(ctx: &mut CompilerContext<'_>, tag: TypeTag) -> Option<NameId> {
        let s = match tag {
            TypeTag::Boolean => "booleanValue",
            TypeTag::Byte => "byteValue",
            TypeTag::Char => "charValue",
            TypeTag::Short => "shortValue",
            TypeTag::Int => "intValue",
            TypeTag::Long => "longValue",
            TypeTag::Float => "floatValue",
            TypeTag::Double => "doubleValue",
            _ => return None,
        };
        Some(ctx.names.from_str(s))
    }

    /// Compute the start source position of a tree, matching OpenJDK `TreeInfo.getStartPos`.
    fn start_pos(ctx: &CompilerContext<'_>, mut tree: TreeId) -> Pos {
        for _ in 0..64 {
            match ctx.trees[tree].kind {
                TreeKind::Apply { meth, .. } => tree = meth,
                TreeKind::Assign { lhs, .. }
                | TreeKind::AssignOp { lhs, .. }
                | TreeKind::Binary { lhs, .. } => tree = lhs,
                TreeKind::Unary {
                    op: UnaryOp::PostInc | UnaryOp::PostDec,
                    arg,
                    ..
                } => tree = arg,
                TreeKind::ClassDecl { mods, .. } => {
                    let mpos = ctx.trees[mods].pos;
                    if mpos != crate::util::NOPOS {
                        return mpos;
                    }
                    return ctx.trees[tree].pos;
                }
                TreeKind::Conditional { cond, .. } => tree = cond,
                TreeKind::Exec { expr } => tree = expr,
                TreeKind::Indexed { indexed, .. } => tree = indexed,
                TreeKind::Select { selected, .. } => tree = selected,
                TreeKind::InstanceOf { expr, .. } => tree = expr,
                TreeKind::NewClass { encl: Some(e), .. } => tree = e,
                _ => return ctx.trees[tree].pos,
            }
        }
        ctx.trees[tree].pos
    }

    fn box_expr(
        &self,
        ctx: &mut CompilerContext<'_>,
        expr: TreeId,
        target_ref_ty: TypeId,
    ) -> TreeId {
        let Some(expr_ty) = ctx.trees[expr].ty else {
            return expr;
        };
        let expr_tag = ctx.types[expr_ty].tag;
        if !expr_tag.is_primitive() {
            return expr;
        }
        // Match `Lower.boxPrimitive`: if `target_ref_ty` is a specific wrapper class (e.g. `Byte`
        // for narrowing constant conversion `Byte b = 127`), box via that wrapper's `valueOf`.
        let target_unboxed = types::unboxed_type(ctx, target_ref_ty);
        let tag = if types::is_primitive(ctx, target_unboxed) {
            ctx.types[target_unboxed].tag
        } else {
            expr_tag
        };
        let Some(boxed_ty) = ctx.symtab.boxed_type(tag) else {
            return expr;
        };
        let pos = Self::start_pos(ctx, expr);
        let prim_ty = ctx.symtab.primitive_type(tag).unwrap_or(expr_ty);
        let value_of = Self::lookup_method(
            ctx,
            boxed_ty,
            ctx.names.value_of,
            &[prim_ty],
            boxed_ty,
            true,
        );
        let boxed_cls_tree = Self::make_type_tree(ctx, pos, boxed_ty);
        Self::make_call(ctx, pos, boxed_cls_tree, value_of, vec![expr])
    }

    fn unbox_expr(
        &self,
        ctx: &mut CompilerContext<'_>,
        expr: TreeId,
        target_prim_ty: TypeId,
    ) -> TreeId {
        let Some(expr_ty) = ctx.trees[expr].ty else {
            return expr;
        };
        if types::is_primitive(ctx, expr_ty) {
            return expr;
        }
        let unboxed = types::unboxed_type(ctx, expr_ty);
        let prim_tag = if types::is_primitive(ctx, unboxed) {
            ctx.types[unboxed].tag
        } else {
            ctx.types[target_prim_ty].tag
        };
        let Some(boxed_ty) = ctx.symtab.boxed_type(prim_tag) else {
            return expr;
        };
        let Some(mname) = Self::unbox_method_name(ctx, prim_tag) else {
            return expr;
        };
        let pos = Self::start_pos(ctx, expr);
        let recv = if types::is_same_type(ctx, expr_ty, boxed_ty) {
            expr
        } else {
            Self::make_cast(ctx, pos, expr, boxed_ty)
        };
        let prim_ret = ctx
            .symtab
            .primitive_type(prim_tag)
            .unwrap_or(target_prim_ty);
        let unbox_sym = Self::lookup_method(ctx, boxed_ty, mname, &[], prim_ret, false);
        Self::make_call(ctx, pos, recv, unbox_sym, Vec::new())
    }

    fn box_or_unbox(
        &self,
        ctx: &mut CompilerContext<'_>,
        expr: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let Some(target_ty) = target else {
            return expr;
        };
        let Some(expr_ty) = ctx.trees[expr].ty else {
            return expr;
        };
        if matches!(
            ctx.types[expr_ty].tag,
            TypeTag::None | TypeTag::Void | TypeTag::Error | TypeTag::Bot
        ) || matches!(
            ctx.types[target_ty].tag,
            TypeTag::None | TypeTag::Void | TypeTag::Error
        ) {
            return expr;
        }
        let expr_prim = types::is_primitive(ctx, expr_ty);
        let target_prim = types::is_primitive(ctx, target_ty);
        if expr_prim && !target_prim {
            self.box_expr(ctx, expr, target_ty)
        } else if !expr_prim && target_prim {
            self.unbox_expr(ctx, expr, target_ty)
        } else {
            expr
        }
    }

    // ========================================================================
    // Inner / Local / Anonymous Class Capture Analysis & `this$0` / `val$x`
    // ========================================================================

    fn needs_outer_this(
        ctx: &CompilerContext<'_>,
        csym: SymId,
        in_static_context: bool,
    ) -> Option<SymId> {
        if (ctx.syms[csym].flags
            & (flags::STATIC | flags::INTERFACE | flags::ENUM | flags::RECORD | flags::NOOUTERTHIS))
            != 0
        {
            return None;
        }
        if in_static_context && ctx.syms[csym].name == ctx.names.empty {
            return None;
        }
        // Respect `outer_field` computed by `Enter` / `Attr` (which skips enclosing classes
        // in early construction contexts `is_self_call` / `is_ctor_prologue`, JEP 513).
        let outer_ty = types::enclosing_type(ctx, ctx.syms[csym].ty);
        if ctx.types[outer_ty].tag == TypeTag::Class
            && let Some(encl_sym) = ctx.types[outer_ty].tsym
        {
            let direct_iface_member = ctx.syms[csym]
                .owner
                .is_some_and(|o| o == encl_sym && ctx.syms[encl_sym].is_interface());
            return if direct_iface_member {
                None
            } else {
                Some(encl_sym)
            };
        }
        let owner = ctx.syms[csym].owner?;
        match ctx.syms[owner].kind {
            Kind::Typ => {
                if ctx.syms[owner].is_interface() {
                    None
                } else {
                    Some(owner)
                }
            }
            Kind::Mth | Kind::Var => {
                if ctx.syms[owner].is_static() {
                    return None;
                }
                // Walk up to enclosing class.
                let mut cur = ctx.syms[owner].owner;
                while let Some(s) = cur {
                    if matches!(ctx.syms[s].detail, SymKind::Class(_)) {
                        return Some(s);
                    }
                    cur = ctx.syms[s].owner;
                }
                None
            }
            _ => None,
        }
    }

    fn is_inside_class(ctx: &CompilerContext<'_>, sym: SymId, class_sym: SymId) -> bool {
        let mut cur = ctx.syms[sym].owner;
        for _ in 0..32 {
            let Some(c) = cur else { break };
            if c == class_sym {
                return true;
            }
            cur = ctx.syms[c].owner;
        }
        false
    }

    fn collect_transitive_captures(
        ctx: &CompilerContext<'_>,
        target_cls: SymId,
        class_sym: SymId,
        class_captures: &HashMap<SymId, ClassCaptureInfo>,
        declared: &HashSet<SymId>,
        free_vars: &mut Vec<SymId>,
        seen: &mut HashSet<SymId>,
    ) {
        let mut cur_opt = Some(target_cls);
        for _ in 0..16 {
            let Some(cur) = cur_opt else { break };
            if let Some(cap) = class_captures.get(&cur) {
                // Match `Lower.FreeVarCollector.addFreeVars`: javac caches `freevars(c)` in
                // prepend (reverse) order, so forwarding iterates in reverse before prepending
                // to the caller's list (which reverses again upon constructor synthesis).
                for &(orig, _) in cap.captured_fields.iter().rev() {
                    if !Self::is_inside_class(ctx, orig, class_sym)
                        && !declared.contains(&orig)
                        && seen.insert(orig)
                    {
                        free_vars.push(orig);
                    }
                }
            }
            let sup_opt = match &ctx.types[ctx.syms[cur].ty].kind {
                TypeKind::Class(ct) => ct.supertype_field,
                _ => None,
            };
            if let Some(sup) = sup_opt
                && ctx.types[sup].tag == TypeTag::Class
            {
                cur_opt = ctx.types[sup].tsym;
            } else {
                break;
            }
        }
    }

    fn collect_free_vars(
        ctx: &CompilerContext<'_>,
        class_tree: TreeId,
        class_sym: SymId,
        class_captures: &HashMap<SymId, ClassCaptureInfo>,
    ) -> Vec<SymId> {
        let mut declared: HashSet<SymId> = HashSet::new();
        let mut free_vars: Vec<SymId> = Vec::new();
        let mut seen: HashSet<SymId> = HashSet::new();
        // Match `Lower.FreeVarCollector.visitClassDef`: collect transitive captures from
        // `class_sym`'s superclass chain BEFORE scanning `class_tree`'s own body.
        let sup_opt = match &ctx.types[ctx.syms[class_sym].ty].kind {
            TypeKind::Class(ct) => ct.supertype_field,
            _ => None,
        };
        if let Some(sup) = sup_opt
            && ctx.types[sup].tag == TypeTag::Class
            && let Some(sup_sym) = ctx.types[sup].tsym
        {
            Self::collect_transitive_captures(
                ctx,
                sup_sym,
                class_sym,
                class_captures,
                &declared,
                &mut free_vars,
                &mut seen,
            );
        }
        Self::scan_free_vars(
            ctx,
            class_tree,
            class_sym,
            class_captures,
            &mut declared,
            &mut free_vars,
            &mut seen,
        );
        free_vars
    }

    fn scan_free_vars(
        ctx: &CompilerContext<'_>,
        tree: TreeId,
        class_sym: SymId,
        class_captures: &HashMap<SymId, ClassCaptureInfo>,
        declared: &mut HashSet<SymId>,
        free_vars: &mut Vec<SymId>,
        seen: &mut HashSet<SymId>,
    ) {
        match &ctx.trees[tree].kind {
            TreeKind::ClassDecl { defs, .. } => {
                for &d in defs {
                    Self::scan_free_vars(
                        ctx,
                        d,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
            }
            TreeKind::MethodDecl { params, body, .. } => {
                for &p in params {
                    if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[p].kind {
                        declared.insert(s);
                    }
                }
                if let Some(b) = *body {
                    Self::scan_free_vars(
                        ctx,
                        b,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
            }
            TreeKind::VarDecl { init, sym, .. } => {
                if let Some(s) = *sym {
                    declared.insert(s);
                }
                if let Some(e) = *init {
                    Self::scan_free_vars(
                        ctx,
                        e,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
            }
            TreeKind::Ident { sym: Some(s), .. } => {
                let s = *s;
                if ctx.syms[s].kind != Kind::Var {
                    return;
                }
                if let SymKind::Var(ref v) = ctx.syms[s].detail
                    && v.const_value.is_some()
                {
                    return;
                }
                let Some(owner) = ctx.syms[s].owner else {
                    return;
                };
                if matches!(ctx.syms[owner].kind, Kind::Mth | Kind::Var) {
                    // Check if `owner` is inside `class_sym`; if not, `s` is an outer captured local!
                    let mut inside = false;
                    let mut cur = Some(owner);
                    for _ in 0..32 {
                        let Some(c) = cur else { break };
                        if c == class_sym {
                            inside = true;
                            break;
                        }
                        cur = ctx.syms[c].owner;
                    }
                    if !inside && !declared.contains(&s) && seen.insert(s) {
                        free_vars.push(s);
                    }
                }
            }
            TreeKind::Block { stats, .. } => {
                for &s in stats {
                    Self::scan_free_vars(
                        ctx,
                        s,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
            }
            TreeKind::DoWhileLoop { body, cond } => {
                Self::scan_free_vars(
                    ctx,
                    *body,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                Self::scan_free_vars(
                    ctx,
                    *cond,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
            }
            TreeKind::WhileLoop { cond, body } => {
                Self::scan_free_vars(
                    ctx,
                    *cond,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                Self::scan_free_vars(
                    ctx,
                    *body,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                for &i in init {
                    Self::scan_free_vars(
                        ctx,
                        i,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
                if let Some(c) = *cond {
                    Self::scan_free_vars(
                        ctx,
                        c,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
                for &s in step {
                    Self::scan_free_vars(
                        ctx,
                        s,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
                Self::scan_free_vars(
                    ctx,
                    *body,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[*var].kind {
                    declared.insert(s);
                }
                Self::scan_free_vars(
                    ctx,
                    *expr,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                Self::scan_free_vars(
                    ctx,
                    *body,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
            }
            TreeKind::LabeledStatement { body, .. }
            | TreeKind::Exec { expr: body }
            | TreeKind::Throw { expr: body }
            | TreeKind::Yield { value: body, .. }
            | TreeKind::Parens { expr: body }
            | TreeKind::Unary { arg: body, .. }
            | TreeKind::TypeCast { expr: body, .. }
            | TreeKind::InstanceOf { expr: body, .. }
            | TreeKind::Select { selected: body, .. } => {
                Self::scan_free_vars(
                    ctx,
                    *body,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
            }
            TreeKind::Return { expr: Some(e) } => {
                Self::scan_free_vars(
                    ctx,
                    *e,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                Self::scan_free_vars(
                    ctx,
                    *cond,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                Self::scan_free_vars(
                    ctx,
                    *thenpart,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                if let Some(el) = *elsepart {
                    Self::scan_free_vars(
                        ctx,
                        el,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                Self::scan_free_vars(
                    ctx,
                    *cond,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                Self::scan_free_vars(
                    ctx,
                    *truepart,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                Self::scan_free_vars(
                    ctx,
                    *falsepart,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
            }
            TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Binary { lhs, rhs, .. }
            | TreeKind::Indexed {
                indexed: lhs,
                index: rhs,
            }
            | TreeKind::Synchronized {
                lock: lhs,
                body: rhs,
            } => {
                Self::scan_free_vars(
                    ctx,
                    *lhs,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                Self::scan_free_vars(
                    ctx,
                    *rhs,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
            }
            TreeKind::Assert { cond, detail } => {
                Self::scan_free_vars(
                    ctx,
                    *cond,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                if let Some(d) = *detail {
                    Self::scan_free_vars(
                        ctx,
                        d,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
            }
            TreeKind::Apply { meth, args, .. } => {
                Self::scan_free_vars(
                    ctx,
                    *meth,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                for &a in args {
                    Self::scan_free_vars(
                        ctx,
                        a,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
            }
            TreeKind::NewClass {
                encl,
                args,
                def,
                constructor,
                ..
            } => {
                if let Some(e) = *encl {
                    Self::scan_free_vars(
                        ctx,
                        e,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
                for &a in args {
                    Self::scan_free_vars(
                        ctx,
                        a,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
                if let Some(d) = *def {
                    Self::scan_free_vars(
                        ctx,
                        d,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
                if let Some(ctor) = *constructor
                    && let Some(owner) = ctx.syms[ctor].owner
                {
                    Self::collect_transitive_captures(
                        ctx,
                        owner,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
            }
            TreeKind::NewArray { dims, elems, .. } => {
                for &d in dims {
                    Self::scan_free_vars(
                        ctx,
                        d,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
                if let Some(el) = elems {
                    for &e in el {
                        Self::scan_free_vars(
                            ctx,
                            e,
                            class_sym,
                            class_captures,
                            declared,
                            free_vars,
                            seen,
                        );
                    }
                }
            }
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                Self::scan_free_vars(
                    ctx,
                    *selector,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                for &c in cases {
                    if let TreeKind::Case {
                        labels,
                        guard,
                        stats,
                        ..
                    } = &ctx.trees[c].kind
                    {
                        for &l in labels {
                            if let TreeKind::ConstantCaseLabel { expr } = ctx.trees[l].kind {
                                Self::scan_free_vars(
                                    ctx,
                                    expr,
                                    class_sym,
                                    class_captures,
                                    declared,
                                    free_vars,
                                    seen,
                                );
                            }
                        }
                        if let Some(g) = *guard {
                            Self::scan_free_vars(
                                ctx,
                                g,
                                class_sym,
                                class_captures,
                                declared,
                                free_vars,
                                seen,
                            );
                        }
                        for &s in stats {
                            Self::scan_free_vars(
                                ctx,
                                s,
                                class_sym,
                                class_captures,
                                declared,
                                free_vars,
                                seen,
                            );
                        }
                    }
                }
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                for &r in resources {
                    Self::scan_free_vars(
                        ctx,
                        r,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
                Self::scan_free_vars(
                    ctx,
                    *body,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
                for &c in catchers {
                    if let TreeKind::Catch { param, body: cb } = ctx.trees[c].kind {
                        if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[param].kind {
                            declared.insert(s);
                        }
                        Self::scan_free_vars(
                            ctx,
                            cb,
                            class_sym,
                            class_captures,
                            declared,
                            free_vars,
                            seen,
                        );
                    }
                }
                if let Some(f) = *finalizer {
                    Self::scan_free_vars(
                        ctx,
                        f,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
            }
            TreeKind::LetExpr { defs, expr } => {
                for &d in defs {
                    Self::scan_free_vars(
                        ctx,
                        d,
                        class_sym,
                        class_captures,
                        declared,
                        free_vars,
                        seen,
                    );
                }
                Self::scan_free_vars(
                    ctx,
                    *expr,
                    class_sym,
                    class_captures,
                    declared,
                    free_vars,
                    seen,
                );
            }
            _ => {}
        }
    }

    /// Compute the synthetic outer-`this` field/parameter name (`Lower.outerThisName`).
    ///
    /// Counts enclosing `CLASS` types of `encl_cls`'s type to pick `this$0`, `this$1`, ...
    /// and disambiguates with trailing `$` suffixes if `owner` is a class whose member scope
    /// already defines that name.
    fn outer_this_name(ctx: &mut CompilerContext<'_>, encl_cls: SymId, owner: SymId) -> NameId {
        let mut nesting_level = 0usize;
        let mut cur = encl_cls;
        for _ in 0..64 {
            if (ctx.syms[cur].flags & (flags::STATIC | flags::NOOUTERTHIS)) != 0
                || ctx.types[types::enclosing_type(ctx, ctx.syms[cur].ty)].tag != TypeTag::Class
            {
                break;
            }
            // Walk lexically enclosing classes via `owner` so early-construction classes whose
            // `outer_field` skipped an uninitialized enclosing class still count full nesting
            // depth (e.g. `Main$Outer$1$Inner$1` gets `this$2` for `Main$Outer$1`).
            let mut p = ctx.syms[cur].owner;
            let mut next_cls = None;
            while let Some(o) = p {
                if ctx.syms[o].kind == Kind::Typ {
                    next_cls = Some(o);
                    break;
                }
                if matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var) && ctx.syms[o].is_static() {
                    break;
                }
                p = ctx.syms[o].owner;
            }
            let Some(next) = next_cls else {
                break;
            };
            nesting_level += 1;
            cur = next;
        }
        let mut name_str = format!("this${nesting_level}");
        let mut result = ctx.names.from_str(&name_str);
        if ctx.syms[owner].kind == Kind::Typ
            && let SymKind::Class(ref cdata) = ctx.syms[owner].detail
            && let Some(sc) = cdata.members_field
        {
            while !ctx.scopes.get_symbols_by_name(sc, result).is_empty() {
                name_str.push('$');
                result = ctx.names.from_str(&name_str);
            }
        }
        result
    }

    fn prepare_class_capture(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        class_tree: TreeId,
        class_sym: SymId,
    ) -> ClassCaptureInfo {
        if let Some(existing) = self.class_captures.get(&class_sym) {
            return existing.clone();
        }
        let pos = ctx.trees[class_tree].pos;
        let mut info = ClassCaptureInfo::default();

        if let Some(encl_cls) = Self::needs_outer_this(ctx, class_sym, self.in_static_context) {
            let encl_ty = types::erasure(ctx, ctx.syms[encl_cls].ty);
            let fname = Self::outer_this_name(ctx, encl_cls, class_sym);
            let fsym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::FINAL | flags::SYNTHETIC,
                name: fname,
                owner: Some(class_sym),
                ty: encl_ty,
                erasure_field: Some(encl_ty),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos,
                    ..Default::default()
                }),
            });
            // Defer entering `this$0` into `members_field` until `lower_class_decl` confirms
            // whether `shouldEmitOuterThis` is true (JDK-8271623 unused `this$0` elimination).
            info.this_field = Some(fsym);
            info.encl_class = Some(encl_cls);
        }

        let mut is_local_or_anon = false;
        let mut owner_cur = ctx.syms[class_sym].owner;
        for _ in 0..32 {
            let Some(o) = owner_cur else { break };
            if matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var) {
                is_local_or_anon = true;
                break;
            }
            if ctx.syms[o].kind != Kind::Typ {
                break;
            }
            owner_cur = ctx.syms[o].owner;
        }
        if is_local_or_anon {
            let free_vars =
                Self::collect_free_vars(ctx, class_tree, class_sym, &self.class_captures);
            let mut used_val_names: HashSet<NameId> = HashSet::new();
            for orig in free_vars {
                let vty = types::erasure(ctx, ctx.syms[orig].ty);
                let orig_name = ctx.names.as_str(ctx.syms[orig].name).to_owned();
                let mut fname = ctx.names.from_str(&format!("val${orig_name}"));
                let mut suffix = 1u32;
                while !used_val_names.insert(fname) {
                    fname = ctx.names.from_str(&format!("val${orig_name}${suffix}"));
                    suffix += 1;
                }
                let fsym = ctx.syms.alloc(SymData {
                    kind: Kind::Var,
                    flags: flags::FINAL | flags::SYNTHETIC | flags::LOCAL_CAPTURE_FIELD,
                    name: fname,
                    owner: Some(class_sym),
                    ty: vty,
                    erasure_field: Some(vty),
                    completer: Completer::None,
                    metadata: Default::default(),
                    detail: SymKind::Var(VarSymData {
                        pos,
                        ..Default::default()
                    }),
                });
                // Defer entering `val$x` into `members_field` until after lowering the class body
                // (`Lower.visitClassDef`), so `$assertionsDisabled` precedes `val$x` fields.
                info.captured_fields.push((orig, fsym));
                info.captured_map.insert(orig, fsym);
            }
        }

        self.class_captures.insert(class_sym, info.clone());
        info
    }

    fn enter_synthetic_field(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        class_sym: SymId,
        fsym: SymId,
    ) {
        let fname = ctx.syms[fsym].name;
        let has_conflict = if let SymKind::Class(ref cdata) = ctx.syms[class_sym].detail
            && let Some(sc) = cdata.members_field
        {
            ctx.scopes
                .get_symbols_by_name(sc, fname)
                .into_iter()
                .any(|s| {
                    ctx.syms[s].kind == Kind::Var && (ctx.syms[s].flags & flags::SYNTHETIC) == 0
                })
        } else {
            false
        };
        if has_conflict {
            let cname = crate::comp::check::sym_display_name(ctx, class_sym);
            let sname = ctx.names.as_str(fname).to_owned();
            ctx.log.error(
                pos,
                "compiler.err.cannot.generate.class",
                vec![cname.clone(), sname.clone()],
                format!(
                    "error while generating class {cname}: the symbol {sname} conflicts with a compiler-synthesized symbol in {cname}"
                ),
            );
        }
        if let SymKind::Class(ref cdata) = ctx.syms[class_sym].detail
            && let Some(sc) = cdata.members_field
        {
            ctx.scopes.enter(sc, fname, fsym);
        }
    }

    fn check_user_field_synthetic_conflict(
        &self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        csym: SymId,
        vsym: SymId,
    ) {
        let fname = ctx.syms[vsym].name;
        let vty_erased = types::erasure(ctx, ctx.syms[vsym].ty);
        let mut cur_opt = Some(csym);
        for _ in 0..32 {
            let Some(cur) = cur_opt else { break };
            let is_same_class = cur == csym;
            let scope_conflict = if is_same_class
                && let SymKind::Class(ref cdata) = ctx.syms[cur].detail
                && let Some(sc) = cdata.members_field
            {
                ctx.scopes
                    .get_symbols_by_name(sc, fname)
                    .into_iter()
                    .any(|s| {
                        s != vsym
                            && ctx.syms[s].kind == Kind::Var
                            && (ctx.syms[s].flags & flags::SYNTHETIC) != 0
                    })
            } else {
                false
            };
            let cap_conflict = self.class_captures.get(&cur).is_some_and(|cap| {
                let this_conflict = cap.this_field.is_some_and(|tf| {
                    if ctx.syms[tf].name != fname {
                        return false;
                    }
                    if is_same_class {
                        return true;
                    }
                    if !self.used_this_fields.contains(&tf) {
                        return false;
                    }
                    let tf_erased = types::erasure(ctx, ctx.syms[tf].ty);
                    types::is_same_type(ctx, vty_erased, tf_erased)
                });
                let val_conflict = is_same_class
                    && cap
                        .captured_fields
                        .iter()
                        .any(|&(_, vf)| ctx.syms[vf].name == fname);
                this_conflict || val_conflict
            });
            if scope_conflict || cap_conflict {
                let cname = crate::comp::check::sym_display_name(ctx, csym);
                let sname = ctx.names.as_str(fname).to_owned();
                ctx.log.error(
                    pos,
                    "compiler.err.cannot.generate.class",
                    vec![cname.clone(), sname.clone()],
                    format!(
                        "error while generating class {cname}: the symbol {sname} conflicts with a compiler-synthesized symbol in {cname}"
                    ),
                );
                return;
            }
            let sup = types::supertype(ctx, ctx.syms[cur].ty);
            cur_opt = if ctx.types[sup].tag == TypeTag::Class {
                ctx.types[sup].tsym
            } else {
                None
            };
        }
    }

    /// Build expression walking `this` -> `this.this$0` -> `this.this$0.this$0`... to reach `target_class`.
    fn make_outer_this(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        target_class: SymId,
    ) -> TreeId {
        self.make_outer_this_inner(ctx, pos, target_class, false)
    }

    /// Build expression walking `this` -> `this.this$0`... to reach exact enclosing `target_class`
    /// (`Lower.makeThis`, JLS §15.8.4 — qualified `Outer.this` never stops at a subclass).
    fn make_outer_this_exact(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        target_class: SymId,
    ) -> TreeId {
        self.make_outer_this_inner(ctx, pos, target_class, true)
    }

    fn make_outer_this_inner(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        target_class: SymId,
        exact_match: bool,
    ) -> TreeId {
        let Some(cur_state) = self.class_stack.last() else {
            return Self::make_this(ctx, pos, target_class);
        };
        let mut cur_cls = cur_state.class_sym;
        let ctor_param = cur_state.ctor_this_param;
        let mut expr = Self::make_this(ctx, pos, cur_cls);
        let mut first_hop = true;
        for _ in 0..32 {
            if cur_cls == target_class
                || (!exact_match && types::is_subclass(ctx, cur_cls, target_class))
            {
                return expr;
            }
            let cap = self
                .class_stack
                .iter()
                .rev()
                .find(|s| s.class_sym == cur_cls)
                .map(|s| s.capture.clone())
                .or_else(|| self.class_captures.get(&cur_cls).cloned());
            let Some(c) = cap else { break };
            let Some(this_field) = c.this_field else {
                break;
            };
            let Some(next_cls) = c.encl_class else { break };
            if first_hop && let Some(psym) = ctor_param {
                // Inside a constructor, access the `this$0` parameter directly without
                // forcing the class to emit a `this$0` field (`Lower.outerThisStack`).
                expr = Self::make_ident(ctx, pos, psym);
            } else {
                self.used_this_fields.insert(this_field);
                let fty = types::erasure(ctx, ctx.syms[this_field].ty);
                expr = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(fty),
                    kind: TreeKind::Select {
                        selected: expr,
                        name: ctx.syms[this_field].name,
                        sym: Some(this_field),
                    },
                });
            }
            first_hop = false;
            cur_cls = next_cls;
        }
        expr
    }

    /// Build outer `this` expression for an unqualified `super(...)` constructor call,
    /// never selecting `this` on the first hop (`Lower.makeOwnerThisN(..., false)`).
    fn make_outer_this_for_super(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        target_class: SymId,
        exact_match: bool,
    ) -> TreeId {
        let Some(cur_state) = self.class_stack.last() else {
            return Self::make_this(ctx, pos, target_class);
        };
        let mut cur_cls = cur_state.class_sym;
        let ctor_param = cur_state.ctor_this_param;
        let mut expr = Self::make_this(ctx, pos, cur_cls);
        let mut first_hop = true;
        for _ in 0..32 {
            if !first_hop
                && (cur_cls == target_class
                    || (!exact_match && types::is_subclass(ctx, cur_cls, target_class)))
            {
                return expr;
            }
            let cap = self
                .class_stack
                .iter()
                .rev()
                .find(|s| s.class_sym == cur_cls)
                .map(|s| s.capture.clone())
                .or_else(|| self.class_captures.get(&cur_cls).cloned());
            let Some(c) = cap else { break };
            let Some(this_field) = c.this_field else {
                break;
            };
            let Some(next_cls) = c.encl_class else { break };
            if first_hop && let Some(psym) = ctor_param {
                expr = Self::make_ident(ctx, pos, psym);
            } else {
                self.used_this_fields.insert(this_field);
                let fty = types::erasure(ctx, ctx.syms[this_field].ty);
                expr = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(fty),
                    kind: TreeKind::Select {
                        selected: expr,
                        name: ctx.syms[this_field].name,
                        sym: Some(this_field),
                    },
                });
            }
            first_hop = false;
            cur_cls = next_cls;
        }
        expr
    }

    // ========================================================================
    // `access$NNN` bridge synthesis (`Lower.accessSymbol` / `Lower.accessDef`)
    // ========================================================================

    fn package_of(ctx: &CompilerContext<'_>, sym: SymId) -> Option<SymId> {
        let mut cur = Some(sym);
        while let Some(s) = cur {
            if ctx.syms[s].kind == Kind::Pck {
                return Some(s);
            }
            cur = ctx.syms[s].owner;
        }
        None
    }

    fn access_code_for_assign_op(ctx: &CompilerContext<'_>, op_sym: SymId) -> Option<i32> {
        use crate::jvm::bytecodes as bc;
        match ctx.syms[op_sym].detail {
            SymKind::Operator { opcode } => {
                if opcode >= i32::from(bc::IADD) && opcode <= i32::from(bc::LXOR) {
                    Some((opcode - i32::from(bc::IADD)) * 2 + 12)
                } else if opcode == bc::STRING_ADD {
                    Some(84)
                } else if (bc::ISHLL..=bc::LUSHRL).contains(&opcode) {
                    Some(
                        (opcode - bc::ISHLL + i32::from(bc::LXOR) + 2 - i32::from(bc::IADD)) * 2
                            + 12,
                    )
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn binary_access_rhs_and_op(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        acode_even: i32,
    ) -> Option<(AssignOp, TypeId, SymId)> {
        use crate::jvm::bytecodes as bc;
        let int_t = ctx.symtab.int_type;
        let long_t = ctx.symtab.long_type;
        let float_t = ctx.symtab.float_type;
        let double_t = ctx.symtab.double_type;
        let str_t = ctx.symtab.string_type;
        let obj_t = ctx.symtab.object_type;

        if acode_even == 84 {
            let op_sym = operators::resolve_binary(ctx, pos, BinaryOp::Plus, str_t, obj_t);
            return Some((AssignOp::PlusAsg, obj_t, op_sym));
        }
        if (86..=96).contains(&acode_even) {
            let (asg, bop, lhs_t) = match acode_even {
                86 => (AssignOp::SlAsg, BinaryOp::Sl, int_t),
                88 => (AssignOp::SlAsg, BinaryOp::Sl, long_t),
                90 => (AssignOp::SrAsg, BinaryOp::Sr, int_t),
                92 => (AssignOp::SrAsg, BinaryOp::Sr, long_t),
                94 => (AssignOp::UsrAsg, BinaryOp::Usr, int_t),
                96 => (AssignOp::UsrAsg, BinaryOp::Usr, long_t),
                _ => return None,
            };
            let op_sym = operators::resolve_binary(ctx, pos, bop, lhs_t, long_t);
            return Some((asg, long_t, op_sym));
        }
        if !(12..=82).contains(&acode_even) || acode_even % 2 != 0 {
            return None;
        }
        let opcode = ((acode_even - 12) / 2 + i32::from(bc::IADD)) as u8;
        let (asg, bop, lhs_t, rhs_t) = match opcode {
            bc::IADD => (AssignOp::PlusAsg, BinaryOp::Plus, int_t, int_t),
            bc::LADD => (AssignOp::PlusAsg, BinaryOp::Plus, long_t, long_t),
            bc::FADD => (AssignOp::PlusAsg, BinaryOp::Plus, float_t, float_t),
            bc::DADD => (AssignOp::PlusAsg, BinaryOp::Plus, double_t, double_t),
            bc::ISUB => (AssignOp::MinusAsg, BinaryOp::Minus, int_t, int_t),
            bc::LSUB => (AssignOp::MinusAsg, BinaryOp::Minus, long_t, long_t),
            bc::FSUB => (AssignOp::MinusAsg, BinaryOp::Minus, float_t, float_t),
            bc::DSUB => (AssignOp::MinusAsg, BinaryOp::Minus, double_t, double_t),
            bc::IMUL => (AssignOp::MulAsg, BinaryOp::Mul, int_t, int_t),
            bc::LMUL => (AssignOp::MulAsg, BinaryOp::Mul, long_t, long_t),
            bc::FMUL => (AssignOp::MulAsg, BinaryOp::Mul, float_t, float_t),
            bc::DMUL => (AssignOp::MulAsg, BinaryOp::Mul, double_t, double_t),
            bc::IDIV => (AssignOp::DivAsg, BinaryOp::Div, int_t, int_t),
            bc::LDIV => (AssignOp::DivAsg, BinaryOp::Div, long_t, long_t),
            bc::FDIV => (AssignOp::DivAsg, BinaryOp::Div, float_t, float_t),
            bc::DDIV => (AssignOp::DivAsg, BinaryOp::Div, double_t, double_t),
            bc::IMOD => (AssignOp::ModAsg, BinaryOp::Mod, int_t, int_t),
            bc::LMOD => (AssignOp::ModAsg, BinaryOp::Mod, long_t, long_t),
            bc::FMOD => (AssignOp::ModAsg, BinaryOp::Mod, float_t, float_t),
            bc::DMOD => (AssignOp::ModAsg, BinaryOp::Mod, double_t, double_t),
            bc::ISHL => (AssignOp::SlAsg, BinaryOp::Sl, int_t, int_t),
            bc::LSHL => (AssignOp::SlAsg, BinaryOp::Sl, long_t, int_t),
            bc::ISHR => (AssignOp::SrAsg, BinaryOp::Sr, int_t, int_t),
            bc::LSHR => (AssignOp::SrAsg, BinaryOp::Sr, long_t, int_t),
            bc::IUSHR => (AssignOp::UsrAsg, BinaryOp::Usr, int_t, int_t),
            bc::LUSHR => (AssignOp::UsrAsg, BinaryOp::Usr, long_t, int_t),
            bc::IAND => (AssignOp::BitAndAsg, BinaryOp::BitAnd, int_t, int_t),
            bc::LAND => (AssignOp::BitAndAsg, BinaryOp::BitAnd, long_t, long_t),
            bc::IOR => (AssignOp::BitOrAsg, BinaryOp::BitOr, int_t, int_t),
            bc::LOR => (AssignOp::BitOrAsg, BinaryOp::BitOr, long_t, long_t),
            bc::IXOR => (AssignOp::BitXorAsg, BinaryOp::BitXor, int_t, int_t),
            bc::LXOR => (AssignOp::BitXorAsg, BinaryOp::BitXor, long_t, long_t),
            _ => return None,
        };
        let op_sym = operators::resolve_binary(ctx, pos, bop, lhs_t, rhs_t);
        Some((asg, rhs_t, op_sym))
    }

    fn needs_protected_access(
        &self,
        ctx: &mut CompilerContext<'_>,
        sym: SymId,
        expr: TreeId,
    ) -> bool {
        if (ctx.syms[sym].flags & flags::PROTECTED) == 0 {
            return false;
        }
        let Some(sym_owner) = ctx.syms[sym].owner else {
            return false;
        };
        let cur_cls = self.current_class_sym(ctx);
        if ctx.syms[sym_owner].owner == ctx.syms[cur_cls].owner {
            return false;
        }
        if Self::package_of(ctx, sym) == Self::package_of(ctx, cur_cls) {
            return false;
        }
        if !types::is_subclass(ctx, cur_cls, sym_owner) {
            return true;
        }
        if ctx.syms[sym].is_static() {
            return false;
        }
        let TreeKind::Select { selected, .. } = ctx.trees[expr].kind else {
            return false;
        };
        let sel_name = match ctx.trees[selected].kind {
            TreeKind::Ident { name, .. } | TreeKind::Select { name, .. } => Some(name),
            _ => None,
        };
        if sel_name == Some(ctx.names._super) {
            return false;
        }
        let Some(sel_ty) = ctx.trees[selected].ty else {
            return false;
        };
        let Some(sel_cls) = ctx.types[sel_ty].tsym else {
            return false;
        };
        !types::is_subclass(ctx, sel_cls, cur_cls)
    }

    fn access_class_for_protected(
        &self,
        ctx: &mut CompilerContext<'_>,
        sym: SymId,
        expr: TreeId,
    ) -> Option<SymId> {
        let sym_owner = ctx.syms[sym].owner?;
        let mut c = self.current_class_sym(ctx);
        if !ctx.syms[sym].is_static()
            && let TreeKind::Select { selected, .. } = ctx.trees[expr].kind
            && let Some(sel_ty) = ctx.trees[selected].ty
            && let Some(qual_cls) = ctx.types[sel_ty].tsym
        {
            while !types::is_subclass(ctx, qual_cls, c) {
                c = Self::enclosing_class_of(ctx, c)?;
            }
            return Some(c);
        }
        while !types::is_subclass(ctx, c, sym_owner) {
            c = Self::enclosing_class_of(ctx, c)?;
        }
        Some(c)
    }

    fn enclosing_class_of(ctx: &CompilerContext<'_>, sym: SymId) -> Option<SymId> {
        let mut cur = ctx.syms[sym].owner;
        while let Some(s) = cur {
            if matches!(ctx.syms[s].detail, SymKind::Class(_)) {
                return Some(s);
            }
            cur = ctx.syms[s].owner;
        }
        None
    }

    /// Detect if `expr` (an `Ident` or `Select`, possibly parenthesized) requires an `access$NNN`
    /// bridge method (`Outer.super.<member>` or cross-package `protected` member).
    /// Returns `(acc_owner, target_sym, ref_super, base_opt)`.
    fn check_member_access(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        expr: TreeId,
        acode_even: i32,
    ) -> Option<(SymId, SymId, bool, Option<TreeId>)> {
        let inner = tree_info::skip_parens(&ctx.trees, expr);
        let pos = ctx.trees[inner].pos;
        match ctx.trees[inner].kind {
            TreeKind::Select {
                selected,
                sym: Some(target_sym),
                ..
            } => {
                if !matches!(ctx.syms[target_sym].kind, Kind::Var | Kind::Mth) {
                    return None;
                }
                let target_owner = ctx.syms[target_sym].owner?;
                if !matches!(ctx.syms[target_owner].detail, SymKind::Class(_)) {
                    return None;
                }
                if acode_even == 0
                    && ctx.syms[target_sym].kind == Kind::Var
                    && let SymKind::Var(ref vd) = ctx.syms[target_sym].detail
                    && vd.const_value.is_some()
                {
                    return None;
                }
                // Qualified `Outer.super.<member>`
                if let TreeKind::Select {
                    selected: qual_cls,
                    name: sup_name,
                    ..
                } = ctx.trees[selected].kind
                    && sup_name == ctx.names._super
                    && let Some(outer_cls) = tree_info::symbol(&ctx.trees, qual_cls)
                    && self.class_stack.iter().any(|s| s.class_sym == outer_cls)
                {
                    let base = self.make_outer_this(ctx, pos, outer_cls);
                    return Some((outer_cls, target_sym, true, Some(base)));
                }
                // Cross-package `protected` member via `Select`
                if self.needs_protected_access(ctx, target_sym, inner) {
                    let acc_owner = self.access_class_for_protected(ctx, target_sym, inner)?;
                    if self.class_stack.iter().any(|s| s.class_sym == acc_owner) {
                        let base = self.translate(ctx, selected, None);
                        return Some((acc_owner, target_sym, false, Some(base)));
                    }
                }
                None
            }
            TreeKind::Ident {
                sym: Some(target_sym),
                ..
            } => {
                if !matches!(ctx.syms[target_sym].kind, Kind::Var | Kind::Mth) {
                    return None;
                }
                let target_owner = ctx.syms[target_sym].owner?;
                if !matches!(ctx.syms[target_owner].detail, SymKind::Class(_)) {
                    return None;
                }
                if acode_even == 0
                    && ctx.syms[target_sym].kind == Kind::Var
                    && let SymKind::Var(ref vd) = ctx.syms[target_sym].detail
                    && vd.const_value.is_some()
                {
                    return None;
                }
                if self.needs_protected_access(ctx, target_sym, inner) {
                    let acc_owner = self.access_class_for_protected(ctx, target_sym, inner)?;
                    if self.class_stack.iter().any(|s| s.class_sym == acc_owner) {
                        return Some((acc_owner, target_sym, false, None));
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn make_access_method(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        acc_owner: SymId,
        target_sym: SymId,
        acode_even: i32,
        ref_super: bool,
    ) -> Option<SymId> {
        let acode = acode_even + if ref_super { 1 } else { 0 };
        let same_owner = ctx.syms[target_sym].owner == Some(acc_owner);
        if same_owner
            && let Some(&existing) = self.access_cache.get(&(target_sym, acc_owner, acode))
        {
            return Some(existing);
        }

        let mpos = self
            .class_stack
            .iter()
            .rev()
            .find(|s| s.class_sym == acc_owner)?
            .access_pos;

        let anum = self.access_counter;
        self.access_counter += 1;
        let aname = ctx.names.from_str(&format!("access${anum}{acode:02}"));

        let target_erased = types::erasure(ctx, ctx.syms[target_sym].ty);
        let is_static = ctx.syms[target_sym].is_static();
        let owner_ty = types::erasure(ctx, ctx.syms[acc_owner].ty);

        let mut arg_types: Vec<TypeId> = Vec::new();
        let mut thrown: Vec<TypeId> = Vec::new();
        let mut assign_op_info: Option<(AssignOp, SymId)> = None;
        let ret_ty: TypeId;

        match ctx.syms[target_sym].kind {
            Kind::Var => {
                if acode_even >= 12 {
                    let (asg_op, rhs_ty, op_sym) =
                        Self::binary_access_rhs_and_op(ctx, mpos, acode_even)?;
                    arg_types.push(rhs_ty);
                    assign_op_info = Some((asg_op, op_sym));
                } else if acode_even == 2 {
                    arg_types.push(target_erased);
                }
                ret_ty = target_erased;
            }
            Kind::Mth => {
                arg_types.extend_from_slice(&types::param_types(ctx, target_erased));
                ret_ty = types::return_type(ctx, target_erased);
                thrown = types::thrown_types(ctx, ctx.syms[target_sym].ty);
            }
            _ => return None,
        }

        if !is_static {
            arg_types.insert(0, owner_ty);
        }

        let mtype = ctx.types.alloc_method(
            arg_types.clone(),
            ret_ty,
            thrown.clone(),
            ctx.symtab.method_class,
        );
        let mflags = flags::STATIC
            | flags::SYNTHETIC
            | if ctx.syms[acc_owner].is_interface() {
                flags::PUBLIC
            } else {
                0
            };
        let msym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: mflags,
            name: aname,
            owner: Some(acc_owner),
            ty: mtype,
            erasure_field: Some(mtype),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });

        let mut param_syms = Vec::with_capacity(arg_types.len());
        let mut param_trees = Vec::with_capacity(arg_types.len());
        for (i, &aty) in arg_types.iter().enumerate() {
            let pname = ctx.names.from_str(&format!("x{i}"));
            let psym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::PARAMETER,
                name: pname,
                owner: Some(msym),
                ty: aty,
                erasure_field: Some(aty),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos: mpos,
                    is_param: true,
                    ..Default::default()
                }),
            });
            param_syms.push(psym);
            param_trees.push(Self::make_var_decl(ctx, mpos, psym, None));
        }
        if let SymKind::Method(ref mut m) = ctx.syms[msym].detail {
            m.params = param_syms.clone();
        }

        let (ref_tree, extra_arg_idents): (TreeId, Vec<TreeId>) = if is_static {
            let site_ty = if acode % 2 != 0 {
                let raw_super = types::supertype(ctx, ctx.syms[acc_owner].ty);
                types::erasure(ctx, raw_super)
            } else {
                owner_ty
            };
            let site_tree = Self::make_type_tree(ctx, mpos, site_ty);
            let ref_sel = ctx.trees.alloc(TreeNode {
                pos: mpos,
                end_pos: mpos,
                ty: Some(target_erased),
                kind: TreeKind::Select {
                    selected: site_tree,
                    name: ctx.syms[target_sym].name,
                    sym: Some(target_sym),
                },
            });
            let rest = param_syms
                .iter()
                .map(|&p| Self::make_ident(ctx, mpos, p))
                .collect();
            (ref_sel, rest)
        } else {
            let site = Self::make_ident(ctx, mpos, param_syms[0]);
            if acode % 2 != 0 {
                let raw_super = types::supertype(ctx, ctx.syms[acc_owner].ty);
                let super_ty = types::erasure(ctx, raw_super);
                ctx.trees[site].ty = Some(super_ty);
            }
            let ref_sel = ctx.trees.alloc(TreeNode {
                pos: mpos,
                end_pos: mpos,
                ty: Some(target_erased),
                kind: TreeKind::Select {
                    selected: site,
                    name: ctx.syms[target_sym].name,
                    sym: Some(target_sym),
                },
            });
            let rest = param_syms[1..]
                .iter()
                .map(|&p| Self::make_ident(ctx, mpos, p))
                .collect();
            (ref_sel, rest)
        };

        let stat = if ctx.syms[target_sym].kind == Kind::Var {
            let expr = match acode_even {
                0 => ref_tree,
                2 => ctx.trees.alloc(TreeNode {
                    pos: mpos,
                    end_pos: mpos,
                    ty: Some(ret_ty),
                    kind: TreeKind::Assign {
                        lhs: ref_tree,
                        rhs: extra_arg_idents[0],
                    },
                }),
                4 | 6 | 8 | 10 => {
                    let uop = match acode_even {
                        4 => UnaryOp::PreInc,
                        6 => UnaryOp::PreDec,
                        8 => UnaryOp::PostInc,
                        _ => UnaryOp::PostDec,
                    };
                    let u = Self::make_unary(ctx, mpos, uop, ref_tree);
                    ctx.trees[u].ty = Some(ret_ty);
                    u
                }
                _ => {
                    let (asg_op, op_sym) = assign_op_info?;
                    ctx.trees.alloc(TreeNode {
                        pos: mpos,
                        end_pos: mpos,
                        ty: Some(ret_ty),
                        kind: TreeKind::AssignOp {
                            op: asg_op,
                            lhs: ref_tree,
                            rhs: extra_arg_idents[0],
                            operator: Some(op_sym),
                        },
                    })
                }
            };
            ctx.trees
                .alloc(TreeNode::new(mpos, TreeKind::Return { expr: Some(expr) }))
        } else {
            let call = ctx.trees.alloc(TreeNode {
                pos: mpos,
                end_pos: mpos,
                ty: Some(ret_ty),
                kind: TreeKind::Apply {
                    typeargs: Vec::new(),
                    meth: ref_tree,
                    args: extra_arg_idents,
                    varargs_element: None,
                    poly_kind: PolyKind::Standalone,
                },
            });
            if ctx.types[ret_ty].tag == TypeTag::Void {
                ctx.trees
                    .alloc(TreeNode::new(mpos, TreeKind::Exec { expr: call }))
            } else {
                ctx.trees
                    .alloc(TreeNode::new(mpos, TreeKind::Return { expr: Some(call) }))
            }
        };

        let body = ctx.trees.alloc(TreeNode {
            pos: mpos,
            end_pos: mpos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![stat],
                endpos: mpos,
            },
        });
        let mmods = ctx.trees.alloc(TreeNode::new(
            mpos,
            TreeKind::Modifiers {
                flags: mflags,
                annotations: Vec::new(),
            },
        ));
        let restype = Self::make_type_tree(ctx, mpos, ret_ty);
        let thrown_trees: Vec<TreeId> = thrown
            .iter()
            .map(|&t| Self::make_type_tree(ctx, mpos, t))
            .collect();
        let mdecl = ctx.trees.alloc(TreeNode {
            pos: mpos,
            end_pos: mpos,
            ty: Some(mtype),
            kind: TreeKind::MethodDecl {
                mods: mmods,
                name: aname,
                restype: Some(restype),
                typarams: Vec::new(),
                recvparam: None,
                params: param_trees,
                thrown: thrown_trees,
                body: Some(body),
                default_value: None,
                sym: Some(msym),
            },
        });
        if let SymKind::Class(ref cdata) = ctx.syms[acc_owner].detail
            && let Some(sc) = cdata.members_field
        {
            ctx.scopes.enter(sc, aname, msym);
        }
        let state = self
            .class_stack
            .iter_mut()
            .rev()
            .find(|s| s.class_sym == acc_owner)?;
        state.has_access_methods = true;
        // Prepend each `accessDef` to `cdef.defs` (matching `Lower.makeAccessible` `prepend`),
        // so `Gen` visits accessors in reverse allocation order while `ClassWriter` emits methods
        // in `members_field` (ascending allocation) order.
        state.prepended_defs.insert(0, mdecl);
        if same_owner {
            self.access_cache
                .insert((target_sym, acc_owner, acode), msym);
        }
        Some(msym)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "matches javac Lower access method call builder"
    )]
    fn build_access_call(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        acc_owner: SymId,
        target_sym: SymId,
        mut base: Option<TreeId>,
        accessor: SymId,
        extra_args: Vec<TreeId>,
    ) -> TreeId {
        let mut call_args = Vec::with_capacity(extra_args.len() + 1);
        if !ctx.syms[target_sym].is_static() {
            let b = base
                .take()
                .unwrap_or_else(|| self.make_outer_this(ctx, pos, acc_owner));
            call_args.push(b);
        }
        call_args.extend(extra_args);
        let receiver = base.unwrap_or_else(|| {
            let owner_ty = types::erasure(ctx, ctx.syms[acc_owner].ty);
            Self::make_type_tree(ctx, pos, owner_ty)
        });
        Self::make_call(ctx, pos, receiver, accessor, call_args)
    }

    // ========================================================================
    // Enum synthesis (`$VALUES`, `$values()`, `values()`, `valueOf`, ctors)
    // ========================================================================

    fn synthetic_enum_name(ctx: &mut CompilerContext<'_>, csym: SymId, base: &str) -> NameId {
        let mut s = format!("${base}");
        loop {
            let candidate = ctx.names.from_str(&s);
            let clash = if let SymKind::Class(ref cdata) = ctx.syms[csym].detail
                && let Some(sc) = cdata.members_field
            {
                !ctx.scopes.get_symbols_by_name(sc, candidate).is_empty()
            } else {
                false
            };
            if !clash {
                return candidate;
            }
            s.push('$');
        }
    }

    fn synthesize_enum_members(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        csym: SymId,
        defs: &mut Vec<TreeId>,
    ) {
        let enum_ty = types::erasure(ctx, ctx.syms[csym].ty);
        let arr_ty = types::make_array_type(ctx, enum_ty);

        // Partition `defs` into enum constant declarations and other declarations (`Lower.visitEnumDef`),
        // injecting `(name, ordinal)` into each constant's `NewClass` initializer.
        let mut const_syms: Vec<SymId> = Vec::new();
        let mut enum_defs: Vec<TreeId> = Vec::new();
        let mut other_defs: Vec<TreeId> = Vec::new();
        for &def in defs.iter() {
            if let TreeKind::VarDecl {
                init,
                sym: Some(vsym),
                ..
            } = ctx.trees[def].kind
                && (ctx.syms[vsym].flags & flags::ENUM) != 0
            {
                let ordinal = const_syms.len() as i32;
                const_syms.push(vsym);
                if let Some(init_expr) = init
                    && matches!(ctx.trees[init_expr].kind, TreeKind::NewClass { .. })
                {
                    let dpos = ctx.trees[def].pos;
                    let cname = ctx.names.as_str(ctx.syms[vsym].name).to_owned();
                    let name_lit = Self::make_string_lit(ctx, dpos, cname);
                    let ord_lit = Self::make_int_lit(ctx, dpos, ordinal);
                    if let TreeKind::NewClass {
                        args: ref mut nc_args,
                        ..
                    } = ctx.trees[init_expr].kind
                    {
                        nc_args.insert(0, ord_lit);
                        nc_args.insert(0, name_lit);
                    }
                }
                enum_defs.push(def);
            } else {
                other_defs.push(def);
            }
        }

        // 1. Synthesize `private static final E[] $VALUES` and `private static E[] $values()`
        //    with clash-free names matching `Lower.visitEnumDef`.
        let values_field_name = Self::synthetic_enum_name(ctx, csym, "VALUES");
        let values_field_flags = flags::PRIVATE | flags::STATIC | flags::FINAL | flags::SYNTHETIC;
        let values_field_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: values_field_flags,
            name: values_field_name,
            owner: Some(csym),
            ty: arr_ty,
            erasure_field: Some(arr_ty),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                pos,
                ..Default::default()
            }),
        });

        let values_helper_name = Self::synthetic_enum_name(ctx, csym, "values");
        let values_helper_mtype =
            ctx.types
                .alloc_method(Vec::new(), arr_ty, Vec::new(), ctx.symtab.method_class);
        let values_helper_flags = flags::PRIVATE | flags::STATIC | flags::SYNTHETIC;
        let values_helper_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: values_helper_flags,
            name: values_helper_name,
            owner: Some(csym),
            ty: values_helper_mtype,
            erasure_field: Some(values_helper_mtype),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });
        if let SymKind::Class(ref cdata) = ctx.syms[csym].detail
            && let Some(sc) = cdata.members_field
        {
            ctx.scopes.enter(sc, values_helper_name, values_helper_sym);
            ctx.scopes.enter(sc, values_field_name, values_field_sym);
        }
        let elem_trees: Vec<TreeId> = const_syms
            .iter()
            .map(|&s| Self::make_ident(ctx, pos, s))
            .collect();
        let elem_type_tree = Self::make_type_tree(ctx, pos, enum_ty);
        let new_arr = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(arr_ty),
            kind: TreeKind::NewArray {
                elemtype: Some(elem_type_tree),
                dims: Vec::new(),
                annotations: Vec::new(),
                dim_annotations: Vec::new(),
                elems: Some(elem_trees),
            },
        });
        let ret_arr = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Return {
                expr: Some(new_arr),
            },
        ));
        let vh_body = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![ret_arr],
                endpos: pos,
            },
        });
        let vh_mods = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Modifiers {
                flags: values_helper_flags,
                annotations: Vec::new(),
            },
        ));
        let vh_ret = Self::make_type_tree(ctx, pos, arr_ty);
        let vh_decl = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(values_helper_mtype),
            kind: TreeKind::MethodDecl {
                mods: vh_mods,
                name: values_helper_name,
                restype: Some(vh_ret),
                typarams: Vec::new(),
                recvparam: None,
                params: Vec::new(),
                thrown: Vec::new(),
                body: Some(vh_body),
                default_value: None,
                sym: Some(values_helper_sym),
            },
        });

        let enum_type_tree = Self::make_type_tree(ctx, pos, enum_ty);
        let vh_call = Self::make_call(ctx, pos, enum_type_tree, values_helper_sym, Vec::new());
        let values_field_decl = Self::make_var_decl(ctx, pos, values_field_sym, Some(vh_call));

        // Append `$values()` and `$VALUES` right after enum constants (before static initializers).
        enum_defs.push(vh_decl);
        enum_defs.push(values_field_decl);

        // 2. Ensure `values()` and `valueOf(String)` have bodies (and appear right after `$VALUES`).
        let mut has_values_body = false;
        let mut has_value_of_body = false;
        let mut values_decl: Option<TreeId> = None;
        let mut value_of_decl: Option<TreeId> = None;
        let mut filtered_other: Vec<TreeId> = Vec::with_capacity(other_defs.len());
        for def in other_defs {
            if let TreeKind::MethodDecl {
                name,
                params,
                body,
                sym: Some(_msym),
                ..
            } = ctx.trees[def].kind.clone()
            {
                if name == ctx.names.values && params.is_empty() {
                    has_values_body = true;
                    if body.is_none() {
                        let f_id = Self::make_ident(ctx, pos, values_field_sym);
                        let clone_call = Self::make_call(
                            ctx,
                            pos,
                            f_id,
                            ctx.symtab.array_clone_method,
                            Vec::new(),
                        );
                        let cast_call = Self::make_cast(ctx, pos, clone_call, arr_ty);
                        let ret = ctx.trees.alloc(TreeNode::new(
                            pos,
                            TreeKind::Return {
                                expr: Some(cast_call),
                            },
                        ));
                        let blk = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: None,
                            kind: TreeKind::Block {
                                flags: 0,
                                stats: vec![ret],
                                endpos: pos,
                            },
                        });
                        if let TreeKind::MethodDecl {
                            body: ref mut bd, ..
                        } = ctx.trees[def].kind
                        {
                            *bd = Some(blk);
                        }
                    }
                    values_decl = Some(def);
                    continue;
                } else if name == ctx.names.value_of
                    && params.len() == 1
                    && let TreeKind::VarDecl {
                        sym: Some(psym), ..
                    } = ctx.trees[params[0]].kind
                    && {
                        let pty = types::erasure(ctx, ctx.syms[psym].ty);
                        types::is_same_type(ctx, pty, ctx.symtab.string_type)
                    }
                {
                    has_value_of_body = true;
                    if body.is_none() {
                        let blk = Self::make_enum_value_of_body(ctx, pos, enum_ty, psym);
                        if let TreeKind::MethodDecl {
                            body: ref mut bd, ..
                        } = ctx.trees[def].kind
                        {
                            *bd = Some(blk);
                        }
                    }
                    value_of_decl = Some(def);
                    continue;
                }
            }
            filtered_other.push(def);
        }

        // If `MemberEnter` added `values()` / `valueOf(String)` only to scope (not AST), synthesize their `MethodDecl`s.
        if !has_values_body
            && let SymKind::Class(ref cdata) = ctx.syms[csym].detail
            && let Some(sc) = cdata.members_field
            && let Some(vsym) = ctx
                .scopes
                .get_symbols_by_name(sc, ctx.names.values)
                .into_iter()
                .find(|&s| {
                    ctx.syms[s].kind == Kind::Mth
                        && types::param_types(ctx, ctx.syms[s].ty).is_empty()
                })
        {
            let f_id = Self::make_ident(ctx, pos, values_field_sym);
            let clone_call =
                Self::make_call(ctx, pos, f_id, ctx.symtab.array_clone_method, Vec::new());
            let cast_call = Self::make_cast(ctx, pos, clone_call, arr_ty);
            let ret = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Return {
                    expr: Some(cast_call),
                },
            ));
            let blk = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: vec![ret],
                    endpos: pos,
                },
            });
            let mods = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Modifiers {
                    flags: ctx.syms[vsym].flags,
                    annotations: Vec::new(),
                },
            ));
            let restype = Self::make_type_tree(ctx, pos, arr_ty);
            let md = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ctx.syms[vsym].ty),
                kind: TreeKind::MethodDecl {
                    mods,
                    name: ctx.names.values,
                    restype: Some(restype),
                    typarams: Vec::new(),
                    recvparam: None,
                    params: Vec::new(),
                    thrown: Vec::new(),
                    body: Some(blk),
                    default_value: None,
                    sym: Some(vsym),
                },
            });
            values_decl = Some(md);
        }

        if !has_value_of_body
            && let SymKind::Class(ref cdata) = ctx.syms[csym].detail
            && let Some(sc) = cdata.members_field
            && let Some(vosym) = ctx
                .scopes
                .get_symbols_by_name(sc, ctx.names.value_of)
                .into_iter()
                .find(|&s| {
                    if ctx.syms[s].kind != Kind::Mth {
                        return false;
                    }
                    let pts = types::param_types(ctx, ctx.syms[s].ty);
                    if pts.len() != 1 {
                        return false;
                    }
                    let pty = types::erasure(ctx, pts[0]);
                    types::is_same_type(ctx, pty, ctx.symtab.string_type)
                })
        {
            let pname = ctx.names._name;
            let psym = match &ctx.syms[vosym].detail {
                SymKind::Method(m) if !m.params.is_empty() => m.params[0],
                _ => {
                    let p = ctx.syms.alloc(SymData {
                        kind: Kind::Var,
                        flags: flags::PARAMETER | flags::MANDATED,
                        name: pname,
                        owner: Some(vosym),
                        ty: ctx.symtab.string_type,
                        erasure_field: Some(ctx.symtab.string_type),
                        completer: Completer::None,
                        metadata: Default::default(),
                        detail: SymKind::Var(VarSymData {
                            pos,
                            is_param: true,
                            ..Default::default()
                        }),
                    });
                    if let SymKind::Method(ref mut m) = ctx.syms[vosym].detail {
                        m.params = vec![p];
                    }
                    p
                }
            };
            let blk = Self::make_enum_value_of_body(ctx, pos, enum_ty, psym);
            let pdecl = Self::make_var_decl(ctx, pos, psym, None);
            let mods = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Modifiers {
                    flags: ctx.syms[vosym].flags,
                    annotations: Vec::new(),
                },
            ));
            let restype = Self::make_type_tree(ctx, pos, enum_ty);
            let md = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ctx.syms[vosym].ty),
                kind: TreeKind::MethodDecl {
                    mods,
                    name: ctx.names.value_of,
                    restype: Some(restype),
                    typarams: Vec::new(),
                    recvparam: None,
                    params: vec![pdecl],
                    thrown: Vec::new(),
                    body: Some(blk),
                    default_value: None,
                    sym: Some(vosym),
                },
            });
            value_of_decl = Some(md);
        }

        if let Some(vd) = values_decl {
            enum_defs.push(vd);
        }
        if let Some(vod) = value_of_decl {
            enum_defs.push(vod);
        }
        enum_defs.extend(filtered_other);
        *defs = enum_defs;
    }

    fn make_enum_value_of_body(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        enum_ty: TypeId,
        name_param: SymId,
    ) -> TreeId {
        let enum_t = Self::make_type_tree(ctx, pos, enum_ty);
        let enum_cls_lit = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ctx.symtab.class_type),
            kind: TreeKind::Select {
                selected: enum_t,
                name: ctx.names._class,
                sym: None,
            },
        });
        let name_ident = Self::make_ident(ctx, pos, name_param);
        let enum_value_of = Self::lookup_method(
            ctx,
            ctx.symtab.enum_type,
            ctx.names.value_of,
            &[ctx.symtab.class_type, ctx.symtab.string_type],
            ctx.symtab.enum_type,
            true,
        );
        let enum_base_t = Self::make_type_tree(ctx, pos, ctx.symtab.enum_type);
        let call = Self::make_call(
            ctx,
            pos,
            enum_base_t,
            enum_value_of,
            vec![enum_cls_lit, name_ident],
        );
        let cast_call = Self::make_cast(ctx, pos, call, enum_ty);
        let ret = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Return {
                expr: Some(cast_call),
            },
        ));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![ret],
                endpos: pos,
            },
        })
    }

    // ========================================================================
    // Record synthesis (`ObjectMethods.bootstrap`, accessors, canonical ctor)
    // ========================================================================

    fn synthesize_record_members(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        csym: SymId,
        defs: &mut Vec<TreeId>,
    ) {
        let rec_ty = types::erasure(ctx, ctx.syms[csym].ty);
        let components = match &ctx.syms[csym].detail {
            SymKind::Class(c) => c.record_components.clone(),
            _ => Vec::new(),
        };
        let member_scope = match &ctx.syms[csym].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        };

        // Find backing fields corresponding to record components.
        let mut comp_fields: Vec<(SymId, SymId)> = Vec::new();
        for &rc in &components {
            let rc_name = ctx.syms[rc].name;
            let field_sym = member_scope
                .and_then(|sc| {
                    ctx.scopes
                        .get_symbols_by_name(sc, rc_name)
                        .into_iter()
                        .find(|&s| ctx.syms[s].kind == Kind::Var && !ctx.syms[s].is_static())
                })
                .unwrap_or(rc);
            comp_fields.push((rc, field_sym));
        }

        // Filter `RECORD_COMPONENT` declaration annotations on each record component (removing
        // `TYPE_USE`-only annotations that belong solely in `RuntimeVisibleTypeAnnotations`).
        let rc_target = ctx.names.elem_record_component;
        for &(rc, _) in &comp_fields {
            let attrs = ctx.syms[rc].metadata.attributes.clone();
            if !attrs.is_empty() {
                let mut kept = Vec::with_capacity(attrs.len());
                for c in attrs {
                    let applicable = match ctx.types[c.ty].tsym {
                        Some(ann_sym) => {
                            ctx.complete(ann_sym);
                            match crate::comp::check::get_explicit_target_names(ctx, ann_sym) {
                                None => true,
                                Some(targets) => targets.contains(&rc_target),
                            }
                        }
                        None => true,
                    };
                    if applicable {
                        kept.push(c);
                    }
                }
                ctx.syms[rc].metadata.attributes = kept;
            }
        }

        // Synthesize `MethodDecl` trees for `GENERATED_MEMBER` record methods (`toString`,
        // `hashCode`, `equals`, component accessors) that `TypeEnter` entered into `members_field`
        // without adding a `MethodDecl` to `ClassDecl.defs`.
        let mut existing_msyms: HashSet<SymId> = HashSet::new();
        for &def in defs.iter() {
            if let TreeKind::MethodDecl {
                sym: Some(msym), ..
            } = ctx.trees[def].kind
            {
                existing_msyms.insert(msym);
            }
        }
        if let Some(sc) = member_scope {
            let scope_syms = ctx.scopes.local_symbols(sc);
            let mth_target = ctx.names.elem_method;
            for msym in scope_syms {
                if ctx.syms[msym].kind != Kind::Mth
                    || (ctx.syms[msym].flags & flags::GENERATED_MEMBER) == 0
                    || existing_msyms.contains(&msym)
                {
                    continue;
                }
                let mname = ctx.syms[msym].name;
                let mty = ctx.syms[msym].ty;
                let erased_mty = types::erasure(ctx, mty);
                let ret_ty = types::return_type(ctx, erased_mty);
                let mparams = match &ctx.syms[msym].detail {
                    SymKind::Method(m) => m.params.clone(),
                    _ => Vec::new(),
                };
                // Separate `METHOD` vs `TYPE_USE` annotations on generated record accessors.
                if mparams.is_empty()
                    && let Some(&(_, field_sym)) = comp_fields
                        .iter()
                        .find(|&&(rc, _)| ctx.syms[rc].name == mname)
                {
                    let attrs = ctx.syms[msym].metadata.attributes.clone();
                    if !attrs.is_empty() {
                        let mut kept = Vec::with_capacity(attrs.len());
                        for c in attrs {
                            let applicable = match ctx.types[c.ty].tsym {
                                Some(ann_sym) => {
                                    ctx.complete(ann_sym);
                                    match crate::comp::check::get_explicit_target_names(
                                        ctx, ann_sym,
                                    ) {
                                        None => true,
                                        Some(targets) => targets.contains(&mth_target),
                                    }
                                }
                                None => true,
                            };
                            if applicable {
                                kept.push(c);
                            }
                        }
                        ctx.syms[msym].metadata.attributes = kept;
                    }
                    let field_tas = ctx.syms[field_sym].metadata.type_attributes.clone();
                    for mut tc in field_tas {
                        tc.position.target_type = crate::code::TargetType::MethodReturn;
                        let dup = ctx.syms[msym].metadata.type_attributes.iter().any(|e| {
                            e.compound.ty == tc.compound.ty
                                && e.position.pos == tc.position.pos
                                && e.position.target_type == tc.position.target_type
                                && e.position.location == tc.position.location
                        });
                        if !dup {
                            ctx.syms[msym].metadata.type_attributes.push(tc);
                        }
                    }
                }
                let param_decls: Vec<TreeId> = mparams
                    .iter()
                    .map(|&psym| Self::make_var_decl(ctx, pos, psym, None))
                    .collect();
                let mods = ctx.trees.alloc(TreeNode::new(
                    pos,
                    TreeKind::Modifiers {
                        flags: ctx.syms[msym].flags,
                        annotations: Vec::new(),
                    },
                ));
                let restype = Self::make_type_tree(ctx, pos, ret_ty);
                let mdecl = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(mty),
                    kind: TreeKind::MethodDecl {
                        mods,
                        name: mname,
                        restype: Some(restype),
                        typarams: Vec::new(),
                        recvparam: None,
                        params: param_decls,
                        thrown: Vec::new(),
                        body: None,
                        default_value: None,
                        sym: Some(msym),
                    },
                });
                // OpenJDK runs `Lower` before `LambdaToMethod`, so generated record methods
                // (`toString`, `hashCode`, `equals`, accessors) precede `lambda$*` methods.
                if let Some(first_lambda) = defs.iter().position(|&d| {
                    matches!(
                        ctx.trees[d].kind,
                        TreeKind::MethodDecl { sym: Some(s), .. }
                            if (ctx.syms[s].flags & flags::LAMBDA_METHOD) != 0
                    )
                }) {
                    defs.insert(first_lambda, mdecl);
                } else {
                    defs.push(mdecl);
                }
                existing_msyms.insert(msym);
            }
        }

        // Complete implicit accessor bodies, compact constructor assignments, and ObjectMethods bodies.
        for &def in defs.iter() {
            let TreeKind::MethodDecl {
                name,
                params,
                body,
                sym: Some(msym),
                ..
            } = ctx.trees[def].kind.clone()
            else {
                continue;
            };

            let is_generated = (ctx.syms[msym].flags & flags::GENERATED_MEMBER) != 0;

            // Compact record constructor: append `this.c = c;` for every component at the
            // constructor's position, and ensure the synthetic `super()` call uses the body's `{` pos.
            if name == ctx.names.init
                && (ctx.syms[msym].flags & flags::COMPACT_RECORD_CONSTRUCTOR) != 0
                && let Some(b) = body
            {
                let mpos = ctx.trees[def].pos;
                let bpos = ctx.trees[b].pos;
                let mut assigns = Vec::new();
                for ((_, fsym), &ptree) in comp_fields.iter().zip(params.iter()) {
                    if let TreeKind::VarDecl {
                        sym: Some(psym), ..
                    } = ctx.trees[ptree].kind
                    {
                        let fty = types::erasure(ctx, ctx.syms[*fsym].ty);
                        let this_expr = Self::make_this(ctx, mpos, csym);
                        let lhs = ctx.trees.alloc(TreeNode {
                            pos: mpos,
                            end_pos: mpos,
                            ty: Some(fty),
                            kind: TreeKind::Select {
                                selected: this_expr,
                                name: ctx.syms[*fsym].name,
                                sym: Some(*fsym),
                            },
                        });
                        let rhs = Self::make_ident(ctx, mpos, psym);
                        let asg = ctx.trees.alloc(TreeNode {
                            pos: mpos,
                            end_pos: mpos,
                            ty: Some(fty),
                            kind: TreeKind::Assign { lhs, rhs },
                        });
                        assigns.push(
                            ctx.trees
                                .alloc(TreeNode::new(mpos, TreeKind::Exec { expr: asg })),
                        );
                    }
                }
                let first_stmt = match ctx.trees[b].kind {
                    TreeKind::Block { ref stats, .. } => stats.first().copied(),
                    _ => None,
                };
                if let Some(first_stmt) = first_stmt
                    && let TreeKind::Exec { expr: call } = ctx.trees[first_stmt].kind
                    && tree_info::is_super_call(&ctx.trees, first_stmt, &ctx.names)
                {
                    ctx.trees[first_stmt].pos = bpos;
                    ctx.trees[call].pos = bpos;
                    if let TreeKind::Apply { meth, .. } = ctx.trees[call].kind {
                        ctx.trees[meth].pos = bpos;
                    }
                }
                if let TreeKind::Block {
                    stats: ref mut ss, ..
                } = ctx.trees[b].kind
                {
                    ss.extend(assigns);
                }
                continue;
            }

            // Generated canonical constructor with empty/missing body.
            if name == ctx.names.init && is_generated && body.is_none() {
                let mut stats = Vec::new();
                // `super();`
                let rec_ctor = Self::lookup_method(
                    ctx,
                    ctx.symtab.record_type,
                    ctx.names.init,
                    &[],
                    ctx.symtab.void_type,
                    false,
                );
                let super_id = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ctx.syms[rec_ctor].ty),
                    kind: TreeKind::Ident {
                        name: ctx.names._super,
                        sym: Some(rec_ctor),
                    },
                });
                let super_call = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ctx.symtab.void_type),
                    kind: TreeKind::Apply {
                        typeargs: Vec::new(),
                        meth: super_id,
                        args: Vec::new(),
                        varargs_element: None,
                        poly_kind: PolyKind::Standalone,
                    },
                });
                stats.push(
                    ctx.trees
                        .alloc(TreeNode::new(pos, TreeKind::Exec { expr: super_call })),
                );
                for ((_, fsym), &ptree) in comp_fields.iter().zip(params.iter()) {
                    if let TreeKind::VarDecl {
                        sym: Some(psym), ..
                    } = ctx.trees[ptree].kind
                    {
                        let fty = types::erasure(ctx, ctx.syms[*fsym].ty);
                        let this_expr = Self::make_this(ctx, pos, csym);
                        let lhs = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(fty),
                            kind: TreeKind::Select {
                                selected: this_expr,
                                name: ctx.syms[*fsym].name,
                                sym: Some(*fsym),
                            },
                        });
                        let rhs = Self::make_ident(ctx, pos, psym);
                        let asg = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(fty),
                            kind: TreeKind::Assign { lhs, rhs },
                        });
                        stats.push(
                            ctx.trees
                                .alloc(TreeNode::new(pos, TreeKind::Exec { expr: asg })),
                        );
                    }
                }
                let blk = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: None,
                    kind: TreeKind::Block {
                        flags: 0,
                        stats,
                        endpos: pos,
                    },
                });
                if let TreeKind::MethodDecl {
                    body: ref mut bd, ..
                } = ctx.trees[def].kind
                {
                    *bd = Some(blk);
                }
                continue;
            }

            // Generated `equals` / `hashCode` / `toString` -> `ObjectMethods.bootstrap` invokedynamic!
            if is_generated
                && body.is_none()
                && ((name == ctx.names.equals && params.len() == 1)
                    || (name == ctx.names.hash_code && params.is_empty())
                    || (name == ctx.names.to_string && params.is_empty()))
            {
                let blk = self.make_record_object_method_body(
                    ctx,
                    pos,
                    csym,
                    rec_ty,
                    msym,
                    &params,
                    &comp_fields,
                );
                if let TreeKind::MethodDecl {
                    body: ref mut bd, ..
                } = ctx.trees[def].kind
                {
                    *bd = Some(blk);
                }
                continue;
            }

            // Generated component accessor -> `return this.comp;`
            if is_generated
                && body.is_none()
                && params.is_empty()
                && let Some(&(_, fsym)) = comp_fields
                    .iter()
                    .find(|&&(rc, _)| ctx.syms[rc].name == name)
            {
                let fty = types::erasure(ctx, ctx.syms[fsym].ty);
                let this_expr = Self::make_this(ctx, pos, csym);
                let sel = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(fty),
                    kind: TreeKind::Select {
                        selected: this_expr,
                        name: ctx.syms[fsym].name,
                        sym: Some(fsym),
                    },
                });
                let ret = ctx
                    .trees
                    .alloc(TreeNode::new(pos, TreeKind::Return { expr: Some(sel) }));
                let blk = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: None,
                    kind: TreeKind::Block {
                        flags: 0,
                        stats: vec![ret],
                        endpos: pos,
                    },
                });
                if let TreeKind::MethodDecl {
                    body: ref mut bd, ..
                } = ctx.trees[def].kind
                {
                    *bd = Some(blk);
                }
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "matches javac Lower record Object method body generator"
    )]
    fn make_record_object_method_body(
        &self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        csym: SymId,
        rec_ty: TypeId,
        msym: SymId,
        params: &[TreeId],
        comp_fields: &[(SymId, SymId)],
    ) -> TreeId {
        let mname = ctx.syms[msym].name;
        let is_equals = mname == ctx.names.equals;

        let td_name = ctx.names.from_str("java.lang.invoke.TypeDescriptor");
        let td_sym = ctx.symtab.enter_class(
            ctx.symtab.java_base,
            td_name,
            &mut ctx.names,
            &mut ctx.types,
            &mut ctx.syms,
            &mut ctx.scopes,
        );
        let td_ty = ctx.syms[td_sym].ty;
        let mh_arr = types::make_array_type(ctx, ctx.symtab.method_handle_type);
        let bsm = Self::lookup_method(
            ctx,
            ctx.symtab.object_methods_type,
            ctx.names.bootstrap,
            &[
                ctx.symtab.method_handles_lookup_type,
                ctx.symtab.string_type,
                td_ty,
                ctx.symtab.class_type,
                ctx.symtab.string_type,
                mh_arr,
            ],
            ctx.symtab.object_type,
            true,
        );

        let names_str: String = comp_fields
            .iter()
            .map(|&(rc, _)| ctx.names.as_str(ctx.syms[rc].name))
            .collect::<Vec<_>>()
            .join(";");
        let mut static_args = vec![
            BootstrapStaticArg::Class(rec_ty),
            BootstrapStaticArg::Const(ConstValue::String(names_str)),
        ];
        for &(_, fsym) in comp_fields {
            static_args.push(BootstrapStaticArg::MethodHandle {
                kind: REF_GETFIELD,
                sym: fsym,
            });
        }

        let erased_mty = types::erasure(ctx, ctx.syms[msym].ty);
        let ret_ty = types::return_type(ctx, erased_mty);
        let (indy_arg_types, call_args) = if is_equals {
            let other_sym = params.first().and_then(|&p| match ctx.trees[p].kind {
                TreeKind::VarDecl { sym, .. } => sym,
                _ => None,
            });
            let other_expr = other_sym
                .map(|s| Self::make_ident(ctx, pos, s))
                .unwrap_or_else(|| Self::make_null_lit(ctx, pos));
            (
                vec![rec_ty, ctx.symtab.object_type],
                vec![Self::make_this(ctx, pos, csym), other_expr],
            )
        } else {
            (vec![rec_ty], vec![Self::make_this(ctx, pos, csym)])
        };

        let indy_type =
            ctx.types
                .alloc_method(indy_arg_types, ret_ty, Vec::new(), ctx.symtab.method_class);
        let dyn_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC | flags::STATIC | flags::SYNTHETIC,
            name: mname,
            owner: Some(ctx.symtab.no_symbol),
            ty: indy_type,
            erasure_field: Some(indy_type),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData {
                dynamic: Some(DynamicMeta {
                    bsm,
                    bsm_kind: REF_INVOKESTATIC,
                    static_args,
                }),
                ..Default::default()
            }),
        });

        let om_tree = Self::make_type_tree(ctx, pos, ctx.symtab.object_methods_type);
        let sel = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(indy_type),
            kind: TreeKind::Select {
                selected: om_tree,
                name: mname,
                sym: Some(dyn_sym),
            },
        });
        let call = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ret_ty),
            kind: TreeKind::Apply {
                typeargs: Vec::new(),
                meth: sel,
                args: call_args,
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        });
        let ret = ctx
            .trees
            .alloc(TreeNode::new(pos, TreeKind::Return { expr: Some(call) }));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![ret],
                endpos: pos,
            },
        })
    }

    // ========================================================================
    // Synthetic empty class creation (`Lower.makeEmptyClass`)
    // ========================================================================

    fn make_empty_class(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        cflags: u64,
        owner: SymId,
        pos: Pos,
    ) -> (SymId, TreeId) {
        let host = self.outermost_class.unwrap_or(owner);
        let sym = ctx.syms.alloc(SymData {
            kind: Kind::Typ,
            flags: cflags,
            name: ctx.names.empty,
            owner: Some(owner),
            ty: ctx.symtab.no_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Class(ClassSymData {
                members_field: None,
                fullname: ctx.names.empty,
                flatname: ctx.names.empty,
                sourcefile: match &ctx.syms[owner].detail {
                    SymKind::Class(c) => c.sourcefile.clone(),
                    _ => None,
                },
                is_binary: false,
                trans_local: None,
                record_components: Vec::new(),
                permitted: Vec::new(),
                nest_host: Some(host),
                nest_members: Vec::new(),
                enclosing_method: None,
                annotation_type_metadata: None,
            }),
        });
        let flat = check::local_class_name(ctx, sym);
        if let SymKind::Class(ref mut c) = ctx.syms[sym].detail {
            c.flatname = flat;
            c.fullname = flat;
        }
        ctx.compiled.insert(flat, sym);

        let ty = ctx.types.alloc_class(ctx.symtab.no_type, Vec::new(), sym);
        if let TypeKind::Class(ref mut ct) = ctx.types[ty].kind {
            ct.supertype_field = Some(ctx.symtab.object_type);
        }
        ctx.syms[sym].ty = ty;
        ctx.syms[sym].erasure_field = Some(ty);
        let sc = ctx.scopes.create_writeable(sym, None);
        if let SymKind::Class(ref mut c) = ctx.syms[sym].detail {
            c.members_field = Some(sc);
        }
        // Match `Lower.makeEmptyClass`: enter synthetic class into `owner.members()`.
        if let SymKind::Class(ref oc) = ctx.syms[owner].detail
            && let Some(osc) = oc.members_field
        {
            ctx.scopes.enter(osc, ctx.names.empty, sym);
        }

        let mods = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Modifiers {
                flags: cflags,
                annotations: Vec::new(),
            },
        ));
        let cdecl = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::ClassDecl {
                mods,
                name: ctx.names.empty,
                typarams: Vec::new(),
                extending: None,
                implementing: Vec::new(),
                permitting: Vec::new(),
                defs: Vec::new(),
                sym: Some(sym),
            },
        });
        (sym, cdecl)
    }

    // ========================================================================
    // `$assertionsDisabled` synthesis (`Lower.assertFlagTest`)
    // ========================================================================

    fn get_or_make_assertions_disabled(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
    ) -> SymId {
        let csym = self.current_class_sym(ctx);
        let is_iface = ctx.syms[csym].is_interface();
        if !is_iface
            && let Some(existing) = self.class_stack.last().and_then(|s| s.assertions_disabled)
        {
            return existing;
        }
        if is_iface && let Some((_, _, Some(existing))) = self.assertions_disabled_class {
            return existing;
        }

        let toplevel_cls = self.outermost_class.unwrap_or(csym);
        let toplevel_ty = types::erasure(ctx, ctx.syms[toplevel_cls].ty);
        let current_class_pos = self.class_stack.last().map_or(pos, |s| s.class_pos);

        let (container, container_pos, ad_cls_tree) = if !is_iface {
            (csym, current_class_pos, None)
        } else {
            let (ad_sym, ad_tree) = if let Some((s, t, _)) = self.assertions_disabled_class {
                (s, t)
            } else {
                let (s, t) =
                    self.make_empty_class(ctx, flags::STATIC | flags::SYNTHETIC, toplevel_cls, pos);
                self.assertions_disabled_class = Some((s, t, None));
                (s, t)
            };
            (ad_sym, ctx.trees[ad_tree].pos, Some(ad_tree))
        };

        let fname = ctx.names.from_str("$assertionsDisabled");
        let fflags = flags::STATIC | flags::FINAL | flags::SYNTHETIC;
        let fsym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: fflags,
            name: fname,
            owner: Some(container),
            ty: ctx.symtab.boolean_type,
            erasure_field: Some(ctx.symtab.boolean_type),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                pos: container_pos,
                ..Default::default()
            }),
        });
        Self::enter_synthetic_field(ctx, container_pos, container, fsym);

        // `!TopLevel.class.desiredAssertionStatus()` at `container_pos` (`make_at(containerDef.pos())`).
        let top_tree = Self::make_type_tree(ctx, container_pos, toplevel_ty);
        let cls_lit = ctx.trees.alloc(TreeNode {
            pos: container_pos,
            end_pos: container_pos,
            ty: Some(ctx.symtab.class_type),
            kind: TreeKind::Select {
                selected: top_tree,
                name: ctx.names._class,
                sym: None,
            },
        });
        let das_sym = Self::lookup_method(
            ctx,
            ctx.symtab.class_type,
            ctx.names.desired_assertion_status,
            &[],
            ctx.symtab.boolean_type,
            false,
        );
        let das_call = Self::make_call(ctx, container_pos, cls_lit, das_sym, Vec::new());
        let not_das = Self::make_unary(ctx, container_pos, UnaryOp::Not, das_call);
        let fdecl = Self::make_var_decl(ctx, container_pos, fsym, Some(not_das));

        if let Some(ad_tree) = ad_cls_tree {
            if let TreeKind::ClassDecl {
                defs: ref mut ds, ..
            } = ctx.trees[ad_tree].kind
            {
                ds.insert(0, fdecl);
            }
            if let Some((_, _, ref mut slot)) = self.assertions_disabled_class {
                *slot = Some(fsym);
            }
            // Match `Lower.assertFlagTest` for interfaces: prepend
            // `static { if (Container.$assertionsDisabled) ; }` at `currentClassDef.pos()`.
            let container_ty = ctx.syms[container].ty;
            let container_type_tree = Self::make_type_tree(ctx, current_class_pos, container_ty);
            let qual_field = ctx.trees.alloc(TreeNode {
                pos: current_class_pos,
                end_pos: current_class_pos,
                ty: Some(ctx.symtab.boolean_type),
                kind: TreeKind::Select {
                    selected: container_type_tree,
                    name: fname,
                    sym: Some(fsym),
                },
            });
            let skip = ctx
                .trees
                .alloc(TreeNode::new(current_class_pos, TreeKind::Skip));
            let dummy_if = ctx.trees.alloc(TreeNode::new(
                current_class_pos,
                TreeKind::If {
                    cond: qual_field,
                    thenpart: skip,
                    elsepart: None,
                },
            ));
            let clinit_blk = ctx.trees.alloc(TreeNode {
                pos: current_class_pos,
                end_pos: current_class_pos,
                ty: None,
                kind: TreeKind::Block {
                    flags: flags::STATIC,
                    stats: vec![dummy_if],
                    endpos: current_class_pos,
                },
            });
            if let Some(state) = self.class_stack.last_mut() {
                state.assertions_disabled = Some(fsym);
                state.prepended_defs.insert(0, clinit_blk);
            }
        } else if let Some(state) = self.class_stack.last_mut() {
            state.assertions_disabled = Some(fsym);
            state.prepended_defs.insert(0, fdecl);
        }
        fsym
    }

    // ========================================================================
    // String `switch` lowering (`Lower.visitStringSwitch`)
    // ========================================================================

    fn java_string_const_hash_code(cv: &ConstValue) -> i32 {
        let mut h: i32 = 0;
        match cv {
            ConstValue::String(s) => {
                for u in s.encode_utf16() {
                    h = h.wrapping_mul(31).wrapping_add(i32::from(u));
                }
            }
            ConstValue::Utf16(units) => {
                for &u in units {
                    h = h.wrapping_mul(31).wrapping_add(i32::from(u));
                }
            }
            _ => {}
        }
        h
    }

    fn lower_string_switch(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        selector: TreeId,
        cases: Vec<TreeId>,
        is_expr: bool,
    ) -> TreeId {
        let pos = ctx.trees[tree].pos;
        let str_ty = ctx.symtab.string_type;
        let int_ty = ctx.symtab.int_type;
        let byte_ty = ctx.symtab.byte_type;
        let bool_ty = ctx.symtab.boolean_type;

        // `Lower.visitStringSwitch`: empty switch statement is lowered to a null check on selector.
        if cases.is_empty() {
            let nullchk_op = operators::resolve_unary(ctx, pos, UnaryOp::NullChk, str_ty);
            let nullchk = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(str_ty),
                kind: TreeKind::Unary {
                    op: UnaryOp::NullChk,
                    arg: selector,
                    operator: Some(nullchk_op),
                },
            });
            return ctx
                .trees
                .alloc(TreeNode::new(pos, TreeKind::Exec { expr: nullchk }));
        }

        let s_name = self.fresh_name(ctx, "s");
        let s_sym = self.make_local_var(ctx, pos, s_name, str_ty, 0);
        let s_decl = Self::make_var_decl(ctx, pos, s_sym, Some(selector));

        let idx_name = self.fresh_name(ctx, "tmp");
        let idx_sym = self.make_local_var(ctx, pos, idx_name, byte_ty, 0);
        let neg_one = Self::make_byte_lit(ctx, pos, -1);
        let idx_decl = Self::make_var_decl(ctx, pos, idx_sym, Some(neg_one));

        // Group all string case literals by their Java `hashCode()`.
        let mut hash_buckets: Vec<(i32, Vec<(ConstValue, i32)>)> = Vec::new();
        let mut bucket_pos: HashMap<i32, usize> = HashMap::new();
        let mut next_case_idx: i32 = 0;
        let mut second_cases: Vec<TreeId> = Vec::new();

        for case_tree in cases {
            let cpos = ctx.trees[case_tree].pos;
            let (case_kind, labels, stats, completes_normally) =
                match ctx.trees[case_tree].kind.clone() {
                    TreeKind::Case {
                        case_kind,
                        labels,
                        stats,
                        completes_normally,
                        ..
                    } => (case_kind, labels, stats, completes_normally),
                    _ => continue,
                };
            let mut body_stats = stats;
            if !is_expr && case_kind == CaseKind::Rule && completes_normally {
                let brk_pos = Self::rule_break_pos(ctx, &body_stats, cpos);
                let brk = ctx.trees.alloc(TreeNode::new(
                    brk_pos,
                    TreeKind::Break {
                        label: None,
                        target: Some(tree),
                    },
                ));
                body_stats.push(brk);
            }

            let mut new_labels: Vec<TreeId> = Vec::new();
            for lbl in labels {
                match ctx.trees[lbl].kind {
                    TreeKind::DefaultCaseLabel => {
                        new_labels.push(lbl);
                    }
                    TreeKind::ConstantCaseLabel { expr } => {
                        let expr = self.translate(ctx, expr, None);
                        let s_val = ctx.trees[expr]
                            .ty
                            .and_then(|t| ctx.types[t].metadata.const_value.clone())
                            .or_else(|| match &ctx.trees[expr].kind {
                                TreeKind::Literal { value, .. } => value.clone(),
                                _ => None,
                            })
                            .filter(|cv| matches!(cv, ConstValue::String(_) | ConstValue::Utf16(_)))
                            .unwrap_or_else(|| ConstValue::String(String::new()));
                        let h = Self::java_string_const_hash_code(&s_val);
                        let cidx = next_case_idx;
                        next_case_idx += 1;
                        let bi = *bucket_pos.entry(h).or_insert_with(|| {
                            let i = hash_buckets.len();
                            hash_buckets.push((h, Vec::new()));
                            i
                        });
                        hash_buckets[bi].1.push((s_val, cidx));
                        let lit = Self::make_int_lit(ctx, cpos, cidx);
                        let clbl = ctx.trees.alloc(TreeNode::new(
                            cpos,
                            TreeKind::ConstantCaseLabel { expr: lit },
                        ));
                        new_labels.push(clbl);
                    }
                    _ => {}
                }
            }

            // Flatten multi-label cases so `Gen.handle_switch` gets 1 label per `Case`.
            let last_li = new_labels.len().saturating_sub(1);
            for (li, lbl) in new_labels.into_iter().enumerate() {
                let cstats = if li == last_li {
                    std::mem::take(&mut body_stats)
                } else {
                    Vec::new()
                };
                second_cases.push(ctx.trees.alloc(TreeNode::new(
                    cpos,
                    TreeKind::Case {
                        case_kind: CaseKind::Statement,
                        labels: vec![lbl],
                        guard: None,
                        stats: cstats,
                        completes_normally: li != last_li || completes_normally,
                    },
                )));
            }
        }

        // First switch: `switch (s$.hashCode()) { case H: if (s$.equals("...")) { tmp$ = idx; } ... break; }`
        let hash_sym = Self::lookup_method(ctx, str_ty, ctx.names.hash_code, &[], int_ty, false);
        let eq_sym = Self::lookup_method(
            ctx,
            str_ty,
            ctx.names.equals,
            &[ctx.symtab.object_type],
            bool_ty,
            false,
        );
        let s_id = Self::make_ident(ctx, pos, s_sym);
        let hash_call = Self::make_call(ctx, pos, s_id, hash_sym, Vec::new());

        let first_switch = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Switch {
                selector: hash_call,
                cases: Vec::new(),
                has_total_pattern: false,
                pattern_switch: false,
            },
        ));

        let mut first_cases: Vec<TreeId> = Vec::with_capacity(hash_buckets.len());
        for (h, entries) in hash_buckets {
            let mut else_chain: Option<TreeId> = None;
            // Match `Lower.visitStringSwitch`: wrapping `elsepart = make.If(..., elsepart)` in
            // forward insertion order tests the last colliding string first.
            for (lit_cv, cidx) in entries {
                let s_id2 = Self::make_ident(ctx, pos, s_sym);
                let lit_arg = Self::make_string_const_lit(ctx, pos, lit_cv);
                let eq_call = Self::make_call(ctx, pos, s_id2, eq_sym, vec![lit_arg]);
                let idx_lhs = Self::make_ident(ctx, pos, idx_sym);
                let idx_rhs = Self::make_byte_lit(ctx, pos, cidx);
                let asg = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(byte_ty),
                    kind: TreeKind::Assign {
                        lhs: idx_lhs,
                        rhs: idx_rhs,
                    },
                });
                let asg_stmt = ctx
                    .trees
                    .alloc(TreeNode::new(pos, TreeKind::Exec { expr: asg }));
                let then_blk = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: None,
                    kind: TreeKind::Block {
                        flags: 0,
                        stats: vec![asg_stmt],
                        endpos: pos,
                    },
                });
                else_chain = Some(ctx.trees.alloc(TreeNode::new(
                    pos,
                    TreeKind::If {
                        cond: eq_call,
                        thenpart: then_blk,
                        elsepart: else_chain,
                    },
                )));
            }
            let brk = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Break {
                    label: None,
                    target: Some(first_switch),
                },
            ));
            let mut cstats = Vec::new();
            if let Some(if_tree) = else_chain {
                cstats.push(if_tree);
            }
            cstats.push(brk);
            let hlit = Self::make_int_lit(ctx, pos, h);
            let hlbl = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::ConstantCaseLabel { expr: hlit },
            ));
            first_cases.push(ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Case {
                    case_kind: CaseKind::Statement,
                    labels: vec![hlbl],
                    guard: None,
                    stats: cstats,
                    completes_normally: false,
                },
            )));
        }
        if let TreeKind::Switch {
            cases: ref mut cs, ..
        } = ctx.trees[first_switch].kind
        {
            *cs = first_cases;
        }

        // Second switch on `idx_sym`:
        let idx_ident = Self::make_ident(ctx, pos, idx_sym);
        match &mut ctx.trees[tree].kind {
            TreeKind::Switch {
                selector: s,
                cases: cs,
                ..
            }
            | TreeKind::SwitchExpression {
                selector: s,
                cases: cs,
                ..
            } => {
                *s = idx_ident;
                *cs = second_cases;
            }
            _ => {}
        }

        if is_expr {
            let ty = ctx.trees[tree].ty;
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty,
                kind: TreeKind::LetExpr {
                    defs: vec![s_decl, idx_decl, first_switch],
                    expr: tree,
                },
            })
        } else {
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: vec![s_decl, idx_decl, first_switch, tree],
                    endpos: pos,
                },
            })
        }
    }

    // ========================================================================
    // Enum `switch` lowering (direct ordinal vs `$SwitchMap$` synthetic class)
    // ========================================================================

    fn get_or_make_switch_map_field(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        enum_sym: SymId,
    ) -> (SymId, usize) {
        let host = self
            .outermost_class
            .unwrap_or_else(|| self.current_class_sym(ctx));
        if self.switch_map_class.is_none() {
            let (sm_sym, cdecl) =
                self.make_empty_class(ctx, flags::STATIC | flags::SYNTHETIC, host, pos);
            self.switch_map_class = Some(SwitchMapClass {
                class_sym: sm_sym,
                class_tree: cdecl,
                entries: Vec::new(),
            });
        }

        let smc = self.switch_map_class.as_mut().unwrap();
        if let Some((idx, entry)) = smc
            .entries
            .iter()
            .enumerate()
            .find(|(_, e)| e.enum_sym == enum_sym)
        {
            return (entry.map_field, idx);
        }
        let enum_flat = ctx
            .names
            .as_str(types::flat_name(ctx, enum_sym))
            .replace('.', "$");
        let fname = ctx.names.from_str(&format!("$SwitchMap${enum_flat}"));
        let int_arr = types::make_array_type(ctx, ctx.symtab.int_type);
        let fsym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::STATIC | flags::FINAL | flags::SYNTHETIC,
            name: fname,
            owner: Some(smc.class_sym),
            ty: int_arr,
            erasure_field: Some(int_arr),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                pos,
                ..Default::default()
            }),
        });
        if let SymKind::Class(ref cdata) = ctx.syms[smc.class_sym].detail
            && let Some(sc) = cdata.members_field
        {
            ctx.scopes.enter(sc, fname, fsym);
        }

        let idx = smc.entries.len();
        smc.entries.push(SwitchMapEntry {
            enum_sym,
            map_field: fsym,
            pos,
            next_idx: 1,
            values: Vec::new(),
        });
        (fsym, idx)
    }

    fn lower_enum_switch(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        selector: TreeId,
        enum_sym: SymId,
        cases: Vec<TreeId>,
        is_expr: bool,
    ) -> TreeId {
        let pos = ctx.trees[tree].pos;
        let enum_ty = types::erasure(ctx, ctx.syms[enum_sym].ty);
        let int_ty = ctx.symtab.int_type;
        let ord_sym = Self::lookup_method(ctx, enum_ty, ctx.names.ordinal, &[], int_ty, false);
        let ord_call = Self::make_call(ctx, pos, selector, ord_sym, Vec::new());

        // `Lower.mapForEnum` / `Lower.enumNamesFor`: if the enum is defined within the
        // same top-level class and we are not inside an anonymous enum constant subclass,
        // switch directly on `selector.ordinal()` using compile-time ordinal constants.
        let cur_cls = self.current_class_sym(ctx);
        let cur_super_ty = types::supertype(ctx, ctx.syms[cur_cls].ty);
        let cur_super_is_enum = ctx.types[cur_super_ty]
            .tsym
            .is_some_and(|s| ctx.syms[s].is_enum());
        let direct_enum_names = if !cur_super_is_enum {
            self.enum_constants_map.get(&enum_sym).cloned()
        } else {
            None
        };

        let (mapped_selector, entry_idx_opt) = if direct_enum_names.is_some() {
            (ord_call, None)
        } else {
            let (map_field, entry_idx) = self.get_or_make_switch_map_field(ctx, pos, enum_sym);
            let sm_cls_sym = self.switch_map_class.as_ref().unwrap().class_sym;
            let sm_cls_tree = Self::make_type_tree(ctx, pos, ctx.syms[sm_cls_sym].ty);
            let map_sel = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ctx.syms[map_field].ty),
                kind: TreeKind::Select {
                    selected: sm_cls_tree,
                    name: ctx.syms[map_field].name,
                    sym: Some(map_field),
                },
            });
            let indexed = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(int_ty),
                kind: TreeKind::Indexed {
                    indexed: map_sel,
                    index: ord_call,
                },
            });
            (indexed, Some(entry_idx))
        };

        let mut new_cases: Vec<TreeId> = Vec::new();

        for case_tree in cases {
            let cpos = ctx.trees[case_tree].pos;
            let (case_kind, labels, mut stats, completes_normally) =
                match ctx.trees[case_tree].kind.clone() {
                    TreeKind::Case {
                        case_kind,
                        labels,
                        stats,
                        completes_normally,
                        ..
                    } => (case_kind, labels, stats, completes_normally),
                    _ => continue,
                };
            if !is_expr && case_kind == CaseKind::Rule && completes_normally {
                let brk_pos = Self::rule_break_pos(ctx, &stats, cpos);
                let brk = ctx.trees.alloc(TreeNode::new(
                    brk_pos,
                    TreeKind::Break {
                        label: None,
                        target: Some(tree),
                    },
                ));
                stats.push(brk);
            }

            let mut mapped_labels: Vec<TreeId> = Vec::new();
            for lbl in labels {
                match ctx.trees[lbl].kind {
                    TreeKind::DefaultCaseLabel => mapped_labels.push(lbl),
                    TreeKind::ConstantCaseLabel { expr } => {
                        if let Some(const_sym) = tree_info::symbol(&ctx.trees, expr) {
                            let val = if let Some(ref names) = direct_enum_names {
                                let cname = ctx.syms[const_sym].name;
                                names.iter().position(|&n| n == cname).unwrap_or(0) as i32
                            } else {
                                let entry_idx = entry_idx_opt.unwrap();
                                // Share mapped index per enum constant (`Lower.RuntimeEnumMapping.caseValue`).
                                let entry =
                                    &mut self.switch_map_class.as_mut().unwrap().entries[entry_idx];
                                if let Some(&(_, existing_val)) =
                                    entry.values.iter().find(|&&(s, _)| s == const_sym)
                                {
                                    existing_val
                                } else {
                                    let v = entry.next_idx;
                                    entry.next_idx += 1;
                                    entry.values.push((const_sym, v));
                                    v
                                }
                            };

                            let lit = Self::make_int_lit(ctx, cpos, val);
                            mapped_labels.push(ctx.trees.alloc(TreeNode::new(
                                cpos,
                                TreeKind::ConstantCaseLabel { expr: lit },
                            )));
                        }
                    }
                    _ => {}
                }
            }

            let last_li = mapped_labels.len().saturating_sub(1);
            for (li, lbl) in mapped_labels.into_iter().enumerate() {
                let cstats = if li == last_li {
                    std::mem::take(&mut stats)
                } else {
                    Vec::new()
                };
                new_cases.push(ctx.trees.alloc(TreeNode::new(
                    cpos,
                    TreeKind::Case {
                        case_kind: CaseKind::Statement,
                        labels: vec![lbl],
                        guard: None,
                        stats: cstats,
                        completes_normally: li != last_li || completes_normally,
                    },
                )));
            }
        }

        // Match `Lower.visitEnumSwitch` (lines 3946-3950), which constructs a fresh
        // `make.Switch`/`make.SwitchExpression` whose `endpos` is `NOPOS` (so `Gen` uses
        // the switch's start line at the join point rather than its closing brace).
        ctx.trees[tree].end_pos = crate::util::NOPOS;
        match &mut ctx.trees[tree].kind {
            TreeKind::Switch {
                selector: s,
                cases: cs,
                ..
            }
            | TreeKind::SwitchExpression {
                selector: s,
                cases: cs,
                ..
            } => {
                *s = mapped_selector;
                *cs = new_cases;
            }
            _ => {}
        }
        tree
    }

    // ========================================================================
    // Enhanced `for` loop lowering (`Lower.visitForeachLoop`)
    // ========================================================================

    fn lower_enhanced_for(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        var: TreeId,
        expr: TreeId,
        body: TreeId,
    ) -> TreeId {
        let pos = Self::start_pos(ctx, expr);
        let orig_expr_ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
        let lowered_expr = self.translate(ctx, expr, None);
        let var_ty = match ctx.trees[var].kind {
            TreeKind::VarDecl { sym: Some(s), .. } => types::erasure(ctx, ctx.syms[s].ty),
            _ => ctx.trees[var].ty.unwrap_or(ctx.symtab.object_type),
        };

        // Pre-allocate the `ForLoop` node so `break`/`continue` targets inside `body` remap to it!
        let for_tree = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::ForLoop {
                init: Vec::new(),
                cond: None,
                step: Vec::new(),
                body: tree,
            },
        ));
        self.target_remap.insert(tree, for_tree);
        let lowered_body = self.translate(ctx, body, None);
        self.target_remap.remove(&tree);

        if let Some(arr_elem_ty) = types::elemtype(ctx, orig_expr_ty) {
            // Array enhanced-for:
            // `Elem[] arr$ = expr; int len$ = arr$.length; for (int i$ = 0; i$ < len$; ++i$) { T v = arr$[i$]; body }`
            let erased_arr_ty = types::erasure(ctx, orig_expr_ty);
            let erased_elem_ty = types::erasure(ctx, arr_elem_ty);
            let int_ty = ctx.symtab.int_type;

            let arr_name = self.fresh_name(ctx, "arr");
            let arr_sym = self.make_local_var(ctx, pos, arr_name, erased_arr_ty, 0);
            let arr_decl = Self::make_var_decl(ctx, pos, arr_sym, Some(lowered_expr));

            let len_name = self.fresh_name(ctx, "len");
            let len_sym = self.make_local_var(ctx, pos, len_name, int_ty, 0);
            let arr_id_1 = Self::make_ident(ctx, pos, arr_sym);
            let len_init = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(int_ty),
                kind: TreeKind::Select {
                    selected: arr_id_1,
                    name: ctx.names.length,
                    sym: Some(ctx.symtab.length_var),
                },
            });
            let len_decl = Self::make_var_decl(ctx, pos, len_sym, Some(len_init));

            let idx_name = self.fresh_name(ctx, "i");
            let idx_sym = self.make_local_var(ctx, pos, idx_name, int_ty, 0);
            let zero_lit = Self::make_int_lit(ctx, pos, 0);
            let idx_decl = Self::make_var_decl(ctx, pos, idx_sym, Some(zero_lit));

            let idx_id_1 = Self::make_ident(ctx, pos, idx_sym);
            let len_id_1 = Self::make_ident(ctx, pos, len_sym);
            let cond = Self::make_binary(ctx, pos, BinaryOp::Lt, idx_id_1, len_id_1);
            let idx_id_2 = Self::make_ident(ctx, pos, idx_sym);
            let step_expr = Self::make_unary(ctx, pos, UnaryOp::PreInc, idx_id_2);
            let step_stmt = ctx
                .trees
                .alloc(TreeNode::new(pos, TreeKind::Exec { expr: step_expr }));

            let arr_id_2 = Self::make_ident(ctx, pos, arr_sym);
            let idx_id_3 = Self::make_ident(ctx, pos, idx_sym);
            let elem_read = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(erased_elem_ty),
                kind: TreeKind::Indexed {
                    indexed: arr_id_2,
                    index: idx_id_3,
                },
            });
            let elem_val = self.box_or_unbox(ctx, elem_read, Some(var_ty));
            ctx.trees[var].pos = pos;
            if let TreeKind::VarDecl {
                init: ref mut ini, ..
            } = ctx.trees[var].kind
            {
                *ini = Some(elem_val);
            }
            let body_end = Self::tree_end_pos(ctx, lowered_body);
            let loop_body = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: body_end,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: vec![var, lowered_body],
                    endpos: body_end,
                },
            });
            if let TreeKind::ForLoop {
                init: ref mut init_slot,
                cond: ref mut c,
                step: ref mut step_slot,
                body: ref mut b,
            } = ctx.trees[for_tree].kind
            {
                *init_slot = vec![arr_decl, len_decl, idx_decl];
                *c = Some(cond);
                *step_slot = vec![step_stmt];
                *b = loop_body;
            }
            for_tree
        } else {
            // Iterable enhanced-for:
            // `for (Iterator i$ = expr.iterator(); i$.hasNext(); ) { T v = (T) i$.next(); body }`
            let iter_ty = ctx.symtab.iterator_type;
            let iterable_ty = types::erasure(ctx, ctx.symtab.iterable_type);
            // Match `Lower.visitIterableForeachLoop`: coerce `expr` to `Iterable` when its
            // erased type (e.g., intersection `T extends Number & List<Integer>` -> `Number`)
            // is not a subtype of `java.lang.Iterable`.
            let erased_expr_ty = ctx.trees[lowered_expr]
                .ty
                .map(|t| types::erasure(ctx, t))
                .unwrap_or(iterable_ty);
            let iter_recv = if !types::is_subtype(ctx, erased_expr_ty, iterable_ty) {
                Self::make_cast(ctx, pos, lowered_expr, iterable_ty)
            } else {
                lowered_expr
            };
            let iter_recv_ty = ctx.trees[iter_recv].ty.unwrap_or(iterable_ty);
            let iterator_sym = Self::lookup_iterator_method(ctx, iter_recv_ty, iter_ty);
            let has_next_sym = Self::lookup_method(
                ctx,
                iter_ty,
                ctx.names.has_next,
                &[],
                ctx.symtab.boolean_type,
                false,
            );
            let next_sym = Self::lookup_method(
                ctx,
                iter_ty,
                ctx.names.next,
                &[],
                ctx.symtab.object_type,
                false,
            );

            let it_call = Self::make_call(ctx, pos, iter_recv, iterator_sym, Vec::new());
            let it_name = self.fresh_name(ctx, "i");
            let it_sym = self.make_local_var(ctx, pos, it_name, iter_ty, 0);
            let it_decl = Self::make_var_decl(ctx, pos, it_sym, Some(it_call));

            let it_id_1 = Self::make_ident(ctx, pos, it_sym);
            let cond = Self::make_call(ctx, pos, it_id_1, has_next_sym, Vec::new());
            let it_id_2 = Self::make_ident(ctx, pos, it_sym);
            let next_call = Self::make_call(ctx, pos, it_id_2, next_sym, Vec::new());

            // Match `Lower.visitIterableForeachLoop` (`Lower.java:3660-3693`):
            // when the loop variable is primitive, cast `Iterator.next()` to the erased
            // `Iterable` element type (`iteratorTarget`, e.g. `Integer` for `for (long v : List<Integer>)`),
            // then unbox (and widen if needed); otherwise cast directly to `var_ty`.
            let elem_target = if types::is_primitive(ctx, var_ty) {
                let mut iterator_target = ctx.symtab.object_type;
                let upper = types::cvar_upper_bound(ctx, orig_expr_ty);
                if let Some(iterable_tsym) = ctx.types[ctx.symtab.iterable_type].tsym
                    && let Some(iterable_super) = types::as_super(ctx, upper, iterable_tsym)
                {
                    let targs = types::type_args(ctx, iterable_super);
                    if let Some(&first) = targs.first() {
                        iterator_target = types::erasure(ctx, first);
                    }
                }
                types::cvar_upper_bound(ctx, iterator_target)
            } else {
                var_ty
            };
            let cast_next = Self::make_cast(ctx, pos, next_call, elem_target);
            let elem_val = self.box_or_unbox(ctx, cast_next, Some(var_ty));
            ctx.trees[var].pos = pos;
            if let TreeKind::VarDecl {
                init: ref mut ini, ..
            } = ctx.trees[var].kind
            {
                *ini = Some(elem_val);
            }
            let body_end = Self::tree_end_pos(ctx, lowered_body);
            let loop_body = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: body_end,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: vec![var, lowered_body],
                    endpos: body_end,
                },
            });
            if let TreeKind::ForLoop {
                init: ref mut init_slot,
                cond: ref mut c,
                step: ref mut step_slot,
                body: ref mut b,
            } = ctx.trees[for_tree].kind
            {
                *init_slot = vec![it_decl];
                *c = Some(cond);
                *step_slot = Vec::new();
                *b = loop_body;
            }
            for_tree
        }
    }

    // ========================================================================
    // `try`-with-resources lowering (`Lower.makeTwrTry` / `Lower.makeTwrBlock`)
    // ========================================================================

    fn block_end_pos(ctx: &CompilerContext<'_>, tree: TreeId) -> Pos {
        Self::tree_end_pos(ctx, tree)
    }

    fn make_resource_close_invocation(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        res_sym: SymId,
    ) -> TreeId {
        let ac_ty = ctx.symtab.auto_closeable_type;
        let raw_ty = types::erasure(ctx, ctx.syms[res_sym].ty);
        let res_ident = Self::make_ident(ctx, pos, res_sym);
        let (recv, close_owner_ty) =
            if types::is_subtype(ctx, raw_ty, ac_ty) && ctx.types[raw_ty].tag != TypeTag::Bot {
                (res_ident, raw_ty)
            } else {
                (Self::make_cast(ctx, pos, res_ident, ac_ty), ac_ty)
            };
        let close_sym = Self::lookup_method(
            ctx,
            close_owner_ty,
            ctx.names.close,
            &[],
            ctx.symtab.void_type,
            false,
        );
        let close_call = Self::make_call(ctx, pos, recv, close_sym, Vec::new());
        ctx.trees
            .alloc(TreeNode::new(pos, TreeKind::Exec { expr: close_call }))
    }

    fn make_twr_block(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        resources: &[TreeId],
        block: TreeId,
        depth: u32,
    ) -> TreeId {
        if resources.is_empty() {
            return block;
        }

        let thr_ty = ctx.symtab.throwable_type;
        let ac_ty = ctx.symtab.auto_closeable_type;
        let add_sup_sym = Self::lookup_method(
            ctx,
            thr_ty,
            ctx.names.add_suppressed,
            &[thr_ty],
            ctx.symtab.void_type,
            false,
        );

        let res = resources[0];
        let rpos = ctx.trees[res].pos;
        let (res_decl, res_sym, resource_non_null) = match ctx.trees[res].kind {
            TreeKind::VarDecl {
                init, sym: Some(s), ..
            } => {
                let non_null = init.is_some_and(|e| {
                    matches!(
                        ctx.trees[tree_info::skip_parens(&ctx.trees, e)].kind,
                        TreeKind::NewClass { .. }
                    )
                });
                (res, s, non_null)
            }
            _ => {
                let rty = ctx.trees[res]
                    .ty
                    .filter(|&t| ctx.types[t].tag != TypeTag::Bot)
                    .unwrap_or(ac_ty);
                let rname = self.fresh_name(ctx, &format!("twrVar{depth}"));
                let rsym = self.make_local_var(ctx, rpos, rname, rty, flags::FINAL);
                let rdecl = Self::make_var_decl(ctx, rpos, rsym, Some(res));
                (rdecl, rsym, false)
            }
        };

        let body_end = Self::block_end_pos(ctx, block);

        // Semi-finally (`BODY_ONLY_FINALIZE`) copied onto normal exits of the try body:
        // `[if (#resource != null)] #resource.close();`
        let mut body_close = Self::make_resource_close_invocation(ctx, body_end, res_sym);
        if !resource_non_null {
            let res_id = Self::make_ident(ctx, body_end, res_sym);
            let null_lit = Self::make_null_lit(ctx, body_end);
            let cond = Self::make_binary(ctx, body_end, BinaryOp::Ne, res_id, null_lit);
            body_close = ctx.trees.alloc(TreeNode::new(
                body_end,
                TreeKind::If {
                    cond,
                    thenpart: body_close,
                    elsepart: None,
                },
            ));
        }
        let finally_clause = ctx.trees.alloc(TreeNode {
            pos: body_end,
            end_pos: body_end,
            ty: None,
            kind: TreeKind::Block {
                flags: flags::BODY_ONLY_FINALIZE,
                stats: vec![body_close],
                endpos: body_end,
            },
        });

        // Exceptional catch clause (`Lower.makeTwrBlock`):
        // `catch (Throwable t$) { [if (r != null)] try { r.close(); } catch (Throwable x2) { t$.addSuppressed(x2); } throw t$; }`
        let primary_name = self.fresh_name(ctx, "t");
        let primary_sym = self.make_local_var(ctx, pos, primary_name, thr_ty, flags::FINAL);
        let primary_decl = Self::make_var_decl(ctx, pos, primary_sym, None);

        let sup_name = self.fresh_name(ctx, "x2");
        let sup_sym = self.make_local_var(ctx, pos, sup_name, thr_ty, 0);
        let sup_decl = Self::make_var_decl(ctx, pos, sup_sym, None);

        let prim_id = Self::make_ident(ctx, pos, primary_sym);
        let sup_id = Self::make_ident(ctx, pos, sup_sym);
        let add_sup_call = Self::make_call(ctx, pos, prim_id, add_sup_sym, vec![sup_id]);
        let add_sup_stmt = ctx
            .trees
            .alloc(TreeNode::new(pos, TreeKind::Exec { expr: add_sup_call }));
        let sup_block = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![add_sup_stmt],
                endpos: pos,
            },
        });
        let sup_catch = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Catch {
                param: sup_decl,
                body: sup_block,
            },
        ));

        let close_in_catch = Self::make_resource_close_invocation(ctx, pos, res_sym);
        let close_try_body = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![close_in_catch],
                endpos: pos,
            },
        });
        let close_try = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Try {
                resources: Vec::new(),
                body: close_try_body,
                catchers: vec![sup_catch],
                finalizer: None,
                finally_can_complete_normally: true,
            },
        ));

        let mut exc_close_stmt = close_try;
        if !resource_non_null {
            let res_id = Self::make_ident(ctx, pos, res_sym);
            let null_lit = Self::make_null_lit(ctx, pos);
            let cond = Self::make_binary(ctx, pos, BinaryOp::Ne, res_id, null_lit);
            exc_close_stmt = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::If {
                    cond,
                    thenpart: exc_close_stmt,
                    elsepart: None,
                },
            ));
        }

        let rethrow_id = Self::make_ident(ctx, pos, primary_sym);
        let rethrow = ctx
            .trees
            .alloc(TreeNode::new(pos, TreeKind::Throw { expr: rethrow_id }));
        let exc_catch_body = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![exc_close_stmt, rethrow],
                endpos: pos,
            },
        });
        let exc_catch = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Catch {
                param: primary_decl,
                body: exc_catch_body,
            },
        ));

        let inner_body = self.make_twr_block(ctx, pos, &resources[1..], block, depth + 1);
        let outer_try = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Try {
                resources: Vec::new(),
                body: inner_body,
                catchers: vec![exc_catch],
                finalizer: Some(finally_clause),
                finally_can_complete_normally: true,
            },
        ));

        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: crate::util::NOPOS,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![res_decl, outer_try],
                endpos: crate::util::NOPOS,
            },
        })
    }

    // ========================================================================
    // Boxed compound assignments (`a[i++] += n`) & `++`/`--` with temp saving
    // ========================================================================

    /// Check whether an rvalue expression can be reused directly without spilling to a synthetic
    /// temporary (`Lower.abstractRval`: literals, `this`/`super`, and `final` local variables).
    fn is_stable_rval(ctx: &CompilerContext<'_>, expr: TreeId) -> bool {
        let e = tree_info::skip_parens(&ctx.trees, expr);
        match ctx.trees[e].kind {
            TreeKind::Literal { .. } => true,
            TreeKind::Ident { name, sym } => {
                if name == ctx.names._this || name == ctx.names._super {
                    return true;
                }
                if let Some(s) = sym {
                    let is_final = (ctx.syms[s].flags & flags::FINAL) != 0;
                    let is_local = ctx.syms[s]
                        .owner
                        .is_some_and(|o| ctx.syms[o].kind == Kind::Mth);
                    if is_final && is_local {
                        return true;
                    }
                }
                false
            }
            TreeKind::Select { name, .. } => name == ctx.names._this || name == ctx.names._super,
            _ => false,
        }
    }

    /// Abstract an rvalue into a synthetic temp unless `is_stable_rval` holds (`Lower.abstractRval`).
    /// Returns a factory closure or pair/triple of fresh tree copies; here we return 3 copies so
    /// post-inc/dec can read old, read for op, and write with distinct `TreeId`s.
    fn abstract_rval_3(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        rval: TreeId,
        target_ty: Option<TypeId>,
        temps: &mut Vec<TreeId>,
    ) -> (TreeId, TreeId, TreeId) {
        let inner = tree_info::skip_parens(&ctx.trees, rval);
        let pos = ctx.trees[inner].pos;
        if Self::is_stable_rval(ctx, inner) {
            let t1 = self.translate(ctx, inner, target_ty);
            let t2 = self.clone_tree(ctx, t1);
            let t3 = self.clone_tree(ctx, t1);
            return (t1, t2, t3);
        }
        let lowered = self.translate(ctx, inner, target_ty);
        let ty = target_ty
            .or(ctx.trees[lowered].ty)
            .unwrap_or(ctx.symtab.object_type);
        let tname = self.fresh_name(ctx, "tmp");
        let tsym = self.make_local_var(ctx, pos, tname, ty, flags::FINAL);
        temps.push(Self::make_var_decl(ctx, pos, tsym, Some(lowered)));
        (
            Self::make_ident(ctx, pos, tsym),
            Self::make_ident(ctx, pos, tsym),
            Self::make_ident(ctx, pos, tsym),
        )
    }

    /// Deep-clone a simple AST expression tree (for duplicating stabilized lvalues/rvalues).
    fn clone_tree(&self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        let node = ctx.trees[tree].clone();
        let kind = match node.kind {
            TreeKind::Select {
                selected,
                name,
                sym,
            } => {
                let s = self.clone_tree(ctx, selected);
                TreeKind::Select {
                    selected: s,
                    name,
                    sym,
                }
            }
            TreeKind::Indexed { indexed, index } => {
                let a = self.clone_tree(ctx, indexed);
                let i = self.clone_tree(ctx, index);
                TreeKind::Indexed {
                    indexed: a,
                    index: i,
                }
            }
            TreeKind::TypeCast { clazz, expr } => {
                let c = self.clone_tree(ctx, clazz);
                let e = self.clone_tree(ctx, expr);
                TreeKind::TypeCast { clazz: c, expr: e }
            }
            TreeKind::Parens { expr } => {
                let e = self.clone_tree(ctx, expr);
                TreeKind::Parens { expr: e }
            }
            other => other,
        };
        ctx.trees.alloc(TreeNode {
            pos: node.pos,
            end_pos: node.end_pos,
            ty: node.ty,
            kind,
        })
    }

    /// Abstract an untranslated lvalue (`Lower.abstractLval`) into `(read1, read2, write)` copies,
    /// recording any required synthetic receiver/index temporaries in `temps`.
    /// Note: `read1`/`read2` preserve any enclosing `TypeCast` (e.g. `(Integer) box.value`),
    /// while `write` targets the underlying unwrapped lvalue.
    fn stabilize_lvalue(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        lhs: TreeId,
        temps: &mut Vec<TreeId>,
    ) -> (TreeId, TreeId, TreeId) {
        let inner = tree_info::skip_parens(&ctx.trees, lhs);
        let pos = ctx.trees[inner].pos;
        match ctx.trees[inner].kind.clone() {
            TreeKind::TypeCast { expr, .. } => {
                let cast_ty = ctx.trees[inner].ty.unwrap_or(ctx.symtab.object_type);
                let (r1, r2, w) = self.stabilize_lvalue(ctx, expr, temps);
                let cr1 = Self::make_cast(ctx, pos, r1, cast_ty);
                let cr2 = Self::make_cast(ctx, pos, r2, cast_ty);
                (cr1, cr2, w)
            }
            TreeKind::Ident { .. } => {
                if let Some((acc_owner, target_sym, ref_super, base)) =
                    self.check_member_access(ctx, inner, 0)
                    && ctx.syms[target_sym].kind == Kind::Var
                    && let Some(accessor1) =
                        self.make_access_method(ctx, acc_owner, target_sym, 0, ref_super)
                {
                    let r1 = self.build_access_call(
                        ctx,
                        pos,
                        acc_owner,
                        target_sym,
                        base,
                        accessor1,
                        Vec::new(),
                    );
                    let r2 = if let Some((ao2, ts2, rs2, b2)) =
                        self.check_member_access(ctx, inner, 0)
                        && let Some(accessor2) = self.make_access_method(ctx, ao2, ts2, 0, rs2)
                    {
                        self.build_access_call(ctx, pos, ao2, ts2, b2, accessor2, Vec::new())
                    } else {
                        self.clone_tree(ctx, r1)
                    };
                    return (r1, r2, inner);
                }
                let t1 = self.translate(ctx, inner, None);
                let t2 = self.clone_tree(ctx, t1);
                let t3 = self.clone_tree(ctx, t1);
                (t1, t2, t3)
            }
            TreeKind::Select {
                selected,
                name,
                sym,
            } => {
                let sel_is_qual_super = matches!(
                    ctx.trees[selected].kind,
                    TreeKind::Select { name: sn, .. } if sn == ctx.names._super
                );
                let sel_is_type = tree_info::symbol(&ctx.trees, selected)
                    .is_some_and(|s| ctx.syms[s].kind == Kind::Typ);
                let (sel_r1, sel_r2, sel_w) = if sel_is_qual_super {
                    let s2 = self.clone_tree(ctx, selected);
                    let s3 = self.clone_tree(ctx, selected);
                    (selected, s2, s3)
                } else if sel_is_type {
                    let s1 = self.translate(ctx, selected, None);
                    let s2 = self.clone_tree(ctx, s1);
                    let s3 = self.clone_tree(ctx, s1);
                    (s1, s2, s3)
                } else {
                    self.abstract_rval_3(ctx, selected, None, temps)
                };
                let l_ty = ctx.trees[inner].ty;
                let make_sel = |ctx: &mut CompilerContext<'_>, sel: TreeId| {
                    ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: l_ty,
                        kind: TreeKind::Select {
                            selected: sel,
                            name,
                            sym,
                        },
                    })
                };
                let mut r1 = make_sel(ctx, sel_r1);
                let mut r2 = make_sel(ctx, sel_r2);
                let w = make_sel(ctx, sel_w);
                if let Some((acc_owner, target_sym, ref_super, base)) =
                    self.check_member_access(ctx, r1, 0)
                    && ctx.syms[target_sym].kind == Kind::Var
                    && let Some(accessor1) =
                        self.make_access_method(ctx, acc_owner, target_sym, 0, ref_super)
                {
                    r1 = self.build_access_call(
                        ctx,
                        pos,
                        acc_owner,
                        target_sym,
                        base,
                        accessor1,
                        Vec::new(),
                    );
                    if let Some((ao2, ts2, rs2, b2)) = self.check_member_access(ctx, r2, 0)
                        && let Some(accessor2) = self.make_access_method(ctx, ao2, ts2, 0, rs2)
                    {
                        r2 = self.build_access_call(ctx, pos, ao2, ts2, b2, accessor2, Vec::new());
                    }
                }
                (r1, r2, w)
            }
            TreeKind::Indexed { indexed, index } => {
                let (a1, a2, a3) = self.abstract_rval_3(ctx, indexed, None, temps);
                let int_ty = ctx.symtab.int_type;
                let (i1, i2, i3) = self.abstract_rval_3(ctx, index, Some(int_ty), temps);
                let l_ty = ctx.trees[inner].ty;
                let make_idx = |ctx: &mut CompilerContext<'_>, a: TreeId, i: TreeId| {
                    ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: l_ty,
                        kind: TreeKind::Indexed {
                            indexed: a,
                            index: i,
                        },
                    })
                };
                (
                    make_idx(ctx, a1, i1),
                    make_idx(ctx, a2, i2),
                    make_idx(ctx, a3, i3),
                )
            }
            _ => {
                let t1 = self.translate(ctx, inner, None);
                let t2 = self.clone_tree(ctx, t1);
                let t3 = self.clone_tree(ctx, t1);
                (t1, t2, t3)
            }
        }
    }

    fn make_boxed_assign(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        lhs_write: TreeId,
        rhs_val: TreeId,
        ty: TypeId,
    ) -> TreeId {
        if let Some((acc_owner, target_sym, ref_super, base)) =
            self.check_member_access(ctx, lhs_write, 2)
            && let Some(accessor) =
                self.make_access_method(ctx, acc_owner, target_sym, 2, ref_super)
        {
            return self.build_access_call(
                ctx,
                pos,
                acc_owner,
                target_sym,
                base,
                accessor,
                vec![rhs_val],
            );
        }
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::Assign {
                lhs: lhs_write,
                rhs: rhs_val,
            },
        })
    }

    fn lower_boxed_assign_op(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        op: AssignOp,
        lhs: TreeId,
        rhs: TreeId,
        lhs_ty: TypeId,
    ) -> TreeId {
        let mut temps = Vec::new();
        let (lhs_read, _, lhs_write) = self.stabilize_lvalue(ctx, lhs, &mut temps);
        let unboxed_ty = types::unboxed_type(ctx, lhs_ty);
        let unboxed_lhs = self.unbox_expr(ctx, lhs_read, unboxed_ty);
        let rhs_ty = ctx.trees[rhs].ty.unwrap_or(unboxed_ty);
        let unboxed_rhs = if !types::is_primitive(ctx, rhs_ty)
            && (op != AssignOp::PlusAsg
                || !types::is_same_type(ctx, lhs_ty, ctx.symtab.string_type))
        {
            let ur = types::unboxed_type(ctx, rhs_ty);
            self.unbox_expr(ctx, rhs, ur)
        } else {
            rhs
        };

        let bin_op = op.no_assign_op();
        let computed = Self::make_binary(ctx, pos, bin_op, unboxed_lhs, unboxed_rhs);
        let narrowed = if types::is_primitive(ctx, unboxed_ty) {
            Self::make_cast(ctx, pos, computed, unboxed_ty)
        } else {
            computed
        };
        let boxed = self.box_or_unbox(ctx, narrowed, Some(lhs_ty));
        let assign = self.make_boxed_assign(ctx, pos, lhs_write, boxed, lhs_ty);
        if temps.is_empty() {
            assign
        } else {
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(lhs_ty),
                kind: TreeKind::LetExpr {
                    defs: temps,
                    expr: assign,
                },
            })
        }
    }

    fn lower_boxed_inc_dec(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        op: UnaryOp,
        arg: TreeId,
        arg_ty: TypeId,
    ) -> TreeId {
        let mut temps = Vec::new();
        let (lhs_old, lhs_read, lhs_write) = self.stabilize_lvalue(ctx, arg, &mut temps);
        let is_post = matches!(op, UnaryOp::PostInc | UnaryOp::PostDec);
        let bin_op = if matches!(op, UnaryOp::PreInc | UnaryOp::PostInc) {
            BinaryOp::Plus
        } else {
            BinaryOp::Minus
        };
        let unboxed_ty = types::unboxed_type(ctx, arg_ty);

        if is_post {
            // `Lower.lowerBoxedPostop`: save `tmp2 = lval`, then perform `lval = box(unbox(lval) +/- 1)`
            // reading `lval` again, and yield `tmp2`.
            let old_name = self.fresh_name(ctx, "old");
            let old_sym = self.make_local_var(ctx, pos, old_name, arg_ty, flags::FINAL);
            temps.push(Self::make_var_decl(ctx, pos, old_sym, Some(lhs_old)));
            let unboxed = self.unbox_expr(ctx, lhs_read, unboxed_ty);
            let one = Self::make_int_lit(ctx, pos, 1);
            let next_val = Self::make_binary(ctx, pos, bin_op, unboxed, one);
            let narrowed = Self::make_cast(ctx, pos, next_val, unboxed_ty);
            let boxed = self.box_expr(ctx, narrowed, arg_ty);
            let assign = self.make_boxed_assign(ctx, pos, lhs_write, boxed, arg_ty);
            temps.push(
                ctx.trees
                    .alloc(TreeNode::new(pos, TreeKind::Exec { expr: assign })),
            );
            let old_id_2 = Self::make_ident(ctx, pos, old_sym);
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(arg_ty),
                kind: TreeKind::LetExpr {
                    defs: temps,
                    expr: old_id_2,
                },
            })
        } else {
            let unboxed = self.unbox_expr(ctx, lhs_read, unboxed_ty);
            let one = Self::make_int_lit(ctx, pos, 1);
            let next_val = Self::make_binary(ctx, pos, bin_op, unboxed, one);
            let narrowed = Self::make_cast(ctx, pos, next_val, unboxed_ty);
            let boxed = self.box_expr(ctx, narrowed, arg_ty);
            let assign = self.make_boxed_assign(ctx, pos, lhs_write, boxed, arg_ty);
            if temps.is_empty() {
                assign
            } else {
                ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(arg_ty),
                    kind: TreeKind::LetExpr {
                        defs: temps,
                        expr: assign,
                    },
                })
            }
        }
    }

    // ========================================================================
    // Varargs array packing (`Lower.translateArgs`)
    // ========================================================================

    fn pack_varargs(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        _pos: Pos,
        args: Vec<TreeId>,
        param_types: &[TypeId],
        varargs_element: Option<TypeId>,
    ) -> Vec<TreeId> {
        let Some(ve) = varargs_element else {
            return args
                .into_iter()
                .enumerate()
                .map(|(i, a)| {
                    let pt = param_types.get(i).copied();
                    self.translate(ctx, a, pt)
                })
                .collect();
        };
        let fixed_len = param_types.len().saturating_sub(1);
        let mut out = Vec::with_capacity(fixed_len + 1);
        let mut varargs_elems = Vec::new();
        for (i, a) in args.into_iter().enumerate() {
            if i < fixed_len {
                out.push(self.translate(ctx, a, param_types.get(i).copied()));
            } else {
                varargs_elems.push(self.translate(ctx, a, Some(ve)));
            }
        }
        let arr_pos = varargs_elems
            .first()
            .map_or(crate::util::NOPOS, |&e| ctx.trees[e].pos);
        let arr_ty = types::make_array_type(ctx, ve);
        let elem_tree = Self::make_type_tree(ctx, arr_pos, ve);
        let new_arr = ctx.trees.alloc(TreeNode {
            pos: arr_pos,
            end_pos: arr_pos,
            ty: Some(arr_ty),
            kind: TreeKind::NewArray {
                elemtype: Some(elem_tree),
                dims: Vec::new(),
                annotations: Vec::new(),
                dim_annotations: Vec::new(),
                elems: Some(varargs_elems),
            },
        });
        out.push(new_arr);
        out
    }

    // ========================================================================
    // Class & Constructor lowering
    // ========================================================================

    fn lower_class_decl(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        let TreeKind::ClassDecl {
            mut defs,
            sym: Some(csym),
            ..
        } = ctx.trees[tree].kind.clone()
        else {
            return tree;
        };
        let pos = ctx.trees[tree].pos;
        let class_start_pos = Self::start_pos(ctx, tree);

        // Anonymous enum constant subclasses (`Choice$1`, `Extras$1`) are `final` (not `static`)
        // in JVMS `InnerClasses`.
        if ctx.syms[csym].name == ctx.names.empty && (ctx.syms[csym].flags & flags::SYNTHETIC) == 0
        {
            let super_ty = types::supertype(ctx, ctx.syms[csym].ty);
            if ctx.types[super_ty]
                .tsym
                .is_some_and(|s| ctx.syms[s].is_enum())
            {
                ctx.syms[csym].flags &= !flags::STATIC;
            }
        }

        self.register_nest_member(ctx, csym, pos);
        let capture = self.prepare_class_capture(ctx, tree, csym);
        let prev_static_ctx = self.in_static_context;
        let prev_method = self.current_method;
        self.in_static_context = false;
        self.current_method = None;

        // Pre-synthesize enum / record members before translating method bodies.
        if ctx.syms[csym].is_enum() && ctx.syms[csym].name != ctx.names.empty {
            self.synthesize_enum_members(ctx, class_start_pos, csym, &mut defs);
        }
        if ctx.syms[csym].is_record() {
            self.synthesize_record_members(ctx, pos, csym, &mut defs);
        }

        // Prepend `val$x` field decls for inner/local/anonymous classes; `this$0` is deferred until
        // after lowering all members and nested classes (`Lower.shouldEmitOuterThis`).
        let mut synth_fields: Vec<TreeId> = Vec::new();
        for &(_, vf) in &capture.captured_fields {
            synth_fields.push(Self::make_var_decl(ctx, pos, vf, None));
        }
        let val_field_count = synth_fields.len();

        self.class_stack.push(ClassLowerState {
            class_sym: csym,
            class_pos: class_start_pos,
            access_pos: pos,
            capture: capture.clone(),
            assertions_disabled: None,
            has_access_methods: false,
            prepended_defs: Vec::new(),
            added_defs: Vec::new(),
            ctor_this_param: None,
            ctor_val_params: HashMap::new(),
            ctors_needing_outer_this: Vec::new(),
            pending_lambdas: HashMap::new(),
            lowered_lambdas: Vec::new(),
        });

        // Match `Flow.FlowAnalyzer.visitClassDef`: propagate checked exceptions thrown by
        // instance field initializers and instance initializer blocks onto anonymous class
        // constructors so `ClassWriter` emits the exact `Exceptions` attribute.
        if ctx.syms[csym].name == ctx.names.empty {
            Self::propagate_anon_init_throws(ctx, &defs);
        }

        // Pre-analyze captures of direct nested classes before translating this class's members
        // (including lambda bridge methods appended by `LambdaToMethod` that instantiate `new Inner(...)`),
        // so `TreeKind::NewClass` always sees `class_captures` for inner classes.
        for &def in &defs {
            if let TreeKind::ClassDecl {
                sym: Some(nsym), ..
            } = ctx.trees[def].kind
                && !self.class_captures.contains_key(&nsym)
            {
                let _ = self.prepare_class_capture(ctx, def, nsym);
            }
        }

        let mut kept_defs: Vec<TreeId> = Vec::with_capacity(synth_fields.len() + defs.len());
        kept_defs.extend(synth_fields);
        let mut regular_items: Vec<(Option<usize>, TreeId)> = Vec::with_capacity(defs.len());
        let mut lambda_items: Vec<(Pos, SymId, usize, TreeId)> = Vec::new();

        for def in defs {
            if matches!(ctx.trees[def].kind, TreeKind::ClassDecl { .. }) {
                regular_items.push((None, def));
                continue;
            }
            let slot = kept_defs.len();
            kept_defs.push(def);
            if let TreeKind::MethodDecl {
                sym: Some(msym), ..
            } = ctx.trees[def].kind
                && (ctx.syms[msym].flags & flags::LAMBDA_METHOD) != 0
            {
                lambda_items.push((ctx.trees[def].pos, msym, slot, def));
                if let Some(st) = self.class_stack.last_mut() {
                    st.pending_lambdas.insert(msym, (slot, def));
                }
            } else {
                regular_items.push((Some(slot), def));
            }
        }
        // `LambdaToMethod` appends synthetic `lambda$*` methods in reverse completion order;
        // lower them on demand at their `invokedynamic` call site (falling back to source-position
        // order for any unvisited lambda) so `access$NNN` numbering, interface `$assertionsDisabled`
        // placement, `$SwitchMap` line numbers, and `Lower.prunedTree` order match OpenJDK
        // (`Lower` before `LambdaToMethod`), while keeping `kept_defs` order intact for `Gen`.
        lambda_items.reverse();
        lambda_items.sort_by_key(|&(lpos, _, _, _)| {
            if lpos == crate::util::NOPOS {
                i32::MAX
            } else {
                lpos
            }
        });
        let mut lambda_cursor = 0usize;

        for (slot_opt, def) in regular_items {
            let def_pos = ctx.trees[def].pos;
            if def_pos != crate::util::NOPOS {
                while lambda_cursor < lambda_items.len() {
                    let (lpos, lsym, lslot, ldef) = lambda_items[lambda_cursor];
                    if lpos == crate::util::NOPOS || lpos >= def_pos {
                        break;
                    }
                    lambda_cursor += 1;
                    let still_pending = self
                        .class_stack
                        .last_mut()
                        .and_then(|st| st.pending_lambdas.remove(&lsym))
                        .is_some();
                    if still_pending {
                        let lowered = self.translate(ctx, ldef, None);
                        kept_defs[lslot] = lowered;
                    }
                }
            }
            let Some(slot) = slot_opt else {
                let _ = self.lower_class_decl(ctx, def);
                continue;
            };
            let is_static_member = match ctx.trees[def].kind {
                TreeKind::VarDecl { sym: Some(s), .. } => {
                    if (ctx.syms[s].flags & flags::SYNTHETIC) == 0 {
                        self.check_user_field_synthetic_conflict(ctx, ctx.trees[def].pos, csym, s);
                    }
                    ctx.syms[s].is_static()
                }
                TreeKind::Block { flags: bflags, .. } => (bflags & flags::STATIC) != 0,
                _ => false,
            };
            self.in_static_context = is_static_member;
            let lowered = self.translate(ctx, def, None);
            self.in_static_context = false;
            kept_defs[slot] = lowered;
        }
        while lambda_cursor < lambda_items.len() {
            let (_, lsym, lslot, ldef) = lambda_items[lambda_cursor];
            lambda_cursor += 1;
            let still_pending = self
                .class_stack
                .last_mut()
                .and_then(|st| st.pending_lambdas.remove(&lsym))
                .is_some();
            if still_pending {
                let lowered = self.translate(ctx, ldef, None);
                kept_defs[lslot] = lowered;
            }
        }
        if let Some(st) = self.class_stack.last_mut() {
            for (lslot, lowered) in std::mem::take(&mut st.lowered_lambdas) {
                kept_defs[lslot] = lowered;
            }
        }

        // Match `Lower.visitClassDef`: append this class to `translated` after lowering its
        // body defs (so anonymous/local/nested classes are generated before their enclosing class
        // and inherit the pre-enclosing-`<clinit>` `TreeMaker.pos`).
        self.translated.push(tree);

        let pruned = self.pruned_trees.remove(&csym).unwrap_or_default();
        PRUNED_TREES.with(|map| {
            if pruned.is_empty() {
                map.borrow_mut().remove(&csym);
            } else {
                map.borrow_mut().insert(csym, pruned);
            }
        });

        let state = self.class_stack.pop().unwrap();
        self.in_static_context = prev_static_ctx;
        self.current_method = prev_method;

        // OpenJDK runs `Lower` before `LambdaToMethod`, so `access$NNN` bridges, enum
        // `$values()`, and generated record methods entered in `members_field` precede
        // `lambda$*` / `$deserializeLambda$` methods in `ClassWriter`.
        if (state.has_access_methods || (ctx.syms[csym].flags & (flags::ENUM | flags::RECORD)) != 0)
            && let SymKind::Class(ref cdata) = ctx.syms[csym].detail
            && let Some(sc) = cdata.members_field
        {
            let deser_name = ctx.names.from_str("$deserializeLambda$");
            let syms = ctx.scopes.local_symbols(sc);
            let lambda_syms: Vec<(NameId, SymId)> = syms
                .into_iter()
                .filter(|&s| {
                    ctx.syms[s].kind == Kind::Mth
                        && ((ctx.syms[s].flags & flags::LAMBDA_METHOD) != 0
                            || ctx.syms[s].name == deser_name)
                })
                .map(|s| (ctx.syms[s].name, s))
                .collect();
            for (lname, lsym) in lambda_syms {
                ctx.scopes.remove(sc, lname, lsym);
                ctx.scopes.enter(sc, lname, lsym);
            }
        }
        let prepended_count = state.prepended_defs.len();
        if prepended_count > 0 {
            let mut new_kept =
                Vec::with_capacity(prepended_count + kept_defs.len() + state.added_defs.len());
            new_kept.extend(state.prepended_defs);
            new_kept.extend(kept_defs);
            kept_defs = new_kept;
        }
        kept_defs.extend(state.added_defs);

        // Enter `val$x` capture fields into `members_field` after lowering the class body
        // (`Lower.visitClassDef`), so `$assertionsDisabled` precedes `val$x` and `this$0`.
        for &(_, vf) in &capture.captured_fields {
            Self::enter_synthetic_field(ctx, pos, csym, vf);
        }

        // Finalize `this$0` field and constructor null-check / assignment (`Lower.shouldEmitOuterThis`).
        if let Some(tf) = capture.this_field {
            let stores_this = self.used_this_fields.contains(&tf)
                || types::is_subtype(ctx, ctx.syms[csym].ty, ctx.symtab.serializable_type);
            if stores_this {
                Self::enter_synthetic_field(ctx, pos, csym, tf);
                kept_defs.insert(
                    prepended_count + val_field_count,
                    Self::make_var_decl(ctx, pos, tf, None),
                );
            }
            for (body_block, insert_idx, cpos, psym) in state.ctors_needing_outer_this {
                let id = Self::make_ident(ctx, cpos, psym);
                let fty = types::erasure(ctx, ctx.syms[tf].ty);
                let nullchk_op = operators::resolve_unary(ctx, cpos, UnaryOp::NullChk, fty);
                let rhs = ctx.trees.alloc(TreeNode {
                    pos: cpos,
                    end_pos: cpos,
                    ty: Some(fty),
                    kind: TreeKind::Unary {
                        op: UnaryOp::NullChk,
                        arg: id,
                        operator: Some(nullchk_op),
                    },
                });
                let init_expr = if stores_this {
                    let this_expr = Self::make_this(ctx, cpos, csym);
                    let lhs = ctx.trees.alloc(TreeNode {
                        pos: cpos,
                        end_pos: cpos,
                        ty: Some(fty),
                        kind: TreeKind::Select {
                            selected: this_expr,
                            name: ctx.syms[tf].name,
                            sym: Some(tf),
                        },
                    });
                    ctx.trees.alloc(TreeNode {
                        pos: cpos,
                        end_pos: cpos,
                        ty: Some(fty),
                        kind: TreeKind::Assign { lhs, rhs },
                    })
                } else {
                    rhs
                };
                let stmt = ctx
                    .trees
                    .alloc(TreeNode::new(cpos, TreeKind::Exec { expr: init_expr }));
                if let TreeKind::Block {
                    stats: ref mut bstats,
                    ..
                } = ctx.trees[body_block].kind
                {
                    let idx = insert_idx.min(bstats.len());
                    bstats.insert(idx, stmt);
                }
            }
        }

        if let TreeKind::ClassDecl {
            defs: ref mut ds, ..
        } = ctx.trees[tree].kind
        {
            *ds = kept_defs;
        }
        tree
    }

    #[inline(never)]
    fn lower_ctor_params(
        &self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        msym: SymId,
        body: Option<TreeId>,
        params: &mut Vec<TreeId>,
        capture: &ClassCaptureInfo,
    ) -> CtorSynthParams {
        let csym = self.current_class_sym(ctx);
        let pos = ctx.trees[tree].pos;
        let is_enum = ctx.syms[csym].is_enum();
        let mut enum_params: Option<(SymId, SymId)> = None;
        let mut this_param: Option<(SymId, SymId)> = None;
        let mut cap_params: Vec<(SymId, SymId)> = Vec::new();

        // Match `TypeEnter`: anonymous classes extending a class (or diamond interface,
        // handled in `trans_types`) use `ANONCONSTR` so `ClassWriter` omits `Signature`
        // on `<init>`.
        if ctx.syms[csym].name == ctx.names.empty
            && types::interfaces(ctx, ctx.syms[csym].ty).is_empty()
        {
            ctx.syms[msym].flags |= flags::ANONCONSTR;
        }
        // Match `TypeEnter.AnonClassConstructorHelper.constructorSymbol`: forwarded
        // anonymous constructor parameters inherit `FINAL` (etc.) from the chosen
        // superclass constructor's formal parameters for `MethodParameters`.
        if (ctx.syms[msym].flags & flags::ANONCONSTR) != 0
            && let Some(b) = body
            && let TreeKind::Block { ref stats, .. } = ctx.trees[b].kind
            && let Some(&first_stmt) = stats.first()
            && let TreeKind::Exec { expr } = ctx.trees[first_stmt].kind
            && let TreeKind::Apply { meth, .. } = ctx.trees[expr].kind
            && let Some(super_ctor) = tree_info::symbol(&ctx.trees, meth)
            && let SymKind::Method(ref super_m) = ctx.syms[super_ctor].detail
        {
            let super_param_flags: Vec<u64> = super_m
                .params
                .iter()
                .map(|&p| ctx.syms[p].flags & flags::FINAL)
                .collect();
            let skip = usize::from((ctx.syms[msym].flags & flags::ANONCONSTR_BASED) != 0);
            for (&pt, sflag) in params.iter().skip(skip).zip(super_param_flags) {
                if sflag != 0
                    && let TreeKind::VarDecl { sym: Some(ps), .. } = ctx.trees[pt].kind
                {
                    ctx.syms[ps].flags |= sflag;
                }
            }
        }
        let mut prefix_params: Vec<(SymId, TreeId)> = Vec::new();
        let mut suffix_params: Vec<(SymId, TreeId)> = Vec::new();

        if is_enum {
            let n_name = ctx.names.from_str("$enum$name");
            let o_name = ctx.names.from_str("$enum$ordinal");
            let n_sym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::PARAMETER | flags::SYNTHETIC,
                name: n_name,
                owner: Some(msym),
                ty: ctx.symtab.string_type,
                erasure_field: Some(ctx.symtab.string_type),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos,
                    is_param: true,
                    ..Default::default()
                }),
            });
            let o_sym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::PARAMETER | flags::SYNTHETIC,
                name: o_name,
                owner: Some(msym),
                ty: ctx.symtab.int_type,
                erasure_field: Some(ctx.symtab.int_type),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos,
                    is_param: true,
                    ..Default::default()
                }),
            });
            prefix_params.push((n_sym, Self::make_var_decl(ctx, pos, n_sym, None)));
            prefix_params.push((o_sym, Self::make_var_decl(ctx, pos, o_sym, None)));
            enum_params = Some((n_sym, o_sym));
        }

        if let Some(tf) = capture.this_field {
            let fty = types::erasure(ctx, ctx.syms[tf].ty);
            let pname = if let Some(encl_cls) = capture.encl_class {
                Self::outer_this_name(ctx, encl_cls, msym)
            } else {
                ctx.syms[tf].name
            };
            let is_mandated = (ctx.syms[csym].flags & (flags::PRIVATE | flags::STATIC)) == 0;
            let outer_flag = if is_mandated {
                flags::MANDATED
            } else {
                flags::SYNTHETIC
            };
            let psym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::FINAL | flags::PARAMETER | outer_flag,
                name: pname,
                owner: Some(msym),
                ty: fty,
                erasure_field: Some(fty),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos,
                    is_param: true,
                    ..Default::default()
                }),
            });
            prefix_params.push((psym, Self::make_var_decl(ctx, pos, psym, None)));
            this_param = Some((tf, psym));
        }

        for &(_, vf) in &capture.captured_fields {
            let fty = types::erasure(ctx, ctx.syms[vf].ty);
            let pname = ctx.syms[vf].name;
            let psym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::FINAL | flags::PARAMETER | flags::SYNTHETIC,
                name: pname,
                owner: Some(msym),
                ty: fty,
                erasure_field: Some(fty),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos,
                    is_param: true,
                    ..Default::default()
                }),
            });
            suffix_params.push((psym, Self::make_var_decl(ctx, pos, psym, None)));
            cap_params.push((vf, psym));
        }

        if !prefix_params.is_empty() || !suffix_params.is_empty() {
            let mut new_param_trees =
                Vec::with_capacity(prefix_params.len() + params.len() + suffix_params.len());
            let mut extra_param_syms = Vec::with_capacity(prefix_params.len());
            let mut user_param_syms = Vec::with_capacity(params.len());
            let mut captured_param_syms = Vec::with_capacity(suffix_params.len());
            let mut new_arg_types = Vec::new();

            for (ps, pt) in prefix_params {
                extra_param_syms.push(ps);
                new_arg_types.push(ctx.syms[ps].ty);
                new_param_trees.push(pt);
            }
            for &pt in params.iter() {
                if let TreeKind::VarDecl { sym: Some(ps), .. } = ctx.trees[pt].kind {
                    user_param_syms.push(ps);
                    new_arg_types.push(types::erasure(ctx, ctx.syms[ps].ty));
                }
                new_param_trees.push(pt);
            }
            for (ps, pt) in suffix_params {
                captured_param_syms.push(ps);
                new_arg_types.push(ctx.syms[ps].ty);
                new_param_trees.push(pt);
            }

            *params = new_param_trees;
            let thrown = types::thrown_types(ctx, ctx.syms[msym].ty);
            let new_mtype = ctx.types.alloc_method(
                new_arg_types,
                ctx.symtab.void_type,
                thrown,
                ctx.symtab.method_class,
            );
            ctx.syms[msym].erasure_field = Some(new_mtype);
            ctx.trees[tree].ty = Some(new_mtype);
            if let SymKind::Method(ref mut m) = ctx.syms[msym].detail {
                m.extra_params = extra_param_syms;
                m.params = user_param_syms;
                m.captured_locals = captured_param_syms;
            }
        }

        CtorSynthParams {
            enum_params,
            this_param,
            cap_params,
        }
    }

    #[inline(never)]
    fn patch_ctor_body(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        b: TreeId,
        pos: i32,
        synth: CtorSynthParams,
    ) {
        let csym = self.current_class_sym(ctx);
        let CtorSynthParams {
            enum_params,
            this_param,
            cap_params,
        } = synth;
        let mut new_stats = match &ctx.trees[b].kind {
            TreeKind::Block { stats, .. } => stats.clone(),
            _ => return,
        };
        let ctor_call_idx = new_stats.iter().position(|&s| {
            tree_info::is_self_call(&ctx.trees, s, &ctx.names)
                || tree_info::is_super_call(&ctx.trees, s, &ctx.names)
        });
        let is_self_call = ctor_call_idx
            .is_some_and(|i| tree_info::is_self_call(&ctx.trees, new_stats[i], &ctx.names));
        let is_super_call = ctor_call_idx
            .is_some_and(|i| tree_info::is_super_call(&ctx.trees, new_stats[i], &ctx.names));

        // Match `Attr.visitMethodDef`: an implicit `super();` synthesized by `Attr`
        // belongs at `tree.body.pos` (the `{` token), not the constructor header's pos.
        if let Some(ci) = ctor_call_idx
            && is_super_call
            && ctx.trees[new_stats[ci]].pos == pos
            && ctx.trees[b].pos != pos
            && let TreeKind::Exec { expr: call_id } = ctx.trees[new_stats[ci]].kind
            && let TreeKind::Apply { meth, ref args, .. } = ctx.trees[call_id].kind
            && args.is_empty()
        {
            let bpos = ctx.trees[b].pos;
            ctx.trees[new_stats[ci]].pos = bpos;
            ctx.trees[call_id].pos = bpos;
            ctx.trees[meth].pos = bpos;
        }

        // Forward synthetic params to `this(...)` or `super(...)` call, or synthesize
        // `super($enum$name, $enum$ordinal)` for enum constructors lacking an explicit call.
        if let Some(ci) = ctor_call_idx
            && (is_self_call || is_super_call)
            && let TreeKind::Exec { expr: call_id } = ctx.trees[new_stats[ci]].kind
            && matches!(ctx.trees[call_id].kind, TreeKind::Apply { .. })
        {
            let mut prefix_fwd = Vec::new();
            let mut suffix_fwd = Vec::new();
            if let Some((nsym, osym)) = enum_params {
                prefix_fwd.push(Self::make_ident(ctx, pos, nsym));
                prefix_fwd.push(Self::make_ident(ctx, pos, osym));
            }
            if is_self_call {
                if let Some((_, tpsym)) = this_param {
                    prefix_fwd.push(Self::make_ident(ctx, pos, tpsym));
                }
                for &(_, cpsym) in &cap_params {
                    suffix_fwd.push(Self::make_ident(ctx, pos, cpsym));
                }
            }
            if let TreeKind::Apply {
                args: ref mut cargs,
                ..
            } = ctx.trees[call_id].kind
            {
                if !prefix_fwd.is_empty() {
                    let mut combined = prefix_fwd;
                    combined.append(cargs);
                    *cargs = combined;
                }
                cargs.extend(suffix_fwd);
            }
        } else if let Some((nsym, osym)) = enum_params {
            let bpos = ctx.trees[b].pos;
            let enum_ctor = Self::lookup_method(
                ctx,
                ctx.symtab.enum_type,
                ctx.names.init,
                &[ctx.symtab.string_type, ctx.symtab.int_type],
                ctx.symtab.void_type,
                false,
            );
            let super_ident = ctx.trees.alloc(TreeNode {
                pos: bpos,
                end_pos: bpos,
                ty: Some(ctx.syms[enum_ctor].ty),
                kind: TreeKind::Ident {
                    name: ctx.names._super,
                    sym: Some(enum_ctor),
                },
            });
            let name_arg = Self::make_ident(ctx, bpos, nsym);
            let ord_arg = Self::make_ident(ctx, bpos, osym);
            let super_call = ctx.trees.alloc(TreeNode {
                pos: bpos,
                end_pos: bpos,
                ty: Some(ctx.symtab.void_type),
                kind: TreeKind::Apply {
                    typeargs: Vec::new(),
                    meth: super_ident,
                    args: vec![name_arg, ord_arg],
                    varargs_element: None,
                    poly_kind: PolyKind::Standalone,
                },
            });
            let super_stmt = ctx
                .trees
                .alloc(TreeNode::new(bpos, TreeKind::Exec { expr: super_call }));
            new_stats.insert(0, super_stmt);
        }

        // Initialize `this.val$x = val$x;` and `this$0` immediately before `super(...)`
        // wrapped in a `Block` at `mdef.body.pos` (`Lower.visitClassDef`:
        // `TreeInfo.mapSuperCalls(mdef.body, supercall -> make.Block(0, initializer.append(supercall)))`).
        if !is_self_call && (this_param.is_some() || !cap_params.is_empty()) {
            let body_pos = ctx.trees[b].pos;
            let mut pre_init = Vec::new();
            for (vf, psym) in cap_params {
                let fty = types::erasure(ctx, ctx.syms[vf].ty);
                let this_expr = Self::make_this(ctx, body_pos, csym);
                let lhs = ctx.trees.alloc(TreeNode {
                    pos: body_pos,
                    end_pos: body_pos,
                    ty: Some(fty),
                    kind: TreeKind::Select {
                        selected: this_expr,
                        name: ctx.syms[vf].name,
                        sym: Some(vf),
                    },
                });
                let rhs = Self::make_ident(ctx, body_pos, psym);
                let asg = ctx.trees.alloc(TreeNode {
                    pos: body_pos,
                    end_pos: body_pos,
                    ty: Some(fty),
                    kind: TreeKind::Assign { lhs, rhs },
                });
                pre_init.push(
                    ctx.trees
                        .alloc(TreeNode::new(body_pos, TreeKind::Exec { expr: asg })),
                );
            }
            let outer_this_insert_idx = pre_init.len();
            if let Some(super_idx) = new_stats
                .iter()
                .position(|&st| tree_info::is_super_call(&ctx.trees, st, &ctx.names))
            {
                let super_stmt = new_stats[super_idx];
                pre_init.push(super_stmt);
                let wrapper = ctx.trees.alloc(TreeNode {
                    pos: body_pos,
                    end_pos: crate::util::NOPOS,
                    ty: None,
                    kind: TreeKind::Block {
                        flags: 0,
                        stats: pre_init,
                        endpos: crate::util::NOPOS,
                    },
                });
                new_stats[super_idx] = wrapper;
                if let Some((_, psym)) = this_param
                    && let Some(st) = self.class_stack.last_mut()
                {
                    st.ctors_needing_outer_this.push((
                        wrapper,
                        outer_this_insert_idx,
                        body_pos,
                        psym,
                    ));
                }
            } else {
                if let Some((_, psym)) = this_param
                    && let Some(st) = self.class_stack.last_mut()
                {
                    st.ctors_needing_outer_this
                        .push((b, outer_this_insert_idx, body_pos, psym));
                }
                pre_init.append(&mut new_stats);
                new_stats = pre_init;
            }
        }

        if let TreeKind::Block {
            stats: ref mut ss, ..
        } = ctx.trees[b].kind
        {
            *ss = new_stats;
        }
    }

    #[inline(never)]
    fn lower_method_decl(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        let (name, mut params, body, sym) = match &ctx.trees[tree].kind {
            TreeKind::MethodDecl {
                name,
                params,
                body,
                sym,
                ..
            } => (*name, params.clone(), *body, *sym),
            _ => return tree,
        };
        let pos = ctx.trees[tree].pos;
        let prev_method = self.current_method;
        let prev_ret = self.current_return_type;
        self.current_method = sym;

        let ret_ty = sym.map(|s| {
            let e = types::erasure(ctx, ctx.syms[s].ty);
            types::return_type(ctx, e)
        });
        self.current_return_type = ret_ty;

        let is_ctor = name == ctx.names.init;

        let (ctor_synth, cap_val_map) = if is_ctor && let Some(msym) = sym {
            let capture = self
                .class_stack
                .last()
                .map(|s| s.capture.clone())
                .unwrap_or_default();
            let synth = self.lower_ctor_params(ctx, tree, msym, body, &mut params, &capture);
            let mut map = HashMap::new();
            for (&(orig_local, _), &(_, psym)) in
                capture.captured_fields.iter().zip(synth.cap_params.iter())
            {
                map.insert(orig_local, psym);
            }
            (Some(synth), map)
        } else {
            (None, HashMap::new())
        };

        let mut lambda_outer_this_param: Option<SymId> = None;
        if !is_ctor
            && let Some(msym) = sym
            && (ctx.syms[msym].flags & (flags::STATIC | flags::LAMBDA_METHOD))
                == (flags::STATIC | flags::LAMBDA_METHOD)
            && let Some(encl_cls) = self.class_stack.last().and_then(|s| s.capture.encl_class)
            && let Some(&first_pt) = params.first()
            && let TreeKind::VarDecl {
                sym: Some(psym), ..
            } = ctx.trees[first_pt].kind
            && ctx.names.as_str(ctx.syms[psym].name).starts_with("this$")
        {
            let p_erased = types::erasure(ctx, ctx.syms[psym].ty);
            let e_erased = types::erasure(ctx, ctx.syms[encl_cls].ty);
            if types::is_same_type(ctx, p_erased, e_erased) {
                lambda_outer_this_param = Some(psym);
            }
        }

        let (prev_ctor_this, prev_ctor_vals) = self
            .class_stack
            .last_mut()
            .map(|s| {
                let prev_this = s.ctor_this_param;
                let prev_vals = std::mem::replace(&mut s.ctor_val_params, cap_val_map);
                s.ctor_this_param = ctor_synth
                    .as_ref()
                    .and_then(|cs| cs.this_param.map(|(_, psym)| psym))
                    .or(lambda_outer_this_param);
                (prev_this, prev_vals)
            })
            .unwrap_or_default();
        let prev_static_ctx = self.in_static_context;
        self.in_static_context =
            sym.is_some_and(|s| ctx.syms[s].is_static()) && lambda_outer_this_param.is_none();
        let lowered_body = body.map(|b| self.translate(ctx, b, None));
        self.in_static_context = prev_static_ctx;
        if let Some(s) = self.class_stack.last_mut() {
            s.ctor_this_param = prev_ctor_this;
            s.ctor_val_params = prev_ctor_vals;
        }

        if let Some(synth) = ctor_synth
            && let Some(b) = lowered_body
        {
            self.patch_ctor_body(ctx, b, pos, synth);
        }

        if let TreeKind::MethodDecl {
            params: ref mut ps,
            body: ref mut bd,
            ..
        } = ctx.trees[tree].kind
        {
            *ps = params;
            *bd = lowered_body;
        }

        self.current_method = prev_method;
        self.current_return_type = prev_ret;
        tree
    }

    // ========================================================================
    // Main recursive AST visitor
    // ========================================================================

    fn translate_list(&mut self, ctx: &mut CompilerContext<'_>, list: Vec<TreeId>) -> Vec<TreeId> {
        list.into_iter()
            .map(|t| self.translate(ctx, t, None))
            .collect()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "1:1 javac Lower.java visitor across all JCTree variants"
    )]
    fn translate(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let res = match &ctx.trees[tree].kind {
            TreeKind::ClassDecl { .. } => {
                // Local class inside a method body: flatten into `self.translated` and replace with `Skip`.
                let pos = ctx.trees[tree].pos;
                let _ = self.lower_class_decl(ctx, tree);
                ctx.trees.alloc(TreeNode::new(pos, TreeKind::Skip))
            }
            TreeKind::MethodDecl { .. } => self.lower_method_decl(ctx, tree),
            TreeKind::VarDecl { init, sym, .. } => {
                let (init, sym) = (*init, *sym);
                let var_ty = sym
                    .map(|s| types::erasure(ctx, ctx.syms[s].ty))
                    .or(ctx.trees[tree].ty);
                let new_init = init.map(|e| self.translate(ctx, e, var_ty));
                if let TreeKind::VarDecl {
                    init: ref mut ini, ..
                } = ctx.trees[tree].kind
                {
                    *ini = new_init;
                }
                tree
            }
            TreeKind::Block { stats, .. } => {
                let stats = stats.clone();
                let new_stats = self.translate_list(ctx, stats);
                if let TreeKind::Block {
                    stats: ref mut ss, ..
                } = ctx.trees[tree].kind
                {
                    *ss = new_stats;
                }
                tree
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                let (var, expr, body) = (*var, *expr, *body);
                self.lower_enhanced_for(ctx, tree, var, expr, body)
            }
            TreeKind::WhileLoop { cond, body } => {
                let (cond, body) = (*cond, *body);
                let nc = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
                let nb = self.translate(ctx, body, None);
                if let TreeKind::WhileLoop {
                    cond: ref mut c,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *c = nc;
                    *b = nb;
                }
                tree
            }
            TreeKind::DoWhileLoop { body, cond } => {
                let (body, cond) = (*body, *cond);
                let nb = self.translate(ctx, body, None);
                let nc = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
                if let TreeKind::DoWhileLoop {
                    body: ref mut b,
                    cond: ref mut c,
                } = ctx.trees[tree].kind
                {
                    *b = nb;
                    *c = nc;
                }
                tree
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                let init = init.clone();
                let cond = *cond;
                let step = step.clone();
                let body = *body;
                let ni = self.translate_list(ctx, init);
                let nc = cond.map(|c| self.translate(ctx, c, Some(ctx.symtab.boolean_type)));
                let ns = self.translate_list(ctx, step);
                let nb = self.translate(ctx, body, None);
                if let TreeKind::ForLoop {
                    init: ref mut i,
                    cond: ref mut c,
                    step: ref mut s,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *i = ni;
                    *c = nc;
                    *s = ns;
                    *b = nb;
                }
                tree
            }
            TreeKind::LabeledStatement { body, .. } => {
                let body = *body;
                let nb = self.translate(ctx, body, None);
                if let TreeKind::LabeledStatement {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = nb;
                }
                tree
            }
            TreeKind::Switch {
                selector,
                cases,
                pattern_switch,
                ..
            } => {
                let (selector, pattern_switch) = (*selector, *pattern_switch);
                let cases = cases.clone();
                self.lower_switch(ctx, tree, selector, cases, pattern_switch, false)
            }
            TreeKind::SwitchExpression {
                selector,
                cases,
                pattern_switch,
                ..
            } => {
                let (selector, pattern_switch) = (*selector, *pattern_switch);
                let cases = cases.clone();
                let sw_ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.object_type);
                self.switch_expr_types.push(sw_ty);
                let res = self.lower_switch(ctx, tree, selector, cases, pattern_switch, true);
                self.switch_expr_types.pop();
                res
            }
            TreeKind::Case {
                labels,
                guard,
                stats,
                ..
            } => {
                let labels = labels.clone();
                let guard = *guard;
                let stats = stats.clone();
                let nl = self.translate_list(ctx, labels);
                let ng = guard.map(|g| self.translate(ctx, g, Some(ctx.symtab.boolean_type)));
                let ns = self.translate_list(ctx, stats);
                if let TreeKind::Case {
                    labels: ref mut ls,
                    guard: ref mut g,
                    stats: ref mut ss,
                    ..
                } = ctx.trees[tree].kind
                {
                    *ls = nl;
                    *g = ng;
                    *ss = ns;
                }
                tree
            }
            TreeKind::Try { .. } => return self.translate_try(ctx, tree, target),
            TreeKind::Catch { param, body } => {
                let (param, body) = (*param, *body);
                let nb = self.translate(ctx, body, None);
                if let TreeKind::Catch {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = nb;
                }
                let _ = param;
                tree
            }
            TreeKind::Synchronized { lock, body } => {
                let (lock, body) = (*lock, *body);
                let nl = self.translate(ctx, lock, None);
                let nb = self.translate(ctx, body, None);
                if let TreeKind::Synchronized {
                    lock: ref mut l,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *l = nl;
                    *b = nb;
                }
                tree
            }
            TreeKind::If { .. } => self.translate_if(ctx, tree),
            TreeKind::Conditional { .. } => return self.translate_conditional(ctx, tree, target),
            TreeKind::Assert { .. } => self.translate_assert(ctx, tree),
            TreeKind::Exec { expr } => {
                let expr = *expr;
                let ne = self.translate(ctx, expr, None);
                if let TreeKind::Exec { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                tree
            }
            TreeKind::Return { expr } => {
                let expr = *expr;
                let rpt = self.current_return_type;
                let ne = expr.map(|e| self.translate(ctx, e, rpt));
                if let TreeKind::Return { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                tree
            }
            TreeKind::Yield {
                value,
                target: ytarget,
            } => {
                let (value, ytarget) = (*value, *ytarget);
                let ypt = self.switch_expr_types.last().copied();
                let nv = self.translate(ctx, value, ypt);
                let new_target = ytarget.map(|t| *self.target_remap.get(&t).unwrap_or(&t));
                if let TreeKind::Yield {
                    value: ref mut v,
                    target: ref mut t,
                } = ctx.trees[tree].kind
                {
                    *v = nv;
                    *t = new_target;
                }
                tree
            }
            TreeKind::Break {
                target: btarget, ..
            } => {
                if let Some(t) = *btarget
                    && let Some(&remapped) = self.target_remap.get(&t)
                    && let TreeKind::Break {
                        target: ref mut bt, ..
                    } = ctx.trees[tree].kind
                {
                    *bt = Some(remapped);
                }
                tree
            }
            TreeKind::Continue {
                target: ctarget, ..
            } => {
                if let Some(t) = *ctarget
                    && let Some(&remapped) = self.target_remap.get(&t)
                    && let TreeKind::Continue {
                        target: ref mut ct, ..
                    } = ctx.trees[tree].kind
                {
                    *ct = Some(remapped);
                }
                tree
            }
            TreeKind::Throw { expr } => {
                let expr = *expr;
                let ne = self.translate(ctx, expr, None);
                if let TreeKind::Throw { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                tree
            }
            TreeKind::Apply { .. } => return self.translate_apply(ctx, tree, target),
            TreeKind::NewClass { .. } => self.translate_new_class(ctx, tree),
            TreeKind::NewArray { dims, elems, .. } => {
                let dims = dims.clone();
                let elems = elems.clone();
                let nd: Vec<TreeId> = dims
                    .into_iter()
                    .map(|d| self.translate(ctx, d, Some(ctx.symtab.int_type)))
                    .collect();
                let elem_ty = ctx.trees[tree].ty.and_then(|t| types::elemtype(ctx, t));
                let ne = elems.map(|es| {
                    es.into_iter()
                        .map(|e| self.translate(ctx, e, elem_ty))
                        .collect()
                });
                if let TreeKind::NewArray {
                    dims: ref mut d,
                    elems: ref mut e,
                    ..
                } = ctx.trees[tree].kind
                {
                    *d = nd;
                    *e = ne;
                }
                tree
            }
            TreeKind::Assign { .. } => return self.translate_assign(ctx, tree, target),
            TreeKind::AssignOp { .. } => return self.translate_assign_op(ctx, tree, target),
            TreeKind::Unary { .. } => return self.translate_unary(ctx, tree, target),
            TreeKind::Binary { .. } => self.translate_binary(ctx, tree),
            TreeKind::TypeCast { clazz, expr } => {
                let (clazz, expr) = (*clazz, *expr);
                let cast_ty = ctx.trees[tree].ty;
                let ne = self.translate(ctx, expr, cast_ty);
                if let TreeKind::TypeCast {
                    clazz: _,
                    expr: ref mut e,
                } = ctx.trees[tree].kind
                {
                    *e = ne;
                }
                let _ = clazz;
                tree
            }
            TreeKind::InstanceOf { expr, .. } => {
                let expr = *expr;
                let ne = self.translate(ctx, expr, None);
                if let TreeKind::InstanceOf {
                    expr: ref mut e, ..
                } = ctx.trees[tree].kind
                {
                    *e = ne;
                }
                tree
            }
            TreeKind::Indexed { indexed, index } => {
                let (indexed, index) = (*indexed, *index);
                if self.is_chainable_postfix(ctx, indexed) {
                    return self.translate_postfix_chain(ctx, tree, target);
                }
                let na = self.translate(ctx, indexed, None);
                let ni = self.translate(ctx, index, Some(ctx.symtab.int_type));
                if let TreeKind::Indexed {
                    indexed: ref mut a,
                    index: ref mut i,
                } = ctx.trees[tree].kind
                {
                    *a = na;
                    *i = ni;
                }
                tree
            }
            TreeKind::Select { .. } => return self.translate_select(ctx, tree, target),
            TreeKind::Ident { sym: Some(s), .. } => {
                let s = *s;
                return self.translate_ident(ctx, tree, s, target);
            }
            TreeKind::Parens { expr } => {
                let expr = *expr;
                let ne = self.translate(ctx, expr, target);
                if let TreeKind::Parens { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                ctx.trees[tree].ty = ctx.trees[ne].ty;
                return tree;
            }
            TreeKind::LetExpr { defs, expr } => {
                let defs = defs.clone();
                let expr = *expr;
                let nd = self.translate_list(ctx, defs);
                let ne = self.translate(ctx, expr, target);
                if let TreeKind::LetExpr {
                    defs: ref mut d,
                    expr: ref mut e,
                } = ctx.trees[tree].kind
                {
                    *d = nd;
                    *e = ne;
                }
                ctx.trees[tree].ty = ctx.trees[ne].ty;
                return tree;
            }
            _ => tree,
        };

        self.box_or_unbox(ctx, res, target)
    }

    #[inline(never)]
    fn translate_try(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let TreeKind::Try {
            resources,
            body,
            catchers,
            finalizer,
            finally_can_complete_normally,
        } = &ctx.trees[tree].kind
        else {
            return self.box_or_unbox(ctx, tree, target);
        };
        let resources = resources.clone();
        let body = *body;
        let catchers = catchers.clone();
        let finalizer = *finalizer;
        let finally_can_complete_normally = *finally_can_complete_normally;
        let pos = ctx.trees[tree].pos;
        if !resources.is_empty() {
            let twr_block = self.make_twr_block(ctx, pos, &resources, body, 0);
            if catchers.is_empty() && finalizer.is_none() {
                return self.translate(ctx, twr_block, None);
            }
            let outer = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Try {
                    resources: Vec::new(),
                    body: twr_block,
                    catchers,
                    finalizer,
                    finally_can_complete_normally,
                },
            ));
            return self.translate(ctx, outer, None);
        }

        // `Lower.visitTry`: elide empty-finally and empty-body try blocks.
        let has_body = match ctx.trees[body].kind {
            TreeKind::Block { ref stats, .. } => !stats.is_empty(),
            _ => true,
        };
        let has_catchers = !catchers.is_empty();
        let has_finally = finalizer.is_some_and(|f| match ctx.trees[f].kind {
            TreeKind::Block { ref stats, .. } => !stats.is_empty(),
            _ => true,
        });
        if !has_catchers && !has_finally {
            return self.translate(ctx, body, None);
        }
        if !has_body {
            return if let Some(fin) = finalizer
                && has_finally
            {
                self.translate(ctx, fin, None)
            } else {
                self.translate(ctx, body, None)
            };
        }

        let lowered_body = self.translate(ctx, body, None);
        let lc = self.translate_list(ctx, catchers);
        let lf = finalizer.map(|f| self.translate(ctx, f, None));
        if let TreeKind::Try {
            body: ref mut bd,
            catchers: ref mut cs,
            finalizer: ref mut fnz,
            ..
        } = ctx.trees[tree].kind
        {
            *bd = lowered_body;
            *cs = lc;
            *fnz = lf;
        }
        self.box_or_unbox(ctx, tree, target)
    }

    #[inline(never)]
    fn translate_if(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        let mut frames = Vec::new();
        let mut cur = tree;
        let mut tail_else: Option<TreeId> = None;
        let mut pruned_conds: Vec<TreeId> = Vec::new();
        loop {
            let TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } = ctx.trees[cur].kind
            else {
                unreachable!();
            };
            let nc = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
            let const_bool = ctx.trees[nc]
                .ty
                .and_then(|t| ctx.types[t].metadata.const_value.as_ref())
                .and_then(|cv| match cv {
                    ConstValue::Int(v) => Some(*v != 0),
                    _ => None,
                });
            if const_bool == Some(true) && elsepart.is_none_or(|e| Self::no_class_def_in(ctx, e)) {
                tail_else = Some(self.translate(ctx, thenpart, None));
                pruned_conds.push(nc);
                break;
            }
            if const_bool == Some(false) && Self::no_class_def_in(ctx, thenpart) {
                pruned_conds.push(nc);
                match elsepart {
                    Some(e) if matches!(ctx.trees[e].kind, TreeKind::If { .. }) => {
                        cur = e;
                        continue;
                    }
                    Some(e) => {
                        tail_else = Some(self.translate(ctx, e, None));
                        break;
                    }
                    None => {
                        tail_else = Some(
                            ctx.trees
                                .alloc(TreeNode::new(ctx.trees[cur].pos, TreeKind::Skip)),
                        );
                        break;
                    }
                }
            }
            let nt = self.translate(ctx, thenpart, None);
            if let TreeKind::If {
                cond: ref mut c,
                thenpart: ref mut t,
                ..
            } = ctx.trees[cur].kind
            {
                *c = nc;
                *t = nt;
            }
            frames.push(cur);
            match elsepart {
                Some(e) if matches!(ctx.trees[e].kind, TreeKind::If { .. }) => {
                    cur = e;
                }
                Some(e) => {
                    tail_else = Some(self.translate(ctx, e, None));
                    break;
                }
                None => break,
            }
        }
        if !pruned_conds.is_empty() {
            let cur_cls = self.current_class_sym(ctx);
            for pc in pruned_conds.into_iter().rev() {
                self.add_pruned_info(cur_cls, pc);
            }
        }
        let mut acc = tail_else;
        for if_tree in frames.into_iter().rev() {
            if let TreeKind::If {
                elsepart: ref mut e,
                ..
            } = ctx.trees[if_tree].kind
            {
                *e = acc;
            }
            acc = Some(if_tree);
        }
        acc.unwrap_or(tree)
    }

    #[inline(never)]
    fn translate_conditional(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let TreeKind::Conditional {
            cond,
            truepart,
            falsepart,
            ..
        } = ctx.trees[tree].kind
        else {
            return self.box_or_unbox(ctx, tree, target);
        };
        let cty = ctx.trees[tree].ty;
        let nc = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
        let const_bool = ctx.trees[nc]
            .ty
            .and_then(|t| ctx.types[t].metadata.const_value.as_ref())
            .and_then(|cv| match cv {
                ConstValue::Int(v) => Some(*v != 0),
                _ => None,
            });
        let can_prune = match const_bool {
            Some(true) => Self::no_class_def_in(ctx, falsepart),
            Some(false) => Self::no_class_def_in(ctx, truepart),
            None => false,
        };
        if can_prune && let Some(b) = const_bool {
            let chosen = if b { truepart } else { falsepart };
            let res = self.translate(ctx, chosen, cty);
            let cur_cls = self.current_class_sym(ctx);
            self.add_pruned_info(cur_cls, nc);
            if let Some(target_ty) = cty
                && let Some(res_ty) = ctx.trees[res].ty
                && types::is_primitive(ctx, target_ty)
                && types::is_primitive(ctx, res_ty)
                && ctx.types[res_ty].tag != ctx.types[target_ty].tag
            {
                let pos = ctx.trees[tree].pos;
                let coerced_ty = if ctx.types[res_ty].metadata.const_value.is_some() {
                    crate::comp::const_fold::coerce(ctx, res_ty, target_ty)
                } else {
                    target_ty
                };
                let clazz = Self::make_type_tree(ctx, pos, target_ty);
                let cast = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: ctx.trees[tree].end_pos,
                    ty: Some(coerced_ty),
                    kind: TreeKind::TypeCast { clazz, expr: res },
                });
                return self.box_or_unbox(ctx, cast, target);
            }
            return self.box_or_unbox(ctx, res, target);
        }
        let nt = self.translate(ctx, truepart, cty);
        let nf = self.translate(ctx, falsepart, cty);
        if let TreeKind::Conditional {
            cond: ref mut c,
            truepart: ref mut t,
            falsepart: ref mut f,
            ..
        } = ctx.trees[tree].kind
        {
            *c = nc;
            *t = nt;
            *f = nf;
        }
        self.box_or_unbox(ctx, tree, target)
    }

    #[inline(never)]
    fn translate_assert(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        let TreeKind::Assert { cond, detail } = ctx.trees[tree].kind else {
            return tree;
        };
        let pos = ctx.trees[tree].pos;
        let nc = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
        let const_bool = ctx.trees[nc]
            .ty
            .and_then(|t| ctx.types[t].metadata.const_value.as_ref())
            .and_then(|cv| match cv {
                ConstValue::Int(v) => Some(*v != 0),
                _ => None,
            });
        // `Lower.visitAssert`: constant-true assertion is pruned without creating
        // `$assertionsDisabled`.
        if const_bool == Some(true) {
            return ctx.trees.alloc(TreeNode::new(pos, TreeKind::Skip));
        }
        let ad_sym = self.get_or_make_assertions_disabled(ctx, pos);
        let nd = detail.map(|d| self.translate(ctx, d, None));

        // `if (!$assertionsDisabled && !cond) throw new AssertionError(detail);`
        let ad_ident = Self::make_ident(ctx, pos, ad_sym);
        let not_ad = Self::make_unary(ctx, pos, UnaryOp::Not, ad_ident);
        let full_cond = if const_bool == Some(false) {
            not_ad
        } else {
            let not_cond = Self::make_unary(ctx, pos, UnaryOp::Not, nc);
            Self::make_binary(ctx, pos, BinaryOp::And, not_ad, not_cond)
        };

        let ae_ty = ctx.symtab.assertion_error_type;
        let (ctor_params, ctor_args): (Vec<TypeId>, Vec<TreeId>) = if let Some(d) = nd {
            let dty = ctx.trees[d].ty.unwrap_or(ctx.symtab.object_type);
            let pty = match ctx.types[dty].tag {
                TypeTag::Boolean
                | TypeTag::Char
                | TypeTag::Int
                | TypeTag::Long
                | TypeTag::Float
                | TypeTag::Double => dty,
                TypeTag::Byte | TypeTag::Short => ctx.symtab.int_type,
                _ => ctx.symtab.object_type,
            };
            (vec![pty], vec![d])
        } else {
            (Vec::new(), Vec::new())
        };
        let ae_ctor = Self::lookup_method(
            ctx,
            ae_ty,
            ctx.names.init,
            &ctor_params,
            ctx.symtab.void_type,
            false,
        );
        let ae_clazz = Self::make_type_tree(ctx, pos, ae_ty);
        let new_ae = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ae_ty),
            kind: TreeKind::NewClass {
                encl: None,
                typeargs: Vec::new(),
                clazz: ae_clazz,
                args: ctor_args,
                def: None,
                constructor: Some(ae_ctor),
                varargs_element: None,
                constructor_type: Some(ctx.syms[ae_ctor].ty),
                poly_kind: PolyKind::Standalone,
            },
        });
        let throw_ae = ctx
            .trees
            .alloc(TreeNode::new(pos, TreeKind::Throw { expr: new_ae }));
        ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::If {
                cond: full_cond,
                thenpart: throw_ae,
                elsepart: None,
            },
        ))
    }

    #[inline(never)]
    fn translate_apply(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let (meth, args, varargs_element) = match &ctx.trees[tree].kind {
            TreeKind::Apply {
                meth,
                args,
                varargs_element,
                ..
            } => (*meth, args.clone(), *varargs_element),
            _ => return self.box_or_unbox(ctx, tree, target),
        };
        if self.is_chainable_postfix(ctx, tree) && self.is_chainable_postfix(ctx, meth) {
            return self.translate_postfix_chain(ctx, tree, target);
        }
        let pos = ctx.trees[tree].pos;
        // Check for qualified `Outer.super.m(...)` or cross-package `protected` `m(...)`
        // -> `acc_owner.access$NNN([base], args...)`.
        // Translate args BEFORE creating the access method to match `Lower.visitApply`.
        let res = if let Some(msym) = tree_info::symbol(&ctx.trees, meth) {
            let em = types::erasure(ctx, ctx.syms[msym].ty);
            let ptypes = types::param_types(ctx, em);
            let mut packed = self.pack_varargs(ctx, pos, args, &ptypes, varargs_element);
            self.lower_pending_lambda_for_call(ctx, msym);

            // Qualified `encl.super(...)` constructor call (`Lower.visitApply` line 3185):
            // prepend `NullChk(translate(encl))` to `args` and replace `meth` with `Ident(super)`.
            if ctx.syms[msym].name == ctx.names.init
                && let TreeKind::Select {
                    selected,
                    name: mname,
                    sym: Some(ctor_sym),
                } = ctx.trees[meth].kind
                && mname == ctx.names._super
            {
                let spos = Self::start_pos(ctx, selected);
                let lsel = self.translate(ctx, selected, None);
                let inner = tree_info::skip_parens(&ctx.trees, lsel);
                let skip_nc = match ctx.trees[inner].kind {
                    TreeKind::NewClass { .. } => true,
                    TreeKind::Ident { name, .. }
                        if name == ctx.names._this || name == ctx.names._super =>
                    {
                        true
                    }
                    _ => false,
                };
                let this_arg = if skip_nc {
                    lsel
                } else {
                    let ety = ctx.trees[lsel].ty.unwrap_or(ctx.symtab.object_type);
                    let nullchk_op = operators::resolve_unary(ctx, spos, UnaryOp::NullChk, ety);
                    ctx.trees.alloc(TreeNode {
                        pos: spos,
                        end_pos: spos,
                        ty: Some(ety),
                        kind: TreeKind::Unary {
                            op: UnaryOp::NullChk,
                            arg: lsel,
                            operator: Some(nullchk_op),
                        },
                    })
                };
                packed.insert(0, this_arg);
                let super_id = ctx.trees.alloc(TreeNode {
                    pos: ctx.trees[meth].pos,
                    end_pos: ctx.trees[meth].pos,
                    ty: ctx.trees[meth].ty,
                    kind: TreeKind::Ident {
                        name: mname,
                        sym: Some(ctor_sym),
                    },
                });
                if let TreeKind::Apply {
                    meth: ref mut m,
                    args: ref mut a,
                    varargs_element: ref mut ve,
                    ..
                } = ctx.trees[tree].kind
                {
                    *m = super_id;
                    *a = packed;
                    *ve = None;
                }
                return tree;
            }

            // Unqualified `super(...)` call to a superclass with an outer instance or
            // captured local variables (`Lower.visitApply`, lines 3158-3203).
            if ctx.syms[msym].name == ctx.names.init
                && let TreeKind::Ident { name: mname, .. } = ctx.trees[meth].kind
                && mname == ctx.names._super
                && let Some(super_cls) = ctx.syms[msym].owner
            {
                let cap = self.class_captures.get(&super_cls).cloned();
                let super_encl = if let Some(ref c) = cap {
                    if c.this_field.is_some() {
                        c.encl_class
                    } else {
                        None
                    }
                } else if ctx.syms[super_cls]
                    .owner
                    .is_some_and(|o| ctx.syms[o].kind == Kind::Typ)
                {
                    Self::needs_outer_this(ctx, super_cls, false)
                } else {
                    None
                };
                if let Some(encl_cls) = super_encl {
                    let exact = ctx.syms[super_cls]
                        .owner
                        .is_some_and(|o| matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var));
                    let this_arg = self.make_outer_this_for_super(ctx, pos, encl_cls, exact);
                    packed.insert(0, this_arg);
                }
                if let Some(c) = cap {
                    for (orig_local, _) in c.captured_fields {
                        let ident = Self::make_ident(ctx, pos, orig_local);
                        let lowered_cap = self.translate(ctx, ident, None);
                        packed.push(lowered_cap);
                    }
                }
            }

            if let Some((acc_owner, target_sym, ref_super, base)) =
                self.check_member_access(ctx, meth, 0)
                && let Some(accessor) =
                    self.make_access_method(ctx, acc_owner, target_sym, 0, ref_super)
            {
                let access_call =
                    self.build_access_call(ctx, pos, acc_owner, target_sym, base, accessor, packed);
                return self.box_or_unbox(ctx, access_call, target);
            }
            let nm = self.translate(ctx, meth, None);
            if let TreeKind::Apply {
                meth: ref mut m,
                args: ref mut a,
                varargs_element: ref mut ve,
                ..
            } = ctx.trees[tree].kind
            {
                *m = nm;
                *a = packed;
                *ve = None;
            }
            tree
        } else {
            let nm = self.translate(ctx, meth, None);
            let ptypes = tree_info::symbol(&ctx.trees, nm)
                .map(|s| {
                    let e = types::erasure(ctx, ctx.syms[s].ty);
                    types::param_types(ctx, e)
                })
                .unwrap_or_default();
            let na = self.pack_varargs(ctx, pos, args, &ptypes, varargs_element);
            if let TreeKind::Apply {
                meth: ref mut m,
                args: ref mut a,
                varargs_element: ref mut ve,
                ..
            } = ctx.trees[tree].kind
            {
                *m = nm;
                *a = na;
                *ve = None;
            }
            tree
        };
        self.box_or_unbox(ctx, res, target)
    }

    #[inline(never)]
    fn translate_new_class(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        let (encl, args, def, constructor, varargs_element) = match &ctx.trees[tree].kind {
            TreeKind::NewClass {
                encl,
                args,
                def,
                constructor,
                varargs_element,
                ..
            } => (*encl, args.clone(), *def, *constructor, *varargs_element),
            _ => return tree,
        };
        let pos = ctx.trees[tree].pos;
        let mut target_cls: Option<SymId> = constructor.and_then(|c| ctx.syms[c].owner);
        let mut resolved_ctor = constructor;
        let mut anon_super_encl = false;
        if let Some(d) = def {
            if let TreeKind::ClassDecl {
                ref defs,
                sym: Some(dsym),
                ..
            } = ctx.trees[d].kind
            {
                target_cls = Some(dsym);
                for &mem in defs {
                    if let TreeKind::MethodDecl {
                        name,
                        sym: Some(msym),
                        ..
                    } = ctx.trees[mem].kind
                        && name == ctx.names.init
                    {
                        if resolved_ctor.and_then(|c| ctx.syms[c].owner) != Some(dsym) {
                            resolved_ctor = Some(msym);
                        }
                        // `type_enter::build_default_constructor` marks qualified anonymous
                        // subclasses (`other.new Member() { ... }`) with `ANONCONSTR_BASED`
                        // and adds the leading `x0` param forwarding to `x0.super(...)`.
                        if encl.is_some() && (ctx.syms[msym].flags & flags::ANONCONSTR_BASED) != 0 {
                            anon_super_encl = true;
                        }
                        break;
                    }
                }
            }
            let _ = self.lower_class_decl(ctx, d);
        }
        let mut ptypes = resolved_ctor
            .map(|s| {
                let e = ctx.syms[s]
                    .erasure_field
                    .unwrap_or_else(|| types::erasure(ctx, ctx.syms[s].ty));
                let mut ps = types::param_types(ctx, e);
                // If `s` was already lowered, skip synthetic `extra_params` (`this$0`,
                // `$enum$name`, `$enum$ordinal`) when matching explicit user `args`,
                // except for enum constant `NewClass` which already carries `($enum$name, $enum$ordinal)` in `args`.
                if let SymKind::Method(ref m) = ctx.syms[s].detail {
                    if !m.extra_params.is_empty() {
                        let is_enum_owner =
                            ctx.syms[s].owner.is_some_and(|o| ctx.syms[o].is_enum());
                        let skip = if is_enum_owner {
                            m.extra_params.len().saturating_sub(2)
                        } else {
                            m.extra_params.len()
                        };
                        if skip > 0 && ps.len() >= skip {
                            ps.drain(0..skip);
                        }
                    }
                    if !m.captured_locals.is_empty() && ps.len() >= m.captured_locals.len() {
                        ps.truncate(ps.len() - m.captured_locals.len());
                    }
                }
                if anon_super_encl && !ps.is_empty() {
                    ps.remove(0);
                }
                ps
            })
            .unwrap_or_default();
        // Enum constant `NewClass` already has `($enum$name, $enum$ordinal)` prepended by
        // `synthesize_enum_members`, while the enum constructor symbol may not yet have been
        // lowered when enum constant fields are visited first.
        if let Some(ctor_sym) = resolved_ctor
            && let Some(owner) = ctx.syms[ctor_sym].owner
            && ctx.syms[owner].is_enum()
            && let SymKind::Method(ref m) = ctx.syms[ctor_sym].detail
            && m.extra_params.is_empty()
        {
            ptypes.insert(0, ctx.symtab.int_type);
            ptypes.insert(0, ctx.symtab.string_type);
        }
        let mut lowered_args = self.pack_varargs(ctx, pos, args, &ptypes, varargs_element);

        if anon_super_encl && let Some(e) = encl {
            let epos = Self::start_pos(ctx, e);
            let le = self.translate(ctx, e, None);
            let inner = tree_info::skip_parens(&ctx.trees, le);
            let skip_nc = match ctx.trees[inner].kind {
                TreeKind::NewClass { .. } => true,
                TreeKind::Ident { name, .. }
                    if name == ctx.names._this || name == ctx.names._super =>
                {
                    true
                }
                _ => false,
            };
            let checked_e = if skip_nc {
                le
            } else {
                let ety = ctx.trees[le].ty.unwrap_or(ctx.symtab.object_type);
                let nullchk_op = operators::resolve_unary(ctx, epos, UnaryOp::NullChk, ety);
                ctx.trees.alloc(TreeNode {
                    pos: epos,
                    end_pos: epos,
                    ty: Some(ety),
                    kind: TreeKind::Unary {
                        op: UnaryOp::NullChk,
                        arg: le,
                        operator: Some(nullchk_op),
                    },
                })
            };
            lowered_args.insert(0, checked_e);
        }

        // Inject enclosing instance (`this$0`) and captured locals (`val$x`) into `NewClass` args!
        if let Some(tcls) = target_cls {
            let cap = self.class_captures.get(&tcls).cloned();
            if let Some(c) = cap {
                if c.this_field.is_some() {
                    let outer_arg = if !anon_super_encl && let Some(e) = encl {
                        let epos = Self::start_pos(ctx, e);
                        let le = self.translate(ctx, e, None);
                        let inner = tree_info::skip_parens(&ctx.trees, le);
                        let skip_nc = match ctx.trees[inner].kind {
                            TreeKind::NewClass { .. } => true,
                            TreeKind::Ident { name, .. }
                                if name == ctx.names._this || name == ctx.names._super =>
                            {
                                true
                            }
                            _ => false,
                        };
                        if skip_nc {
                            le
                        } else {
                            let ety = ctx.trees[le].ty.unwrap_or(ctx.symtab.object_type);
                            let nullchk_op =
                                operators::resolve_unary(ctx, epos, UnaryOp::NullChk, ety);
                            ctx.trees.alloc(TreeNode {
                                pos: epos,
                                end_pos: epos,
                                ty: Some(ety),
                                kind: TreeKind::Unary {
                                    op: UnaryOp::NullChk,
                                    arg: le,
                                    operator: Some(nullchk_op),
                                },
                            })
                        }
                    } else if let Some(encl_cls) = c.encl_class {
                        let exact = ctx.syms[tcls]
                            .owner
                            .is_some_and(|o| matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var));
                        if exact {
                            self.make_outer_this_exact(ctx, pos, encl_cls)
                        } else {
                            self.make_outer_this(ctx, pos, encl_cls)
                        }
                    } else {
                        Self::make_this(ctx, pos, self.current_class_sym(ctx))
                    };
                    lowered_args.insert(0, outer_arg);
                }
                for (orig_local, _) in c.captured_fields {
                    // If we are inside a synthesized lambda method that transitively
                    // captured `orig_local` as a synthetic parameter, pass that parameter.
                    let cap_sym = self
                        .current_method
                        .and_then(|msym| {
                            if (ctx.syms[msym].flags & flags::LAMBDA_METHOD) == 0 {
                                return None;
                            }
                            let target_name = ctx.syms[orig_local].name;
                            let SymKind::Method(ref md) = ctx.syms[msym].detail else {
                                return None;
                            };
                            md.params.iter().copied().find(|&p| {
                                (ctx.syms[p].flags & flags::SYNTHETIC) != 0
                                    && ctx.syms[p].name == target_name
                            })
                        })
                        .unwrap_or(orig_local);
                    let ident = Self::make_ident(ctx, pos, cap_sym);
                    let lowered_cap = self.translate(ctx, ident, None);
                    lowered_args.push(lowered_cap);
                }
            } else if !anon_super_encl && let Some(e) = encl {
                let epos = Self::start_pos(ctx, e);
                let le = self.translate(ctx, e, None);
                let inner = tree_info::skip_parens(&ctx.trees, le);
                let skip_nc = match ctx.trees[inner].kind {
                    TreeKind::NewClass { .. } => true,
                    TreeKind::Ident { name, .. }
                        if name == ctx.names._this || name == ctx.names._super =>
                    {
                        true
                    }
                    _ => false,
                };
                let checked = if skip_nc {
                    le
                } else {
                    let ety = ctx.trees[le].ty.unwrap_or(ctx.symtab.object_type);
                    let nullchk_op = operators::resolve_unary(ctx, epos, UnaryOp::NullChk, ety);
                    ctx.trees.alloc(TreeNode {
                        pos: epos,
                        end_pos: epos,
                        ty: Some(ety),
                        kind: TreeKind::Unary {
                            op: UnaryOp::NullChk,
                            arg: le,
                            operator: Some(nullchk_op),
                        },
                    })
                };
                lowered_args.insert(0, checked);
            } else if !anon_super_encl
                && let Some(encl_cls) = Self::needs_outer_this(ctx, tcls, false)
            {
                let exact = ctx.syms[tcls]
                    .owner
                    .is_some_and(|o| matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var));
                let outer_arg = if exact {
                    self.make_outer_this_exact(ctx, pos, encl_cls)
                } else {
                    self.make_outer_this(ctx, pos, encl_cls)
                };
                lowered_args.insert(0, outer_arg);
            }
        }

        if let TreeKind::NewClass {
            encl: ref mut en,
            args: ref mut a,
            def: ref mut df,
            constructor: ref mut ctor_slot,
            varargs_element: ref mut ve,
            ..
        } = ctx.trees[tree].kind
        {
            *en = None;
            *a = lowered_args;
            *df = None;
            *ctor_slot = resolved_ctor;
            *ve = None;
        }
        tree
    }

    #[inline(never)]
    fn translate_assign(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let TreeKind::Assign { lhs, rhs } = ctx.trees[tree].kind else {
            return self.box_or_unbox(ctx, tree, target);
        };
        let pos = ctx.trees[tree].pos;
        if let Some((acc_owner, target_sym, ref_super, base)) =
            self.check_member_access(ctx, lhs, 2)
            && let Some(accessor) =
                self.make_access_method(ctx, acc_owner, target_sym, 2, ref_super)
        {
            let l_ty = Some(types::erasure(ctx, ctx.syms[target_sym].ty));
            let nr = self.translate(ctx, rhs, l_ty);
            let call =
                self.build_access_call(ctx, pos, acc_owner, target_sym, base, accessor, vec![nr]);
            return self.box_or_unbox(ctx, call, target);
        }
        let nl = self.translate(ctx, lhs, None);
        let l_ty = ctx.trees[nl].ty;
        let nr = self.translate(ctx, rhs, l_ty);
        if let TreeKind::Assign {
            lhs: ref mut l,
            rhs: ref mut r,
        } = ctx.trees[tree].kind
        {
            *l = nl;
            *r = nr;
        }
        self.box_or_unbox(ctx, tree, target)
    }

    #[inline(never)]
    fn translate_assign_op(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let TreeKind::AssignOp {
            op,
            lhs,
            rhs,
            operator,
        } = ctx.trees[tree].kind
        else {
            return self.box_or_unbox(ctx, tree, target);
        };
        let pos = ctx.trees[tree].pos;
        let l_ty = ctx.trees[lhs]
            .ty
            .or(ctx.trees[tree].ty)
            .unwrap_or(ctx.symtab.int_type);
        let l_unboxed = types::unboxed_type(ctx, l_ty);
        let res = if !types::is_primitive(ctx, l_ty)
            && !types::is_same_type(ctx, l_ty, ctx.symtab.string_type)
            && types::is_primitive(ctx, l_unboxed)
        {
            let r_pt =
                operator.and_then(|s| types::param_types(ctx, ctx.syms[s].ty).get(1).copied());
            let nr = self.translate(ctx, rhs, r_pt);
            let boxed_ty = ctx.trees[tree].ty.unwrap_or(l_ty);
            self.lower_boxed_assign_op(ctx, pos, op, lhs, nr, boxed_ty)
        } else {
            if let Some(op_sym) = operator
                && let Some(acode_even) = Self::access_code_for_assign_op(ctx, op_sym)
                && let Some((acc_owner, target_sym, ref_super, base)) =
                    self.check_member_access(ctx, lhs, acode_even)
                && let Some(accessor) =
                    self.make_access_method(ctx, acc_owner, target_sym, acode_even, ref_super)
            {
                let r_pt = types::param_types(ctx, ctx.syms[op_sym].ty).get(1).copied();
                let mut nr = self.translate(ctx, rhs, r_pt);
                if acode_even == 84 {
                    nr = self.box_or_unbox(ctx, nr, Some(ctx.symtab.object_type));
                }
                let call = self.build_access_call(
                    ctx,
                    pos,
                    acc_owner,
                    target_sym,
                    base,
                    accessor,
                    vec![nr],
                );
                return self.box_or_unbox(ctx, call, target);
            }
            let nl = self.translate(ctx, lhs, None);
            let r_pt =
                operator.and_then(|s| types::param_types(ctx, ctx.syms[s].ty).get(1).copied());
            let nr = self.translate(ctx, rhs, r_pt);
            if let TreeKind::AssignOp {
                lhs: ref mut l,
                rhs: ref mut r,
                ..
            } = ctx.trees[tree].kind
            {
                *l = nl;
                *r = nr;
            }
            tree
        };
        self.box_or_unbox(ctx, res, target)
    }

    #[inline(never)]
    fn translate_unary(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let TreeKind::Unary { op, arg, operator } = ctx.trees[tree].kind else {
            return self.box_or_unbox(ctx, tree, target);
        };
        let pos = ctx.trees[tree].pos;
        let res = if matches!(
            op,
            UnaryOp::PreInc | UnaryOp::PostInc | UnaryOp::PreDec | UnaryOp::PostDec
        ) {
            let a_ty = ctx.trees[arg]
                .ty
                .or(ctx.trees[tree].ty)
                .unwrap_or(ctx.symtab.int_type);
            let a_unboxed = types::unboxed_type(ctx, a_ty);
            if !types::is_primitive(ctx, a_ty) && types::is_primitive(ctx, a_unboxed) {
                self.lower_boxed_inc_dec(ctx, pos, op, arg, a_ty)
            } else {
                let acode_even = match op {
                    UnaryOp::PreInc => 4,
                    UnaryOp::PreDec => 6,
                    UnaryOp::PostInc => 8,
                    _ => 10,
                };
                if let Some((acc_owner, target_sym, ref_super, base)) =
                    self.check_member_access(ctx, arg, acode_even)
                    && let Some(accessor) =
                        self.make_access_method(ctx, acc_owner, target_sym, acode_even, ref_super)
                {
                    let call = self.build_access_call(
                        ctx,
                        pos,
                        acc_owner,
                        target_sym,
                        base,
                        accessor,
                        Vec::new(),
                    );
                    return self.box_or_unbox(ctx, call, target);
                }
                let na = self.translate(ctx, arg, None);
                if let TreeKind::Unary { arg: ref mut a, .. } = ctx.trees[tree].kind {
                    *a = na;
                }
                tree
            }
        } else {
            let arg_pt = if op == UnaryOp::NullChk {
                None
            } else {
                operator.and_then(|s| types::param_types(ctx, ctx.syms[s].ty).first().copied())
            };
            let na = self.translate(ctx, arg, arg_pt);
            // `Attr.makeNullCheck`: unparenthesized `this`/`super` or `new C(...)` can never be null.
            if op == UnaryOp::NullChk {
                let skip_nullchk = match ctx.trees[na].kind {
                    TreeKind::NewClass { .. } => true,
                    TreeKind::Ident { name, .. }
                        if name == ctx.names._this || name == ctx.names._super =>
                    {
                        true
                    }
                    _ => false,
                };
                if skip_nullchk {
                    return self.box_or_unbox(ctx, na, target);
                }
            }
            if let TreeKind::Unary { arg: ref mut a, .. } = ctx.trees[tree].kind {
                *a = na;
            }
            tree
        };
        self.box_or_unbox(ctx, res, target)
    }

    #[inline(never)]
    fn translate_binary(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        type BinStep = (TreeId, BinaryOp, Option<TypeId>, Option<TypeId>, TreeId);
        let mut steps: Vec<BinStep> = Vec::new();
        let mut cur = tree;
        let base = loop {
            if let TreeKind::Binary {
                op,
                lhs,
                rhs,
                operator,
            } = ctx.trees[cur].kind
            {
                let op_params = operator
                    .map(|s| types::param_types(ctx, ctx.syms[s].ty))
                    .unwrap_or_default();
                steps.push((
                    cur,
                    op,
                    op_params.first().copied(),
                    op_params.get(1).copied(),
                    rhs,
                ));
                cur = lhs;
            } else {
                break cur;
            }
        };
        let first_lhs_target = steps.last().and_then(|s| s.2);
        let mut nl = self.translate(ctx, base, first_lhs_target);
        let len = steps.len();
        for (rev_idx, (bin_tree, op, _lhs_t, rhs_t, rhs)) in steps.iter().copied().rev().enumerate()
        {
            let step_target = if rev_idx + 1 < len {
                steps[len - 2 - rev_idx].2
            } else {
                None
            };
            let lhs_const_bool = ctx.trees[nl]
                .ty
                .and_then(|t| ctx.types[t].metadata.const_value.as_ref())
                .and_then(|cv| match cv {
                    ConstValue::Int(v) => Some(*v != 0),
                    _ => None,
                });
            let res_tree = match op {
                BinaryOp::Or if lhs_const_bool == Some(true) => nl,
                BinaryOp::Or if lhs_const_bool == Some(false) => self.translate(ctx, rhs, rhs_t),
                BinaryOp::And if lhs_const_bool == Some(false) => nl,
                BinaryOp::And if lhs_const_bool == Some(true) => self.translate(ctx, rhs, rhs_t),
                _ => {
                    let nr = self.translate(ctx, rhs, rhs_t);
                    if let TreeKind::Binary {
                        lhs: ref mut l,
                        rhs: ref mut r,
                        ..
                    } = ctx.trees[bin_tree].kind
                    {
                        *l = nl;
                        *r = nr;
                    }
                    bin_tree
                }
            };
            nl = if step_target.is_some() {
                self.box_or_unbox(ctx, res_tree, step_target)
            } else {
                res_tree
            };
        }
        nl
    }

    #[inline(never)]
    fn translate_select(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let TreeKind::Select {
            selected,
            name,
            sym,
        } = ctx.trees[tree].kind
        else {
            return self.box_or_unbox(ctx, tree, target);
        };
        if self.is_chainable_postfix(ctx, tree) && self.is_chainable_postfix(ctx, selected) {
            return self.translate_postfix_chain(ctx, tree, target);
        }
        let pos = ctx.trees[tree].pos;
        // Primitive `.class` (`int.class`, `void.class`) -> `Integer.TYPE`, `Void.TYPE`!
        if name == ctx.names._class
            && let Some(sel_ty) = ctx.trees[selected].ty
            && types::is_primitive_or_void(ctx, sel_ty)
        {
            let tag = ctx.types[sel_ty].tag;
            if let Some(boxed_ty) = ctx.symtab.boxed_type(tag)
                && let Some(boxed_sym) = ctx.types[boxed_ty].tsym
            {
                let type_name = ctx.names.from_str("TYPE");
                let type_field = ctx
                    .complete_and_lookup_field(boxed_sym, type_name)
                    .unwrap_or_else(|| {
                        ctx.syms.alloc(SymData {
                            kind: Kind::Var,
                            flags: flags::PUBLIC | flags::STATIC | flags::FINAL,
                            name: type_name,
                            owner: Some(boxed_sym),
                            ty: ctx.symtab.class_type,
                            erasure_field: Some(ctx.symtab.class_type),
                            completer: Completer::None,
                            metadata: Default::default(),
                            detail: SymKind::Var(VarSymData::default()),
                        })
                    });
                let boxed_tree = Self::make_type_tree(ctx, pos, boxed_ty);
                let res_sel = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ctx.symtab.class_type),
                    kind: TreeKind::Select {
                        selected: boxed_tree,
                        name: type_name,
                        sym: Some(type_field),
                    },
                });
                return self.box_or_unbox(ctx, res_sel, target);
            }
        }

        // Qualified `Outer.this` -> `this.this$0` chain!
        if name == ctx.names._this
            && let Some(outer_cls) = tree_info::symbol(&ctx.trees, selected)
        {
            let outer_this = self.make_outer_this_exact(ctx, pos, outer_cls);
            return self.box_or_unbox(ctx, outer_this, target);
        }

        // Qualified `Outer.super.f` or cross-package `protected` field read -> `access$NNN`.
        if let Some((acc_owner, target_sym, ref_super, base)) =
            self.check_member_access(ctx, tree, 0)
            && ctx.syms[target_sym].kind == Kind::Var
            && let Some(accessor) =
                self.make_access_method(ctx, acc_owner, target_sym, 0, ref_super)
        {
            let call =
                self.build_access_call(ctx, pos, acc_owner, target_sym, base, accessor, Vec::new());
            return self.box_or_unbox(ctx, call, target);
        }

        let ns = self.translate(ctx, selected, None);
        if let TreeKind::Select {
            selected: ref mut s,
            ..
        } = ctx.trees[tree].kind
        {
            *s = ns;
        }
        let _ = sym;
        self.box_or_unbox(ctx, tree, target)
    }

    #[inline(never)]
    fn translate_ident(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        s: SymId,
        target: Option<TypeId>,
    ) -> TreeId {
        let pos = ctx.trees[tree].pos;
        // Inside a constructor, captured outer locals resolve directly to the synthetic
        // `val$x` parameter (`Lower.proxies`).
        if let Some(state) = self.class_stack.last()
            && let Some(&psym) = state.ctor_val_params.get(&s)
        {
            let id = Self::make_ident(ctx, pos, psym);
            return self.box_or_unbox(ctx, id, target);
        }
        // Rewrite captured outer local variable to `this.val$x` (or outer `this$0.val$x`).
        if let Some(state) = self.class_stack.last()
            && let Some(&vf) = state.capture.captured_map.get(&s)
        {
            let csym = state.class_sym;
            let fty = types::erasure(ctx, ctx.syms[vf].ty);
            let this_expr = Self::make_this(ctx, pos, csym);
            let read = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(fty),
                kind: TreeKind::Select {
                    selected: this_expr,
                    name: ctx.syms[vf].name,
                    sym: Some(vf),
                },
            });
            return self.box_or_unbox(ctx, read, target);
        }
        // Member class inside a local/anonymous class accessing a local variable
        // captured by an enclosing class (`this.this$0...val$x`).
        if !self.in_static_context && self.class_stack.len() > 1 {
            let mut found: Option<(SymId, SymId)> = None;
            let mut can_walk = self
                .class_stack
                .last()
                .is_some_and(|st| st.capture.this_field.is_some());
            for st in self.class_stack.iter().rev().skip(1) {
                if !can_walk {
                    break;
                }
                if let Some(&vf) = st.capture.captured_map.get(&s) {
                    found = Some((st.class_sym, vf));
                    break;
                }
                can_walk = st.capture.this_field.is_some();
            }
            if let Some((owner_cls, vf)) = found {
                let fty = types::erasure(ctx, ctx.syms[vf].ty);
                let outer_expr = self.make_outer_this_exact(ctx, pos, owner_cls);
                let read = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(fty),
                    kind: TreeKind::Select {
                        selected: outer_expr,
                        name: ctx.syms[vf].name,
                        sym: Some(vf),
                    },
                });
                return self.box_or_unbox(ctx, read, target);
            }
        }

        // Match `Lower.access` (`Lower.java:1149-1164`): unqualified compile-time constant
        // fields from external/enclosing classes (`!sym.isMemberOf(currentClass, types)`)
        // are recorded in `prunedTree` and replaced by their constant literal.
        if ctx.syms[s].kind == Kind::Var
            && let SymKind::Var(ref vd) = ctx.syms[s].detail
            && let Some(cv) = vd.const_value.clone()
            && let Some(owner) = ctx.syms[s].owner
            && ctx.syms[owner].kind == Kind::Typ
            && owner != ctx.symtab.predef_class
        {
            let cur_cls = self.current_class_sym(ctx);
            if !types::is_member_of(ctx, s, cur_cls) {
                self.add_pruned_info(cur_cls, tree);
                let lit_ty = ctx.trees[tree].ty.unwrap_or(ctx.syms[s].ty);
                let lit = Self::make_const_lit(ctx, pos, lit_ty, cv);
                return self.box_or_unbox(ctx, lit, target);
            }
        }

        // Cross-package `protected` field read via bare `Ident` -> `access$NNN`.
        if let Some((acc_owner, target_sym, ref_super, base)) =
            self.check_member_access(ctx, tree, 0)
            && ctx.syms[target_sym].kind == Kind::Var
            && let Some(accessor) =
                self.make_access_method(ctx, acc_owner, target_sym, 0, ref_super)
        {
            let call =
                self.build_access_call(ctx, pos, acc_owner, target_sym, base, accessor, Vec::new());
            return self.box_or_unbox(ctx, call, target);
        }

        // Implicit reference to instance member of an enclosing outer class -> `this$0.member`!
        // A `private` member of an enclosing superclass is NOT inherited by a subclass
        // (`Joiner$2 extends Joiner` reading `Joiner.separator`), so it must resolve via
        // the enclosing `this$0` chain (`make_outer_this_exact`). Never rewrite `super(...)`
        // / `this(...)` constructor identifiers (`name == <init>`).
        if matches!(ctx.syms[s].kind, Kind::Var | Kind::Mth)
            && !ctx.syms[s].is_static()
            && ctx.syms[s].name != ctx.names.init
            && let Some(owner) = ctx.syms[s].owner
            && matches!(ctx.syms[owner].detail, SymKind::Class(_))
        {
            let cur_cls = self.current_class_sym(ctx);
            let is_private = (ctx.syms[s].flags & flags::PRIVATE) != 0;
            if owner != cur_cls && (is_private || !types::is_subclass(ctx, cur_cls, owner)) {
                let outer_recv = if is_private {
                    self.make_outer_this_exact(ctx, pos, owner)
                } else {
                    self.make_outer_this(ctx, pos, owner)
                };
                let sty = types::erasure(ctx, ctx.syms[s].ty);
                let sel = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(sty),
                    kind: TreeKind::Select {
                        selected: outer_recv,
                        name: ctx.syms[s].name,
                        sym: Some(s),
                    },
                });
                return self.box_or_unbox(ctx, sel, target);
            }
        }

        self.box_or_unbox(ctx, tree, target)
    }

    fn might_need_member_access(&self, ctx: &CompilerContext<'_>, expr: TreeId) -> bool {
        let inner = tree_info::skip_parens(&ctx.trees, expr);
        let cur_pkg = self
            .class_stack
            .last()
            .and_then(|s| ctx.syms[s.class_sym].owner);
        let is_cross_pkg_protected = |sym: SymId| {
            (ctx.syms[sym].flags & flags::PROTECTED) != 0
                && ctx.syms[sym]
                    .owner
                    .is_some_and(|o| ctx.syms[o].owner != cur_pkg)
        };
        match ctx.trees[inner].kind {
            TreeKind::Select {
                selected,
                sym: Some(target_sym),
                ..
            } => {
                is_cross_pkg_protected(target_sym)
                    || matches!(
                        ctx.trees[selected].kind,
                        TreeKind::Select { name: sup_name, .. } if sup_name == ctx.names._super
                    )
            }
            TreeKind::Ident {
                sym: Some(target_sym),
                ..
            } => is_cross_pkg_protected(target_sym),
            _ => false,
        }
    }

    /// Return true if `tree` is a standard `Indexed`, `Select`, or `Apply` node that can be
    /// lowered iteratively along a postfix/receiver chain without special rewriting.
    fn is_chainable_postfix(&self, ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
        match ctx.trees[tree].kind {
            TreeKind::Indexed { .. } => true,
            TreeKind::Select { name, .. } => {
                name != ctx.names._class
                    && name != ctx.names._this
                    && !self.might_need_member_access(ctx, tree)
            }
            TreeKind::Apply { meth, .. } => {
                let is_init = tree_info::symbol(&ctx.trees, meth)
                    .is_some_and(|msym| ctx.syms[msym].name == ctx.names.init);
                !is_init && !self.might_need_member_access(ctx, meth)
            }
            _ => false,
        }
    }

    #[inline(never)]
    fn translate_postfix_chain(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        root: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let mut steps = Vec::new();
        let mut cur = root;
        let base = loop {
            if !self.is_chainable_postfix(ctx, cur) {
                break cur;
            }
            match ctx.trees[cur].kind {
                TreeKind::Indexed { indexed, .. } => {
                    steps.push(cur);
                    cur = indexed;
                }
                TreeKind::Select { selected, .. } => {
                    steps.push(cur);
                    cur = selected;
                }
                TreeKind::Apply { meth, .. } => {
                    steps.push(cur);
                    cur = meth;
                }
                _ => break cur,
            }
        };

        let mut acc = self.translate(ctx, base, None);
        for step in steps.into_iter().rev() {
            match &ctx.trees[step].kind {
                TreeKind::Indexed { index, .. } => {
                    let index = *index;
                    let ni = self.translate(ctx, index, Some(ctx.symtab.int_type));
                    if let TreeKind::Indexed {
                        indexed: ref mut a,
                        index: ref mut i,
                    } = ctx.trees[step].kind
                    {
                        *a = acc;
                        *i = ni;
                    }
                    acc = step;
                }
                TreeKind::Select { .. } => {
                    if let TreeKind::Select {
                        selected: ref mut s,
                        ..
                    } = ctx.trees[step].kind
                    {
                        *s = acc;
                    }
                    acc = step;
                }
                TreeKind::Apply {
                    args,
                    varargs_element,
                    ..
                } => {
                    let args = args.clone();
                    let varargs_element = *varargs_element;
                    let pos = ctx.trees[step].pos;
                    let ptypes = tree_info::symbol(&ctx.trees, acc)
                        .map(|s| {
                            let e = types::erasure(ctx, ctx.syms[s].ty);
                            types::param_types(ctx, e)
                        })
                        .unwrap_or_default();
                    let packed = self.pack_varargs(ctx, pos, args, &ptypes, varargs_element);
                    if let Some(msym) = tree_info::symbol(&ctx.trees, acc) {
                        self.lower_pending_lambda_for_call(ctx, msym);
                    }
                    if let TreeKind::Apply {
                        meth: ref mut m,
                        args: ref mut a,
                        varargs_element: ref mut ve,
                        ..
                    } = ctx.trees[step].kind
                    {
                        *m = acc;
                        *a = packed;
                        *ve = None;
                    }
                    acc = step;
                }
                _ => {}
            }
        }
        self.box_or_unbox(ctx, acc, target)
    }

    /// Closing position of a statement tree (`TreeInfo.endPos`, `TreeInfo.java:506-523`).
    fn tree_end_pos(ctx: &CompilerContext<'_>, tree: TreeId) -> Pos {
        match ctx.trees[tree].kind {
            TreeKind::Block { endpos, .. } if endpos != crate::util::NOPOS => endpos,
            TreeKind::Synchronized { body, .. } => Self::tree_end_pos(ctx, body),
            TreeKind::Try {
                body,
                ref catchers,
                finalizer,
                ..
            } => {
                if let Some(fin) = finalizer {
                    Self::tree_end_pos(ctx, fin)
                } else if let Some(&last_catch) = catchers.last()
                    && let TreeKind::Catch { body: cbody, .. } = ctx.trees[last_catch].kind
                {
                    Self::tree_end_pos(ctx, cbody)
                } else {
                    Self::tree_end_pos(ctx, body)
                }
            }
            TreeKind::Switch { .. } | TreeKind::SwitchExpression { .. }
                if ctx.trees[tree].end_pos != crate::util::NOPOS =>
            {
                ctx.trees[tree].end_pos
            }
            _ => ctx.trees[tree].pos,
        }
    }

    /// Position for the synthetic `break` appended to a `CaseKind::Rule` case
    /// (`Lower.handleSwitch`, `Lower.java:3858`: `TreeInfo.endPos(c.stats.last())`).
    fn rule_break_pos(ctx: &CompilerContext<'_>, stats: &[TreeId], fallback: Pos) -> Pos {
        stats
            .last()
            .map_or(fallback, |&last| Self::tree_end_pos(ctx, last))
    }

    /// Prepend `default: throw new MatchException(null, null);` when a switch expression
    /// has no explicit `default` label (`Lower.addDefaultIfNeeded`, `Lower.java:3808-3823`).
    fn add_default_if_needed(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        mut cases: Vec<TreeId>,
    ) -> Vec<TreeId> {
        let has_default = cases.iter().any(|&c| {
            if let TreeKind::Case { ref labels, .. } = ctx.trees[c].kind {
                labels
                    .iter()
                    .any(|&l| matches!(ctx.trees[l].kind, TreeKind::DefaultCaseLabel))
            } else {
                false
            }
        });
        if !has_default {
            let match_exc_ty = ctx.symtab.match_exception_type;
            let ctor = Self::lookup_method(
                ctx,
                match_exc_ty,
                ctx.names.init,
                &[ctx.symtab.string_type, ctx.symtab.throwable_type],
                ctx.symtab.void_type,
                false,
            );
            let clazz = Self::make_type_tree(ctx, pos, match_exc_ty);
            let null1 = Self::make_null_lit(ctx, pos);
            let null2 = Self::make_null_lit(ctx, pos);
            let new_me = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(match_exc_ty),
                kind: TreeKind::NewClass {
                    encl: None,
                    typeargs: Vec::new(),
                    clazz,
                    args: vec![null1, null2],
                    def: None,
                    constructor: Some(ctor),
                    varargs_element: None,
                    constructor_type: Some(ctx.syms[ctor].ty),
                    poly_kind: PolyKind::Standalone,
                },
            });
            let throw_me = ctx
                .trees
                .alloc(TreeNode::new(pos, TreeKind::Throw { expr: new_me }));
            let def_lbl = ctx
                .trees
                .alloc(TreeNode::new(pos, TreeKind::DefaultCaseLabel));
            let def_case = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Case {
                    case_kind: CaseKind::Statement,
                    labels: vec![def_lbl],
                    guard: None,
                    stats: vec![throw_me],
                    completes_normally: false,
                },
            ));
            cases.insert(0, def_case);
        }
        cases
    }

    fn lower_switch(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        selector: TreeId,
        mut cases: Vec<TreeId>,
        pattern_switch: bool,
        is_expr: bool,
    ) -> TreeId {
        let sel_ty = ctx.trees[selector].ty.unwrap_or(ctx.symtab.int_type);

        // Pattern switches were already lowered by `TransPatterns` to `int` switches with `typeSwitch`/`enumSwitch`.
        if pattern_switch {
            let ns = self.translate(ctx, selector, Some(ctx.symtab.int_type));
            let ncs = self.translate_list(ctx, cases);
            match &mut ctx.trees[tree].kind {
                TreeKind::Switch {
                    selector: s,
                    cases: cs,
                    ..
                }
                | TreeKind::SwitchExpression {
                    selector: s,
                    cases: cs,
                    ..
                } => {
                    *s = ns;
                    *cs = ncs;
                }
                _ => {}
            }
            return tree;
        }

        // `Lower.visitSwitchExpression` (`Lower.java:3804`): prepend synthetic
        // `default: throw new MatchException(null, null);` when exhaustive switch expression
        // (e.g. over an enum) has no explicit `default` label.
        if is_expr {
            cases = Self::add_default_if_needed(ctx, ctx.trees[tree].pos, cases);
        }

        // String switch -> two-stage `hashCode()` + `equals()` + index switch.
        if types::is_same_type(ctx, sel_ty, ctx.symtab.string_type) {
            let ns = self.translate(ctx, selector, Some(ctx.symtab.string_type));
            let ncs = self.translate_list(ctx, cases);
            return self.lower_string_switch(ctx, tree, ns, ncs, is_expr);
        }

        // Enum switch -> `$SwitchMap$` synthetic helper class + `ordinal()`.
        if let Some(esym) = ctx.types[sel_ty].tsym
            && ctx.syms[esym].is_enum()
        {
            let ns = self.translate(ctx, selector, None);
            let ncs = self.translate_list(ctx, cases);
            return self.lower_enum_switch(ctx, tree, ns, esym, ncs, is_expr);
        }

        // Primitive / boxed integer switch: unbox selector if boxed, flatten multi-label cases,
        // and append `break` to `CaseKind::Rule` cases in statement switches.
        let ns = self.translate(ctx, selector, Some(ctx.symtab.int_type));
        let mut flat_cases: Vec<TreeId> = Vec::new();
        for case_tree in cases {
            let cpos = ctx.trees[case_tree].pos;
            let (case_kind, labels, stats, completes_normally) =
                match ctx.trees[case_tree].kind.clone() {
                    TreeKind::Case {
                        case_kind,
                        labels,
                        stats,
                        completes_normally,
                        ..
                    } => (case_kind, labels, stats, completes_normally),
                    _ => {
                        flat_cases.push(case_tree);
                        continue;
                    }
                };
            for &lbl in &labels {
                if let TreeKind::ConstantCaseLabel { expr } = ctx.trees[lbl].kind {
                    let ne = self.translate(ctx, expr, None);
                    if let TreeKind::ConstantCaseLabel { expr: ref mut e } = ctx.trees[lbl].kind {
                        *e = ne;
                    }
                }
            }
            let mut lowered_stats = self.translate_list(ctx, stats);
            if !is_expr && case_kind == CaseKind::Rule && completes_normally {
                let brk_pos = Self::rule_break_pos(ctx, &lowered_stats, cpos);
                let brk = ctx.trees.alloc(TreeNode::new(
                    brk_pos,
                    TreeKind::Break {
                        label: None,
                        target: Some(tree),
                    },
                ));
                lowered_stats.push(brk);
            }
            if labels.len() <= 1 {
                if let TreeKind::Case {
                    stats: ref mut ss, ..
                } = ctx.trees[case_tree].kind
                {
                    *ss = lowered_stats;
                }
                flat_cases.push(case_tree);
            } else {
                let last_li = labels.len() - 1;
                for (li, lbl) in labels.into_iter().enumerate() {
                    let cstats = if li == last_li {
                        std::mem::take(&mut lowered_stats)
                    } else {
                        Vec::new()
                    };
                    flat_cases.push(ctx.trees.alloc(TreeNode::new(
                        cpos,
                        TreeKind::Case {
                            case_kind: CaseKind::Statement,
                            labels: vec![lbl],
                            guard: None,
                            stats: cstats,
                            completes_normally: li != last_li || completes_normally,
                        },
                    )));
                }
            }
        }

        match &mut ctx.trees[tree].kind {
            TreeKind::Switch {
                selector: s,
                cases: cs,
                ..
            }
            | TreeKind::SwitchExpression {
                selector: s,
                cases: cs,
                ..
            } => {
                *s = ns;
                *cs = flat_cases;
            }
            _ => {}
        }
        tree
    }
}

trait FieldLookupExt {
    fn complete_and_lookup_field(&mut self, csym: SymId, name: NameId) -> Option<SymId>;
}

impl FieldLookupExt for CompilerContext<'_> {
    fn complete_and_lookup_field(&mut self, csym: SymId, name: NameId) -> Option<SymId> {
        self.complete(csym);
        let sc = match &self.syms[csym].detail {
            SymKind::Class(c) => c.members_field?,
            _ => return None,
        };
        self.scopes
            .get_symbols_by_name(sc, name)
            .into_iter()
            .find(|&s| self.syms[s].kind == Kind::Var)
    }
}
