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
//! Rust port of `OpenJDK` javac 25.0.3 `code/Types.java`.
//!
//! Semantic type-relation and type-transformation engine used by `Enter`,
//! `TypeEnter`, `Attr`, `Check`, `Resolve`, `Infer`, `TransTypes`, `Lower`,
//! `Gen`, and `ClassWriter`.

#![expect(
    dead_code,
    reason = "complete 1:1 javac Types.java semantic type engine used across compiler passes"
)]

use std::cmp::Ordering;

use hashbrown::{HashMap, HashSet};

use crate::code::{
    BoundKind, ClassSymData, ClassTypeData, Completer, ConstValue, InferenceBound, Kind, SymData,
    SymId, SymKind, SymbolMetadata, TypeData, TypeId, TypeKind, TypeMetadata, TypeTag, flags,
};
use crate::context::CompilerContext;
use crate::jvm::bytecodes::{
    BYTE_CODE, CHAR_CODE, DOUBLE_CODE, FLOAT_CODE, INT_CODE, LONG_CODE, OBJECT_CODE, SHORT_CODE,
    VOID_CODE,
};
use crate::util::NameId;

/// Hard recursion bound guarding against pathological F-bounded types or cyclic hierarchies.
const MAX_RECURSION_DEPTH: usize = 64;

/// Maximum array dimensions handled iteratively (JVM permits up to 255).
const MAX_ARRAY_PEEL: usize = 1024;

/// Iteratively peel `TypeKind::Array` layers so 255-dimensional JVM arrays never trip
/// `MAX_RECURSION_DEPTH`.
fn peel_array(ctx: &CompilerContext<'_>, mut ty: TypeId) -> (TypeId, usize) {
    let mut dims = 0usize;
    while let TypeKind::Array { elemtype } = ctx.types[ty].kind {
        if dims >= MAX_ARRAY_PEEL {
            break;
        }
        ty = elemtype;
        dims += 1;
    }
    (ty, dims)
}

// ============================================================================
// Internal helper utilities
// ============================================================================

/// Complete `sym` and return its flags.
pub(crate) fn flags_complete(ctx: &mut CompilerContext<'_>, sym: SymId) -> u64 {
    ctx.complete(sym);
    ctx.syms[sym].flags
}

/// Complete `sym` and check whether it is an interface.
fn sym_is_interface(ctx: &mut CompilerContext<'_>, sym: SymId) -> bool {
    (flags_complete(ctx, sym) & flags::INTERFACE) != 0
}

/// Complete `ty`'s `tsym` (if any) and check whether it is an interface.
fn ty_is_interface_complete(ctx: &mut CompilerContext<'_>, ty: TypeId) -> bool {
    match ctx.types[ty].tsym {
        Some(sym) => sym_is_interface(ctx, sym),
        None => false,
    }
}

/// Return the enclosing `ClassSymbol` of `sym` (or `sym` itself if it is a class).
fn encl_class(ctx: &CompilerContext<'_>, mut sym: SymId) -> Option<SymId> {
    for _ in 0..MAX_RECURSION_DEPTH {
        if matches!(ctx.syms[sym].detail, SymKind::Class(_)) {
            return Some(sym);
        }
        sym = ctx.syms[sym].owner?;
    }
    None
}

/// Return the enclosing `PackageSymbol` of `sym`.
fn packge(ctx: &CompilerContext<'_>, mut sym: SymId) -> Option<SymId> {
    for _ in 0..MAX_RECURSION_DEPTH {
        if ctx.syms[sym].kind == Kind::Pck {
            return Some(sym);
        }
        sym = ctx.syms[sym].owner?;
    }
    None
}

/// Return whether `ty` has erased supertypes (`ClassType.hasErasedSupertypes`).
///
/// Note: `class_reader` currently stores `is_erased: true` on `ClassSymbol.erasure_field`, even for
/// non-generic classes/interfaces like `javax.json.JsonArray extends List<JsonValue>` or
/// `java.lang.String implements Comparable<String>`. Per JLS §4.8, only genuinely raw types (and
/// transitive supertypes produced by `erasure_recursive`, which allocates a distinct `TypeId` not
/// equal to `csym.erasure_field`) have erased supertypes.
fn has_erased_supertypes(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            is_raw(ctx, ty)
                || (c.is_erased
                    && ctx.types[ty]
                        .tsym
                        .is_none_or(|s| ctx.syms[s].erasure_field != Some(ty)))
        }
        _ => false,
    }
}

/// Return whether `a` and `b` represent the same type variable or captured type ignoring type-use
/// metadata (`Type.equalsIgnoreMetadata` for `TypeVar`/`Captured`).
///
/// Annotated uses of the same type variable (e.g. `@Nullable T` vs `T`) allocate a new `TypeId`
/// carrying `metadata.annotations` while sharing the same `TypeVariableSymbol` (`tsym`). Genuinely
/// distinct type variables (including `new_instances`, `subst_bounds`, and `capture`) each own a
/// distinct `SymId`.
pub(crate) fn is_same_tvar(ctx: &CompilerContext<'_>, a: TypeId, b: TypeId) -> bool {
    if a == b {
        return true;
    }
    match (&ctx.types[a].kind, &ctx.types[b].kind) {
        (TypeKind::TypeVar { .. }, TypeKind::TypeVar { .. })
        | (TypeKind::Captured { .. }, TypeKind::Captured { .. }) => {
            ctx.types[a].tsym.is_some() && ctx.types[a].tsym == ctx.types[b].tsym
        }
        _ => false,
    }
}

/// Return whether `ty` is a partial type (`Type.isPartial`, i.e., `UndetVar` or `Error`).
pub(crate) fn is_partial(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    matches!(ctx.types[ty].tag, TypeTag::UndetVar | TypeTag::Error)
}

/// Return whether `ty` is a wildcard with `EXTENDS` or `UNBOUND` bound (`Type.isExtendsBound`).
pub(crate) fn is_extends_bound(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    matches!(
        ctx.types[ty].kind,
        TypeKind::Wildcard {
            kind: BoundKind::Extends | BoundKind::Unbound,
            ..
        }
    )
}

/// Return whether `ty` is a wildcard with `SUPER` or `UNBOUND` bound (`Type.isSuperBound`).
pub(crate) fn is_super_bound(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    matches!(
        ctx.types[ty].kind,
        TypeKind::Wildcard {
            kind: BoundKind::Super | BoundKind::Unbound,
            ..
        }
    )
}

/// Return whether `ty` is an unbounded wildcard (`?` or `? extends java.lang.Object`).
pub(crate) fn is_unbound_wildcard(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    match ctx.types[ty].kind {
        TypeKind::Wildcard {
            kind: BoundKind::Unbound,
            ..
        } => true,
        TypeKind::Wildcard {
            ty: bound_ty,
            kind: BoundKind::Extends,
            ..
        } => ctx.types[bound_ty]
            .tsym
            .is_some_and(|sym| flat_name(ctx, sym) == ctx.names.java_lang_object),
        _ => false,
    }
}

/// Return whether `ty` is a `CapturedType`.
pub(crate) fn is_captured(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    matches!(ctx.types[ty].kind, TypeKind::Captured { .. })
}

/// Return whether `ty` is a `UnionClassType`.
pub(crate) fn is_union(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    matches!(&ctx.types[ty].kind, TypeKind::Class(c) if c.is_union)
}

/// Return whether `ty` is an interface type (without triggering completion).
pub(crate) fn is_interface(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    ctx.types[ty]
        .tsym
        .is_some_and(|sym| ctx.syms[sym].is_interface())
}

/// Return the enclosing type of a `ClassType`, or `symtab.no_type` otherwise.
pub(crate) fn enclosing_type(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => c.outer_field,
        _ => ctx.symtab.no_type,
    }
}

/// Return the immediate type arguments of a `ClassType` or quantified type variables of a `ForAll`.
pub(crate) fn type_args(ctx: &CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => c.typarams_field.clone(),
        TypeKind::ForAll { tvars, .. } => tvars.clone(),
        _ => Vec::new(),
    }
}

/// Return whether `ty` or any of its enclosing types has at least one type parameter
/// (`!all_params(ctx, ty).is_empty()` without allocating).
fn has_all_params(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    has_all_params_rec(ctx, ty, 0)
}

fn has_all_params_rec(ctx: &CompilerContext<'_>, ty: TypeId, depth: usize) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            if let Some(ref cached) = c.allparams_field {
                return !cached.is_empty();
            }
            !c.typarams_field.is_empty()
                || (c.outer_field != ctx.symtab.no_type
                    && c.outer_field != ty
                    && has_all_params_rec(ctx, c.outer_field, depth + 1))
        }
        TypeKind::Array { elemtype } => has_all_params_rec(ctx, *elemtype, depth + 1),
        TypeKind::ForAll { qtype, .. } => has_all_params_rec(ctx, *qtype, depth + 1),
        _ => false,
    }
}

/// Return all type parameters of `ty` and all its enclosing types, outer-first (`Type.allparams`).
pub(crate) fn all_params(ctx: &CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    all_params_rec(ctx, ty, 0)
}

fn all_params_rec(ctx: &CompilerContext<'_>, ty: TypeId, depth: usize) -> Vec<TypeId> {
    if depth >= MAX_RECURSION_DEPTH {
        return Vec::new();
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            if let Some(ref cached) = c.allparams_field {
                return cached.clone();
            }
            let mut out = if c.outer_field != ctx.symtab.no_type && c.outer_field != ty {
                all_params_rec(ctx, c.outer_field, depth + 1)
            } else {
                Vec::new()
            };
            out.extend_from_slice(&c.typarams_field);
            out
        }
        TypeKind::Array { elemtype } => all_params_rec(ctx, *elemtype, depth + 1),
        TypeKind::ForAll { qtype, .. } => all_params_rec(ctx, *qtype, depth + 1),
        _ => Vec::new(),
    }
}

/// Return the parameter types of a `MethodType` or `ForAll` method type.
pub(crate) fn param_types(ctx: &CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    match &ctx.types[ty].kind {
        TypeKind::Method(m) => m.argtypes.clone(),
        TypeKind::ForAll { qtype, .. } => param_types(ctx, *qtype),
        _ => Vec::new(),
    }
}

/// Return the return type of a `MethodType` or `ForAll` method type.
pub(crate) fn return_type(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    match &ctx.types[ty].kind {
        TypeKind::Method(m) => m.restype,
        TypeKind::ForAll { qtype, .. } => return_type(ctx, *qtype),
        _ => ctx.symtab.no_type,
    }
}

/// Return the thrown exception types of a `MethodType` or `ForAll` method type.
pub(crate) fn thrown_types(ctx: &CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    match &ctx.types[ty].kind {
        TypeKind::Method(m) => m.thrown.clone(),
        TypeKind::ForAll { qtype, .. } => thrown_types(ctx, *qtype),
        _ => Vec::new(),
    }
}

/// Return whether `ty` is a `Method` or `ForAll` type.
fn is_method_or_forall(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    matches!(ctx.types[ty].tag, TypeTag::Method | TypeTag::ForAll)
}

/// Unwrap `ForAll` to its underlying `MethodType` (`Type.asMethodType`).
fn as_method_type(ctx: &CompilerContext<'_>, ty: TypeId) -> Option<TypeId> {
    match ctx.types[ty].kind {
        TypeKind::Method(_) => Some(ty),
        TypeKind::ForAll { qtype, .. } => as_method_type(ctx, qtype),
        _ => None,
    }
}

/// Return whether `ty` structurally contains `elem` (`Type.contains`).
pub(crate) fn contains(ctx: &CompilerContext<'_>, ty: TypeId, elem: TypeId) -> bool {
    contains_rec(ctx, ty, elem, 0)
}

fn contains_rec(ctx: &CompilerContext<'_>, ty: TypeId, elem: TypeId, depth: usize) -> bool {
    if ty == elem || is_same_tvar(ctx, ty, elem) {
        return true;
    }
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            if is_parameterized(ctx, ty)
                && (contains_rec(ctx, c.outer_field, elem, depth + 1)
                    || c.typarams_field
                        .iter()
                        .any(|&a| contains_rec(ctx, a, elem, depth + 1)))
            {
                return true;
            }
            if is_compound(ctx, ty) {
                if let Some(st) = c.supertype_field
                    && contains_rec(ctx, st, elem, depth + 1)
                {
                    return true;
                }
                if let Some(ref intfs) = c.interfaces_field
                    && intfs.iter().any(|&i| contains_rec(ctx, i, elem, depth + 1))
                {
                    return true;
                }
            }
            false
        }
        TypeKind::Array { elemtype } => contains_rec(ctx, *elemtype, elem, depth + 1),
        TypeKind::Wildcard { ty: wty, kind, .. } => {
            *kind != BoundKind::Unbound && contains_rec(ctx, *wty, elem, depth + 1)
        }
        TypeKind::Method(m) => {
            m.argtypes
                .iter()
                .any(|&a| contains_rec(ctx, a, elem, depth + 1))
                || contains_rec(ctx, m.restype, elem, depth + 1)
                || m.thrown
                    .iter()
                    .any(|&t| contains_rec(ctx, t, elem, depth + 1))
        }
        TypeKind::ForAll { qtype, .. } => contains_rec(ctx, *qtype, elem, depth + 1),
        _ => false,
    }
}

/// Return whether `ty` contains any type in `elems` (`Type.containsAny`).
pub(crate) fn contains_any(ctx: &CompilerContext<'_>, ty: TypeId, elems: &[TypeId]) -> bool {
    elems.iter().any(|&e| contains(ctx, ty, e))
}

/// Return whether any type in `tys` contains any type in `elems`.
pub(crate) fn list_contains_any(
    ctx: &CompilerContext<'_>,
    tys: &[TypeId],
    elems: &[TypeId],
) -> bool {
    tys.iter().any(|&t| contains_any(ctx, t, elems))
}

/// Check if `(t, s)` is already present in `pairs` using strict (non-mutating) `is_same_type`.
///
/// Mirrors OpenJDK `Types.TypePair.equals` (`isSameTypeStrict`): never mutate `UndetVar` bounds
/// while probing the cycle-detection cache, otherwise comparing nested generic types like
/// `Iterator<? extends Iterator<? extends ?T>>` against `Iterator<? extends ?T>` would add
/// a corrupt cyclic `Eq` bound `?T = Iterator<? extends ?T>`!
fn pairs_contains(
    ctx: &mut CompilerContext<'_>,
    pairs: &[(TypeId, TypeId)],
    t: TypeId,
    s: TypeId,
    depth: usize,
) -> bool {
    let t_pure = if contains_undet_var(ctx, t) {
        map_undet_to_typevar(ctx, t, 0)
    } else {
        t
    };
    let s_pure = if contains_undet_var(ctx, s) {
        map_undet_to_typevar(ctx, s, 0)
    } else {
        s
    };
    for &(p1, p2) in pairs {
        let p1_pure = if contains_undet_var(ctx, p1) {
            map_undet_to_typevar(ctx, p1, 0)
        } else {
            p1
        };
        let p2_pure = if contains_undet_var(ctx, p2) {
            map_undet_to_typevar(ctx, p2, 0)
        } else {
            p2
        };
        if is_same_type_rec(ctx, p1_pure, t_pure, depth + 1)
            && is_same_type_rec(ctx, p2_pure, s_pure, depth + 1)
        {
            return true;
        }
    }
    false
}

/// Add an inference bound to an `UndetVar` (`Type.UndetVar.addBound`).
fn add_undet_bound(
    ctx: &mut CompilerContext<'_>,
    undet_id: TypeId,
    ib: InferenceBound,
    bound: TypeId,
) {
    let qtype = match &ctx.types[undet_id].kind {
        TypeKind::UndetVar(u) => u.qtype,
        _ => return,
    };
    if bound == qtype
        || is_same_tvar(ctx, bound, qtype)
        || bound == undet_id
        || ctx.types[bound].tag == TypeTag::Error
        || (ctx.types[bound].tag == TypeTag::Bot && ib != InferenceBound::Eq)
    {
        return;
    }
    let bound_ref = if is_primitive(ctx, bound) {
        boxed_type_or_type(ctx, bound)
    } else {
        bound
    };
    let bound2 = map_undet_to_typevar(ctx, bound_ref, 0);
    if bound2 == qtype || bound2 == undet_id || ctx.types[bound2].tag == TypeTag::Error {
        return;
    }
    let existing = match &ctx.types[undet_id].kind {
        TypeKind::UndetVar(u) => u.bounds(ib).to_vec(),
        _ => return,
    };
    for prev in existing {
        if prev == bound2 || is_same_type(ctx, prev, bound2) {
            return;
        }
    }
    if let TypeKind::UndetVar(u) = &mut ctx.types[undet_id].kind {
        u.bounds_mut(ib).push(bound2);
    }
}

/// Replace `UndetVar`s with their `inst` or `qtype` (`UndetVar.toTypeVarMap`).
pub(crate) fn map_undet_to_typevar(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    depth: usize,
) -> TypeId {
    if depth >= MAX_RECURSION_DEPTH {
        return ty;
    }
    match &ctx.types[ty].kind {
        TypeKind::UndetVar(u) => u.inst.unwrap_or(u.qtype),
        TypeKind::Class(c) => {
            if c.is_intersection || c.is_union {
                return ty;
            }
            let outer_field = c.outer_field;
            let param_len = c.typarams_field.len();
            if outer_field == ctx.symtab.no_type && param_len == 0 {
                return ty;
            }
            let outer1 = map_undet_to_typevar(ctx, outer_field, depth + 1);
            let mut changed = outer1 != outer_field;
            let mut params1: Option<Vec<TypeId>> = None;
            for i in 0..param_len {
                let p = match &ctx.types[ty].kind {
                    TypeKind::Class(c) => c.typarams_field[i],
                    _ => unreachable!(),
                };
                let p1 = map_undet_to_typevar(ctx, p, depth + 1);
                if p1 != p {
                    changed = true;
                    let vec = params1.get_or_insert_with(|| match &ctx.types[ty].kind {
                        TypeKind::Class(c) => {
                            let mut v = Vec::with_capacity(param_len);
                            v.extend_from_slice(&c.typarams_field[..i]);
                            v
                        }
                        _ => unreachable!(),
                    });
                    vec.push(p1);
                } else if let Some(ref mut vec) = params1 {
                    vec.push(p1);
                }
            }
            if !changed {
                ty
            } else if let Some(tsym) = ctx.types[ty].tsym {
                let final_params = params1.unwrap_or_else(|| match &ctx.types[ty].kind {
                    TypeKind::Class(c) => c.typarams_field.clone(),
                    _ => unreachable!(),
                });
                ctx.types.alloc_class(outer1, final_params, tsym)
            } else {
                ty
            }
        }
        TypeKind::Array { elemtype } => {
            let elemtype = *elemtype;
            let e1 = map_undet_to_typevar(ctx, elemtype, depth + 1);
            if e1 == elemtype {
                ty
            } else {
                make_array_type(ctx, e1)
            }
        }
        TypeKind::Wildcard {
            ty: wty,
            kind: bk,
            bound,
        } => {
            let (wty, bk, bound) = (*wty, *bk, *bound);
            let w1 = map_undet_to_typevar(ctx, wty, depth + 1);
            if w1 == wty {
                ty
            } else {
                ctx.types
                    .alloc_wildcard(w1, bk, ctx.symtab.bound_class, bound)
            }
        }
        _ => ty,
    }
}

/// Collect all distinct `TypeTag::UndetVar` `TypeId`s appearing anywhere inside `ty`.
pub(crate) fn collect_undet_vars(ctx: &CompilerContext<'_>, ty: TypeId, out: &mut Vec<TypeId>) {
    collect_undet_vars_rec(ctx, ty, out, 0);
}

fn collect_undet_vars_rec(
    ctx: &CompilerContext<'_>,
    ty: TypeId,
    out: &mut Vec<TypeId>,
    depth: usize,
) {
    if depth >= MAX_RECURSION_DEPTH {
        return;
    }
    match &ctx.types[ty].kind {
        TypeKind::UndetVar(_) => {
            if !out.contains(&ty) {
                out.push(ty);
            }
        }
        TypeKind::Class(c) => {
            if c.is_intersection {
                if let Some(st) = c.supertype_field {
                    collect_undet_vars_rec(ctx, st, out, depth + 1);
                }
                if let Some(intfs) = &c.interfaces_field {
                    for &i in intfs {
                        collect_undet_vars_rec(ctx, i, out, depth + 1);
                    }
                }
            } else if c.is_union {
                for &alt in &c.alternatives {
                    collect_undet_vars_rec(ctx, alt, out, depth + 1);
                }
            } else {
                if c.outer_field != ctx.symtab.no_type {
                    collect_undet_vars_rec(ctx, c.outer_field, out, depth + 1);
                }
                for &p in &c.typarams_field {
                    collect_undet_vars_rec(ctx, p, out, depth + 1);
                }
            }
        }
        TypeKind::Array { elemtype } => collect_undet_vars_rec(ctx, *elemtype, out, depth + 1),
        TypeKind::Wildcard { ty: wty, .. } => collect_undet_vars_rec(ctx, *wty, out, depth + 1),
        TypeKind::Method(m) => {
            for &a in &m.argtypes {
                collect_undet_vars_rec(ctx, a, out, depth + 1);
            }
            collect_undet_vars_rec(ctx, m.restype, out, depth + 1);
            for &th in &m.thrown {
                collect_undet_vars_rec(ctx, th, out, depth + 1);
            }
        }
        TypeKind::ForAll { qtype, .. } => collect_undet_vars_rec(ctx, *qtype, out, depth + 1),
        _ => {}
    }
}

/// Return true if `ty` contains any `TypeTag::UndetVar`.
pub(crate) fn contains_undet_var(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    contains_undet_var_rec(ctx, ty, 0)
}

fn contains_undet_var_rec(ctx: &CompilerContext<'_>, ty: TypeId, depth: usize) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    match &ctx.types[ty].kind {
        TypeKind::UndetVar(_) => true,
        TypeKind::Class(c) => {
            if c.is_intersection {
                c.supertype_field
                    .is_some_and(|st| contains_undet_var_rec(ctx, st, depth + 1))
                    || c.interfaces_field.as_ref().is_some_and(|intfs| {
                        intfs
                            .iter()
                            .any(|&i| contains_undet_var_rec(ctx, i, depth + 1))
                    })
            } else if c.is_union {
                c.alternatives
                    .iter()
                    .any(|&alt| contains_undet_var_rec(ctx, alt, depth + 1))
            } else {
                (c.outer_field != ctx.symtab.no_type
                    && contains_undet_var_rec(ctx, c.outer_field, depth + 1))
                    || c.typarams_field
                        .iter()
                        .any(|&p| contains_undet_var_rec(ctx, p, depth + 1))
            }
        }
        TypeKind::Array { elemtype } => contains_undet_var_rec(ctx, *elemtype, depth + 1),
        TypeKind::Wildcard { ty: wty, .. } => contains_undet_var_rec(ctx, *wty, depth + 1),
        TypeKind::Method(m) => {
            m.argtypes
                .iter()
                .any(|&a| contains_undet_var_rec(ctx, a, depth + 1))
                || contains_undet_var_rec(ctx, m.restype, depth + 1)
                || m.thrown
                    .iter()
                    .any(|&th| contains_undet_var_rec(ctx, th, depth + 1))
        }
        TypeKind::ForAll { qtype, .. } => contains_undet_var_rec(ctx, *qtype, depth + 1),
        _ => false,
    }
}

/// Return the explicit components of an `IntersectionClassType` (dropping implicit `Object` when
/// all explicit bounds are interfaces).
pub(crate) fn intersection_explicit_components(
    ctx: &CompilerContext<'_>,
    ty: TypeId,
) -> Vec<TypeId> {
    if let TypeKind::Class(c) = &ctx.types[ty].kind
        && c.is_intersection
    {
        let intfs = c.interfaces_field.clone().unwrap_or_default();
        let all_interfaces = c.supertype_field == Some(ctx.symtab.object_type)
            && ctx.types[ty]
                .tsym
                .and_then(|s| ctx.syms[s].erasure_field)
                .is_some_and(|e| is_interface(ctx, e));
        if all_interfaces {
            return intfs;
        }
        let mut out = Vec::with_capacity(1 + intfs.len());
        if let Some(st) = c.supertype_field {
            out.push(st);
        }
        out.extend(intfs);
        return out;
    }
    Vec::new()
}

// ============================================================================
// 1. Type queries & inspection
// ============================================================================

/// Is `ty` a raw type (`Type.isRaw`)?
pub(crate) fn is_raw(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    is_raw_rec(ctx, ty, 0)
}

fn is_raw_rec(ctx: &CompilerContext<'_>, ty: TypeId, depth: usize) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(_) => {
            let Some(tsym) = ctx.types[ty].tsym else {
                return false;
            };
            let decl_ty = ctx.syms[tsym].ty;
            ty != decl_ty && has_all_params(ctx, decl_ty) && !has_all_params(ctx, ty)
        }
        TypeKind::Array { elemtype } => is_raw_rec(ctx, *elemtype, depth + 1),
        _ => false,
    }
}

/// Is `ty` a parameterized type (`Type.isParameterized`)?
pub(crate) fn is_parameterized(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    is_parameterized_rec(ctx, ty, 0)
}

fn is_parameterized_rec(ctx: &CompilerContext<'_>, ty: TypeId, depth: usize) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(_) => has_all_params(ctx, ty),
        TypeKind::Array { elemtype } => is_parameterized_rec(ctx, *elemtype, depth + 1),
        _ => false,
    }
}

/// Is `ty` a Java primitive type (`byte`, `short`, `char`, `int`, `long`, `float`, `double`, `boolean`)?
pub(crate) fn is_primitive(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    ctx.types[ty].tag.is_primitive()
}

/// Is `ty` a primitive type or `void`?
pub(crate) fn is_primitive_or_void(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    let tag = ctx.types[ty].tag;
    tag.is_primitive() || tag == TypeTag::Void
}

/// Is `ty` a reference type (`Class`, `Array`, `TypeVar`, `Wildcard`)?
pub(crate) fn is_reference(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    matches!(
        ctx.types[ty].tag,
        TypeTag::Class | TypeTag::Array | TypeTag::TypeVar | TypeTag::Wildcard
    )
}

/// Is `ty` the null type (`Bot`) or a reference type?
pub(crate) fn is_null_or_reference(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    ctx.types[ty].tag == TypeTag::Bot || is_reference(ctx, ty)
}

/// Is `ty` a compound type (an intersection type or a union type whose LUB is compound)?
pub(crate) fn is_compound(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            if c.is_intersection {
                true
            } else if c.is_union {
                ctx.types[ty]
                    .tsym
                    .is_some_and(|s| ctx.syms[s].ty != ty && is_compound(ctx, ctx.syms[s].ty))
            } else {
                ctx.types[ty]
                    .tsym
                    .is_some_and(|s| (ctx.syms[s].flags & flags::COMPOUND) != 0)
            }
        }
        _ => false,
    }
}

/// Is `ty` an `IntersectionClassType`?
pub(crate) fn is_intersection(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    matches!(&ctx.types[ty].kind, TypeKind::Class(c) if c.is_intersection)
}

/// Is `ty` an array type (unwrapping wildcards)? (`Types.isArray`)
pub(crate) fn is_array(ctx: &CompilerContext<'_>, mut ty: TypeId) -> bool {
    for _ in 0..MAX_RECURSION_DEPTH {
        if ctx.types[ty].tag != TypeTag::Wildcard {
            break;
        }
        let next = wild_upper_bound(ctx, ty);
        if next == ty {
            break;
        }
        ty = next;
    }
    ctx.types[ty].tag == TypeTag::Array
}

/// The element type of an array type (`Types.elemtype`).
pub(crate) fn elemtype(ctx: &CompilerContext<'_>, ty: TypeId) -> Option<TypeId> {
    elemtype_rec(ctx, ty, 0)
}

fn elemtype_rec(ctx: &CompilerContext<'_>, ty: TypeId, depth: usize) -> Option<TypeId> {
    if depth >= MAX_RECURSION_DEPTH {
        return None;
    }
    match ctx.types[ty].kind {
        TypeKind::Wildcard { .. } => elemtype_rec(ctx, wild_upper_bound(ctx, ty), depth + 1),
        TypeKind::Array { elemtype } => Some(elemtype),
        TypeKind::ForAll { qtype, .. } => elemtype_rec(ctx, qtype, depth + 1),
        TypeKind::Error { .. } => Some(ty),
        _ => None,
    }
}

/// The element type of an array type, or `ty` itself if not an array (`Types.elemtypeOrType`).
pub(crate) fn elemtype_or_type(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    elemtype(ctx, ty).unwrap_or(ty)
}

/// The number of dimensions of an array type (`Types.dimensions`).
pub(crate) fn dimensions(ctx: &CompilerContext<'_>, ty: TypeId) -> usize {
    peel_array(ctx, ty).1
}

/// Construct an `ArrayType` with component type `elem` (`Types.makeArrayType`).
pub(crate) fn make_array_type(ctx: &mut CompilerContext<'_>, elem: TypeId) -> TypeId {
    ctx.types.alloc_array(elem, ctx.symtab.array_class)
}

/// Does `ty` contain any error type (`Type.isErroneous`)?
pub(crate) fn is_erroneous(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    is_erroneous_rec(ctx, ty, 0)
}

fn is_erroneous_rec(ctx: &CompilerContext<'_>, mut ty: TypeId, depth: usize) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    (ty, _) = peel_array(ctx, ty);
    match &ctx.types[ty].kind {
        TypeKind::Error { .. } => true,
        TypeKind::Class(c) => {
            if is_erroneous_rec(ctx, c.outer_field, depth + 1) {
                return true;
            }
            if c.typarams_field
                .iter()
                .any(|&a| is_erroneous_rec(ctx, a, depth + 1))
            {
                return true;
            }
            if let Some(tsym) = ctx.types[ty].tsym {
                let decl = ctx.syms[tsym].ty;
                if decl != ty && is_erroneous_rec(ctx, decl, depth + 1) {
                    return true;
                }
            }
            false
        }
        TypeKind::Array { elemtype } => is_erroneous_rec(ctx, *elemtype, depth + 1),
        TypeKind::Method(m) => {
            m.argtypes
                .iter()
                .any(|&a| is_erroneous_rec(ctx, a, depth + 1))
                || is_erroneous_rec(ctx, m.restype, depth + 1)
                || m.thrown
                    .iter()
                    .any(|&t| is_erroneous_rec(ctx, t, depth + 1))
        }
        TypeKind::ForAll { qtype, .. } => is_erroneous_rec(ctx, *qtype, depth + 1),
        TypeKind::Wildcard { ty: wty, .. } => is_erroneous_rec(ctx, *wty, depth + 1),
        _ => false,
    }
}

/// Is `ty` a reifiable type (JLS §4.7, `Types.isReifiable`)?
pub(crate) fn is_reifiable(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    is_reifiable_rec(ctx, ty, 0)
}

fn is_reifiable_rec(ctx: &CompilerContext<'_>, mut ty: TypeId, depth: usize) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    (ty, _) = peel_array(ctx, ty);
    match &ctx.types[ty].kind {
        TypeKind::Class(_) => {
            if is_compound(ctx, ty) {
                return false;
            }
            if !is_parameterized(ctx, ty) {
                return true;
            }
            all_params(ctx, ty)
                .into_iter()
                .all(|param| is_unbound_wildcard(ctx, param))
        }
        TypeKind::Array { elemtype } => is_reifiable_rec(ctx, *elemtype, depth + 1),
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => false,
        TypeKind::ForAll { qtype, .. } => is_reifiable_rec(ctx, *qtype, depth + 1),
        TypeKind::UndetVar(u) => is_reifiable_rec(ctx, u.qtype, depth + 1),
        _ => true,
    }
}

/// Checks whether all type arguments of `ty` are unbounded wildcards or raw (`Types.isUnbounded`).
pub(crate) fn is_unbounded(ctx: &mut CompilerContext<'_>, ty: TypeId) -> bool {
    match ctx.types[ty].kind {
        TypeKind::Class(_) => {
            let Some(tsym) = ctx.types[ty].tsym else {
                return true;
            };
            ctx.complete(tsym);
            let parms = all_params(ctx, ctx.syms[tsym].ty);
            let args = all_params(ctx, ty);
            if args.is_empty() {
                // Raw type
                return true;
            }
            if parms.len() != args.len() {
                return false;
            }
            for (parm, arg) in parms.into_iter().zip(args) {
                let unb = ctx.types.alloc_wildcard(
                    ctx.symtab.object_type,
                    BoundKind::Unbound,
                    ctx.symtab.bound_class,
                    Some(parm),
                );
                if !contains_type(ctx, arg, unb) {
                    return false;
                }
            }
            true
        }
        TypeKind::ForAll { qtype, .. } => is_unbounded(ctx, qtype),
        TypeKind::UndetVar(ref u) => {
            let q = u.qtype;
            is_unbounded(ctx, q)
        }
        _ => true,
    }
}

/// Is `ty` raw or derived from a raw supertype (`Types.isDerivedRaw`)?
pub(crate) fn is_derived_raw(ctx: &mut CompilerContext<'_>, ty: TypeId) -> bool {
    let mut seen = HashSet::new();
    is_derived_raw_rec(ctx, ty, &mut seen, 0)
}

fn is_derived_raw_rec(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    seen: &mut HashSet<TypeId>,
    depth: usize,
) -> bool {
    if depth >= MAX_RECURSION_DEPTH || is_erroneous(ctx, ty) || !seen.insert(ty) {
        return false;
    }
    if is_raw(ctx, ty) {
        return true;
    }
    let st = supertype(ctx, ty);
    if st != ctx.symtab.no_type && is_derived_raw_rec(ctx, st, seen, depth + 1) {
        return true;
    }
    let intfs = interfaces(ctx, ty);
    for intf in intfs {
        if is_derived_raw_rec(ctx, intf, seen, depth + 1) {
            return true;
        }
    }
    false
}

/// Return whether `ty` has unchecked bounds (raw / derived-raw or parameterized bounds requiring
/// unchecked conversion).
pub(crate) fn has_unchecked_bounds(ctx: &mut CompilerContext<'_>, ty: TypeId) -> bool {
    has_unchecked_bounds_rec(ctx, ty, 0)
}

fn has_unchecked_bounds_rec(ctx: &mut CompilerContext<'_>, ty: TypeId, depth: usize) -> bool {
    if depth >= MAX_RECURSION_DEPTH || is_erroneous(ctx, ty) {
        return false;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(_) => {
            if is_raw(ctx, ty) {
                return true;
            }
            let Some(tsym) = ctx.types[ty].tsym else {
                return false;
            };
            ctx.complete(tsym);
            let decl = ctx.syms[tsym].ty;
            let formals = all_params(ctx, decl);
            let actuals = all_params(ctx, ty);
            if formals.len() == actuals.len() && !formals.is_empty() {
                for (&formal, &actual) in formals.iter().zip(actuals.iter()) {
                    let f_bound = subst(ctx, upper_bound(ctx, formal), &formals, &actuals);
                    let arg_upper = wild_upper_bound(ctx, actual);
                    let mut warn = false;
                    if !is_subtype(ctx, arg_upper, f_bound)
                        && is_subtype_unchecked(ctx, arg_upper, f_bound, &mut warn)
                    {
                        return true;
                    }
                    if warn || has_unchecked_bounds_rec(ctx, arg_upper, depth + 1) {
                        return true;
                    }
                }
            }
            is_derived_raw(ctx, ty)
        }
        TypeKind::Array { elemtype } => {
            let elemtype = *elemtype;
            has_unchecked_bounds_rec(ctx, elemtype, depth + 1)
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            let ub = upper_bound(ctx, ty);
            ub != ty && has_unchecked_bounds_rec(ctx, ub, depth + 1)
        }
        TypeKind::Wildcard { .. } => {
            let ub = wild_upper_bound(ctx, ty);
            ub != ty && has_unchecked_bounds_rec(ctx, ub, depth + 1)
        }
        _ => false,
    }
}

/// Return the upper bound of a type variable, captured type, or wildcard, or `ty` itself.
pub(crate) fn upper_bound(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    match ctx.types[ty].kind {
        TypeKind::TypeVar { bound, .. } | TypeKind::Captured { bound, .. } => {
            bound.unwrap_or(ctx.symtab.object_type)
        }
        TypeKind::Wildcard { .. } => wild_upper_bound(ctx, ty),
        TypeKind::UndetVar(ref u) => u.inst.unwrap_or(u.qtype),
        _ => ty,
    }
}

/// Return the lower bound of a type variable, captured type, or wildcard, or `symtab.bot_type`.
pub(crate) fn lower_bound(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    match ctx.types[ty].kind {
        TypeKind::TypeVar { lower, .. } | TypeKind::Captured { lower, .. } => lower,
        TypeKind::Wildcard { .. } => wild_lower_bound(ctx, ty),
        _ => ctx.symtab.bot_type,
    }
}

/// Get a wildcard's upper bound, returning non-wildcards unchanged (`Types.wildUpperBound`).
pub(crate) fn wild_upper_bound(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    wild_upper_bound_rec(ctx, ty, 0)
}

fn wild_upper_bound_rec(ctx: &CompilerContext<'_>, ty: TypeId, depth: usize) -> TypeId {
    if depth >= MAX_RECURSION_DEPTH {
        return ctx.symtab.object_type;
    }
    match ctx.types[ty].kind {
        TypeKind::Wildcard {
            ty: inner,
            kind,
            bound,
        } => {
            if matches!(kind, BoundKind::Super | BoundKind::Unbound) {
                match bound {
                    None => ctx.symtab.object_type,
                    Some(b) => upper_bound(ctx, b),
                }
            } else {
                wild_upper_bound_rec(ctx, inner, depth + 1)
            }
        }
        _ => ty,
    }
}

/// Get a capture variable's upper bound, returning other types unchanged (`Types.cvarUpperBound`).
pub(crate) fn cvar_upper_bound(ctx: &CompilerContext<'_>, mut ty: TypeId) -> TypeId {
    for _ in 0..MAX_RECURSION_DEPTH {
        match ctx.types[ty].kind {
            TypeKind::Captured { bound, .. } => {
                let next = bound.unwrap_or(ctx.symtab.object_type);
                if next == ty {
                    break;
                }
                ty = next;
            }
            _ => break,
        }
    }
    ty
}

/// Get a wildcard's lower bound, returning non-wildcards unchanged (`Types.wildLowerBound`).
pub(crate) fn wild_lower_bound(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    wild_lower_bound_rec(ctx, ty, 0)
}

fn wild_lower_bound_rec(ctx: &CompilerContext<'_>, ty: TypeId, depth: usize) -> TypeId {
    if depth >= MAX_RECURSION_DEPTH {
        return ctx.symtab.bot_type;
    }
    match ctx.types[ty].kind {
        TypeKind::Wildcard {
            ty: inner, kind, ..
        } => {
            if matches!(kind, BoundKind::Extends | BoundKind::Unbound) {
                ctx.symtab.bot_type
            } else {
                wild_lower_bound_rec(ctx, inner, depth + 1)
            }
        }
        _ => ty,
    }
}

/// Get a capture variable's lower bound, returning other types unchanged (`Types.cvarLowerBound`).
pub(crate) fn cvar_lower_bound(ctx: &CompilerContext<'_>, mut ty: TypeId) -> TypeId {
    for _ in 0..MAX_RECURSION_DEPTH {
        match ctx.types[ty].kind {
            TypeKind::Captured { lower, .. } => {
                if lower == ty {
                    break;
                }
                ty = lower;
            }
            _ => break,
        }
    }
    ty
}

/// Skip type variables until a class/array type is found, optionally applying capture conversion
/// (`Types.skipTypeVars`).
pub(crate) fn skip_type_vars(
    ctx: &mut CompilerContext<'_>,
    mut site: TypeId,
    do_capture: bool,
) -> TypeId {
    for _ in 0..MAX_RECURSION_DEPTH {
        if ctx.types[site].tag != TypeTag::TypeVar {
            break;
        }
        let next = upper_bound(ctx, site);
        if next == site {
            break;
        }
        site = next;
    }
    if do_capture { capture(ctx, site) } else { site }
}

/// Return the class symbol that boxes the given primitive type (`Types.boxedClass`).
pub(crate) fn boxed_class(ctx: &CompilerContext<'_>, ty: TypeId) -> SymId {
    let tag = ctx.types[ty].tag;
    ctx.symtab
        .boxed_type(tag)
        .and_then(|bt| ctx.types[bt].tsym)
        .unwrap_or(ctx.symtab.no_symbol)
}

/// Return the boxed type if `ty` is primitive, otherwise return `ty` itself
/// (`Types.boxedTypeOrType`).
pub(crate) fn boxed_type_or_type(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    if is_primitive(ctx, ty) {
        let sym = boxed_class(ctx, ty);
        if sym != ctx.symtab.no_symbol {
            return ctx.syms[sym].ty;
        }
    }
    ty
}

/// Return the primitive type corresponding to a boxed type, or `symtab.no_type`
/// (`Types.unboxedType`).
pub(crate) fn unboxed_type(ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
    if ctx.types[ty].tag == TypeTag::Error {
        return ctx.symtab.no_type;
    }
    if let Some(prim) = ctx.symtab.unboxed_type(ty, &ctx.types) {
        return prim;
    }
    let pairs = [
        (ctx.symtab.boxed_byte_type, ctx.symtab.byte_type),
        (ctx.symtab.boxed_char_type, ctx.symtab.char_type),
        (ctx.symtab.boxed_short_type, ctx.symtab.short_type),
        (ctx.symtab.boxed_int_type, ctx.symtab.int_type),
        (ctx.symtab.boxed_long_type, ctx.symtab.long_type),
        (ctx.symtab.boxed_float_type, ctx.symtab.float_type),
        (ctx.symtab.boxed_double_type, ctx.symtab.double_type),
        (ctx.symtab.boxed_boolean_type, ctx.symtab.boolean_type),
    ];
    for (boxed_ty, prim_ty) in pairs {
        if let Some(boxed_sym) = ctx.types[boxed_ty].tsym
            && as_super(ctx, ty, boxed_sym).is_some()
        {
            return prim_ty;
        }
    }
    ctx.symtab.no_type
}

/// Return the unboxed primitive type if `ty` is a boxed class, otherwise return `ty` itself
/// (`Types.unboxedTypeOrType`).
pub(crate) fn unboxed_type_or_type(ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
    let u = unboxed_type(ctx, ty);
    if ctx.types[u].tag == TypeTag::None {
        ty
    } else {
        u
    }
}

// ============================================================================
// 2. Hierarchy & supertypes
// ============================================================================

/// Return the direct supertype of `ty` (`Types.supertype`).
pub(crate) fn supertype(ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
    supertype_rec(ctx, ty, 0)
}

fn supertype_rec(ctx: &mut CompilerContext<'_>, ty: TypeId, depth: usize) -> TypeId {
    if depth >= MAX_RECURSION_DEPTH {
        return ctx.symtab.no_type;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            if let Some(st) = c.supertype_field {
                return st;
            }
            let Some(tsym) = ctx.types[ty].tsym else {
                return ctx.symtab.no_type;
            };
            ctx.complete(tsym);
            // Completion may have populated `ty`'s own supertype_field if `ty == tsym.ty`.
            if let TypeKind::Class(ref c2) = ctx.types[ty].kind
                && let Some(st) = c2.supertype_field
            {
                return st;
            }

            let decl_ty = ctx.syms[tsym].ty;
            let object_sym = ctx.types[ctx.symtab.object_type].tsym;
            let is_object = Some(tsym) == object_sym;
            let is_intf = ctx.syms[tsym].is_interface();

            let decl_super = if is_object {
                ctx.symtab.no_type
            } else if let TypeKind::Class(ref dc) = ctx.types[decl_ty].kind {
                match dc.supertype_field {
                    Some(st) if st != ctx.symtab.no_type => st,
                    _ if is_intf => ctx.symtab.object_type,
                    Some(st) => st,
                    None => ctx.symtab.no_type,
                }
            } else {
                ctx.symtab.no_type
            };

            if ty == decl_ty {
                if let TypeKind::Class(ref mut c_mut) = ctx.types[ty].kind {
                    c_mut.supertype_field = Some(decl_super);
                }
                return decl_super;
            }

            let computed = if has_erased_supertypes(ctx, ty) {
                erasure_recursive(ctx, decl_super)
            } else if has_all_params(ctx, decl_ty) {
                let cb = class_bound(ctx, ty);
                let actuals = all_params(ctx, cb);
                let formals = all_params(ctx, decl_ty);
                subst(ctx, decl_super, &formals, &actuals)
            } else {
                decl_super
            };
            if let TypeKind::Class(ref mut c_mut) = ctx.types[ty].kind {
                c_mut.supertype_field = Some(computed);
            }
            computed
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            let ub = upper_bound(ctx, ty);
            if ub == ty {
                return ctx.symtab.object_type;
            }
            if ctx.types[ub].tag == TypeTag::TypeVar
                || (!is_compound(ctx, ub) && !ty_is_interface_complete(ctx, ub))
            {
                ub
            } else {
                supertype_rec(ctx, ub, depth + 1)
            }
        }
        TypeKind::Array { elemtype } => {
            let elemtype = *elemtype;
            if is_primitive(ctx, elemtype) || is_same_type(ctx, elemtype, ctx.symtab.object_type) {
                array_super_type(ctx)
            } else {
                let sup_elem = supertype_rec(ctx, elemtype, depth + 1);
                if sup_elem == ctx.symtab.no_type {
                    array_super_type(ctx)
                } else {
                    make_array_type(ctx, sup_elem)
                }
            }
        }
        TypeKind::ForAll { qtype, .. } => {
            let qtype = *qtype;
            supertype_rec(ctx, qtype, depth + 1)
        }
        TypeKind::UndetVar(u) => {
            let q = u.qtype;
            supertype_rec(ctx, q, depth + 1)
        }
        _ => ctx.symtab.no_type,
    }
}

/// Return the interfaces directly implemented/extended by `ty` (`Types.interfaces`).
pub(crate) fn interfaces(ctx: &mut CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    interfaces_rec(ctx, ty, 0)
}

fn interfaces_rec(ctx: &mut CompilerContext<'_>, ty: TypeId, depth: usize) -> Vec<TypeId> {
    if depth >= MAX_RECURSION_DEPTH {
        return Vec::new();
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            if let Some(ref intfs) = c.interfaces_field {
                return intfs.clone();
            }
            let Some(tsym) = ctx.types[ty].tsym else {
                return Vec::new();
            };
            ctx.complete(tsym);
            if let TypeKind::Class(ref c2) = ctx.types[ty].kind
                && let Some(ref intfs) = c2.interfaces_field
            {
                return intfs.clone();
            }
            let decl_ty = ctx.syms[tsym].ty;
            let decl_intfs = if let TypeKind::Class(ref dc) = ctx.types[decl_ty].kind {
                if let Some(ref all) = dc.all_interfaces_field {
                    all.clone()
                } else {
                    dc.interfaces_field.clone().unwrap_or_default()
                }
            } else {
                Vec::new()
            };

            if ty == decl_ty {
                if let TypeKind::Class(ref mut c_mut) = ctx.types[ty].kind {
                    c_mut.interfaces_field = Some(decl_intfs.clone());
                }
                return decl_intfs;
            }

            let computed = if decl_intfs.is_empty() {
                decl_intfs
            } else if has_erased_supertypes(ctx, ty) {
                erasure_recursive_list(ctx, &decl_intfs)
            } else if has_all_params(ctx, decl_ty) {
                let actuals = all_params(ctx, ty);
                let formals = all_params(ctx, decl_ty);
                subst_list(ctx, &decl_intfs, &formals, &actuals)
            } else {
                decl_intfs
            };
            if let TypeKind::Class(ref mut c_mut) = ctx.types[ty].kind {
                c_mut.interfaces_field = Some(computed.clone());
            }
            computed
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            let ub = upper_bound(ctx, ty);
            if ub == ty {
                return Vec::new();
            }
            if is_compound(ctx, ub) {
                interfaces_rec(ctx, ub, depth + 1)
            } else if ty_is_interface_complete(ctx, ub) {
                vec![ub]
            } else {
                Vec::new()
            }
        }
        TypeKind::ForAll { qtype, .. } => {
            let qtype = *qtype;
            interfaces_rec(ctx, qtype, depth + 1)
        }
        TypeKind::UndetVar(u) => {
            let q = u.qtype;
            interfaces_rec(ctx, q, depth + 1)
        }
        _ => Vec::new(),
    }
}

/// Return all direct supertypes of `ty` (`Types.directSupertypes`).
pub(crate) fn direct_supertypes(ctx: &mut CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    if is_intersection(ctx, ty) {
        return intersection_explicit_components(ctx, ty);
    }
    let sup = supertype(ctx, ty);
    let intfs = interfaces(ctx, ty);
    if sup == ctx.symtab.no_type || sup == ty {
        intfs
    } else {
        let mut out = Vec::with_capacity(1 + intfs.len());
        out.push(sup);
        out.extend(intfs);
        out
    }
}

/// Is `isym` a direct superinterface of `origin` (`Types.isDirectSuperInterface`)?
pub(crate) fn is_direct_super_interface(
    ctx: &mut CompilerContext<'_>,
    isym: SymId,
    origin: SymId,
) -> bool {
    let origin_ty = ctx.syms[origin].ty;
    interfaces(ctx, origin_ty)
        .into_iter()
        .any(|i| ctx.types[i].tsym == Some(isym))
}

/// If `ty` is a (possibly selected) type variable, return the bounding class of `ty`, otherwise
/// return `ty` itself (`Types.classBound`).
pub(crate) fn class_bound(ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
    class_bound_rec(ctx, ty, 0)
}

fn class_bound_rec(ctx: &mut CompilerContext<'_>, ty: TypeId, depth: usize) -> TypeId {
    if depth >= MAX_RECURSION_DEPTH {
        return ty;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            let outer_field = c.outer_field;
            if outer_field == ctx.symtab.no_type {
                return ty;
            }
            let outer1 = class_bound_rec(ctx, outer_field, depth + 1);
            if outer1 != outer_field
                && let Some(tsym) = ctx.types[ty].tsym
            {
                let mut data = ctx.types[ty].clone();
                if let TypeKind::Class(ref mut cd) = data.kind {
                    cd.outer_field = outer1;
                    cd.allparams_field = None;
                    cd.supertype_field = None;
                    cd.interfaces_field = None;
                }
                data.tsym = Some(tsym);
                return ctx.types.alloc(data);
            }
            ty
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            let st = supertype(ctx, ty);
            class_bound_rec(ctx, st, depth + 1)
        }
        TypeKind::ForAll { qtype, .. } => {
            let qtype = *qtype;
            class_bound_rec(ctx, qtype, depth + 1)
        }
        TypeKind::UndetVar(u) => {
            let q = u.qtype;
            class_bound_rec(ctx, q, depth + 1)
        }
        _ => ty,
    }
}

/// Set the upper bound of type variable `tvar` from a non-empty list of bounds (`Types.setBounds`).
pub(crate) fn set_bounds(ctx: &mut CompilerContext<'_>, tvar: TypeId, bounds: Vec<TypeId>) {
    if bounds.is_empty() {
        return;
    }
    let all_interfaces = ty_is_interface_complete(ctx, bounds[0]);
    set_bounds_explicit(ctx, tvar, bounds, all_interfaces);
}

/// Set the upper bound of `tvar` without triggering symbol completion (`Types.setBounds`).
pub(crate) fn set_bounds_explicit(
    ctx: &mut CompilerContext<'_>,
    tvar: TypeId,
    bounds: Vec<TypeId>,
    all_interfaces: bool,
) {
    if bounds.is_empty() {
        return;
    }
    let ub = if bounds.len() == 1 {
        bounds[0]
    } else {
        make_intersection_type_explicit(ctx, bounds, all_interfaces)
    };
    match &mut ctx.types[tvar].kind {
        TypeKind::TypeVar { bound, .. } | TypeKind::Captured { bound, .. } => {
            *bound = Some(ub);
        }
        _ => {}
    }
}

/// Return the list of explicit upper bounds of a type variable (`Types.getBounds`).
pub(crate) fn get_bounds(ctx: &mut CompilerContext<'_>, tvar: TypeId) -> Vec<TypeId> {
    let ub = upper_bound(ctx, tvar);
    if ctx.types[ub].tag == TypeTag::None {
        Vec::new()
    } else if is_erroneous(ctx, ub) || !is_compound(ctx, ub) {
        vec![ub]
    } else {
        let erased = erasure(ctx, tvar);
        if ty_is_interface_complete(ctx, erased) {
            interfaces(ctx, tvar)
        } else {
            let mut out = vec![supertype(ctx, tvar)];
            out.extend(interfaces(ctx, tvar));
            out
        }
    }
}

/// Longest path length between `ty` and `java.lang.Object` in the inheritance graph (`Types.rank`).
pub(crate) fn rank(ctx: &mut CompilerContext<'_>, ty: TypeId) -> i32 {
    let mut seen = Vec::new();
    rank_rec(ctx, ty, &mut seen, 0)
}

fn rank_rec(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    seen: &mut Vec<TypeId>,
    depth: usize,
) -> i32 {
    if depth >= MAX_RECURSION_DEPTH || seen.contains(&ty) {
        return 0;
    }
    seen.push(ty);
    let result = match ctx.types[ty].tag {
        TypeTag::Class => {
            let is_object = ctx.types[ty]
                .tsym
                .is_some_and(|s| qualified_name(ctx, s) == ctx.names.java_lang_object);
            if is_object {
                0
            } else {
                let st = supertype(ctx, ty);
                let mut r = rank_rec(ctx, st, seen, depth + 1);
                for intf in interfaces(ctx, ty) {
                    let ri = rank_rec(ctx, intf, seen, depth + 1);
                    if ri > r {
                        r = ri;
                    }
                }
                r + 1
            }
        }
        TypeTag::TypeVar => {
            let st = supertype(ctx, ty);
            let mut r = rank_rec(ctx, st, seen, depth + 1);
            for intf in interfaces(ctx, ty) {
                let ri = rank_rec(ctx, intf, seen, depth + 1);
                if ri > r {
                    r = ri;
                }
            }
            r + 1
        }
        _ => 0,
    };
    seen.pop();
    result
}

/// Partial order between type symbols refining the inheritance graph (`TypeSymbol.precedes`).
///
/// Type variables always precede class symbols; among class symbols, higher rank precedes lower
/// rank, with ties broken lexicographically by qualified name.
pub(crate) fn precedes(ctx: &mut CompilerContext<'_>, sym1: SymId, sym2: SymId) -> bool {
    if sym1 == sym2 {
        return false;
    }
    let t1 = ctx.syms[sym1].ty;
    let t2 = ctx.syms[sym2].ty;
    let tag1 = ctx.types[t1].tag;
    let tag2 = ctx.types[t2].tag;
    if tag1 == tag2 {
        if tag1 == TypeTag::Class {
            let r1 = rank(ctx, t1);
            let r2 = rank(ctx, t2);
            if r2 < r1 {
                return true;
            }
            if r2 == r1 {
                let n1 = qualified_name(ctx, sym1);
                let n2 = qualified_name(ctx, sym2);
                return ctx.names.as_str(n1) < ctx.names.as_str(n2);
            }
            return false;
        } else if tag1 == TypeTag::TypeVar {
            return is_subtype(ctx, t1, t2);
        }
    }
    tag1 == TypeTag::TypeVar
}

/// Returns the topological supertype closure of `ty`, ordered by `precedes` (`Types.closure`).
pub(crate) fn closure(ctx: &mut CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    let mut seen = HashSet::new();
    closure_rec(ctx, ty, &mut seen, 0)
}

fn closure_rec(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    seen: &mut HashSet<TypeId>,
    depth: usize,
) -> Vec<TypeId> {
    if depth >= MAX_RECURSION_DEPTH || !seen.insert(ty) {
        return Vec::new();
    }
    let st = supertype(ctx, ty);
    let mut cl = if is_compound(ctx, ty) {
        closure_rec(ctx, st, seen, depth + 1)
    } else if ctx.types[st].tag == TypeTag::Class {
        let sub = closure_rec(ctx, st, seen, depth + 1);
        closure_insert(ctx, sub, ty)
    } else if ctx.types[st].tag == TypeTag::TypeVar {
        let mut sub = closure_rec(ctx, st, seen, depth + 1);
        sub.insert(0, ty);
        sub
    } else {
        vec![ty]
    };
    for intf in interfaces(ctx, ty) {
        let icl = closure_rec(ctx, intf, seen, depth + 1);
        cl = closure_union(ctx, &cl, &icl);
    }
    seen.remove(&ty);
    cl
}

/// Insert `ty` into a `precedes`-ordered closure, skipping duplicates with the same `tsym`
/// (`Types.insert`).
pub(crate) fn closure_insert(
    ctx: &mut CompilerContext<'_>,
    mut cl: Vec<TypeId>,
    ty: TypeId,
) -> Vec<TypeId> {
    let tsym = ctx.types[ty].tsym;
    let mut pos = cl.len();
    for (i, &cur) in cl.iter().enumerate() {
        let csym = ctx.types[cur].tsym;
        if tsym == csym {
            return cl;
        }
        if let (Some(s1), Some(s2)) = (tsym, csym)
            && precedes(ctx, s1, s2)
        {
            pos = i;
            break;
        }
    }
    cl.insert(pos, ty);
    cl
}

/// Form the union of two `precedes`-ordered closures (`Types.union`).
pub(crate) fn closure_union(
    ctx: &mut CompilerContext<'_>,
    cl1: &[TypeId],
    cl2: &[TypeId],
) -> Vec<TypeId> {
    let mut out = Vec::with_capacity(cl1.len() + cl2.len());
    let (mut i, mut j) = (0, 0);
    while i < cl1.len() && j < cl2.len() {
        let t1 = cl1[i];
        let t2 = cl2[j];
        let s1 = ctx.types[t1].tsym;
        let s2 = ctx.types[t2].tsym;
        if s1 == s2 {
            out.push(t1);
            i += 1;
            j += 1;
        } else if let (Some(sym1), Some(sym2)) = (s1, s2)
            && precedes(ctx, sym2, sym1)
        {
            out.push(t2);
            j += 1;
        } else {
            out.push(t1);
            i += 1;
        }
    }
    out.extend_from_slice(&cl1[i..]);
    out.extend_from_slice(&cl2[j..]);
    out
}

/// Return the (most specific) supertype of `ty` whose symbol is `sym`, or `None` (`Types.asSuper`).
pub(crate) fn as_super(ctx: &mut CompilerContext<'_>, ty: TypeId, sym: SymId) -> Option<TypeId> {
    if Some(sym) == ctx.types[ctx.symtab.object_type].tsym {
        return match ctx.types[ty].tag {
            TypeTag::Class | TypeTag::Array | TypeTag::TypeVar | TypeTag::Error => {
                Some(ctx.symtab.object_type)
            }
            _ => None,
        };
    }
    let mut seen = Vec::new();
    as_super_rec(ctx, ty, sym, &mut seen, 0)
}

fn as_super_rec(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    sym: SymId,
    seen: &mut Vec<SymId>,
    depth: usize,
) -> Option<TypeId> {
    if depth >= MAX_RECURSION_DEPTH {
        return None;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(_) => {
            let c = ctx.types[ty].tsym?;
            if c == sym {
                return Some(ty);
            }
            if seen.contains(&c) {
                return None;
            }
            seen.push(c);
            let st = supertype(ctx, ty);
            let res = if matches!(ctx.types[st].tag, TypeTag::Class | TypeTag::TypeVar)
                && let Some(x) = as_super_rec(ctx, st, sym, seen, depth + 1)
            {
                Some(x)
            } else if sym_is_interface(ctx, sym) {
                let mut found = None;
                for intf in interfaces(ctx, ty) {
                    if ctx.types[intf].tag != TypeTag::Error
                        && let Some(x) = as_super_rec(ctx, intf, sym, seen, depth + 1)
                    {
                        found = Some(x);
                        break;
                    }
                }
                found
            } else {
                None
            };
            seen.pop();
            res
        }
        TypeKind::Array { .. } => {
            let sym_ty = ctx.syms[sym].ty;
            if is_subtype(ctx, ty, sym_ty) {
                Some(sym_ty)
            } else {
                None
            }
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            if ctx.types[ty].tsym == Some(sym) {
                Some(ty)
            } else {
                let ub = upper_bound(ctx, ty);
                if ub == ty {
                    None
                } else {
                    as_super_rec(ctx, ub, sym, seen, depth + 1)
                }
            }
        }
        TypeKind::ForAll { qtype, .. } => {
            let qtype = *qtype;
            as_super_rec(ctx, qtype, sym, seen, depth + 1)
        }
        TypeKind::UndetVar(u) => {
            let q = u.qtype;
            as_super_rec(ctx, q, sym, seen, depth + 1)
        }
        TypeKind::Error { .. } => Some(ty),
        _ => None,
    }
}

/// Return the base type of `ty` or any of its outer types starting with `sym` (`Types.asOuterSuper`).
pub(crate) fn as_outer_super(
    ctx: &mut CompilerContext<'_>,
    mut ty: TypeId,
    sym: SymId,
) -> Option<TypeId> {
    match ctx.types[ty].tag {
        TypeTag::Class => {
            for _ in 0..MAX_RECURSION_DEPTH {
                if let Some(s) = as_super(ctx, ty, sym) {
                    return Some(s);
                }
                let outer = enclosing_type(ctx, ty);
                if ctx.types[outer].tag != TypeTag::Class || outer == ty {
                    break;
                }
                ty = outer;
            }
            None
        }
        TypeTag::Array => {
            let sym_ty = ctx.syms[sym].ty;
            if is_subtype(ctx, ty, sym_ty) {
                Some(sym_ty)
            } else {
                None
            }
        }
        TypeTag::TypeVar => as_super(ctx, ty, sym),
        TypeTag::Error => Some(ty),
        _ => None,
    }
}

/// Return the base type of `ty` or any of its enclosing types starting with `sym`
/// (`Types.asEnclosingSuper`).
pub(crate) fn as_enclosing_super(
    ctx: &mut CompilerContext<'_>,
    mut ty: TypeId,
    sym: SymId,
) -> Option<TypeId> {
    match ctx.types[ty].tag {
        TypeTag::Class => {
            for _ in 0..MAX_RECURSION_DEPTH {
                if let Some(s) = as_super(ctx, ty, sym) {
                    return Some(s);
                }
                let outer = enclosing_type(ctx, ty);
                let next = if ctx.types[outer].tag == TypeTag::Class {
                    outer
                } else if let Some(tsym) = ctx.types[ty].tsym
                    && let Some(owner) = ctx.syms[tsym].owner
                    && let Some(ec) = encl_class(ctx, owner)
                {
                    ctx.syms[ec].ty
                } else {
                    ctx.symtab.no_type
                };
                if ctx.types[next].tag != TypeTag::Class || next == ty {
                    break;
                }
                ty = next;
            }
            None
        }
        TypeTag::Array => {
            let sym_ty = ctx.syms[sym].ty;
            if is_subtype(ctx, ty, sym_ty) {
                Some(sym_ty)
            } else {
                None
            }
        }
        TypeTag::TypeVar => as_super(ctx, ty, sym),
        TypeTag::Error => Some(ty),
        _ => None,
    }
}

/// Return the least specific subtype of `ty` that starts with symbol `sym` (`Types.asSub`).
pub(crate) fn as_sub(ctx: &mut CompilerContext<'_>, ty: TypeId, sym: SymId) -> Option<TypeId> {
    match ctx.types[ty].kind {
        TypeKind::Class(_) => {
            let tsym = ctx.types[ty].tsym?;
            if tsym == sym {
                return Some(ty);
            }
            ctx.complete(sym);
            let sym_ty = ctx.syms[sym].ty;
            let base = as_super(ctx, sym_ty, tsym)?;
            let (from, to) = adapt(ctx, base, ty).ok()?;
            let mut res = subst(ctx, sym_ty, &from, &to);
            if !is_subtype(ctx, res, ty) {
                return None;
            }
            let sym_params = all_params(ctx, sym_ty);
            let open_vars: Vec<TypeId> = sym_params
                .into_iter()
                .filter(|&p| contains(ctx, res, p) && !contains(ctx, ty, p))
                .collect();
            if !open_vars.is_empty() {
                if is_raw(ctx, ty) {
                    res = erasure(ctx, res);
                } else {
                    let qs: Vec<TypeId> = open_vars
                        .iter()
                        .map(|&ov| {
                            ctx.types.alloc_wildcard(
                                ctx.symtab.object_type,
                                BoundKind::Unbound,
                                ctx.symtab.bound_class,
                                Some(ov),
                            )
                        })
                        .collect();
                    res = subst(ctx, res, &open_vars, &qs);
                }
            }
            Some(res)
        }
        TypeKind::Error { .. } => Some(ty),
        TypeKind::ForAll { qtype, .. } => as_sub(ctx, qtype, sym),
        TypeKind::UndetVar(ref u) => {
            let q = u.qtype;
            as_sub(ctx, q, sym)
        }
        _ => None,
    }
}

// ============================================================================
// 3. Substitution & erasure
// ============================================================================

/// Attach `tvar` as the formal type parameter bound of a wildcard (`Type.withTypeVar`).
pub(crate) fn with_type_var(ctx: &mut CompilerContext<'_>, ty: TypeId, tvar: TypeId) -> TypeId {
    if let TypeKind::Wildcard {
        ty: wty,
        kind,
        bound,
    } = ctx.types[ty].kind
    {
        if bound == Some(tvar) {
            return ty;
        }
        let mut cloned = ctx.types[ty].clone();
        cloned.kind = TypeKind::Wildcard {
            ty: wty,
            kind,
            bound: Some(tvar),
        };
        return ctx.types.alloc(cloned);
    }
    ty
}

/// Substitute all occurrences of types in `from` with corresponding types in `to` (`Types.subst`).
///
/// Matches `from` and `to` from the right when lengths differ.
pub(crate) fn subst(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    from: &[TypeId],
    to: &[TypeId],
) -> TypeId {
    if from.is_empty() || to.is_empty() {
        return ty;
    }
    let (from, to) = match from.len().cmp(&to.len()) {
        Ordering::Greater => (&from[from.len() - to.len()..], to),
        Ordering::Less => (from, &to[to.len() - from.len()..]),
        Ordering::Equal => (from, to),
    };
    subst_rec(ctx, ty, from, to, 0)
}

/// Substitute `from` -> `to` over a slice of types (`Types.subst(List, ...)`).
pub(crate) fn subst_list(
    ctx: &mut CompilerContext<'_>,
    tys: &[TypeId],
    from: &[TypeId],
    to: &[TypeId],
) -> Vec<TypeId> {
    if from.is_empty() || to.is_empty() {
        return tys.to_vec();
    }
    tys.iter().map(|&t| subst(ctx, t, from, to)).collect()
}

#[expect(
    clippy::too_many_lines,
    reason = "1:1 port of javac Types.Subst across all TypeKind variants"
)]
fn subst_rec(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    from: &[TypeId],
    to: &[TypeId],
    depth: usize,
) -> TypeId {
    if depth >= MAX_RECURSION_DEPTH {
        return ty;
    }
    match &ctx.types[ty].kind {
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            for (&f, &t) in from.iter().zip(to.iter()) {
                if is_same_tvar(ctx, ty, f) {
                    return with_type_var(ctx, t, ty);
                }
            }
            ty
        }
        TypeKind::Class(c) => {
            if is_compound(ctx, ty) {
                let st0 = supertype(ctx, ty);
                let is0 = interfaces(ctx, ty);
                let st1 = subst_rec(ctx, st0, from, to, depth + 1);
                let mut changed = st1 != st0;
                let mut is1 = Vec::with_capacity(is0.len());
                for i in is0 {
                    let i1 = subst_rec(ctx, i, from, to, depth + 1);
                    if i1 != i {
                        changed = true;
                    }
                    is1.push(i1);
                }
                if !changed {
                    return ty;
                }
                let mut bounds = Vec::with_capacity(1 + is1.len());
                if st1 != ctx.symtab.no_type {
                    bounds.push(st1);
                }
                bounds.extend(is1);
                return make_intersection_type(ctx, bounds);
            }
            let outer_field = c.outer_field;
            let param_len = c.typarams_field.len();
            if outer_field == ctx.symtab.no_type && param_len == 0 {
                return ty;
            }
            let outer1 = subst_rec(ctx, outer_field, from, to, depth + 1);
            let mut changed = outer1 != outer_field;
            let mut params1: Option<Vec<TypeId>> = None;
            for i in 0..param_len {
                let p = match &ctx.types[ty].kind {
                    TypeKind::Class(c) => c.typarams_field[i],
                    _ => unreachable!(),
                };
                let p1 = subst_rec(ctx, p, from, to, depth + 1);
                if p1 != p {
                    changed = true;
                    let vec = params1.get_or_insert_with(|| match &ctx.types[ty].kind {
                        TypeKind::Class(c) => {
                            let mut v = Vec::with_capacity(param_len);
                            v.extend_from_slice(&c.typarams_field[..i]);
                            v
                        }
                        _ => unreachable!(),
                    });
                    vec.push(p1);
                } else if let Some(ref mut vec) = params1 {
                    vec.push(p1);
                }
            }
            if !changed {
                ty
            } else if let Some(tsym) = ctx.types[ty].tsym {
                let final_params = params1.unwrap_or_else(|| match &ctx.types[ty].kind {
                    TypeKind::Class(c) => c.typarams_field.clone(),
                    _ => unreachable!(),
                });
                let meta = ctx.types[ty].metadata.clone();
                let new_ty = ctx.types.alloc_class(outer1, final_params, tsym);
                ctx.types[new_ty].metadata = meta;
                new_ty
            } else {
                ty
            }
        }
        TypeKind::Wildcard {
            ty: wty,
            kind,
            bound,
        } => {
            let (wty, kind, bound) = (*wty, *kind, *bound);
            let mut w1 = subst_rec(ctx, wty, from, to, depth + 1);
            if w1 == wty {
                return ty;
            }
            if matches!(kind, BoundKind::Extends | BoundKind::Unbound) && is_extends_bound(ctx, w1)
            {
                w1 = wild_upper_bound(ctx, w1);
            }
            let meta = ctx.types[ty].metadata.clone();
            let new_ty = ctx
                .types
                .alloc_wildcard(w1, kind, ctx.symtab.bound_class, bound);
            ctx.types[new_ty].metadata = meta;
            new_ty
        }
        TypeKind::Array { .. } => {
            let (base, dims) = peel_array(ctx, ty);
            let e1 = subst_rec(ctx, base, from, to, depth + 1);
            if e1 == base {
                ty
            } else {
                let mut cur = e1;
                for _ in 0..dims {
                    cur = make_array_type(ctx, cur);
                }
                cur
            }
        }
        TypeKind::Method(m) => {
            let restype = m.restype;
            let recvtype = m.recvtype;
            let arg_len = m.argtypes.len();
            let thrown_len = m.thrown.len();
            let mut changed = false;
            let mut args1: Option<Vec<TypeId>> = None;
            for i in 0..arg_len {
                let a = match &ctx.types[ty].kind {
                    TypeKind::Method(m) => m.argtypes[i],
                    _ => unreachable!(),
                };
                let a1 = subst_rec(ctx, a, from, to, depth + 1);
                if a1 != a {
                    changed = true;
                    let vec = args1.get_or_insert_with(|| match &ctx.types[ty].kind {
                        TypeKind::Method(m) => {
                            let mut v = Vec::with_capacity(arg_len);
                            v.extend_from_slice(&m.argtypes[..i]);
                            v
                        }
                        _ => unreachable!(),
                    });
                    vec.push(a1);
                } else if let Some(ref mut vec) = args1 {
                    vec.push(a1);
                }
            }
            let res1 = subst_rec(ctx, restype, from, to, depth + 1);
            if res1 != restype {
                changed = true;
            }
            let mut thrown1: Option<Vec<TypeId>> = None;
            for i in 0..thrown_len {
                let th = match &ctx.types[ty].kind {
                    TypeKind::Method(m) => m.thrown[i],
                    _ => unreachable!(),
                };
                let th1 = subst_rec(ctx, th, from, to, depth + 1);
                if th1 != th {
                    changed = true;
                    let vec = thrown1.get_or_insert_with(|| match &ctx.types[ty].kind {
                        TypeKind::Method(m) => {
                            let mut v = Vec::with_capacity(thrown_len);
                            v.extend_from_slice(&m.thrown[..i]);
                            v
                        }
                        _ => unreachable!(),
                    });
                    vec.push(th1);
                } else if let Some(ref mut vec) = thrown1 {
                    vec.push(th1);
                }
            }
            let recv1 = recvtype.map(|r| {
                let r1 = subst_rec(ctx, r, from, to, depth + 1);
                if r1 != r {
                    changed = true;
                }
                r1
            });
            if changed {
                let final_args = args1.unwrap_or_else(|| match &ctx.types[ty].kind {
                    TypeKind::Method(m) => m.argtypes.clone(),
                    _ => unreachable!(),
                });
                let final_thrown = thrown1.unwrap_or_else(|| match &ctx.types[ty].kind {
                    TypeKind::Method(m) => m.thrown.clone(),
                    _ => unreachable!(),
                });
                let new_ty =
                    ctx.types
                        .alloc_method(final_args, res1, final_thrown, ctx.symtab.method_class);
                if let TypeKind::Method(ref mut md) = ctx.types[new_ty].kind {
                    md.recvtype = recv1;
                }
                new_ty
            } else {
                ty
            }
        }
        TypeKind::ForAll { tvars, qtype } => {
            let tvars = tvars.clone();
            let qtype = *qtype;
            let (cur_tvars, cur_qtype) = if list_contains_any(ctx, to, &tvars) {
                let freevars = new_instances(ctx, &tvars);
                let renamed_qtype = subst(ctx, qtype, &tvars, &freevars);
                (freevars, renamed_qtype)
            } else {
                (tvars, qtype)
            };
            let tvars1 = subst_bounds(ctx, &cur_tvars, from, to);
            let qtype1 = subst_rec(ctx, cur_qtype, from, to, depth + 1);
            if tvars1 == cur_tvars && qtype1 == cur_qtype {
                ty
            } else if tvars1 == cur_tvars {
                ctx.types.alloc_forall(tvars1, qtype1)
            } else {
                let qtype2 = subst(ctx, qtype1, &cur_tvars, &tvars1);
                ctx.types.alloc_forall(tvars1, qtype2)
            }
        }
        _ => ty,
    }
}

/// Substitute `from` -> `to` inside the bounds of type variables `tvars` (`Types.substBounds`).
pub(crate) fn subst_bounds(
    ctx: &mut CompilerContext<'_>,
    tvars: &[TypeId],
    from: &[TypeId],
    to: &[TypeId],
) -> Vec<TypeId> {
    if tvars.is_empty() {
        return Vec::new();
    }
    let mut new_bounds = Vec::with_capacity(tvars.len());
    let mut changed = false;
    for &tv in tvars {
        let old_b = upper_bound(ctx, tv);
        let new_b = subst(ctx, old_b, from, to);
        if new_b != old_b {
            changed = true;
        }
        new_bounds.push(new_b);
    }
    if !changed {
        return tvars.to_vec();
    }
    let mut new_tvars = Vec::with_capacity(tvars.len());
    for &tv in tvars {
        let orig_tsym = ctx.types[tv].tsym;
        let meta = ctx.types[tv].metadata.clone();
        let fresh = ctx.types.alloc(TypeData {
            tag: TypeTag::TypeVar,
            tsym: None,
            metadata: meta,
            kind: TypeKind::TypeVar {
                bound: None,
                lower: ctx.symtab.bot_type,
            },
        });
        ctx.types[fresh].tsym = clone_tvar_sym(ctx, orig_tsym, fresh);
        new_tvars.push(fresh);
    }
    for (new_tv, nb) in new_tvars.iter().copied().zip(new_bounds) {
        let updated = subst(ctx, nb, tvars, &new_tvars);
        if let TypeKind::TypeVar { bound, .. } = &mut ctx.types[new_tv].kind {
            *bound = Some(updated);
        }
    }
    new_tvars
}

/// Allocate a fresh cloned `TypeVariableSymbol` pointing to `fresh_ty` so alpha-renamed type
/// variables remain distinct under `is_same_tvar` while preserving their source name and owner.
fn clone_tvar_sym(
    ctx: &mut CompilerContext<'_>,
    orig_tsym: Option<SymId>,
    fresh_ty: TypeId,
) -> Option<SymId> {
    let orig = orig_tsym?;
    let mut sym_data = ctx.syms[orig].clone();
    sym_data.ty = fresh_ty;
    sym_data.erasure_field = None;
    Some(ctx.syms.alloc(sym_data))
}

/// Substitute `from` -> `to` in the upper bound of a single type variable (`Types.substBound`).
pub(crate) fn subst_bound(
    ctx: &mut CompilerContext<'_>,
    tvar: TypeId,
    from: &[TypeId],
    to: &[TypeId],
) -> TypeId {
    let old_b = upper_bound(ctx, tvar);
    let bound1 = subst(ctx, old_b, from, to);
    if bound1 == old_b {
        return tvar;
    }
    let orig_tsym = ctx.types[tvar].tsym;
    let meta = ctx.types[tvar].metadata.clone();
    let fresh = ctx.types.alloc(TypeData {
        tag: TypeTag::TypeVar,
        tsym: None,
        metadata: meta,
        kind: TypeKind::TypeVar {
            bound: None,
            lower: ctx.symtab.bot_type,
        },
    });
    ctx.types[fresh].tsym = clone_tvar_sym(ctx, orig_tsym, fresh);
    let updated = subst(ctx, bound1, &[tvar], &[fresh]);
    if let TypeKind::TypeVar { bound, .. } = &mut ctx.types[fresh].kind {
        *bound = Some(updated);
    }
    fresh
}

/// Create fresh copies of `tvars`, updating recursive bounds from old to new (`Types.newInstances`).
pub(crate) fn new_instances(ctx: &mut CompilerContext<'_>, tvars: &[TypeId]) -> Vec<TypeId> {
    let mut fresh = Vec::with_capacity(tvars.len());
    for &tv in tvars {
        let orig_tsym = ctx.types[tv].tsym;
        let mut data = ctx.types[tv].clone();
        data.tsym = None;
        let fresh_ty = ctx.types.alloc(data);
        ctx.types[fresh_ty].tsym = clone_tvar_sym(ctx, orig_tsym, fresh_ty);
        fresh.push(fresh_ty);
    }
    for &new_tv in &fresh {
        let ub = upper_bound(ctx, new_tv);
        let new_ub = subst(ctx, ub, tvars, &fresh);
        match &mut ctx.types[new_tv].kind {
            TypeKind::TypeVar { bound, .. } | TypeKind::Captured { bound, .. } => {
                *bound = Some(new_ub);
            }
            _ => {}
        }
    }
    fresh
}

/// Compute and cache the erased type of a symbol (`Symbol.erasure`).
pub(crate) fn symbol_erasure(ctx: &mut CompilerContext<'_>, sym: SymId) -> TypeId {
    if let Some(cached) = ctx.syms[sym].erasure_field {
        return cached;
    }
    let is_class = matches!(ctx.syms[sym].detail, SymKind::Class(_));
    let erased = if is_class {
        let decl_ty = ctx.syms[sym].ty;
        let encl = enclosing_type(ctx, decl_ty);
        let erased_encl = erasure(ctx, encl);
        let meta = ctx.types[decl_ty].metadata.clone();
        let new_ty = ctx.types.alloc_class(erased_encl, Vec::new(), sym);
        ctx.types[new_ty].metadata = meta;
        new_ty
    } else {
        let sym_ty = ctx.syms[sym].ty;
        erasure(ctx, sym_ty)
    };
    ctx.syms[sym].erasure_field = Some(erased);
    erased
}

/// Type erasure `|ty|` (`Types.erasure`).
pub(crate) fn erasure(ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
    if erase_not_needed(ctx, ty) {
        return ty;
    }
    erasure_rec(ctx, ty, false, 0)
}

/// Erase a slice of types (`Types.erasure(List)`).
pub(crate) fn erasure_list(ctx: &mut CompilerContext<'_>, tys: &[TypeId]) -> Vec<TypeId> {
    tys.iter().map(|&t| erasure(ctx, t)).collect()
}

/// Recursive erasure producing `ErasedClassType` (`is_erased = true`) so supertypes are erased too
/// (`Types.erasureRecursive`).
pub(crate) fn erasure_recursive(ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
    if is_primitive(ctx, ty) {
        return ty;
    }
    erasure_rec(ctx, ty, true, 0)
}

/// Recursive erasure over a slice of types (`Types.erasureRecursive(List)`).
pub(crate) fn erasure_recursive_list(ctx: &mut CompilerContext<'_>, tys: &[TypeId]) -> Vec<TypeId> {
    tys.iter().map(|&t| erasure_recursive(ctx, t)).collect()
}

fn erase_not_needed(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    is_primitive(ctx, ty)
        || (ctx.types[ty].tsym.is_some()
            && ctx.types[ty].tsym == ctx.types[ctx.symtab.string_type].tsym)
}

#[expect(
    clippy::too_many_lines,
    reason = "1:1 port of javac Types.erasure across all TypeKind variants"
)]
fn erasure_rec(ctx: &mut CompilerContext<'_>, ty: TypeId, recurse: bool, depth: usize) -> TypeId {
    if is_primitive(ctx, ty) || depth >= MAX_RECURSION_DEPTH {
        return ty;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            if c.is_union {
                // Erase union type to the erasure of its LUB (`tsym.ty`).
                if let Some(tsym) = ctx.types[ty].tsym {
                    let lub_ty = ctx.syms[tsym].ty;
                    if lub_ty != ty {
                        return erasure_rec(ctx, lub_ty, recurse, depth + 1);
                    }
                }
                return ctx.symtab.object_type;
            }
            if c.is_intersection {
                if let Some(tsym) = ctx.types[ty].tsym
                    && let Some(ef) = ctx.syms[tsym].erasure_field
                {
                    return if recurse {
                        erasure_rec(ctx, ef, true, depth + 1)
                    } else {
                        ef
                    };
                }
                let comps = intersection_explicit_components(ctx, ty);
                if let Some(&first) = comps.first() {
                    return erasure_rec(ctx, first, recurse, depth + 1);
                }
                return ctx.symtab.object_type;
            }
            let Some(tsym) = ctx.types[ty].tsym else {
                return ty;
            };
            let erased = symbol_erasure(ctx, tsym);
            if recurse {
                let encl = enclosing_type(ctx, erased);
                let mut data = ctx.types[erased].clone();
                if let TypeKind::Class(ref mut cd) = data.kind {
                    cd.outer_field = encl;
                    cd.typarams_field.clear();
                    cd.allparams_field = None;
                    cd.supertype_field = None;
                    cd.interfaces_field = None;
                    cd.is_erased = true;
                }
                data.metadata.annotations.clear();
                data.metadata
                    .const_value
                    .clone_from(&ctx.types[ty].metadata.const_value);
                ctx.types.alloc(data)
            } else {
                erased
            }
        }
        TypeKind::Array { .. } => {
            let (base, dims) = peel_array(ctx, ty);
            let e1 = erasure_rec(ctx, base, recurse, depth + 1);
            if e1 == base {
                ty
            } else {
                let mut cur = e1;
                for _ in 0..dims {
                    cur = make_array_type(ctx, cur);
                }
                cur
            }
        }
        TypeKind::Method(m) => {
            let restype = m.restype;
            let arg_len = m.argtypes.len();
            let thrown_len = m.thrown.len();
            let mut changed = false;
            let mut args1: Option<Vec<TypeId>> = None;
            for i in 0..arg_len {
                let a = match &ctx.types[ty].kind {
                    TypeKind::Method(m) => m.argtypes[i],
                    _ => unreachable!(),
                };
                let a1 = erasure_rec(ctx, a, recurse, depth + 1);
                if a1 != a {
                    changed = true;
                    let vec = args1.get_or_insert_with(|| match &ctx.types[ty].kind {
                        TypeKind::Method(m) => {
                            let mut v = Vec::with_capacity(arg_len);
                            v.extend_from_slice(&m.argtypes[..i]);
                            v
                        }
                        _ => unreachable!(),
                    });
                    vec.push(a1);
                } else if let Some(ref mut vec) = args1 {
                    vec.push(a1);
                }
            }
            let res1 = erasure_rec(ctx, restype, recurse, depth + 1);
            if res1 != restype {
                changed = true;
            }
            let mut thrown1: Option<Vec<TypeId>> = None;
            for i in 0..thrown_len {
                let th = match &ctx.types[ty].kind {
                    TypeKind::Method(m) => m.thrown[i],
                    _ => unreachable!(),
                };
                let th1 = erasure_rec(ctx, th, recurse, depth + 1);
                if th1 != th {
                    changed = true;
                    let vec = thrown1.get_or_insert_with(|| match &ctx.types[ty].kind {
                        TypeKind::Method(m) => {
                            let mut v = Vec::with_capacity(thrown_len);
                            v.extend_from_slice(&m.thrown[..i]);
                            v
                        }
                        _ => unreachable!(),
                    });
                    vec.push(th1);
                } else if let Some(ref mut vec) = thrown1 {
                    vec.push(th1);
                }
            }
            if changed {
                let final_args = args1.unwrap_or_else(|| match &ctx.types[ty].kind {
                    TypeKind::Method(m) => m.argtypes.clone(),
                    _ => unreachable!(),
                });
                let final_thrown = thrown1.unwrap_or_else(|| match &ctx.types[ty].kind {
                    TypeKind::Method(m) => m.thrown.clone(),
                    _ => unreachable!(),
                });
                ctx.types
                    .alloc_method(final_args, res1, final_thrown, ctx.symtab.method_class)
            } else {
                ty
            }
        }
        TypeKind::ForAll { qtype, .. } => {
            let qtype = *qtype;
            erasure_rec(ctx, qtype, recurse, depth + 1)
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            let ub = upper_bound(ctx, ty);
            if ub == ty {
                ctx.symtab.object_type
            } else {
                erasure_rec(ctx, ub, recurse, depth + 1)
            }
        }
        TypeKind::Wildcard { .. } => {
            let ub = wild_upper_bound(ctx, ty);
            if ub == ty {
                ctx.symtab.object_type
            } else {
                erasure_rec(ctx, ub, recurse, depth + 1)
            }
        }
        TypeKind::UndetVar(u) => {
            let next = u.inst.unwrap_or(u.qtype);
            erasure_rec(ctx, next, recurse, depth + 1)
        }
        _ => ty,
    }
}

/// The type of `sym` seen as a member of `site` (`Types.memberType`).
pub(crate) fn member_type(ctx: &mut CompilerContext<'_>, site: TypeId, sym: SymId) -> TypeId {
    ctx.complete(sym);
    if (ctx.syms[sym].flags & flags::STATIC) != 0 {
        return ctx.syms[sym].ty;
    }
    member_type_rec(ctx, site, sym, 0)
}

fn member_type_rec(
    ctx: &mut CompilerContext<'_>,
    site: TypeId,
    sym: SymId,
    depth: usize,
) -> TypeId {
    if depth >= MAX_RECURSION_DEPTH {
        return ctx.syms[sym].ty;
    }
    match &ctx.types[site].kind {
        TypeKind::Wildcard { .. } => {
            let ub = wild_upper_bound(ctx, site);
            member_type_rec(ctx, ub, sym, depth + 1)
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            let ub = upper_bound(ctx, site);
            if ub == site {
                ctx.syms[sym].ty
            } else {
                let cap_ub = if ctx.types[ub].tag == TypeTag::Class {
                    capture(ctx, ub)
                } else {
                    ub
                };
                member_type_rec(ctx, cap_ub, sym, depth + 1)
            }
        }
        TypeKind::Array { .. } => {
            // JLS §10.7: an array type's `clone()` returns the array type itself and throws no
            // checked exceptions (`Types.memberType` / `Symtab.arrayCloneMethod`).
            if ctx.syms[sym].kind == Kind::Mth
                && ctx.syms[sym].name == ctx.names.clone
                && param_types(ctx, ctx.syms[sym].ty).is_empty()
            {
                ctx.types
                    .alloc_method(Vec::new(), site, Vec::new(), ctx.symtab.method_class)
            } else {
                ctx.syms[sym].ty
            }
        }
        TypeKind::Class(_) => {
            let Some(owner) = ctx.syms[sym].owner else {
                return ctx.syms[sym].ty;
            };
            ctx.complete(owner);
            let owner_ty = ctx.syms[owner].ty;
            if (ctx.syms[sym].flags & flags::STATIC) == 0 && is_parameterized(ctx, owner_ty) {
                let mut base = as_outer_super(ctx, site, owner);
                if is_compound(ctx, site) {
                    base = base.map(|b| capture(ctx, b));
                }
                if let Some(b) = base {
                    let owner_params = all_params(ctx, owner_ty);
                    let base_params = all_params(ctx, b);
                    if !owner_params.is_empty() {
                        if base_params.is_empty() {
                            // Receiver is raw: erase member type.
                            let st = ctx.syms[sym].ty;
                            return erasure(ctx, st);
                        }
                        let st = ctx.syms[sym].ty;
                        return subst(ctx, st, &owner_params, &base_params);
                    }
                }
            }
            ctx.syms[sym].ty
        }
        TypeKind::ForAll { qtype, .. } => {
            let qtype = *qtype;
            member_type_rec(ctx, qtype, sym, depth + 1)
        }
        TypeKind::UndetVar(u) => {
            let q = u.qtype;
            member_type_rec(ctx, q, sym, depth + 1)
        }
        TypeKind::Error { .. } => site,
        _ => ctx.syms[sym].ty,
    }
}

/// Clone a method (or `ForAll`) type with replaced parameter types (`Types.createMethodTypeWithParameters`).
pub(crate) fn create_method_type_with_parameters(
    ctx: &mut CompilerContext<'_>,
    original: TypeId,
    new_params: Vec<TypeId>,
) -> TypeId {
    match &ctx.types[original].kind {
        TypeKind::Method(m) => {
            let restype = m.restype;
            let thrown = m.thrown.clone();
            let recvtype = m.recvtype;
            let mt = ctx
                .types
                .alloc_method(new_params, restype, thrown, ctx.symtab.method_class);
            if let TypeKind::Method(ref mut md) = ctx.types[mt].kind {
                md.recvtype = recvtype;
            }
            mt
        }
        TypeKind::ForAll { tvars, qtype } => {
            let tvars = tvars.clone();
            let qtype = *qtype;
            let q = create_method_type_with_parameters(ctx, qtype, new_params);
            ctx.types.alloc_forall(tvars, q)
        }
        _ => original,
    }
}

/// Clone a method (or `ForAll`) type with replaced thrown types (`Types.createMethodTypeWithThrown`).
pub(crate) fn create_method_type_with_thrown(
    ctx: &mut CompilerContext<'_>,
    original: TypeId,
    new_thrown: Vec<TypeId>,
) -> TypeId {
    match &ctx.types[original].kind {
        TypeKind::Method(m) => {
            let argtypes = m.argtypes.clone();
            let restype = m.restype;
            let recvtype = m.recvtype;
            let mt = ctx
                .types
                .alloc_method(argtypes, restype, new_thrown, ctx.symtab.method_class);
            if let TypeKind::Method(ref mut md) = ctx.types[mt].kind {
                md.recvtype = recvtype;
            }
            mt
        }
        TypeKind::ForAll { tvars, qtype } => {
            let tvars = tvars.clone();
            let qtype = *qtype;
            let q = create_method_type_with_thrown(ctx, qtype, new_thrown);
            ctx.types.alloc_forall(tvars, q)
        }
        _ => original,
    }
}

/// Clone a method (or `ForAll`) type with replaced return type (`Types.createMethodTypeWithReturn`).
pub(crate) fn create_method_type_with_return(
    ctx: &mut CompilerContext<'_>,
    original: TypeId,
    new_return: TypeId,
) -> TypeId {
    match &ctx.types[original].kind {
        TypeKind::Method(m) => {
            let argtypes = m.argtypes.clone();
            let thrown = m.thrown.clone();
            let recvtype = m.recvtype;
            let mt = ctx
                .types
                .alloc_method(argtypes, new_return, thrown, ctx.symtab.method_class);
            if let TypeKind::Method(ref mut md) = ctx.types[mt].kind {
                md.recvtype = recvtype;
            }
            mt
        }
        TypeKind::ForAll { tvars, qtype } => {
            let tvars = tvars.clone();
            let qtype = *qtype;
            let q = create_method_type_with_return(ctx, qtype, new_return);
            ctx.types.alloc_forall(tvars, q)
        }
        _ => original,
    }
}

/// Allocate an error type wrapping `original_type` (`Types.createErrorType`).
pub(crate) fn create_error_type(
    ctx: &mut CompilerContext<'_>,
    original_type: Option<TypeId>,
) -> TypeId {
    ctx.types.alloc_error(ctx.symtab.err_symbol, original_type)
}

// ============================================================================
// 4. Type equality, containment, subtyping, assignability, castability
// ============================================================================

/// Are `t` and `s` the same type (`Types.isSameType`)?
pub(crate) fn is_same_type(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    is_same_type_rec(ctx, t, s, 0)
}

/// Are corresponding elements of `ts` and `ss` the same type (`Types.isSameTypes`)?
pub(crate) fn is_same_types(ctx: &mut CompilerContext<'_>, ts: &[TypeId], ss: &[TypeId]) -> bool {
    ts.len() == ss.len()
        && ts
            .iter()
            .zip(ss.iter())
            .all(|(&t, &s)| is_same_type(ctx, t, s))
}

#[expect(
    clippy::too_many_lines,
    reason = "1:1 port of javac Types.isSameTypeVisitor across all TypeKind variants"
)]
fn is_same_type_rec(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId, depth: usize) -> bool {
    if t == s || is_same_tvar(ctx, t, s) {
        return true;
    }
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    let t_tag = ctx.types[t].tag;
    let s_tag = ctx.types[s].tag;
    if t_tag == TypeTag::Error || s_tag == TypeTag::Error {
        return true;
    }
    match &ctx.types[t].kind {
        TypeKind::UndetVar(u) => {
            let (inst, qtype) = (u.inst, u.qtype);
            if let Some(inst) = inst {
                return is_same_type_rec(ctx, inst, s, depth + 1);
            }
            if s_tag == TypeTag::Wildcard {
                return false;
            }
            if t == s || is_same_tvar(ctx, qtype, s) || s_tag == TypeTag::Error {
                return true;
            }
            if let TypeKind::UndetVar(su) = &ctx.types[s].kind
                && let Some(s_inst) = su.inst
            {
                return is_same_type_rec(ctx, t, s_inst, depth + 1);
            }
            add_undet_bound(ctx, t, InferenceBound::Eq, s);
            true
        }
        TypeKind::Wildcard {
            ty: t_inner,
            kind: t_kind,
            ..
        } => {
            let (t_inner, t_kind) = (*t_inner, *t_kind);
            if let TypeKind::Wildcard {
                ty: s_inner,
                kind: s_kind,
                ..
            } = ctx.types[s].kind
            {
                (t_kind == s_kind || (is_extends_bound(ctx, t) && is_extends_bound(ctx, s)))
                    && is_same_type_rec(ctx, t_inner, s_inner, depth + 1)
            } else {
                false
            }
        }
        TypeKind::Class(_) => {
            if is_partial(ctx, s) {
                return is_same_type_rec(ctx, s, t, depth + 1);
            }
            if is_super_bound(ctx, s) && !is_extends_bound(ctx, s) {
                let wu = wild_upper_bound(ctx, s);
                let wl = wild_lower_bound(ctx, s);
                return is_same_type_rec(ctx, t, wu, depth + 1)
                    && is_same_type_rec(ctx, t, wl, depth + 1);
            }
            if is_compound(ctx, t) && is_compound(ctx, s) {
                let st_t = supertype(ctx, t);
                let st_s = supertype(ctx, s);
                if !is_same_type_rec(ctx, st_t, st_s, depth + 1) {
                    return false;
                }
                let mut t_map: HashMap<SymId, TypeId> = HashMap::new();
                for ti in interfaces(ctx, t) {
                    if let Some(sym) = ctx.types[ti].tsym {
                        t_map.insert(sym, ti);
                    }
                }
                for si in interfaces(ctx, s) {
                    let Some(sym) = ctx.types[si].tsym else {
                        return false;
                    };
                    let Some(ti) = t_map.remove(&sym) else {
                        return false;
                    };
                    if !is_same_type_rec(ctx, ti, si, depth + 1) {
                        return false;
                    }
                }
                return t_map.is_empty();
            }
            if s_tag != TypeTag::Class {
                return false;
            }
            if ctx.types[t].tsym != ctx.types[s].tsym {
                return false;
            }
            let t_encl = enclosing_type(ctx, t);
            let s_encl = enclosing_type(ctx, s);
            if !is_same_type_rec(ctx, t_encl, s_encl, depth + 1) {
                return false;
            }
            let (t_len, s_len) = match (&ctx.types[t].kind, &ctx.types[s].kind) {
                (TypeKind::Class(tc), TypeKind::Class(sc)) => {
                    (tc.typarams_field.len(), sc.typarams_field.len())
                }
                _ => (0, 0),
            };
            if t_len != s_len {
                return false;
            }
            if t_len == 0 {
                return true;
            }
            if t_len == 1 {
                let (t0, s0) = match (&ctx.types[t].kind, &ctx.types[s].kind) {
                    (TypeKind::Class(tc), TypeKind::Class(sc)) => {
                        (tc.typarams_field[0], sc.typarams_field[0])
                    }
                    _ => unreachable!(),
                };
                return contains_type_equivalent_rec(ctx, t0, s0, depth + 1);
            }
            let t_args = type_args(ctx, t);
            let s_args = type_args(ctx, s);
            contains_type_equivalents_rec(ctx, &t_args, &s_args, depth + 1)
        }
        TypeKind::Array { elemtype: arr_elem } => {
            let mut te = *arr_elem;
            if is_partial(ctx, s) {
                return is_same_type_rec(ctx, s, t, depth + 1);
            }
            if s_tag != TypeTag::Array {
                return false;
            }
            let Some(mut se) = elemtype(ctx, s) else {
                return false;
            };
            let mut peeled = 0usize;
            while ctx.types[te].tag == TypeTag::Array
                && ctx.types[se].tag == TypeTag::Array
                && peeled < MAX_ARRAY_PEEL
            {
                let (Some(nte), Some(nse)) = (elemtype(ctx, te), elemtype(ctx, se)) else {
                    break;
                };
                te = nte;
                se = nse;
                peeled += 1;
            }
            if is_primitive(ctx, te) || is_primitive(ctx, se) {
                return is_primitive(ctx, te)
                    && is_primitive(ctx, se)
                    && ctx.types[te].tag == ctx.types[se].tag;
            }
            contains_type_equivalent_rec(ctx, te, se, depth + 1)
        }
        TypeKind::Method(m) => {
            let restype = m.restype;
            if is_partial(ctx, s) {
                return is_same_type_rec(ctx, s, t, depth + 1);
            }
            has_same_args(ctx, t, s)
                && is_same_type_rec(ctx, restype, return_type(ctx, s), depth + 1)
        }
        TypeKind::ForAll { tvars, qtype } => {
            let qtype = *qtype;
            if let TypeKind::ForAll {
                tvars: svars,
                qtype: sqtype,
            } = &ctx.types[s].kind
            {
                if tvars.len() != svars.len() {
                    return false;
                }
                let tvars = tvars.clone();
                let svars = svars.clone();
                let sqtype = *sqtype;
                if !has_same_bounds_lists(ctx, &tvars, &svars, depth + 1) {
                    return false;
                }
                let renamed = subst(ctx, sqtype, &svars, &tvars);
                is_same_type_rec(ctx, qtype, renamed, depth + 1)
            } else {
                false
            }
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            if is_partial(ctx, s) {
                return is_same_type_rec(ctx, s, t, depth + 1);
            }
            if s_tag == TypeTag::TypeVar {
                is_same_tvar(ctx, t, s)
            } else {
                is_super_bound(ctx, s)
                    && !is_extends_bound(ctx, s)
                    && is_same_type_rec(ctx, t, wild_upper_bound(ctx, s), depth + 1)
            }
        }
        TypeKind::Package
        | TypeKind::Module
        | TypeKind::Deferred { .. }
        | TypeKind::Uninitialized { .. } => t == s,
        TypeKind::Primitive | TypeKind::Void | TypeKind::Bottom | TypeKind::NoType => {
            if is_partial(ctx, s) {
                return is_same_type_rec(ctx, s, t, depth + 1);
            }
            t_tag == s_tag
        }
        TypeKind::Error { .. } => true,
    }
}

/// Is `t` contained by `s` (`Types.containedBy`)?
pub(crate) fn contained_by(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    contained_by_rec(ctx, t, s, 0)
}

fn contained_by_rec(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId, depth: usize) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    match ctx.types[t].tag {
        TypeTag::UndetVar => {
            if let TypeKind::Wildcard { kind, .. } = ctx.types[s].kind {
                match kind {
                    BoundKind::Unbound => {}
                    BoundKind::Extends => {
                        let bound = wild_upper_bound(ctx, s);
                        add_undet_bound(ctx, t, InferenceBound::Upper, bound);
                    }
                    BoundKind::Super => {
                        let bound = wild_lower_bound(ctx, s);
                        add_undet_bound(ctx, t, InferenceBound::Lower, bound);
                    }
                }
                true
            } else {
                is_same_type_rec(ctx, t, s, depth + 1)
            }
        }
        TypeTag::Error => true,
        _ => contains_type_rec(ctx, s, t, depth + 1),
    }
}

/// JLS §4.5.1 wildcard containment: does type argument `t` contain `s` (`Types.containsType`)?
pub(crate) fn contains_type(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    contains_type_rec(ctx, t, s, 0)
}

/// Element-wise `contains_type` over two slices (`Types.containsType(List, List)`).
pub(crate) fn contains_types(ctx: &mut CompilerContext<'_>, ts: &[TypeId], ss: &[TypeId]) -> bool {
    contains_types_rec(ctx, ts, ss, &mut Vec::new(), 0)
}

fn contains_types_rec(
    ctx: &mut CompilerContext<'_>,
    ts: &[TypeId],
    ss: &[TypeId],
    cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> bool {
    if ts.len() != ss.len() {
        return false;
    }
    for (&t, &s) in ts.iter().zip(ss.iter()) {
        if !contains_type_with_cache(ctx, t, s, cache, depth + 1) {
            return false;
        }
    }
    true
}

fn contains_type_rec(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId, depth: usize) -> bool {
    let mut cache = Vec::new();
    contains_type_with_cache(ctx, t, s, &mut cache, depth)
}

fn contains_type_with_cache(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    match ctx.types[t].kind {
        TypeKind::Wildcard { .. } => {
            if is_partial(ctx, s) {
                return contained_by_rec(ctx, s, t, depth + 1);
            }
            if is_same_wildcard(ctx, t, s) || is_capture_of(ctx, s, t) {
                return true;
            }
            let lower_ok = is_extends_bound(ctx, t)
                || is_subtype_internal(
                    ctx,
                    wild_lower_bound(ctx, t),
                    wild_lower_bound(ctx, s),
                    false,
                    cache,
                    depth + 1,
                );
            if !lower_ok {
                return false;
            }
            is_super_bound(ctx, t)
                || is_subtype_internal(
                    ctx,
                    wild_upper_bound(ctx, s),
                    wild_upper_bound(ctx, t),
                    false,
                    cache,
                    depth + 1,
                )
        }
        TypeKind::UndetVar(_) => {
            if ctx.types[s].tag == TypeTag::Wildcard {
                false
            } else {
                is_same_type_rec(ctx, t, s, depth + 1)
            }
        }
        TypeKind::Error { .. } => true,
        _ => {
            if is_partial(ctx, s) {
                contained_by_rec(ctx, s, t, depth + 1)
            } else {
                is_same_type_rec(ctx, t, s, depth + 1)
            }
        }
    }
}

/// Is `s` a capture of wildcard `t` (`Types.isCaptureOf`)?
pub(crate) fn is_capture_of(ctx: &CompilerContext<'_>, s: TypeId, t: TypeId) -> bool {
    if let TypeKind::Captured { wildcard, .. } = ctx.types[s].kind {
        is_same_wildcard(ctx, t, wildcard)
    } else {
        false
    }
}

/// Are `t` and `s` identical wildcards (`Types.isSameWildcard`)?
pub(crate) fn is_same_wildcard(ctx: &CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    match (&ctx.types[t].kind, &ctx.types[s].kind) {
        (
            TypeKind::Wildcard {
                ty: t_ty,
                kind: t_kind,
                ..
            },
            TypeKind::Wildcard {
                ty: s_ty,
                kind: s_kind,
                ..
            },
        ) => t_kind == s_kind && (*t_ty == *s_ty || is_same_tvar(ctx, *t_ty, *s_ty)),
        _ => false,
    }
}

/// Are `t` and `s` mutually contained (`Types.containsTypeEquivalent`)?
pub(crate) fn contains_type_equivalent(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
) -> bool {
    contains_type_equivalent_rec(ctx, t, s, 0)
}

fn contains_type_equivalent_rec(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    depth: usize,
) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    is_same_type_rec(ctx, t, s, depth + 1)
        || (contains_type_rec(ctx, t, s, depth + 1) && contains_type_rec(ctx, s, t, depth + 1))
}

/// Element-wise `contains_type_equivalent` over two slices.
pub(crate) fn contains_type_equivalents(
    ctx: &mut CompilerContext<'_>,
    ts: &[TypeId],
    ss: &[TypeId],
) -> bool {
    contains_type_equivalents_rec(ctx, ts, ss, 0)
}

fn contains_type_equivalents_rec(
    ctx: &mut CompilerContext<'_>,
    ts: &[TypeId],
    ss: &[TypeId],
    depth: usize,
) -> bool {
    ts.len() == ss.len()
        && ts
            .iter()
            .zip(ss.iter())
            .all(|(&t, &s)| contains_type_equivalent_rec(ctx, t, s, depth + 1))
}

/// Is `t` a subtype of `s` (applying capture conversion to `t`) (`Types.isSubtype`)?
pub(crate) fn is_subtype(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    is_subtype_with_capture(ctx, t, s, true)
}

/// Is `t` a subtype of `s` without capture conversion (`Types.isSubtypeNoCapture`)?
pub(crate) fn is_subtype_no_capture(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    is_subtype_with_capture(ctx, t, s, false)
}

/// Is `t` a subtype of `s`, optionally applying capture conversion to `t`?
pub(crate) fn is_subtype_with_capture(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    do_capture: bool,
) -> bool {
    let mut cache = Vec::new();
    is_subtype_internal(ctx, t, s, do_capture, &mut cache, 0)
}

/// Are corresponding elements of `ts` subtypes of `ss` (`Types.isSubtypes`)?
pub(crate) fn is_subtypes(ctx: &mut CompilerContext<'_>, ts: &[TypeId], ss: &[TypeId]) -> bool {
    ts.len() == ss.len()
        && ts
            .iter()
            .zip(ss.iter())
            .all(|(&t, &s)| is_subtype(ctx, t, s))
}

/// Is `t` a supertype of `s` (`Types.isSuperType`)?
pub(crate) fn is_super_type(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    match &ctx.types[t].kind {
        TypeKind::Error { .. } => true,
        TypeKind::UndetVar(u) => {
            let (inst, qtype) = (u.inst, u.qtype);
            if let Some(inst) = inst {
                return is_subtype(ctx, s, inst);
            }
            if t == s
                || is_same_tvar(ctx, qtype, s)
                || matches!(ctx.types[s].tag, TypeTag::Error | TypeTag::Bot)
            {
                return true;
            }
            if let TypeKind::UndetVar(su) = &ctx.types[s].kind
                && let Some(s_inst) = su.inst
            {
                return is_super_type(ctx, t, s_inst);
            }
            add_undet_bound(ctx, t, InferenceBound::Lower, s);
            true
        }
        _ => is_subtype(ctx, s, t),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "1:1 port of javac Types.isSubtype across all TypeKind variants"
)]
fn is_subtype_internal(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    do_capture: bool,
    cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> bool {
    if t == s || is_same_tvar(ctx, t, s) {
        return true;
    }
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    if is_partial(ctx, s) {
        return is_super_type(ctx, s, t);
    }
    if is_compound(ctx, s) {
        let st = supertype(ctx, s);
        if st != ctx.symtab.no_type
            && !is_subtype_internal(ctx, t, st, do_capture, cache, depth + 1)
        {
            return false;
        }
        for intf in interfaces(ctx, s) {
            if !is_subtype_internal(ctx, t, intf, do_capture, cache, depth + 1) {
                return false;
            }
        }
        return true;
    }

    if ctx.types[t].tag != TypeTag::UndetVar && !is_compound(ctx, t) {
        let lower = cvar_lower_bound(ctx, wild_lower_bound(ctx, s));
        if s != lower && ctx.types[lower].tag != TypeTag::Bot {
            let t_cap = if do_capture { capture(ctx, t) } else { t };
            return is_subtype_internal(ctx, t_cap, lower, false, cache, depth + 1);
        }
    }

    let t = if do_capture { capture(ctx, t) } else { t };
    if t == s || is_same_tvar(ctx, t, s) {
        return true;
    }
    let t_tag = ctx.types[t].tag;
    let s_tag = ctx.types[s].tag;
    match &ctx.types[t].kind {
        TypeKind::Primitive => match t_tag {
            TypeTag::Byte => s_tag != TypeTag::Char && t_tag.is_sub_range_of(s_tag),
            TypeTag::Char => s_tag != TypeTag::Short && t_tag.is_sub_range_of(s_tag),
            TypeTag::Short | TypeTag::Int | TypeTag::Long | TypeTag::Float | TypeTag::Double => {
                t_tag.is_sub_range_of(s_tag)
            }
            TypeTag::Boolean => s_tag == TypeTag::Boolean,
            _ => false,
        },
        TypeKind::Void => s_tag == TypeTag::Void,
        TypeKind::Bottom => matches!(
            s_tag,
            TypeTag::Bot | TypeTag::Class | TypeTag::Array | TypeTag::TypeVar
        ),
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            let ub = upper_bound(ctx, t);
            ub != t && is_subtype_internal(ctx, ub, s, false, cache, depth + 1)
        }
        TypeKind::Class(c) => {
            if c.is_union {
                if !c.alternatives.is_empty() {
                    let alts = c.alternatives.clone();
                    return alts
                        .into_iter()
                        .all(|alt| is_subtype_internal(ctx, alt, s, false, cache, depth + 1));
                }
                if let Some(sup) = c.supertype_field {
                    return is_subtype_internal(ctx, sup, s, false, cache, depth + 1);
                }
            }
            let Some(s_sym) = ctx.types[s].tsym else {
                return false;
            };
            let Some(sup) = as_super(ctx, t, s_sym) else {
                return false;
            };
            if ctx.types[sup].tag != TypeTag::Class {
                return is_subtype_internal(ctx, sup, s, false, cache, depth + 1);
            }
            if ctx.types[sup].tsym != ctx.types[s].tsym {
                return false;
            }
            if is_parameterized(ctx, s) && !contains_type_recursive(ctx, s, sup, cache, depth + 1) {
                return false;
            }
            let sup_encl = enclosing_type(ctx, sup);
            let s_encl = enclosing_type(ctx, s);
            is_subtype_internal(ctx, sup_encl, s_encl, false, cache, depth + 1)
        }
        TypeKind::Array { elemtype: arr_elem } => {
            let mut te = *arr_elem;
            if s_tag == TypeTag::Array {
                let Some(mut se) = elemtype(ctx, s) else {
                    return false;
                };
                let mut peeled = 0usize;
                while ctx.types[te].tag == TypeTag::Array
                    && ctx.types[se].tag == TypeTag::Array
                    && peeled < MAX_ARRAY_PEEL
                {
                    let (Some(nte), Some(nse)) = (elemtype(ctx, te), elemtype(ctx, se)) else {
                        break;
                    };
                    te = nte;
                    se = nse;
                    peeled += 1;
                }
                if is_primitive(ctx, te) || is_primitive(ctx, se) {
                    is_primitive(ctx, te)
                        && is_primitive(ctx, se)
                        && ctx.types[te].tag == ctx.types[se].tag
                } else {
                    is_subtype_internal(ctx, te, se, false, cache, depth + 1)
                }
            } else if s_tag == TypeTag::Class {
                if let Some(s_sym) = ctx.types[s].tsym {
                    let sname = qualified_name(ctx, s_sym);
                    sname == ctx.names.java_lang_object
                        || sname == ctx.names.java_lang_cloneable
                        || sname == ctx.names.java_io_serializable
                } else {
                    false
                }
            } else {
                false
            }
        }
        TypeKind::UndetVar(u) => {
            let (inst, qtype) = (u.inst, u.qtype);
            if let Some(inst) = inst {
                return is_subtype_internal(ctx, inst, s, false, cache, depth + 1);
            }
            if t == s || is_same_tvar(ctx, qtype, s) || s_tag == TypeTag::Error {
                return true;
            }
            if s_tag == TypeTag::Bot {
                return false;
            }
            add_undet_bound(ctx, t, InferenceBound::Upper, s);
            true
        }
        TypeKind::Error { .. } => true,
        TypeKind::ForAll { qtype, .. } => {
            let qtype = *qtype;
            is_subtype_internal(ctx, qtype, s, false, cache, depth + 1)
        }
        _ => false,
    }
}

/// F-bounded cycle-breaking type-argument containment (`Types.isSubtype.containsTypeRecursive`).
fn contains_type_recursive(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    let t_args = type_args(ctx, t);
    if pairs_contains(ctx, cache, t, s, depth) {
        let rewritten = rewrite_supers(ctx, s, depth + 1);
        let r_args = type_args(ctx, rewritten);
        contains_types_rec(ctx, &t_args, &r_args, cache, depth + 1)
    } else {
        cache.push((t, s));
        let s_args = type_args(ctx, s);
        let res = contains_types_rec(ctx, &t_args, &s_args, cache, depth + 1);
        cache.pop();
        res
    }
}

fn rewrite_supers(ctx: &mut CompilerContext<'_>, ty: TypeId, depth: usize) -> TypeId {
    if depth >= MAX_RECURSION_DEPTH || !is_parameterized(ctx, ty) {
        return ty;
    }
    let Some(tsym) = ctx.types[ty].tsym else {
        return ty;
    };
    let decl = ctx.syms[tsym].ty;
    let Ok((from, to)) = adapt(ctx, decl, ty) else {
        return ty;
    };
    if from.is_empty() {
        return ty;
    }
    let mut rewrite = Vec::with_capacity(to.len());
    let mut changed = false;
    for orig in to {
        let mut s = rewrite_supers(ctx, orig, depth + 1);
        if is_super_bound(ctx, s) && !is_extends_bound(ctx, s) {
            let meta = ctx.types[s].metadata.clone();
            s = ctx.types.alloc_wildcard(
                ctx.symtab.object_type,
                BoundKind::Unbound,
                ctx.symtab.bound_class,
                None,
            );
            ctx.types[s].metadata = meta;
            changed = true;
        } else if s != orig {
            let meta = ctx.types[s].metadata.clone();
            let ub = wild_upper_bound(ctx, s);
            s = ctx
                .types
                .alloc_wildcard(ub, BoundKind::Extends, ctx.symtab.bound_class, None);
            ctx.types[s].metadata = meta;
            changed = true;
        }
        rewrite.push(s);
    }
    if changed {
        subst(ctx, decl, &from, &rewrite)
    } else {
        ty
    }
}

/// Is `t` an unchecked subtype of `s` (`Types.isSubtypeUnchecked`)?
/// Sets `*warn = true` if an unchecked conversion warning is triggered.
pub(crate) fn is_subtype_unchecked(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    warn: &mut bool,
) -> bool {
    is_subtype_unchecked_internal(ctx, t, s, true, warn, 0)
}

/// Element-wise `is_subtype_unchecked` over two slices.
pub(crate) fn is_subtypes_unchecked(
    ctx: &mut CompilerContext<'_>,
    ts: &[TypeId],
    ss: &[TypeId],
    warn: &mut bool,
) -> bool {
    ts.len() == ss.len()
        && ts
            .iter()
            .zip(ss.iter())
            .all(|(&t, &s)| is_subtype_unchecked(ctx, t, s, warn))
}

fn is_subtype_unchecked_internal(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    do_capture: bool,
    warn: &mut bool,
    depth: usize,
) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    if ctx.types[t].tag == TypeTag::Array && ctx.types[s].tag == TypeTag::Array {
        let Some(mut te) = elemtype(ctx, t) else {
            return false;
        };
        let Some(mut se) = elemtype(ctx, s) else {
            return false;
        };
        let mut peeled = 0usize;
        while ctx.types[te].tag == TypeTag::Array
            && ctx.types[se].tag == TypeTag::Array
            && peeled < MAX_ARRAY_PEEL
        {
            let (Some(nte), Some(nse)) = (elemtype(ctx, te), elemtype(ctx, se)) else {
                break;
            };
            te = nte;
            se = nse;
            peeled += 1;
        }
        if is_primitive(ctx, te) || is_primitive(ctx, se) {
            is_primitive(ctx, te) && is_primitive(ctx, se) && ctx.types[te].tag == ctx.types[se].tag
        } else {
            is_subtype_unchecked_internal(ctx, te, se, false, warn, depth + 1)
        }
    } else if is_subtype_with_capture(ctx, t, s, do_capture) {
        true
    } else if ctx.types[t].tag == TypeTag::TypeVar {
        let ub = upper_bound(ctx, t);
        ub != t && is_subtype_unchecked_internal(ctx, ub, s, false, warn, depth + 1)
    } else if !is_raw(ctx, s) {
        if let Some(s_sym) = ctx.types[s].tsym
            && let Some(t2) = as_super(ctx, t, s_sym)
            && is_raw(ctx, t2)
        {
            if !is_reifiable(ctx, s) {
                *warn = true;
            }
            return true;
        }
        false
    } else {
        false
    }
}

/// Is `t` convertible to `s` via identity, widening, unchecked, or boxing/unboxing conversion
/// (`Types.isConvertible`)?
pub(crate) fn is_convertible(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    warn: &mut bool,
) -> bool {
    if ctx.types[t].tag == TypeTag::Error {
        return true;
    }
    let t_prim = is_primitive(ctx, t);
    let s_prim = is_primitive(ctx, s);
    if t_prim == s_prim {
        return is_subtype_unchecked(ctx, t, s, warn);
    }
    let t_undet = ctx.types[t].tag == TypeTag::UndetVar;
    let s_undet = ctx.types[s].tag == TypeTag::UndetVar;
    if t_undet || s_undet {
        return if t_undet {
            let bs = boxed_type_or_type(ctx, s);
            is_subtype(ctx, t, bs)
        } else {
            let bt = boxed_type_or_type(ctx, t);
            is_subtype(ctx, bt, s)
        };
    }
    if t_prim {
        let bc = boxed_class(ctx, t);
        if bc == ctx.symtab.no_symbol {
            return false;
        }
        let bt = ctx.syms[bc].ty;
        is_subtype(ctx, bt, s)
    } else {
        let u = unboxed_type(ctx, t);
        is_subtype(ctx, u, s)
    }
}

/// Is `t` assignable to `s` (including constant narrowing + boxing/unboxing + unchecked)?
/// (`Types.isAssignable`).
pub(crate) fn is_assignable(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    warn: &mut bool,
) -> bool {
    if ctx.types[t].tag == TypeTag::Error {
        return true;
    }
    if ctx.types[t].tag.is_sub_range_of(TypeTag::Int)
        && let Some(ConstValue::Int(value)) = ctx.types[t].metadata.const_value
    {
        match ctx.types[s].tag {
            TypeTag::Byte | TypeTag::Char | TypeTag::Short | TypeTag::Int => {
                if ctx.types[s].tag.check_range(value) {
                    return true;
                }
            }
            TypeTag::Class => {
                let unboxed = unboxed_type(ctx, s);
                if matches!(
                    ctx.types[unboxed].tag,
                    TypeTag::Byte | TypeTag::Char | TypeTag::Short
                ) {
                    return is_assignable(ctx, t, unboxed, warn);
                }
            }
            _ => {}
        }
    }
    is_convertible(ctx, t, s, warn)
}

/// Is `t` castable to `s` (JLS §5.5, including sealed-class disjointness JLS §5.1.6.1)?
/// (`Types.isCastable`).
pub(crate) fn is_castable(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    warn: &mut bool,
) -> bool {
    is_castable_rec(ctx, t, s, warn, 0)
}

fn is_castable_rec(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    warn: &mut bool,
    depth: usize,
) -> bool {
    if t == s || is_same_tvar(ctx, t, s) {
        return true;
    }
    if depth >= MAX_RECURSION_DEPTH {
        return true;
    }
    if is_primitive(ctx, t) != is_primitive(ctx, s) {
        let t_skipped = skip_type_vars(ctx, t, false);
        if is_convertible(ctx, t_skipped, s, warn) {
            return true;
        }
        if is_primitive(ctx, s) {
            let bc = boxed_class(ctx, s);
            if bc != ctx.symtab.no_symbol {
                let bt = ctx.syms[bc].ty;
                return is_subtype(ctx, bt, t_skipped);
            }
        }
        return false;
    }

    let result = is_castable_visit(ctx, t, s, warn, depth + 1);
    if result
        && ctx.types[t].tag == TypeTag::Class
        && ctx.types[s].tag == TypeTag::Class
        && let (Some(tsym), Some(ssym)) = (ctx.types[t].tsym, ctx.types[s].tsym)
        && ctx.syms[tsym].kind == Kind::Typ
        && ctx.syms[ssym].kind == Kind::Typ
        && ((flags_complete(ctx, tsym) & flags::SEALED) != 0
            || (flags_complete(ctx, ssym) & flags::SEALED) != 0)
    {
        if is_compound(ctx, t) || is_compound(ctx, s) {
            return true;
        }
        let mut seen = HashSet::new();
        return !are_sealed_disjoint(ctx, tsym, ssym, &mut seen, 0);
    }
    result
}

/// Sealed class disjointness check (JLS §5.1.6.1, `Types.DisjointChecker`).
fn are_sealed_disjoint(
    ctx: &mut CompilerContext<'_>,
    ts: SymId,
    ss: SymId,
    seen: &mut HashSet<(SymId, SymId)>,
    depth: usize,
) -> bool {
    if depth >= MAX_RECURSION_DEPTH || !seen.insert((ts, ss)) {
        return false;
    }
    let t_flags = flags_complete(ctx, ts);
    let s_flags = flags_complete(ctx, ss);
    let t_intf = (t_flags & flags::INTERFACE) != 0;
    let s_intf = (s_flags & flags::INTERFACE) != 0;

    if t_intf != s_intf {
        let (isym, csym, i_flags, c_flags) = if t_intf {
            (ts, ss, t_flags, s_flags)
        } else {
            (ss, ts, s_flags, t_flags)
        };
        let c_erased = symbol_erasure(ctx, csym);
        let i_erased = symbol_erasure(ctx, isym);
        if !is_subtype(ctx, c_erased, i_erased) {
            if (c_flags & flags::FINAL) != 0 {
                return true;
            }
            if (c_flags & flags::SEALED) != 0 {
                return are_disjoint_with_permitted(ctx, isym, csym, seen, depth + 1);
            }
            if (i_flags & flags::SEALED) != 0 {
                return are_disjoint_with_permitted(ctx, csym, isym, seen, depth + 1);
            }
        }
    } else if !t_intf {
        let t_erased = symbol_erasure(ctx, ts);
        let s_erased = symbol_erasure(ctx, ss);
        return !is_subtype(ctx, s_erased, t_erased) && !is_subtype(ctx, t_erased, s_erased);
    } else {
        let t_erased = symbol_erasure(ctx, ts);
        let s_erased = symbol_erasure(ctx, ss);
        if !is_subtype(ctx, t_erased, s_erased) && !is_subtype(ctx, s_erased, t_erased) {
            if (t_flags & flags::SEALED) != 0 {
                return are_disjoint_with_permitted(ctx, ss, ts, seen, depth + 1);
            }
            if (s_flags & flags::SEALED) != 0 {
                return are_disjoint_with_permitted(ctx, ts, ss, seen, depth + 1);
            }
        }
    }
    false
}

fn are_disjoint_with_permitted(
    ctx: &mut CompilerContext<'_>,
    other: SymId,
    sealed_sym: SymId,
    seen: &mut HashSet<(SymId, SymId)>,
    depth: usize,
) -> bool {
    ctx.complete(sealed_sym);
    let permitted = match &ctx.syms[sealed_sym].detail {
        SymKind::Class(c) => c.permitted.clone(),
        _ => return false,
    };
    permitted
        .into_iter()
        .all(|psub| are_sealed_disjoint(ctx, other, psub, seen, depth + 1))
}

#[expect(
    clippy::too_many_lines,
    reason = "1:1 port of javac Types.isCastable visitor across all TypeKind variants"
)]
fn is_castable_visit(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    warn: &mut bool,
    depth: usize,
) -> bool {
    let t_tag = ctx.types[t].tag;
    let s_tag = ctx.types[s].tag;
    if s_tag == TypeTag::Error || t_tag == TypeTag::Error || t_tag == TypeTag::None {
        return true;
    }
    match &ctx.types[t].kind {
        TypeKind::Primitive => match t_tag {
            TypeTag::Byte
            | TypeTag::Char
            | TypeTag::Short
            | TypeTag::Int
            | TypeTag::Long
            | TypeTag::Float
            | TypeTag::Double => s_tag.is_numeric(),
            TypeTag::Boolean => s_tag == TypeTag::Boolean,
            _ => false,
        },
        TypeKind::Bottom => is_subtype(ctx, t, s),
        TypeKind::Wildcard { .. } => {
            let ub = wild_upper_bound(ctx, t);
            is_castable_rec(ctx, ub, s, warn, depth + 1)
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => match s_tag {
            TypeTag::Error | TypeTag::Bot => true,
            TypeTag::TypeVar => {
                if is_subtype(ctx, t, s) {
                    true
                } else {
                    let ub = upper_bound(ctx, t);
                    let mut ignored = false;
                    if ub != t && is_castable_rec(ctx, ub, s, &mut ignored, depth + 1) {
                        *warn = true;
                        true
                    } else {
                        false
                    }
                }
            }
            _ => {
                let ub = upper_bound(ctx, t);
                ub != t && is_castable_rec(ctx, ub, s, warn, depth + 1)
            }
        },
        TypeKind::Array { elemtype: te } => {
            let te = *te;
            match s_tag {
                TypeTag::Error | TypeTag::Bot => true,
                TypeTag::TypeVar => {
                    let mut ignored = false;
                    if is_castable_rec(ctx, s, t, &mut ignored, depth + 1) {
                        *warn = true;
                        true
                    } else {
                        false
                    }
                }
                TypeTag::Class => is_subtype(ctx, t, s),
                TypeTag::Array => {
                    let Some(mut se) = elemtype(ctx, s) else {
                        return false;
                    };
                    let mut te_cur = te;
                    let mut peeled = 0usize;
                    while ctx.types[te_cur].tag == TypeTag::Array
                        && ctx.types[se].tag == TypeTag::Array
                        && peeled < MAX_ARRAY_PEEL
                    {
                        let (Some(nte), Some(nse)) = (elemtype(ctx, te_cur), elemtype(ctx, se))
                        else {
                            break;
                        };
                        te_cur = nte;
                        se = nse;
                        peeled += 1;
                    }
                    if is_primitive(ctx, te_cur) || is_primitive(ctx, se) {
                        ctx.types[te_cur].tag == ctx.types[se].tag
                    } else {
                        is_castable_rec(ctx, te_cur, se, warn, depth + 1)
                    }
                }
                _ => false,
            }
        }
        TypeKind::Class(_) => {
            if matches!(s_tag, TypeTag::Error | TypeTag::Bot) {
                return true;
            }
            if s_tag == TypeTag::TypeVar {
                let s_ub = upper_bound(ctx, s);
                let mut ignored = false;
                if is_castable_rec(ctx, t, s_ub, &mut ignored, depth + 1) {
                    *warn = true;
                    return true;
                }
                return false;
            }
            if is_compound(ctx, t) || is_compound(ctx, s) {
                return if is_compound(ctx, t) {
                    visit_compound_cast(ctx, t, s, false, warn, depth + 1)
                } else {
                    visit_compound_cast(ctx, s, t, true, warn, depth + 1)
                };
            }
            if matches!(s_tag, TypeTag::Class | TypeTag::Array) {
                let et = erasure(ctx, t);
                let es = erasure(ctx, s);
                let upcast = is_subtype(ctx, et, es);
                if upcast || is_subtype(ctx, es, et) {
                    if !upcast && s_tag == TypeTag::Array {
                        if !is_reifiable(ctx, s) {
                            *warn = true;
                        }
                        return true;
                    }
                    if is_raw(ctx, s) {
                        return true;
                    }
                    if is_raw(ctx, t) {
                        if !is_unbounded(ctx, s) {
                            *warn = true;
                        }
                        return true;
                    }
                    let (a, b) = if upcast { (t, s) } else { (s, t) };
                    let mut a_high = rewrite_quantifiers(ctx, a, true, false);
                    let mut a_low = rewrite_quantifiers(ctx, a, false, false);
                    let mut b_high = rewrite_quantifiers(ctx, b, true, false);
                    let mut b_low = rewrite_quantifiers(ctx, b, false, false);
                    let mut low_sub = ctx.types[a_low]
                        .tsym
                        .and_then(|sym| as_sub(ctx, b_low, sym));
                    let mut high_sub = low_sub.and_then(|_| {
                        ctx.types[a_high]
                            .tsym
                            .and_then(|sym| as_sub(ctx, b_high, sym))
                    });
                    if high_sub.is_none() {
                        a_high = rewrite_quantifiers(ctx, a, true, true);
                        a_low = rewrite_quantifiers(ctx, a, false, true);
                        b_high = rewrite_quantifiers(ctx, b, true, true);
                        b_low = rewrite_quantifiers(ctx, b, false, true);
                        low_sub = ctx.types[a_low]
                            .tsym
                            .and_then(|sym| as_sub(ctx, b_low, sym));
                        high_sub = low_sub.and_then(|_| {
                            ctx.types[a_high]
                                .tsym
                                .and_then(|sym| as_sub(ctx, b_high, sym))
                        });
                    }
                    if let (Some(hs), Some(ls)) = (high_sub, low_sub) {
                        let a_high_p = all_params(ctx, a_high);
                        let a_low_p = all_params(ctx, a_low);
                        let hs_p = all_params(ctx, hs);
                        let ls_p = all_params(ctx, ls);
                        if !disjoint_type_lists(ctx, &a_high_p, &hs_p)
                            && !disjoint_type_lists(ctx, &a_high_p, &ls_p)
                            && !disjoint_type_lists(ctx, &a_low_p, &hs_p)
                            && !disjoint_type_lists(ctx, &a_low_p, &ls_p)
                        {
                            let should_warn = if upcast {
                                give_cast_warning(ctx, a, b)
                            } else {
                                give_cast_warning(ctx, b, a)
                            };
                            if should_warn {
                                *warn = true;
                            }
                            return true;
                        }
                    }
                    if is_reifiable(ctx, s) {
                        let mut ignored = false;
                        return is_subtype_unchecked(ctx, a, b, &mut ignored);
                    }
                    return is_subtype_unchecked(ctx, a, b, warn);
                }

                // Sidecast
                if s_tag == TypeTag::Class
                    && let (Some(tsym), Some(ssym)) = (ctx.types[t].tsym, ctx.types[s].tsym)
                {
                    let t_flags = flags_complete(ctx, tsym);
                    let s_flags = flags_complete(ctx, ssym);
                    if (s_flags & flags::INTERFACE) != 0 {
                        return if (t_flags & flags::FINAL) == 0 {
                            side_cast(ctx, t, s, warn)
                        } else {
                            side_cast_final(ctx, t, s, warn)
                        };
                    }
                    if (t_flags & flags::INTERFACE) != 0 {
                        return if (s_flags & flags::FINAL) == 0 {
                            side_cast(ctx, t, s, warn)
                        } else {
                            side_cast_final(ctx, t, s, warn)
                        };
                    }
                    return false;
                }
            }
            false
        }
        TypeKind::ForAll { qtype, .. } => {
            let qtype = *qtype;
            is_castable_rec(ctx, qtype, s, warn, depth + 1)
        }
        TypeKind::UndetVar(u) => {
            let q = u.qtype;
            is_castable_rec(ctx, q, s, warn, depth + 1)
        }
        _ => false,
    }
}

fn visit_compound_cast(
    ctx: &mut CompilerContext<'_>,
    ct: TypeId,
    s: TypeId,
    reverse: bool,
    warn: &mut bool,
    depth: usize,
) -> bool {
    let mut local_warn = false;
    for comp in direct_supertypes(ctx, ct) {
        local_warn = false;
        let ok = if reverse {
            is_castable_rec(ctx, s, comp, &mut local_warn, depth + 1)
        } else {
            is_castable_rec(ctx, comp, s, &mut local_warn, depth + 1)
        };
        if !ok {
            return false;
        }
    }
    if local_warn {
        *warn = true;
    }
    true
}

fn side_cast(
    ctx: &mut CompilerContext<'_>,
    mut from: TypeId,
    mut to: TypeId,
    warn: &mut bool,
) -> bool {
    let mut reverse = false;
    let target = to;
    if !ty_is_interface_complete(ctx, to) {
        reverse = true;
        to = from;
        from = target;
    }
    let from_erased = erasure(ctx, from);
    let common_supers = super_closure(ctx, to, from_erased, 0);
    let mut should_warn = common_supers.is_empty();
    for sup in common_supers {
        let Some(sup_sym) = ctx.types[sup].tsym else {
            continue;
        };
        let Some(t1) = as_super(ctx, from, sup_sym) else {
            continue;
        };
        let t1_args = type_args(ctx, t1);
        let t2_args = type_args(ctx, sup);
        if disjoint_type_lists(ctx, &t1_args, &t2_args) {
            return false;
        }
        should_warn = should_warn
            || if reverse {
                give_cast_warning(ctx, sup, t1)
            } else {
                give_cast_warning(ctx, t1, sup)
            };
    }
    let check_ty = if reverse { from } else { to };
    if should_warn && !is_reifiable(ctx, check_ty) {
        *warn = true;
    }
    true
}

fn side_cast_final(
    ctx: &mut CompilerContext<'_>,
    mut from: TypeId,
    mut to: TypeId,
    warn: &mut bool,
) -> bool {
    let mut reverse = false;
    let target = to;
    if !ty_is_interface_complete(ctx, to) {
        reverse = true;
        to = from;
        from = target;
    }
    let Some(to_sym) = ctx.types[to].tsym else {
        return false;
    };
    let Some(t1) = as_super(ctx, from, to_sym) else {
        return false;
    };
    let t1_args = type_args(ctx, t1);
    let t2_args = type_args(ctx, to);
    if disjoint_type_lists(ctx, &t1_args, &t2_args) {
        return false;
    }
    if !is_reifiable(ctx, target)
        && (if reverse {
            give_cast_warning(ctx, to, t1)
        } else {
            give_cast_warning(ctx, t1, to)
        })
    {
        *warn = true;
    }
    true
}

fn give_cast_warning(ctx: &mut CompilerContext<'_>, from: TypeId, to: TypeId) -> bool {
    let bounds = if is_compound(ctx, to) {
        direct_supertypes(ctx, to)
    } else {
        vec![to]
    };
    for b in bounds {
        let sub_from = ctx.types[b].tsym.and_then(|sym| as_sub(ctx, from, sym));
        if is_parameterized(ctx, b) {
            let safe = is_unbounded(ctx, b)
                || is_subtype(ctx, from, b)
                || sub_from.is_some_and(|sf| {
                    let bp = all_params(ctx, b);
                    let sfp = all_params(ctx, sf);
                    contains_types(ctx, &bp, &sfp)
                });
            if !safe {
                return true;
            }
        }
    }
    false
}

fn super_closure(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId, depth: usize) -> Vec<TypeId> {
    if depth >= MAX_RECURSION_DEPTH {
        return Vec::new();
    }
    let mut cl = Vec::new();
    for intf in interfaces(ctx, t) {
        let ei = erasure(ctx, intf);
        if is_subtype(ctx, s, ei) {
            cl = closure_insert(ctx, cl, intf);
        } else {
            let sub = super_closure(ctx, intf, s, depth + 1);
            cl = closure_union(ctx, &cl, &sub);
        }
    }
    cl
}

/// Are two types or wildcards provably disjoint (`Types.disjointType`)?
pub(crate) fn disjoint_types(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    let mut cache = Vec::new();
    disjoint_type_rec(ctx, t, s, &mut cache, 0)
}

/// Are any corresponding pairs in `ts` and `ss` provably disjoint (`Types.disjointTypes`)?
pub(crate) fn disjoint_type_lists(
    ctx: &mut CompilerContext<'_>,
    ts: &[TypeId],
    ss: &[TypeId],
) -> bool {
    let mut cache = Vec::new();
    for (&t, &s) in ts.iter().zip(ss.iter()) {
        if disjoint_type_rec(ctx, t, s, &mut cache, 0) {
            return true;
        }
    }
    false
}

fn disjoint_type_rec(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> bool {
    if depth >= MAX_RECURSION_DEPTH {
        return false;
    }
    if let TypeKind::Wildcard { ty: t_ty, .. } = ctx.types[t].kind {
        if is_unbound_wildcard(ctx, t) {
            return false;
        }
        if ctx.types[s].tag != TypeTag::Wildcard {
            return if is_extends_bound(ctx, t) {
                not_soft_subtype_cached(ctx, s, t_ty, cache, depth + 1)
            } else {
                not_soft_subtype_cached(ctx, t_ty, s, cache, depth + 1)
            };
        }
        if is_unbound_wildcard(ctx, s) {
            return false;
        }
        if is_extends_bound(ctx, t) {
            if is_extends_bound(ctx, s) {
                return !is_castable_cached(ctx, t_ty, wild_upper_bound(ctx, s), cache, depth + 1);
            }
            if is_super_bound(ctx, s) {
                return not_soft_subtype_cached(
                    ctx,
                    wild_lower_bound(ctx, s),
                    t_ty,
                    cache,
                    depth + 1,
                );
            }
        } else if is_super_bound(ctx, t) && is_extends_bound(ctx, s) {
            return not_soft_subtype_cached(ctx, t_ty, wild_upper_bound(ctx, s), cache, depth + 1);
        }
        return false;
    }
    if ctx.types[s].tag == TypeTag::Wildcard {
        return disjoint_type_rec(ctx, s, t, cache, depth + 1);
    }
    not_soft_subtype_cached(ctx, t, s, cache, depth + 1)
        || not_soft_subtype_cached(ctx, s, t, cache, depth + 1)
}

fn is_castable_cached(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> bool {
    if pairs_contains(ctx, cache, t, s, depth) {
        return true;
    }
    cache.push((t, s));
    let mut ignored = false;
    let res = is_castable_rec(ctx, t, s, &mut ignored, depth + 1);
    cache.pop();
    res
}

fn not_soft_subtype_cached(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> bool {
    if pairs_contains(ctx, cache, t, s, depth) {
        return false;
    }
    cache.push((t, s));
    let res = not_soft_subtype(ctx, t, s);
    cache.pop();
    res
}

/// Is it impossible that something of type `t` can be a subtype of `s` (`Types.notSoftSubtype`)?
pub(crate) fn not_soft_subtype(ctx: &mut CompilerContext<'_>, t: TypeId, mut s: TypeId) -> bool {
    if t == s {
        return false;
    }
    if ctx.types[t].tag == TypeTag::TypeVar {
        let ub = upper_bound(ctx, t);
        let relaxed = relax_bound(ctx, s);
        let mut ignored = false;
        return !is_castable(ctx, ub, relaxed, &mut ignored);
    }
    if ctx.types[s].tag != TypeTag::Wildcard {
        s = cvar_upper_bound(ctx, s);
    }
    let relaxed = relax_bound(ctx, s);
    !is_subtype(ctx, t, relaxed)
}

fn relax_bound(ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
    if ctx.types[ty].tag == TypeTag::TypeVar {
        let skipped = skip_type_vars(ctx, ty, false);
        rewrite_quantifiers(ctx, skipped, true, true)
    } else {
        ty
    }
}

/// Compute a substitution `(from, to)` mapping `source` to `target` (`Types.adapt`).
pub(crate) fn adapt(
    ctx: &mut CompilerContext<'_>,
    source: TypeId,
    target: TypeId,
) -> Result<(Vec<TypeId>, Vec<TypeId>), ()> {
    let mut from = Vec::new();
    let mut to = Vec::new();
    let mut mapping: HashMap<SymId, TypeId> = HashMap::new();
    let mut cache = Vec::new();
    adapt_visit(
        ctx,
        source,
        target,
        &mut from,
        &mut to,
        &mut mapping,
        &mut cache,
        0,
    )?;
    for (f, t_slot) in from.iter().zip(to.iter_mut()) {
        if let Some(sym) = ctx.types[*f].tsym
            && let Some(&val) = mapping.get(&sym)
        {
            *t_slot = val;
        }
    }
    Ok((from, to))
}

#[expect(
    clippy::too_many_arguments,
    reason = "ports javac Types.Adapter state without heap-allocating a visitor object"
)]
fn adapt_visit(
    ctx: &mut CompilerContext<'_>,
    source: TypeId,
    target: TypeId,
    from: &mut Vec<TypeId>,
    to: &mut Vec<TypeId>,
    mapping: &mut HashMap<SymId, TypeId>,
    cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> Result<(), ()> {
    if depth >= MAX_RECURSION_DEPTH {
        return Ok(());
    }
    match &ctx.types[source].kind {
        TypeKind::Class(_) => {
            if ctx.types[target].tag == TypeTag::Class {
                let sp = all_params(ctx, source);
                let tp = all_params(ctx, target);
                if sp.len() == tp.len() {
                    for (s_arg, t_arg) in sp.into_iter().zip(tp) {
                        adapt_recursive(ctx, s_arg, t_arg, from, to, mapping, cache, depth + 1)?;
                    }
                }
            }
            Ok(())
        }
        TypeKind::Array { elemtype: se } => {
            let se = *se;
            if ctx.types[target].tag == TypeTag::Array
                && let Some(te) = elemtype(ctx, target)
            {
                adapt_recursive(ctx, se, te, from, to, mapping, cache, depth + 1)?;
            }
            Ok(())
        }
        TypeKind::Wildcard { .. } => {
            if is_extends_bound(ctx, source) {
                let su = wild_upper_bound(ctx, source);
                let tu = wild_upper_bound(ctx, target);
                adapt_recursive(ctx, su, tu, from, to, mapping, cache, depth + 1)?;
            } else if is_super_bound(ctx, source) {
                let sl = wild_lower_bound(ctx, source);
                let tl = wild_lower_bound(ctx, target);
                adapt_recursive(ctx, sl, tl, from, to, mapping, cache, depth + 1)?;
            }
            Ok(())
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            let Some(sym) = ctx.types[source].tsym else {
                return Ok(());
            };
            let val = if let Some(&existing) = mapping.get(&sym) {
                if is_super_bound(ctx, existing) && is_super_bound(ctx, target) {
                    if is_subtype(
                        ctx,
                        wild_lower_bound(ctx, existing),
                        wild_lower_bound(ctx, target),
                    ) {
                        target
                    } else {
                        existing
                    }
                } else if is_extends_bound(ctx, existing) && is_extends_bound(ctx, target) {
                    if is_subtype(
                        ctx,
                        wild_upper_bound(ctx, existing),
                        wild_upper_bound(ctx, target),
                    ) {
                        existing
                    } else {
                        target
                    }
                } else if !is_same_type(ctx, existing, target) {
                    return Err(());
                } else {
                    existing
                }
            } else {
                from.push(source);
                to.push(target);
                target
            };
            mapping.insert(sym, val);
            Ok(())
        }
        TypeKind::ForAll { qtype, .. } => {
            let qtype = *qtype;
            adapt_visit(ctx, qtype, target, from, to, mapping, cache, depth + 1)
        }
        TypeKind::UndetVar(u) => {
            let q = u.qtype;
            adapt_visit(ctx, q, target, from, to, mapping, cache, depth + 1)
        }
        _ => Ok(()),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "ports javac Types.Adapter.adaptRecursive"
)]
fn adapt_recursive(
    ctx: &mut CompilerContext<'_>,
    source: TypeId,
    target: TypeId,
    from: &mut Vec<TypeId>,
    to: &mut Vec<TypeId>,
    mapping: &mut HashMap<SymId, TypeId>,
    cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> Result<(), ()> {
    if pairs_contains(ctx, cache, source, target, depth) {
        return Ok(());
    }
    cache.push((source, target));
    let res = adapt_visit(ctx, source, target, from, to, mapping, cache, depth + 1);
    cache.pop();
    res
}

/// Rewrite quantifiers (captured wildcards / type variables) to wildcards for castability
/// (`Types.rewriteQuantifiers`).
pub(crate) fn rewrite_quantifiers(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    high: bool,
    rewrite_type_vars: bool,
) -> TypeId {
    let mut arg_map = HashMap::new();
    let mut seen = HashSet::new();
    rewrite_quantifiers_rec(ctx, ty, high, rewrite_type_vars, &mut arg_map, &mut seen, 0)
}

#[expect(
    clippy::too_many_lines,
    reason = "1:1 port of javac Types.Rewriter across all TypeKind variants"
)]
fn rewrite_quantifiers_rec(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    high: bool,
    rewrite_type_vars: bool,
    arg_map: &mut HashMap<TypeId, TypeId>,
    seen: &mut HashSet<TypeId>,
    depth: usize,
) -> TypeId {
    if depth >= MAX_RECURSION_DEPTH {
        return ty;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(_) => {
            let params = all_params(ctx, ty);
            let mut rewritten = Vec::with_capacity(params.len());
            let mut changed = false;
            for arg in params {
                let bound = if let Some(&cached) = arg_map.get(&arg) {
                    cached
                } else {
                    let b = rewrite_quantifiers_rec(
                        ctx,
                        arg,
                        high,
                        rewrite_type_vars,
                        arg_map,
                        seen,
                        depth + 1,
                    );
                    arg_map.insert(arg, b);
                    b
                };
                if arg != bound {
                    changed = true;
                }
                rewritten.push(bound);
            }
            if changed && let Some(tsym) = ctx.types[ty].tsym {
                let decl = ctx.syms[tsym].ty;
                let decl_params = all_params(ctx, decl);
                return subst(ctx, decl, &decl_params, &rewritten);
            }
            ty
        }
        TypeKind::Captured { wildcard, .. } => {
            let wildcard = *wildcard;
            if let TypeKind::Wildcard {
                ty: w_bound,
                kind: w_kind,
                bound: w_formal,
            } = ctx.types[wildcard].kind
            {
                let bound = if contains(ctx, w_bound, ty) {
                    erasure(ctx, w_bound)
                } else {
                    rewrite_quantifiers_rec(
                        ctx,
                        w_bound,
                        high,
                        rewrite_type_vars,
                        arg_map,
                        seen,
                        depth + 1,
                    )
                };
                let b2 = rewrite_quantifiers_rec(
                    ctx,
                    bound,
                    high,
                    rewrite_type_vars,
                    arg_map,
                    seen,
                    depth + 1,
                );
                rewrite_as_wildcard(ctx, b2, w_formal, w_kind, high)
            } else {
                ty
            }
        }
        TypeKind::TypeVar { .. } => {
            if seen.insert(ty) {
                if rewrite_type_vars {
                    let ub = upper_bound(ctx, ty);
                    let bound = if contains(ctx, ub, ty) {
                        erasure(ctx, ub)
                    } else {
                        rewrite_quantifiers_rec(
                            ctx,
                            ub,
                            high,
                            rewrite_type_vars,
                            arg_map,
                            seen,
                            depth + 1,
                        )
                    };
                    rewrite_as_wildcard(ctx, bound, Some(ty), BoundKind::Extends, high)
                } else {
                    ty
                }
            } else if rewrite_type_vars {
                make_extends_wildcard(ctx, ctx.symtab.object_type, Some(ty))
            } else {
                ty
            }
        }
        TypeKind::Wildcard {
            ty: w_ty,
            kind,
            bound,
        } => {
            let (w_ty, kind, bound) = (*w_ty, *kind, *bound);
            let b2 = rewrite_quantifiers_rec(
                ctx,
                w_ty,
                high,
                rewrite_type_vars,
                arg_map,
                seen,
                depth + 1,
            );
            if b2 == w_ty {
                ty
            } else {
                rewrite_as_wildcard(ctx, b2, bound, kind, high)
            }
        }
        _ => ty,
    }
}

fn rewrite_as_wildcard(
    ctx: &mut CompilerContext<'_>,
    bound: TypeId,
    formal: Option<TypeId>,
    bk: BoundKind,
    high: bool,
) -> TypeId {
    match bk {
        BoundKind::Extends => {
            if high {
                let unwrapped = unwrap_wildcard_bound(ctx, bound, high);
                make_extends_wildcard(ctx, unwrapped, formal)
            } else {
                make_extends_wildcard(ctx, ctx.symtab.object_type, formal)
            }
        }
        BoundKind::Super => {
            if high {
                make_super_wildcard(ctx, ctx.symtab.bot_type, formal)
            } else {
                let unwrapped = unwrap_wildcard_bound(ctx, bound, high);
                make_super_wildcard(ctx, unwrapped, formal)
            }
        }
        BoundKind::Unbound => make_extends_wildcard(ctx, ctx.symtab.object_type, formal),
    }
}

fn unwrap_wildcard_bound(ctx: &CompilerContext<'_>, mut ty: TypeId, high: bool) -> TypeId {
    for _ in 0..MAX_RECURSION_DEPTH {
        let TypeKind::Wildcard {
            ty: inner, kind, ..
        } = ctx.types[ty].kind
        else {
            break;
        };
        ty = if high {
            if kind == BoundKind::Extends {
                inner
            } else {
                ctx.symtab.object_type
            }
        } else if kind == BoundKind::Super {
            inner
        } else {
            ctx.symtab.bot_type
        };
    }
    ty
}

fn make_extends_wildcard(
    ctx: &mut CompilerContext<'_>,
    bound: TypeId,
    formal: Option<TypeId>,
) -> TypeId {
    if bound == ctx.symtab.object_type {
        ctx.types.alloc_wildcard(
            ctx.symtab.object_type,
            BoundKind::Unbound,
            ctx.symtab.bound_class,
            formal,
        )
    } else {
        ctx.types
            .alloc_wildcard(bound, BoundKind::Extends, ctx.symtab.bound_class, formal)
    }
}

fn make_super_wildcard(
    ctx: &mut CompilerContext<'_>,
    bound: TypeId,
    formal: Option<TypeId>,
) -> TypeId {
    if ctx.types[bound].tag == TypeTag::Bot {
        ctx.types.alloc_wildcard(
            ctx.symtab.object_type,
            BoundKind::Unbound,
            ctx.symtab.bound_class,
            formal,
        )
    } else {
        ctx.types
            .alloc_wildcard(bound, BoundKind::Super, ctx.symtab.bound_class, formal)
    }
}

/// Check unconditionality between any combination of primitive or reference types (JLS §5.7.2,
/// `Types.isUnconditionallyExact`).
pub(crate) fn is_unconditionally_exact(
    ctx: &mut CompilerContext<'_>,
    source: TypeId,
    target: TypeId,
) -> bool {
    if is_same_type(ctx, source, target) {
        return true;
    }
    if is_primitive(ctx, target) {
        is_unconditionally_exact_primitives(ctx, source, target)
    } else {
        let erased = erasure(ctx, source);
        let boxed = boxed_type_or_type(ctx, erased);
        is_subtype(ctx, boxed, target)
    }
}

/// Check unconditionality between primitive types (`Types.isUnconditionallyExactPrimitives`).
pub(crate) fn is_unconditionally_exact_primitives(
    ctx: &mut CompilerContext<'_>,
    selector_type: TypeId,
    target_type: TypeId,
) -> bool {
    if is_same_type(ctx, selector_type, target_type) {
        return true;
    }
    if !is_primitive(ctx, selector_type) || !is_primitive(ctx, target_type) {
        return false;
    }
    let st = ctx.types[selector_type].tag;
    let tt = ctx.types[target_type].tag;
    st.is_strict_sub_range_of(tt)
        && !((st == TypeTag::Byte && tt == TypeTag::Char)
            || (st == TypeTag::Int && tt == TypeTag::Float)
            || (st == TypeTag::Long && matches!(tt, TypeTag::Double | TypeTag::Float)))
}

// ============================================================================
// 5. Capture conversion, projection, LUB & GLB
// ============================================================================

/// Apply capture conversion to a slice of types (`Types.capture(List)`).
pub(crate) fn capture_list(ctx: &mut CompilerContext<'_>, tys: &[TypeId]) -> Vec<TypeId> {
    tys.iter().map(|&t| capture(ctx, t)).collect()
}

/// JLS §5.1.10 capture conversion (`Types.capture`).
#[expect(clippy::too_many_lines, reason = "1:1 port of javac Types.capture")]
pub(crate) fn capture(ctx: &mut CompilerContext<'_>, mut ty: TypeId) -> TypeId {
    if ctx.types[ty].tag != TypeTag::Class {
        return ty;
    }
    let encl = enclosing_type(ctx, ty);
    if encl != ctx.symtab.no_type {
        let captured_encl = capture(ctx, encl);
        if captured_encl != encl
            && let Some(tsym) = ctx.types[ty].tsym
        {
            let type1 = member_type(ctx, captured_encl, tsym);
            let formals = type_args(ctx, ctx.syms[tsym].ty);
            let actuals = type_args(ctx, ty);
            ty = subst(ctx, type1, &formals, &actuals);
        }
    }
    if is_raw(ctx, ty) || !is_parameterized(ctx, ty) {
        return ty;
    }
    let Some(tsym) = ctx.types[ty].tsym else {
        return ty;
    };
    ctx.complete(tsym);
    let g_ty = ctx.syms[tsym].ty;
    let formal_a = type_args(ctx, g_ty);
    let actual_t = type_args(ctx, ty);
    if formal_a.len() != actual_t.len() {
        return erasure(ctx, ty);
    }

    let mut fresh_s = Vec::with_capacity(actual_t.len());
    let mut captured = false;
    let cap_name = ctx.names.from_str("capture");
    for &ti in &actual_t {
        if let TypeKind::Wildcard { ty: w_ty, kind, .. } = ctx.types[ti].kind {
            captured = true;
            let init_bound = if kind == BoundKind::Extends {
                w_ty
            } else {
                ctx.symtab.object_type
            };
            let cap_sym = ctx.syms.alloc(SymData {
                kind: Kind::Typ,
                flags: flags::SYNTHETIC,
                name: cap_name,
                owner: Some(ctx.symtab.no_symbol),
                ty: ctx.symtab.no_type,
                erasure_field: None,
                completer: Completer::None,
                metadata: SymbolMetadata::default(),
                detail: SymKind::TypeVariable,
            });
            let cap_ty = ctx.types.alloc(TypeData {
                tag: TypeTag::TypeVar,
                tsym: Some(cap_sym),
                metadata: TypeMetadata::default(),
                kind: TypeKind::Captured {
                    bound: Some(init_bound),
                    lower: ctx.symtab.bot_type,
                    wildcard: ti,
                },
            });
            ctx.syms[cap_sym].ty = cap_ty;
            fresh_s.push(cap_ty);
        } else {
            fresh_s.push(ti);
        }
    }

    if !captured {
        return ty;
    }

    let s_snapshot = fresh_s.clone();
    for i in 0..formal_a.len() {
        if fresh_s[i] == actual_t[i] {
            continue;
        }
        let ti = actual_t[i];
        let ui = upper_bound(ctx, formal_a[i]);
        let si = fresh_s[i];
        let TypeKind::Wildcard { ty: w_ty, kind, .. } = ctx.types[ti].kind else {
            continue;
        };
        let (new_upper, new_lower) = match kind {
            BoundKind::Unbound => (subst(ctx, ui, &formal_a, &s_snapshot), ctx.symtab.bot_type),
            BoundKind::Extends => {
                let sub_u = subst(ctx, ui, &formal_a, &s_snapshot);
                (glb_pair(ctx, w_ty, sub_u), ctx.symtab.bot_type)
            }
            BoundKind::Super => (subst(ctx, ui, &formal_a, &s_snapshot), w_ty),
        };
        if let TypeKind::Captured { bound, lower, .. } = &mut ctx.types[si].kind {
            *bound = Some(new_upper);
            *lower = new_lower;
        }
        let tmp_bound = match &ctx.types[new_upper].kind {
            TypeKind::UndetVar(u) => u.qtype,
            _ => new_upper,
        };
        let tmp_lower = match &ctx.types[new_lower].kind {
            TypeKind::UndetVar(u) => u.qtype,
            _ => new_lower,
        };
        if ctx.types[new_upper].tag != TypeTag::Error
            && ctx.types[new_lower].tag != TypeTag::Error
            && is_same_type(ctx, tmp_bound, tmp_lower)
        {
            fresh_s[i] = new_upper;
        }
    }

    let encl_ty = enclosing_type(ctx, ty);
    let meta = ctx.types[ty].metadata.clone();
    let res = ctx.types.alloc_class(encl_ty, fresh_s, tsym);
    ctx.types[res].metadata = meta;
    res
}

/// Collect all captured type variables mentioned in `ty` (`Types.captures`).
pub(crate) fn captures(ctx: &mut CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    captures_scan(ctx, ty, &mut seen, &mut out, 0);
    out
}

fn captures_scan(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    seen: &mut HashSet<TypeId>,
    out: &mut Vec<TypeId>,
    depth: usize,
) {
    if depth >= MAX_RECURSION_DEPTH {
        return;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(_) => {
            if is_compound(ctx, ty) {
                for s in direct_supertypes(ctx, ty) {
                    captures_scan(ctx, s, seen, out, depth + 1);
                }
            } else {
                for ta in all_params(ctx, ty) {
                    captures_scan(ctx, ta, seen, out, depth + 1);
                }
            }
        }
        TypeKind::Array { elemtype } => {
            let elemtype = *elemtype;
            captures_scan(ctx, elemtype, seen, out, depth + 1);
        }
        TypeKind::Wildcard { ty: w_ty, .. } => {
            let w_ty = *w_ty;
            captures_scan(ctx, w_ty, seen, out, depth + 1);
        }
        TypeKind::Captured { bound, lower, .. } => {
            let (bound, lower) = (*bound, *lower);
            if seen.insert(ty) {
                out.push(ty);
                if let Some(b) = bound {
                    captures_scan(ctx, b, seen, out, depth + 1);
                }
                captures_scan(ctx, lower, seen, out, depth + 1);
            }
        }
        TypeKind::TypeVar { bound, .. } => {
            let bound = *bound;
            let is_synthetic = ctx.types[ty]
                .tsym
                .is_some_and(|s| (ctx.syms[s].flags & flags::SYNTHETIC) != 0);
            if is_synthetic && seen.insert(ty) {
                out.push(ty);
                if let Some(b) = bound {
                    captures_scan(ctx, b, seen, out, depth + 1);
                }
            }
        }
        _ => {}
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProjectionKind {
    Upwards,
    Downwards,
}

impl ProjectionKind {
    fn complement(self) -> Self {
        match self {
            Self::Upwards => Self::Downwards,
            Self::Downwards => Self::Upwards,
        }
    }
}

/// JLS §4.10.5 upward projection eliminating restricted variables `vars` (`Types.upward`).
pub(crate) fn upward_projection(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    vars: &[TypeId],
) -> TypeId {
    if vars.is_empty() {
        return ty;
    }
    let mut seen = HashSet::new();
    project_type(ctx, ty, vars, ProjectionKind::Upwards, &mut seen, 0)
        .unwrap_or(ctx.symtab.object_type)
}

/// JLS §4.10.5 downward projection eliminating restricted variables `vars` (returns `None` when
/// undefined).
pub(crate) fn downward_projection(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    vars: &[TypeId],
) -> Option<TypeId> {
    if vars.is_empty() {
        return Some(ty);
    }
    let mut seen = HashSet::new();
    project_type(ctx, ty, vars, ProjectionKind::Downwards, &mut seen, 0)
}

fn project_type(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    vars: &[TypeId],
    pkind: ProjectionKind,
    seen: &mut HashSet<TypeId>,
    depth: usize,
) -> Option<TypeId> {
    if depth >= MAX_RECURSION_DEPTH {
        return match pkind {
            ProjectionKind::Upwards => Some(ctx.symtab.object_type),
            ProjectionKind::Downwards => None,
        };
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            if is_compound(ctx, ty) {
                let comps = direct_supertypes(ctx, ty);
                let mut comps1 = Vec::with_capacity(comps.len());
                let mut changed = false;
                for comp in comps {
                    let c1 = project_type(ctx, comp, vars, pkind, seen, depth + 1)?;
                    if c1 != comp {
                        changed = true;
                    }
                    comps1.push(c1);
                }
                if changed {
                    Some(make_intersection_type(ctx, comps1))
                } else {
                    Some(ty)
                }
            } else {
                let outer_field = c.outer_field;
                let typarams_field = c.typarams_field.clone();
                let outer1 = project_type(ctx, outer_field, vars, pkind, seen, depth + 1)?;
                let Some(tsym) = ctx.types[ty].tsym else {
                    return Some(ty);
                };
                ctx.complete(tsym);
                let formals = type_args(ctx, ctx.syms[tsym].ty);
                let mut typarams1 = Vec::with_capacity(typarams_field.len());
                let mut changed = outer1 != outer_field;
                for (i, &actual) in typarams_field.iter().enumerate() {
                    let declared_bound = formals
                        .get(i)
                        .map_or(ctx.symtab.object_type, |&f| upper_bound(ctx, f));
                    let t2 = if contains_any(ctx, actual, vars) {
                        project_type_arg(
                            ctx,
                            ty,
                            declared_bound,
                            actual,
                            vars,
                            pkind,
                            seen,
                            depth + 1,
                        )?
                    } else {
                        actual
                    };
                    if t2 != actual {
                        changed = true;
                    }
                    typarams1.push(t2);
                }
                if changed {
                    let meta = ctx.types[ty].metadata.clone();
                    let new_ty = ctx.types.alloc_class(outer1, typarams1, tsym);
                    ctx.types[new_ty].metadata = meta;
                    Some(new_ty)
                } else {
                    Some(ty)
                }
            }
        }
        TypeKind::Array { elemtype } => {
            let elemtype = *elemtype;
            let e1 = project_type(ctx, elemtype, vars, pkind, seen, depth + 1)?;
            if e1 == elemtype {
                Some(ty)
            } else {
                let meta = ctx.types[ty].metadata.clone();
                let new_ty = make_array_type(ctx, e1);
                ctx.types[new_ty].metadata = meta;
                Some(new_ty)
            }
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            if vars.contains(&ty) {
                if seen.insert(ty) {
                    let res = match pkind {
                        ProjectionKind::Upwards => {
                            let ub = upper_bound(ctx, ty);
                            project_type(ctx, ub, vars, pkind, seen, depth + 1)
                        }
                        ProjectionKind::Downwards => {
                            let lb = lower_bound(ctx, ty);
                            if ctx.types[lb].tag == TypeTag::Bot {
                                None
                            } else {
                                project_type(ctx, lb, vars, pkind, seen, depth + 1)
                            }
                        }
                    };
                    seen.remove(&ty);
                    res
                } else {
                    match pkind {
                        ProjectionKind::Upwards => Some(ctx.symtab.object_type),
                        ProjectionKind::Downwards => None,
                    }
                }
            } else {
                Some(ty)
            }
        }
        _ => Some(ty),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "ports javac Types.TypeProjection.TypeArgumentProjection"
)]
fn project_type_arg(
    ctx: &mut CompilerContext<'_>,
    site: TypeId,
    declared_bound: TypeId,
    arg: TypeId,
    vars: &[TypeId],
    pkind: ProjectionKind,
    seen: &mut HashSet<TypeId>,
    depth: usize,
) -> Option<TypeId> {
    if let TypeKind::Wildcard { ty: w_ty, kind, .. } = ctx.types[arg].kind {
        return match kind {
            BoundKind::Extends => {
                let bound = project_type(ctx, w_ty, vars, pkind, seen, depth + 1)?;
                Some(ctx.types.alloc_wildcard(
                    bound,
                    BoundKind::Extends,
                    ctx.symtab.bound_class,
                    None,
                ))
            }
            BoundKind::Super => {
                if let Some(bound) =
                    project_type(ctx, w_ty, vars, pkind.complement(), seen, depth + 1)
                {
                    Some(ctx.types.alloc_wildcard(
                        bound,
                        BoundKind::Super,
                        ctx.symtab.bound_class,
                        None,
                    ))
                } else {
                    Some(ctx.types.alloc_wildcard(
                        ctx.symtab.object_type,
                        BoundKind::Unbound,
                        ctx.symtab.bound_class,
                        None,
                    ))
                }
            }
            BoundKind::Unbound => Some(arg),
        };
    }

    if pkind == ProjectionKind::Downwards {
        return None;
    }
    let upper = project_type(ctx, arg, vars, ProjectionKind::Upwards, seen, depth + 1)
        .unwrap_or(ctx.symtab.object_type);
    let lower = project_type(ctx, arg, vars, ProjectionKind::Downwards, seen, depth + 1);
    let formals = ctx.types[site]
        .tsym
        .map(|s| type_args(ctx, ctx.syms[s].ty))
        .unwrap_or_default();
    let (bound, bk) = if !is_same_type(ctx, upper, ctx.symtab.object_type)
        && (contains_any(ctx, declared_bound, &formals) || !is_subtype(ctx, declared_bound, upper))
    {
        (upper, BoundKind::Extends)
    } else if let Some(l) = lower
        && ctx.types[l].tag != TypeTag::Bot
    {
        (l, BoundKind::Super)
    } else {
        (ctx.symtab.object_type, BoundKind::Unbound)
    };
    Some(
        ctx.types
            .alloc_wildcard(bound, bk, ctx.symtab.bound_class, None),
    )
}

/// Make an intersection type from a list of bounds (`Types.makeIntersectionType`).
pub(crate) fn make_intersection_type(ctx: &mut CompilerContext<'_>, bounds: Vec<TypeId>) -> TypeId {
    if bounds.is_empty() {
        return ctx.symtab.object_type;
    }
    let all_interfaces = ty_is_interface_complete(ctx, bounds[0]);
    make_intersection_type_explicit(ctx, bounds, all_interfaces)
}

/// Make an intersection type without triggering symbol completion (`Types.makeIntersectionType`).
pub(crate) fn make_intersection_type_explicit(
    ctx: &mut CompilerContext<'_>,
    mut bounds: Vec<TypeId>,
    all_interfaces: bool,
) -> TypeId {
    if bounds.is_empty() {
        return ctx.symtab.object_type;
    }
    let first_explicit = bounds[0];
    if all_interfaces {
        bounds.insert(0, ctx.symtab.object_type);
    }
    let sym = ctx.syms.alloc(SymData {
        kind: Kind::Typ,
        flags: flags::ABSTRACT
            | flags::PUBLIC
            | flags::SYNTHETIC
            | flags::COMPOUND
            | flags::ACYCLIC,
        name: ctx.names.empty,
        owner: Some(ctx.symtab.no_symbol),
        ty: ctx.symtab.no_type,
        erasure_field: None,
        completer: Completer::None,
        metadata: SymbolMetadata::default(),
        detail: SymKind::Class(ClassSymData {
            members_field: None,
            fullname: ctx.names.empty,
            flatname: ctx.names.empty,
            sourcefile: None,
            is_binary: false,
            trans_local: None,
            record_components: Vec::new(),
            permitted: Vec::new(),
            nest_host: None,
            nest_members: Vec::new(),
            enclosing_method: None,
            annotation_type_metadata: None,
        }),
    });
    let scope = ctx.scopes.create_writeable(sym, None);
    if let SymKind::Class(ref mut c) = ctx.syms[sym].detail {
        c.members_field = Some(scope);
    }
    let supertype_field = Some(bounds[0]);
    let interfaces_field = Some(bounds[1..].to_vec());
    let intersection_ty = ctx.types.alloc(TypeData {
        tag: TypeTag::Class,
        tsym: Some(sym),
        metadata: TypeMetadata::default(),
        kind: TypeKind::Class(ClassTypeData {
            outer_field: ctx.symtab.no_type,
            typarams_field: Vec::new(),
            allparams_field: None,
            supertype_field,
            interfaces_field,
            all_interfaces_field: None,
            is_erased: false,
            is_intersection: true,
            is_union: false,
            alternatives: Vec::new(),
        }),
    });
    ctx.syms[sym].ty = intersection_ty;
    let erased_first = if ctx.types[bounds[0]].tag == TypeTag::TypeVar {
        ctx.symtab.object_type
    } else {
        erasure(ctx, first_explicit)
    };
    ctx.syms[sym].erasure_field = Some(erased_first);
    intersection_ty
}

/// JLS §10.8 array supertype: `Cloneable & Serializable` (`Types.arraySuperType`).
pub(crate) fn array_super_type(ctx: &mut CompilerContext<'_>) -> TypeId {
    make_intersection_type_explicit(
        ctx,
        vec![ctx.symtab.serializable_type, ctx.symtab.cloneable_type],
        true,
    )
}

/// Compute the least upper bound (LUB) of `ts` (JLS §4.10.4, `Types.lub`).
pub(crate) fn lub(ctx: &mut CompilerContext<'_>, ts: &[TypeId]) -> TypeId {
    let mut merge_cache = Vec::new();
    let res = lub_rec(ctx, ts, &mut merge_cache, 0);
    if ctx.types[res].metadata.const_value.is_some()
        && let Some(tsym) = ctx.types[res].tsym
    {
        return ctx.syms[tsym].ty;
    }
    res
}

#[expect(clippy::too_many_lines, reason = "1:1 port of javac Types.lub")]
fn lub_rec(
    ctx: &mut CompilerContext<'_>,
    ts: &[TypeId],
    merge_cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> TypeId {
    const UNKNOWN_BOUND: u8 = 0;
    const ARRAY_BOUND: u8 = 1;
    const CLASS_BOUND: u8 = 2;

    if ts.is_empty() {
        return ctx.symtab.bot_type;
    }
    if depth >= MAX_RECURSION_DEPTH {
        return ctx.symtab.object_type;
    }

    let mut kinds = vec![UNKNOWN_BOUND; ts.len()];
    let mut boundkind = UNKNOWN_BOUND;
    for (i, &orig_t) in ts.iter().enumerate() {
        let mut t = orig_t;
        match ctx.types[t].tag {
            TypeTag::Class => {
                kinds[i] = CLASS_BOUND;
                boundkind |= CLASS_BOUND;
            }
            TypeTag::Array => {
                kinds[i] = ARRAY_BOUND;
                boundkind |= ARRAY_BOUND;
            }
            TypeTag::TypeVar => {
                for _ in 0..MAX_RECURSION_DEPTH {
                    let next = upper_bound(ctx, t);
                    if next == t {
                        break;
                    }
                    t = next;
                    if ctx.types[t].tag != TypeTag::TypeVar {
                        break;
                    }
                }
                if ctx.types[t].tag == TypeTag::Array {
                    kinds[i] = ARRAY_BOUND;
                    boundkind |= ARRAY_BOUND;
                } else {
                    kinds[i] = CLASS_BOUND;
                    boundkind |= CLASS_BOUND;
                }
            }
            _ => {
                kinds[i] = UNKNOWN_BOUND;
                if is_primitive(ctx, t) {
                    return ctx.symtab.err_type;
                }
            }
        }
    }

    match boundkind {
        0 => ctx.symtab.bot_type,
        ARRAY_BOUND => {
            let mut elements = Vec::with_capacity(ts.len());
            for &t in ts {
                let unwrapped = skip_type_vars(ctx, t, false);
                let Some(elem) = elemtype(ctx, unwrapped) else {
                    return array_super_type(ctx);
                };
                if is_primitive(ctx, elem) {
                    let first = ts[0];
                    for &other in &ts[1..] {
                        if !is_same_type(ctx, first, other) {
                            return array_super_type(ctx);
                        }
                    }
                    return first;
                }
                elements.push(elem);
            }
            let elem_lub = lub_rec(ctx, &elements, merge_cache, depth + 1);
            make_array_type(ctx, elem_lub)
        }
        CLASS_BOUND => {
            let Some(start_idx) = ts
                .iter()
                .position(|&t| matches!(ctx.types[t].tag, TypeTag::Class | TypeTag::TypeVar))
            else {
                return ctx.symtab.bot_type;
            };
            // Step 1: erased candidate set (EC)
            let mut cl = erased_supertypes(ctx, ts[start_idx]);
            for &t in &ts[start_idx + 1..] {
                if matches!(ctx.types[t].tag, TypeTag::Class | TypeTag::TypeVar) {
                    let et = erased_supertypes(ctx, t);
                    cl = closure_intersect(ctx, &cl, &et, merge_cache, depth + 1);
                }
            }
            // Step 2: minimal erased candidate set (MEC)
            let mec = closure_min(ctx, &cl);
            // Step 3: for each G in MEC, compute lci(Inv(G))
            let mut candidates = Vec::new();
            for erased_sup in mec {
                let Some(sym) = ctx.types[erased_sup].tsym else {
                    continue;
                };
                let mut lci = match as_super(ctx, ts[start_idx], sym) {
                    Some(s) => vec![s],
                    None => Vec::new(),
                };
                for &t in &ts[start_idx + 1..] {
                    if !matches!(ctx.types[t].tag, TypeTag::Class | TypeTag::TypeVar) {
                        continue;
                    }
                    let next = match as_super(ctx, t, sym) {
                        Some(s) => vec![s],
                        None => Vec::new(),
                    };
                    lci = closure_intersect(ctx, &lci, &next, merge_cache, depth + 1);
                }
                candidates.extend(lci);
            }
            // Step 4: intersection of lci candidates
            compound_min(ctx, &candidates)
        }
        _ => {
            // Mix of class and array bounds: replace arrays with `array_super_type`.
            let mut classes = Vec::with_capacity(ts.len() + 1);
            for (i, &t) in ts.iter().enumerate() {
                if kinds[i] != ARRAY_BOUND {
                    classes.push(t);
                }
            }
            classes.push(array_super_type(ctx));
            lub_rec(ctx, &classes, merge_cache, depth + 1)
        }
    }
}

fn erased_supertypes(ctx: &mut CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    closure(ctx, ty)
        .into_iter()
        .map(|sup| {
            if ctx.types[sup].tag == TypeTag::TypeVar {
                sup
            } else {
                erasure(ctx, sup)
            }
        })
        .collect()
}

fn closure_intersect(
    ctx: &mut CompilerContext<'_>,
    cl1: &[TypeId],
    cl2: &[TypeId],
    merge_cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> Vec<TypeId> {
    if depth >= MAX_RECURSION_DEPTH {
        return Vec::new();
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < cl1.len() && j < cl2.len() {
        let t1 = cl1[i];
        let t2 = cl2[j];
        let s1 = ctx.types[t1].tsym;
        let s2 = ctx.types[t2].tsym;
        if let (Some(sym1), Some(sym2)) = (s1, s2) {
            if precedes(ctx, sym1, sym2) {
                i += 1;
                continue;
            }
            if precedes(ctx, sym2, sym1) {
                j += 1;
                continue;
            }
        }
        if is_same_type(ctx, t1, t2) {
            out.push(t1);
        } else if s1 == s2
            && ctx.types[t1].tag == TypeTag::Class
            && ctx.types[t2].tag == TypeTag::Class
        {
            if is_parameterized(ctx, t1) && is_parameterized(ctx, t2) {
                let merged = merge_parameterized(ctx, t1, t2, merge_cache, depth + 1);
                out.push(merged);
            } else if is_raw(ctx, t1) || is_raw(ctx, t2) {
                out.push(erasure(ctx, t1));
            }
        }
        i += 1;
        j += 1;
    }
    out
}

fn merge_parameterized(
    ctx: &mut CompilerContext<'_>,
    c1: TypeId,
    c2: TypeId,
    merge_cache: &mut Vec<(TypeId, TypeId)>,
    depth: usize,
) -> TypeId {
    let act1 = type_args(ctx, c1);
    let act2 = type_args(ctx, c2);
    let Some(tsym) = ctx.types[c1].tsym else {
        return c1;
    };
    let typarams = type_args(ctx, ctx.syms[tsym].ty);
    let mut merged = Vec::with_capacity(act1.len());
    for ((&a1, &a2), &tp) in act1.iter().zip(act2.iter()).zip(typarams.iter()) {
        if contains_type(ctx, a1, a2) {
            merged.push(a1);
        } else if contains_type(ctx, a2, a1) {
            merged.push(a2);
        } else {
            let m = if depth < MAX_RECURSION_DEPTH
                && !pairs_contains(ctx, merge_cache, c1, c2, depth)
            {
                merge_cache.push((c1, c2));
                let ub1 = wild_upper_bound(ctx, a1);
                let ub2 = wild_upper_bound(ctx, a2);
                let l = lub_rec(ctx, &[ub1, ub2], merge_cache, depth + 1);
                merge_cache.pop();
                ctx.types
                    .alloc_wildcard(l, BoundKind::Extends, ctx.symtab.bound_class, Some(tp))
            } else {
                ctx.types.alloc_wildcard(
                    ctx.symtab.object_type,
                    BoundKind::Unbound,
                    ctx.symtab.bound_class,
                    Some(tp),
                )
            };
            merged.push(m);
        }
    }
    let encl = enclosing_type(ctx, c1);
    ctx.types.alloc_class(encl, merged, tsym)
}

/// Return minimal elements of a closure (`Types.closureMin`).
pub(crate) fn closure_min(ctx: &mut CompilerContext<'_>, cl: &[TypeId]) -> Vec<TypeId> {
    let mut classes = Vec::new();
    let mut intfs = Vec::new();
    let mut to_skip: HashSet<TypeId> = HashSet::new();
    for (idx, &current) in cl.iter().enumerate() {
        let mut keep = !to_skip.contains(&current);
        if keep && ctx.types[current].tag == TypeTag::TypeVar {
            for &t in &cl[idx + 1..] {
                if is_subtype_no_capture(ctx, t, current) {
                    keep = false;
                    break;
                }
            }
        }
        if keep {
            if ty_is_interface_complete(ctx, current) {
                intfs.push(current);
            } else {
                classes.push(current);
            }
            for &t in &cl[idx + 1..] {
                if is_subtype_no_capture(ctx, current, t) {
                    to_skip.insert(t);
                }
            }
        }
    }
    classes.extend(intfs);
    classes
}

fn compound_min(ctx: &mut CompilerContext<'_>, cl: &[TypeId]) -> TypeId {
    if cl.is_empty() {
        return ctx.symtab.object_type;
    }
    let compound = closure_min(ctx, cl);
    match compound.len() {
        0 => ctx.symtab.object_type,
        1 => compound[0],
        _ => make_intersection_type(ctx, compound),
    }
}

/// Compute the greatest lower bound (GLB) of `ts` (JLS §5.1.10, `Types.glb`).
pub(crate) fn glb(ctx: &mut CompilerContext<'_>, ts: &[TypeId]) -> TypeId {
    glb_list_rec(ctx, ts, 0)
}

/// Compute the greatest lower bound of two types (`Types.glb(Type, Type)`).
pub(crate) fn glb_pair(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> TypeId {
    glb_pair_rec(ctx, t, s, 0)
}

fn glb_list_rec(ctx: &mut CompilerContext<'_>, ts: &[TypeId], depth: usize) -> TypeId {
    if ts.is_empty() {
        return ctx.symtab.object_type;
    }
    if depth >= MAX_RECURSION_DEPTH {
        return ts[0];
    }
    let mut acc = ts[0];
    for &t2 in &ts[1..] {
        if is_erroneous(ctx, acc) {
            return acc;
        }
        acc = glb_pair_rec(ctx, acc, t2, depth + 1);
    }
    acc
}

fn glb_pair_rec(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId, depth: usize) -> TypeId {
    if depth >= MAX_RECURSION_DEPTH {
        return t;
    }
    if t == s {
        return t;
    }
    if is_primitive(ctx, t) || is_primitive(ctx, s) {
        return ctx.symtab.err_type;
    }
    // `Object` is the top reference type: `glb(Object, X) == X` without mutating any `UndetVar`!
    let obj_sym = ctx.types[ctx.symtab.object_type].tsym;
    if !is_compound(ctx, t) && ctx.types[t].tag == TypeTag::Class && ctx.types[t].tsym == obj_sym {
        return s;
    }
    if !is_compound(ctx, s) && ctx.types[s].tag == TypeTag::Class && ctx.types[s].tsym == obj_sym {
        return t;
    }
    // Pure subtyping check: never mutate `UndetVar` bounds while computing GLB!
    let t_check = if contains_undet_var(ctx, t) {
        map_undet_to_typevar(ctx, t, 0)
    } else {
        t
    };
    let s_check = if contains_undet_var(ctx, s) {
        map_undet_to_typevar(ctx, s, 0)
    } else {
        s
    };
    if is_subtype_no_capture(ctx, t_check, s_check) {
        return t;
    }
    if is_subtype_no_capture(ctx, s_check, t_check) {
        return s;
    }
    let cl_t = closure(ctx, t_check);
    let cl_s = closure(ctx, s_check);
    let u = closure_union(ctx, &cl_t, &cl_s);
    glb_flattened(ctx, &u, t, depth + 1)
}

fn glb_flattened(
    ctx: &mut CompilerContext<'_>,
    flat_bounds: &[TypeId],
    err_t: TypeId,
    depth: usize,
) -> TypeId {
    let bounds = closure_min(ctx, flat_bounds);
    match bounds.len() {
        0 => ctx.symtab.object_type,
        1 => bounds[0],
        _ => {
            let mut class_count = 0usize;
            let mut cvars = Vec::new();
            let mut lowers = Vec::new();
            for &bound in &bounds {
                if !ty_is_interface_complete(ctx, bound) {
                    class_count += 1;
                    let lower = cvar_lower_bound(ctx, bound);
                    if bound != lower && ctx.types[lower].tag != TypeTag::Bot {
                        cvars.push(bound);
                        lowers.push(lower);
                    }
                }
            }
            if class_count > 1 {
                if lowers.is_empty() || depth >= MAX_RECURSION_DEPTH {
                    return create_error_type(ctx, Some(err_t));
                }
                let mut new_bounds: Vec<TypeId> =
                    bounds.into_iter().filter(|b| !cvars.contains(b)).collect();
                new_bounds.extend(lowers);
                return glb_list_rec(ctx, &new_bounds, depth + 1);
            }
            make_intersection_type(ctx, bounds)
        }
    }
}

// ============================================================================
// 6. Method signatures, overrides, functional interfaces
// ============================================================================

/// Do method types `t` and `s` have the same parameter types (strictly matching type params)?
/// (`Types.hasSameArgs`).
pub(crate) fn has_same_args(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    has_same_args_strict(ctx, t, s, true)
}

/// Do method types `t` and `s` have the same parameter types? (`Types.hasSameArgs(t, s, strict)`).
pub(crate) fn has_same_args_strict(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    strict: bool,
) -> bool {
    match &ctx.types[t].kind {
        TypeKind::Method(m) => {
            if ctx.types[s].tag != TypeTag::Method {
                return false;
            }
            let m_len = m.argtypes.len();
            let s_len = match &ctx.types[s].kind {
                TypeKind::Method(sm) => sm.argtypes.len(),
                _ => return false,
            };
            if m_len != s_len {
                return false;
            }
            if m_len == 0 {
                return true;
            }
            if m_len == 1 {
                let (m0, s0) = match (&ctx.types[t].kind, &ctx.types[s].kind) {
                    (TypeKind::Method(mm), TypeKind::Method(sm)) => {
                        (mm.argtypes[0], sm.argtypes[0])
                    }
                    _ => unreachable!(),
                };
                return contains_type_equivalent(ctx, m0, s0);
            }
            let m_args = m.argtypes.clone();
            let s_args = param_types(ctx, s);
            contains_type_equivalents(ctx, &m_args, &s_args)
        }
        TypeKind::ForAll { tvars, qtype } => {
            let qtype = *qtype;
            if let TypeKind::ForAll {
                tvars: svars,
                qtype: sqtype,
            } = &ctx.types[s].kind
            {
                if tvars.len() != svars.len() {
                    return false;
                }
                let tvars = tvars.clone();
                let svars = svars.clone();
                let sqtype = *sqtype;
                if !has_same_bounds_lists(ctx, &tvars, &svars, 0) {
                    return false;
                }
                let renamed = subst(ctx, sqtype, &svars, &tvars);
                has_same_args_strict(ctx, qtype, renamed, strict)
            } else if strict {
                false
            } else {
                has_same_args_strict(ctx, qtype, s, false)
            }
        }
        _ => false,
    }
}

/// Do two `ForAll` types have the same bounds for quantified type variables (`Types.hasSameBounds`)?
pub(crate) fn has_same_bounds(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    match (&ctx.types[t].kind, &ctx.types[s].kind) {
        (TypeKind::ForAll { tvars: l1, .. }, TypeKind::ForAll { tvars: l2, .. }) => {
            if l1.len() != l2.len() {
                return false;
            }
            let l1 = l1.clone();
            let l2 = l2.clone();
            has_same_bounds_lists(ctx, &l1, &l2, 0)
        }
        _ => false,
    }
}

fn has_same_bounds_lists(
    ctx: &mut CompilerContext<'_>,
    l1: &[TypeId],
    l2: &[TypeId],
    depth: usize,
) -> bool {
    if l1.len() != l2.len() {
        return false;
    }
    for (&tv1, &tv2) in l1.iter().zip(l2.iter()) {
        let b1 = upper_bound(ctx, tv1);
        let b2 = subst(ctx, upper_bound(ctx, tv2), l2, l1);
        if !is_same_type_rec(ctx, b1, b2, depth + 1) {
            return false;
        }
    }
    true
}

/// JLS §8.4.2 subsignature relation (`Types.isSubSignature`).
pub(crate) fn is_subsignature(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    if has_same_args_strict(ctx, t, s, true) {
        return true;
    }
    let es = erasure(ctx, s);
    has_same_args_strict(ctx, t, es, true)
}

/// JLS §8.4.2 override equivalence (`Types.overrideEquivalent`).
pub(crate) fn override_equivalent(ctx: &mut CompilerContext<'_>, t: TypeId, s: TypeId) -> bool {
    if has_same_args(ctx, t, s) {
        return true;
    }
    let es = erasure(ctx, s);
    if has_same_args(ctx, t, es) {
        return true;
    }
    let et = erasure(ctx, t);
    has_same_args(ctx, et, s)
}

/// Is `msym` a signature-polymorphic method (JLS §15.12.3)?
pub(crate) fn is_signature_polymorphic(ctx: &CompilerContext<'_>, msym: SymId) -> bool {
    let data = &ctx.syms[msym];
    if (data.flags & flags::NATIVE) == 0 {
        return false;
    }
    let mh_sym = ctx.types[ctx.symtab.method_handle_type].tsym;
    if data.owner != mh_sym {
        let is_vh = data.owner.is_some_and(|o| {
            ctx.names.as_str(qualified_name(ctx, o)) == "java.lang.invoke.VarHandle"
        });
        if !is_vh {
            return false;
        }
    }
    let args = param_types(ctx, data.ty);
    args.len() == 1
        && ctx.types[args[0]].tag == TypeTag::Array
        && elemtype(ctx, args[0]).and_then(|e| ctx.types[e].tsym)
            == ctx.types[ctx.symtab.object_type].tsym
}

/// Is return type `t` covariant with `s` (`Types.covariantReturnType`)?
pub(crate) fn covariant_return_type(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    warn: &mut bool,
) -> bool {
    is_same_type(ctx, t, s)
        || (!is_primitive(ctx, t) && !is_primitive(ctx, s) && is_assignable(ctx, t, s, warn))
}

/// Does method type `t` have a covariant result type relative to `s` (`Types.resultSubtype`)?
pub(crate) fn result_subtype(
    ctx: &mut CompilerContext<'_>,
    t: TypeId,
    s: TypeId,
    warn: &mut bool,
) -> bool {
    let tvars = type_args(ctx, t);
    let svars = type_args(ctx, s);
    let tres = return_type(ctx, t);
    let sres = subst(ctx, return_type(ctx, s), &svars, &tvars);
    covariant_return_type(ctx, tres, sres, warn)
}

/// JLS §8.4.5 return-type-substitutable (`Types.returnTypeSubstitutable`).
///
/// Accepts either two method/ForAll types (matching javac's `returnTypeSubstitutable(r1, r2)`) or
/// two plain return types directly.
pub(crate) fn return_type_substitutable(
    ctx: &mut CompilerContext<'_>,
    r1: TypeId,
    r2: TypeId,
    warn: &mut bool,
) -> bool {
    if is_method_or_forall(ctx, r1) && is_method_or_forall(ctx, r2) {
        if has_same_args(ctx, r1, r2) {
            result_subtype(ctx, r1, r2, warn)
        } else {
            let r2_res = return_type(ctx, r2);
            return_type_substitutable_with_res(ctx, r1, r2, r2_res, warn)
        }
    } else {
        if is_same_type(ctx, r1, r2) {
            return true;
        }
        if is_primitive(ctx, r1) || is_primitive(ctx, r2) {
            return false;
        }
        if is_subtype_unchecked(ctx, r1, r2, warn) {
            return true;
        }
        let erased_r2 = erasure(ctx, r2);
        if is_subtype(ctx, r1, erased_r2) {
            *warn = true;
            return true;
        }
        false
    }
}

/// Three-argument JLS §8.4.5 return-type-substitutable (`Types.returnTypeSubstitutable(r1, r2, r2res, warn)`).
pub(crate) fn return_type_substitutable_with_res(
    ctx: &mut CompilerContext<'_>,
    r1: TypeId,
    r2: TypeId,
    r2_res: TypeId,
    warn: &mut bool,
) -> bool {
    let r1_res = return_type(ctx, r1);
    if is_same_type(ctx, r1_res, r2_res) {
        return true;
    }
    if is_primitive(ctx, r1_res) || is_primitive(ctx, r2_res) {
        return false;
    }
    if has_same_args(ctx, r1, r2) {
        return covariant_return_type(ctx, r1_res, r2_res, warn);
    }
    if is_subtype_unchecked(ctx, r1_res, r2_res, warn) {
        return true;
    }
    let erased = erasure(ctx, r2_res);
    if !is_subtype(ctx, r1_res, erased) {
        return false;
    }
    *warn = true;
    true
}

/// Is class symbol `sym` a subclass/subinterface of `base` (`ClassSymbol.isSubClass`)?
pub(crate) fn is_subclass(ctx: &mut CompilerContext<'_>, sym: SymId, base: SymId) -> bool {
    let mut seen = Vec::new();
    is_subclass_rec(ctx, sym, base, &mut seen, 0)
}

fn is_subclass_rec(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    base: SymId,
    seen: &mut Vec<SymId>,
    depth: usize,
) -> bool {
    if sym == base {
        return true;
    }
    if depth >= MAX_RECURSION_DEPTH || seen.contains(&sym) {
        return false;
    }
    seen.push(sym);
    let base_is_intf = sym_is_interface(ctx, base);
    let mut cur = ctx.syms[sym].ty;
    let mut steps = 0;
    while ctx.types[cur].tag == TypeTag::Class && steps < MAX_RECURSION_DEPTH {
        steps += 1;
        if ctx.types[cur].tsym == Some(base) {
            seen.pop();
            return true;
        }
        if base_is_intf {
            for intf in interfaces(ctx, cur) {
                if let Some(isym) = ctx.types[intf].tsym
                    && is_subclass_rec(ctx, isym, base, seen, depth + 1)
                {
                    seen.pop();
                    return true;
                }
            }
        }
        let next = supertype(ctx, cur);
        if next == cur {
            break;
        }
        cur = next;
    }
    seen.pop();
    false
}

/// Is member `sym` accessible in class `clazz` (`Symbol.isAccessibleIn`)?
pub(crate) fn is_accessible_in(ctx: &mut CompilerContext<'_>, sym: SymId, clazz: SymId) -> bool {
    let sym_flags = flags_complete(ctx, sym);
    let clazz_flags = flags_complete(ctx, clazz);
    match sym_flags & flags::ACCESS_FLAGS {
        flags::PUBLIC => true,
        flags::PRIVATE => ctx.syms[sym].owner == Some(clazz),
        flags::PROTECTED => (clazz_flags & flags::INTERFACE) == 0,
        0 => {
            let this_pkg = packge(ctx, sym);
            let mut sup = Some(clazz);
            for _ in 0..MAX_RECURSION_DEPTH {
                let Some(s) = sup else {
                    break;
                };
                if Some(s) == ctx.syms[sym].owner {
                    break;
                }
                let mut cur_s = s;
                for _ in 0..MAX_RECURSION_DEPTH {
                    let st = ctx.syms[cur_s].ty;
                    if ctx.types[st].tag != TypeTag::TypeVar {
                        break;
                    }
                    let ub = upper_bound(ctx, st);
                    if let Some(usym) = ctx.types[ub].tsym {
                        cur_s = usym;
                    } else {
                        break;
                    }
                }
                if is_erroneous(ctx, ctx.syms[cur_s].ty) {
                    return true;
                }
                if (flags_complete(ctx, cur_s) & flags::COMPOUND) == 0
                    && packge(ctx, cur_s) != this_pkg
                {
                    return false;
                }
                let next_ty = supertype(ctx, ctx.syms[cur_s].ty);
                sup = ctx.types[next_ty].tsym;
            }
            (clazz_flags & flags::INTERFACE) == 0
        }
        _ => true,
    }
}

/// Is member `sym` inherited in `clazz` (`Symbol.isInheritedIn` / `MethodSymbol.isInheritedIn`)?
pub(crate) fn is_inherited_in(ctx: &mut CompilerContext<'_>, sym: SymId, clazz: SymId) -> bool {
    let sym_flags = flags_complete(ctx, sym);
    if ctx.syms[sym].kind == Kind::Mth && (sym_flags & flags::ACCESS_FLAGS) == flags::PUBLIC {
        let owner_is_intf = ctx.syms[sym]
            .owner
            .is_some_and(|o| sym_is_interface(ctx, o));
        return !owner_is_intf
            || ctx.syms[sym].owner == Some(clazz)
            || (sym_flags & flags::STATIC) == 0;
    }
    is_accessible_in(ctx, sym, clazz)
}

/// Is `sym` a member of `clazz` (`Symbol.isMemberOf`)?
pub(crate) fn is_member_of(ctx: &mut CompilerContext<'_>, sym: SymId, clazz: SymId) -> bool {
    let Some(owner) = ctx.syms[sym].owner else {
        return false;
    };
    if owner == clazz {
        return true;
    }
    is_subclass(ctx, clazz, owner)
        && is_inherited_in(ctx, sym, clazz)
        && !hidden_in(ctx, sym, clazz)
}

fn hidden_in(ctx: &mut CompilerContext<'_>, sym: SymId, clazz: SymId) -> bool {
    let mut seen = Vec::new();
    match hidden_in_internal(ctx, sym, clazz, &mut seen, 0) {
        Some(found) => found != sym,
        None => false,
    }
}

fn hidden_in_internal(
    ctx: &mut CompilerContext<'_>,
    target: SymId,
    current_class: SymId,
    seen: &mut Vec<SymId>,
    depth: usize,
) -> Option<SymId> {
    if Some(current_class) == ctx.syms[target].owner {
        return Some(target);
    }
    if depth >= MAX_RECURSION_DEPTH || seen.contains(&current_class) {
        return None;
    }
    seen.push(current_class);
    ctx.complete(current_class);
    let target_name = ctx.syms[target].name;
    let target_kind = ctx.syms[target].kind;
    let target_ty = ctx.syms[target].ty;
    if let SymKind::Class(ref c) = ctx.syms[current_class].detail
        && let Some(scope) = c.members_field
    {
        if target_kind != Kind::Mth {
            let mut found = None;
            ctx.scopes.for_each_by_name(scope, target_name, &mut |s| {
                if found.is_none() && ctx.syms[s].kind == target_kind {
                    found = Some(s);
                }
            });
            if found.is_some() {
                seen.pop();
                return found;
            }
        } else {
            let mut candidates = Vec::new();
            ctx.scopes.for_each_by_name(scope, target_name, &mut |s| {
                if ctx.syms[s].kind == Kind::Mth && (ctx.syms[s].flags & flags::STATIC) != 0 {
                    candidates.push(s);
                }
            });
            for s in candidates {
                if is_subsignature(ctx, ctx.syms[s].ty, target_ty) {
                    seen.pop();
                    return Some(s);
                }
            }
        }
    }
    let mut hidden_sym = None;
    let cur_ty = ctx.syms[current_class].ty;
    let st = supertype(ctx, cur_ty);
    if ctx.types[st].tag == TypeTag::Class
        && let Some(st_sym) = ctx.types[st].tsym
        && let Some(found) = hidden_in_internal(ctx, target, st_sym, seen, depth + 1)
    {
        if found == target {
            seen.pop();
            return Some(target);
        }
        hidden_sym = Some(found);
    }
    for intf in interfaces(ctx, cur_ty) {
        if ctx.types[intf].tag == TypeTag::Class
            && let Some(st_sym) = ctx.types[intf].tsym
            && let Some(found) = hidden_in_internal(ctx, target, st_sym, seen, depth + 1)
        {
            if found == target {
                seen.pop();
                return Some(target);
            }
            hidden_sym = Some(found);
        }
    }
    seen.pop();
    hidden_sym
}

fn is_overridable_in(ctx: &mut CompilerContext<'_>, method: SymId, origin: SymId) -> bool {
    let m_flags = flags_complete(ctx, method);
    let o_flags = flags_complete(ctx, origin);
    match m_flags & flags::ACCESS_FLAGS {
        flags::PRIVATE => false,
        flags::PUBLIC => {
            let owner_is_intf = ctx.syms[method]
                .owner
                .is_some_and(|o| sym_is_interface(ctx, o));
            !owner_is_intf || (m_flags & flags::STATIC) == 0
        }
        flags::PROTECTED => (o_flags & flags::INTERFACE) == 0,
        0 => packge(ctx, method) == packge(ctx, origin) && (o_flags & flags::INTERFACE) == 0,
        _ => false,
    }
}

/// Does method `m1` override method `m2` when both are seen as members of `origin`?
/// (JLS §8.4.8.1 & §8.4.8.4, `MethodSymbol.overrides`).
pub(crate) fn overrides(
    ctx: &mut CompilerContext<'_>,
    m1: SymId,
    m2: SymId,
    origin: SymId,
) -> bool {
    overrides_ex(ctx, m1, m2, origin, true, true)
}

/// Extended override check matching `MethodSymbol.overrides(other, origin, types, checkResult, requireConcreteIfInherited)`.
pub(crate) fn overrides_ex(
    ctx: &mut CompilerContext<'_>,
    m1: SymId,
    m2: SymId,
    origin: SymId,
    check_result: bool,
    require_concrete_if_inherited: bool,
) -> bool {
    if ctx.syms[m1].is_constructor(ctx.names.init)
        || ctx.syms[m1].kind != Kind::Mth
        || ctx.syms[m2].kind != Kind::Mth
    {
        return false;
    }
    if m1 == m2 {
        return true;
    }
    // Check for a direct implementation
    if let (Some(m1_owner), Some(m2_owner)) = (ctx.syms[m1].owner, ctx.syms[m2].owner)
        && is_overridable_in(ctx, m2, m1_owner)
        && as_super(ctx, ctx.syms[m1_owner].ty, m2_owner).is_some()
    {
        let site = ctx.syms[m1_owner].ty;
        let mt = member_type(ctx, site, m1);
        let ot = member_type(ctx, site, m2);
        if is_subsignature(ctx, mt, ot) {
            if !check_result {
                return true;
            }
            let mut ignored = false;
            if return_type_substitutable(ctx, mt, ot, &mut ignored) {
                return true;
            }
        }
    }

    // Check for an inherited implementation
    let m1_flags = flags_complete(ctx, m1);
    let m2_flags = flags_complete(ctx, m2);
    if ((m1_flags & flags::ABSTRACT) != 0 && require_concrete_if_inherited)
        || ((m2_flags & flags::ABSTRACT) == 0 && (m2_flags & flags::DEFAULT) == 0)
        || !is_overridable_in(ctx, m2, origin)
        || !is_member_of(ctx, m1, origin)
    {
        return false;
    }

    let origin_ty = ctx.syms[origin].ty;
    let mt = member_type(ctx, origin_ty, m1);
    let ot = member_type(ctx, origin_ty, m2);
    let mut ignored = false;
    is_subsignature(ctx, mt, ot) && (!check_result || result_subtype(ctx, mt, ot, &mut ignored))
}

/// Does `msym` override a public method of `java.lang.Object` (`Types.overridesObjectMethod`)?
pub(crate) fn overrides_object_method(
    ctx: &mut CompilerContext<'_>,
    origin: SymId,
    msym: SymId,
) -> bool {
    let Some(obj_sym) = ctx.types[ctx.symtab.object_type].tsym else {
        return false;
    };
    ctx.complete(obj_sym);
    let mname = ctx.syms[msym].name;
    let obj_members = match &ctx.syms[obj_sym].detail {
        SymKind::Class(c) => c
            .members_field
            .map(|sc| ctx.scopes.get_symbols_by_name(sc, mname))
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    for sym in obj_members {
        if overrides_ex(ctx, msym, sym, origin, true, true) {
            return true;
        }
    }
    false
}

/// Find the implementation of `method` in `origin` (walking superclasses, skipping synthetic
/// methods) (`Types.implementation`).
pub(crate) fn implementation(
    ctx: &mut CompilerContext<'_>,
    method: SymId,
    origin: SymId,
    check_result: bool,
) -> Option<SymId> {
    let mname = ctx.syms[method].name;
    let mut t = ctx.syms[origin].ty;
    let mut candidates = Vec::new();
    for _ in 0..MAX_RECURSION_DEPTH {
        if !matches!(ctx.types[t].tag, TypeTag::Class | TypeTag::TypeVar) {
            break;
        }
        let skipped = skip_type_vars(ctx, t, false);
        let Some(c) = ctx.types[skipped].tsym else {
            break;
        };
        ctx.complete(c);
        candidates.clear();
        if let SymKind::Class(cd) = &ctx.syms[c].detail
            && let Some(sc) = cd.members_field
        {
            ctx.scopes.for_each_by_name(sc, mname, &mut |sym| {
                if ctx.syms[sym].kind == Kind::Mth && (ctx.syms[sym].flags & flags::SYNTHETIC) == 0
                {
                    candidates.push(sym);
                }
            });
        }
        let mut best_so_far = None;
        for &sym in &candidates {
            if overrides_ex(ctx, sym, method, origin, check_result, true) {
                best_so_far = Some(sym);
                if (ctx.syms[sym].flags & flags::ABSTRACT) == 0 {
                    break;
                }
            }
        }
        if best_so_far.is_some() {
            return best_so_far;
        }
        let next = supertype(ctx, skipped);
        if next == t || next == skipped {
            break;
        }
        t = next;
    }
    None
}

/// Collect the transitive closure of all member symbols of `site` (`Types.membersClosure`).
pub(crate) fn members_closure_symbols(
    ctx: &mut CompilerContext<'_>,
    site: TypeId,
    skip_interface: bool,
) -> Vec<SymId> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    collect_members_closure(ctx, site, skip_interface, &mut seen, &mut out, 0);
    out
}

fn collect_members_closure(
    ctx: &mut CompilerContext<'_>,
    site: TypeId,
    skip_interface: bool,
    seen: &mut HashSet<SymId>,
    out: &mut Vec<SymId>,
    depth: usize,
) {
    if depth >= MAX_RECURSION_DEPTH {
        return;
    }
    match &ctx.types[site].kind {
        TypeKind::Class(_) => {
            let Some(csym) = ctx.types[site].tsym else {
                return;
            };
            if !seen.insert(csym) {
                return;
            }
            ctx.complete(csym);
            let is_intf = ctx.syms[csym].is_interface();
            if !(skip_interface && is_intf)
                && let SymKind::Class(ref cd) = ctx.syms[csym].detail
                && let Some(scope) = cd.members_field
            {
                out.extend(ctx.scopes.local_symbols(scope));
            }
            let st = supertype(ctx, site);
            if st != ctx.symtab.no_type {
                collect_members_closure(ctx, st, skip_interface, seen, out, depth + 1);
            }
            for intf in interfaces(ctx, site).into_iter().rev() {
                collect_members_closure(ctx, intf, skip_interface, seen, out, depth + 1);
            }
        }
        TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
            let ub = upper_bound(ctx, site);
            if ub != site {
                collect_members_closure(ctx, ub, skip_interface, seen, out, depth + 1);
            }
        }
        TypeKind::ForAll { qtype, .. } => {
            let qtype = *qtype;
            collect_members_closure(ctx, qtype, skip_interface, seen, out, depth + 1);
        }
        TypeKind::UndetVar(u) => {
            let q = u.qtype;
            collect_members_closure(ctx, q, skip_interface, seen, out, depth + 1);
        }
        _ => {}
    }
}

/// Find the minimal set of override-equivalent candidate methods for `ms` in `site`
/// (`Types.interfaceCandidates`).
pub(crate) fn interface_candidates(
    ctx: &mut CompilerContext<'_>,
    site: TypeId,
    ms: SymId,
) -> Vec<SymId> {
    let Some(site_sym) = ctx.types[site].tsym else {
        return Vec::new();
    };
    let site_is_intf = sym_is_interface(ctx, site_sym);
    let ms_name = ctx.syms[ms].name;
    let ms_mt = member_type(ctx, site, ms);
    let mut candidates = Vec::new();
    for s in members_closure_symbols(ctx, site, false) {
        if ctx.syms[s].kind != Kind::Mth
            || ctx.syms[s].name != ms_name
            || (ctx.syms[s].flags & flags::SYNTHETIC) != 0
        {
            continue;
        }
        if !is_inherited_in(ctx, s, site_sym) {
            continue;
        }
        let s_mt = member_type(ctx, site, s);
        if !override_equivalent(ctx, s_mt, ms_mt) {
            continue;
        }
        let s_owner_is_intf = ctx.syms[s].owner.is_some_and(|o| sym_is_interface(ctx, o));
        if !site_is_intf && !s_owner_is_intf {
            return vec![s];
        }
        if !candidates.contains(&s) {
            candidates.push(s);
        }
    }
    prune_methods(ctx, &candidates)
}

/// Prune overridden methods from `methods` (`Types.prune`).
pub(crate) fn prune_methods(ctx: &mut CompilerContext<'_>, methods: &[SymId]) -> Vec<SymId> {
    let mut min = Vec::new();
    for &m1 in methods {
        let mut is_min = true;
        for &m2 in methods {
            if m1 == m2 {
                continue;
            }
            if let (Some(o1), Some(o2)) = (ctx.syms[m1].owner, ctx.syms[m2].owner)
                && o2 != o1
                && as_super(ctx, ctx.syms[o2].ty, o1).is_some()
            {
                is_min = false;
                break;
            }
        }
        if is_min {
            min.push(m1);
        }
    }
    min
}

/// Find the first unimplemented abstract method of class `sym` (`Types.firstUnimplementedAbstract`).
pub(crate) fn first_unimplemented_abstract(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
) -> Option<SymId> {
    let mut seen = HashSet::new();
    first_unimplemented_abstract_rec(ctx, sym, sym, &mut seen, 0)
}

fn first_unimplemented_abstract_rec(
    ctx: &mut CompilerContext<'_>,
    impl_sym: SymId,
    c: SymId,
    seen: &mut HashSet<SymId>,
    depth: usize,
) -> Option<SymId> {
    if depth >= MAX_RECURSION_DEPTH || !seen.insert(c) {
        return None;
    }
    let c_flags = flags_complete(ctx, c);
    if c == impl_sym || (c_flags & (flags::ABSTRACT | flags::INTERFACE)) != 0 {
        let locals = match &ctx.syms[c].detail {
            SymKind::Class(cd) => cd
                .members_field
                .map(|sc| ctx.scopes.local_symbols(sc))
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        for sym in locals {
            let sf = ctx.syms[sym].flags;
            if ctx.syms[sym].kind == Kind::Mth
                && (sf & (flags::ABSTRACT | flags::DEFAULT | flags::PRIVATE)) == flags::ABSTRACT
            {
                let mut impl_meth = implementation(ctx, sym, impl_sym, true);
                if impl_meth.is_none() || impl_meth == Some(sym) {
                    let impl_ty = ctx.syms[impl_sym].ty;
                    let cands = interface_candidates(ctx, impl_ty, sym);
                    if let Some(&prov) = cands.first()
                        && overrides_ex(ctx, prov, sym, impl_sym, true, true)
                    {
                        impl_meth = Some(prov);
                    }
                }
                if impl_meth.is_none() || impl_meth == Some(sym) {
                    return Some(sym);
                }
            }
        }
        let c_ty = ctx.syms[c].ty;
        let st = supertype(ctx, c_ty);
        if ctx.types[st].tag == TypeTag::Class
            && let Some(st_sym) = ctx.types[st].tsym
            && let Some(undef) =
                first_unimplemented_abstract_rec(ctx, impl_sym, st_sym, seen, depth + 1)
        {
            return Some(undef);
        }
        for intf in interfaces(ctx, c_ty) {
            if let Some(isym) = ctx.types[intf].tsym
                && let Some(undef) =
                    first_unimplemented_abstract_rec(ctx, impl_sym, isym, seen, depth + 1)
            {
                return Some(undef);
            }
        }
    }
    None
}

/// Merge multiple override-equivalent abstract methods (`Types.mergeAbstracts`).
/// Returns `(base_symbol, merged_thrown_types)` on success.
pub(crate) fn merge_abstracts(
    ctx: &mut CompilerContext<'_>,
    ambiguous: &[SymId],
    site: TypeId,
    sig_check: bool,
) -> Option<(SymId, Vec<TypeId>)> {
    let &first = ambiguous.first()?;
    let mut should_erase = false;
    let first_erased = symbol_erasure(ctx, first);
    let erased_params = param_types(ctx, first_erased);
    for &s in ambiguous {
        let sf = flags_complete(ctx, s);
        if (sf & flags::ABSTRACT) == 0 {
            return None;
        }
        if sig_check {
            let se = symbol_erasure(ctx, s);
            let s_params = param_types(ctx, se);
            if !is_same_types(ctx, &erased_params, &s_params) {
                return None;
            }
        }
        if ctx.types[ctx.syms[s].ty].tag == TypeTag::ForAll {
            should_erase = true;
        }
    }

    for use_rts in [false, true] {
        'outer: for &s in ambiguous {
            let mt = member_type(ctx, site, s);
            let mut all_thrown = thrown_types(ctx, mt);
            for &s2 in ambiguous {
                if s == s2 {
                    continue;
                }
                let mt2 = member_type(ctx, site, s2);
                if !is_subsignature(ctx, mt, mt2) {
                    continue 'outer;
                }
                let ret_ok = if use_rts {
                    let mut ignored = false;
                    return_type_substitutable(ctx, mt, mt2, &mut ignored)
                } else {
                    let tvars = type_args(ctx, mt);
                    let svars = type_args(ctx, mt2);
                    let r1 = return_type(ctx, mt);
                    let r2 = subst(ctx, return_type(ctx, mt2), &svars, &tvars);
                    is_same_type(ctx, r1, r2)
                        || (!is_primitive(ctx, r1)
                            && !is_primitive(ctx, r2)
                            && is_subtype(ctx, r1, r2))
                };
                if !ret_ok {
                    continue 'outer;
                }
                let mut thrown2 = thrown_types(ctx, mt2);
                if ctx.types[mt].tag != TypeTag::ForAll && should_erase {
                    thrown2 = erasure_list(ctx, &thrown2);
                } else if ctx.types[mt].tag == TypeTag::ForAll {
                    let target_vars = type_args(ctx, mt);
                    let other_vars = type_args(ctx, mt2);
                    thrown2 = subst_list(ctx, &thrown2, &other_vars, &target_vars);
                }
                all_thrown = intersect_thrown(ctx, &all_thrown, &thrown2);
            }
            return Some((s, all_thrown));
        }
    }
    None
}

fn intersect_thrown(ctx: &mut CompilerContext<'_>, ts1: &[TypeId], ts2: &[TypeId]) -> Vec<TypeId> {
    let mut out = Vec::new();
    for &t in ts1 {
        if thrown_subset(ctx, t, ts2) {
            out = thrown_incl(ctx, t, out);
        }
    }
    for &t in ts2 {
        if thrown_subset(ctx, t, ts1) {
            out = thrown_incl(ctx, t, out);
        }
    }
    out
}

fn thrown_subset(ctx: &mut CompilerContext<'_>, t: TypeId, ts: &[TypeId]) -> bool {
    ts.iter().any(|&s| is_subtype(ctx, t, s))
}

fn thrown_incl(ctx: &mut CompilerContext<'_>, t: TypeId, mut ts: Vec<TypeId>) -> Vec<TypeId> {
    if thrown_subset(ctx, t, &ts) {
        return ts;
    }
    let mut kept = Vec::with_capacity(ts.len() + 1);
    kept.push(t);
    for s in ts.drain(..) {
        if !is_subtype(ctx, s, t) {
            kept.push(s);
        }
    }
    kept
}

/// Internal result of finding a functional interface's descriptor.
pub(crate) struct FunctionDescriptorInfo {
    pub(crate) sym: SymId,
    pub(crate) merged_thrown: Option<Vec<TypeId>>,
}

/// Reason a type is not a functional interface (`Types.FunctionDescriptorLookupError`,
/// `Types.java:735-788`).
#[derive(Debug, Clone, Copy)]
pub(crate) enum FunctionalIntfError {
    /// Target symbol is not an interface, or is an annotation or sealed interface
    /// (`compiler.misc.not.a.functional.intf: <origin>`).
    NotInterface(SymId),
    /// Target type has no class/interface symbol (e.g. primitive or array)
    /// (`compiler.misc.not.a.functional.intf: <ty>`).
    NotInterfaceType(TypeId),
    /// Target interface has no abstract non-Object methods
    /// (`compiler.misc.not.a.functional.intf.1: <origin>, (compiler.misc.no.abstracts: ...)`).
    NoAbstracts(SymId),
    /// Target interface has multiple non-overriding abstract methods
    /// (`compiler.misc.not.a.functional.intf.1: <origin>, (compiler.misc.incompatible.abstracts: ...)`).
    IncompatibleAbstracts(SymId),
    /// Target interface has multiple override-equivalent abstract methods that cannot be merged
    /// (`compiler.misc.incompatible.descs.in.functional.intf: ...`).
    IncompatibleDescs(SymId),
    /// Parameterized functional interface instantiation fails generic bounds check
    /// (`compiler.misc.no.suitable.functional.intf.inst: <site>`).
    NoSuitableInst(TypeId),
}

pub(crate) fn find_descriptor_info_result(
    ctx: &mut CompilerContext<'_>,
    origin: SymId,
) -> Result<FunctionDescriptorInfo, FunctionalIntfError> {
    let o_flags = flags_complete(ctx, origin);
    let origin_ty = ctx.syms[origin].ty;
    let mut check_ty = origin_ty;
    if (o_flags & flags::COMPOUND) != 0 {
        // Intersection functional interface (JLS §9.8 / javac Attr.targetChecker):
        // supertype must be Object (or absent), and every interface component must be a
        // non-annotation, non-sealed interface.
        let sup = supertype(ctx, origin_ty);
        if sup != ctx.symtab.no_type
            && ctx.types[sup].tsym != ctx.types[ctx.symtab.object_type].tsym
        {
            return Err(FunctionalIntfError::NotInterface(origin));
        }
        let intfs = interfaces(ctx, origin_ty);
        if intfs.is_empty() {
            return Err(FunctionalIntfError::NotInterface(origin));
        }
        let mut unspec_comps = Vec::with_capacity(intfs.len());
        for intf in intfs {
            let Some(isym) = ctx.types[intf].tsym else {
                return Err(FunctionalIntfError::NotInterface(origin));
            };
            let iflags = flags_complete(ctx, isym);
            if (iflags & flags::INTERFACE) == 0
                || (iflags & flags::ANNOTATION) != 0
                || (iflags & flags::SEALED) != 0
            {
                return Err(FunctionalIntfError::NotInterface(origin));
            }
            unspec_comps.push(ctx.syms[isym].ty);
        }
        // JLS §9.8 / OpenJDK `Types.findDescriptorInternal`: functional-interface abstract method
        // compatibility for an intersection `G<String> & S` is checked on the unspecialized
        // intersection `G<T> & S` so an unrelated specialization cannot merge distinct signatures.
        check_ty = make_intersection_type(ctx, unspec_comps);
    } else if (o_flags & flags::INTERFACE) == 0
        || (o_flags & flags::ANNOTATION) != 0
        || (o_flags & flags::SEALED) != 0
    {
        return Err(FunctionalIntfError::NotInterface(origin));
    }
    let mut abstracts: Vec<SymId> = Vec::new();
    for sym in members_closure_symbols(ctx, check_ty, false) {
        let sf = flags_complete(ctx, sym);
        if ctx.syms[sym].kind != Kind::Mth
            || (sf & (flags::ABSTRACT | flags::DEFAULT)) != flags::ABSTRACT
            || overrides_object_method(ctx, origin, sym)
        {
            continue;
        }
        let cands = interface_candidates(ctx, check_ty, sym);
        if let Some(&first_cand) = cands.first()
            && (flags_complete(ctx, first_cand) & flags::DEFAULT) != 0
        {
            continue;
        }
        let mtype = member_type(ctx, check_ty, sym);
        if abstracts.is_empty() {
            abstracts.push(sym);
        } else {
            let first = abstracts[0];
            let first_mt = member_type(ctx, check_ty, first);
            if ctx.syms[sym].name == ctx.syms[first].name
                && override_equivalent(ctx, mtype, first_mt)
            {
                let sym_encl = encl_class(ctx, sym);
                let already_subsumed = abstracts.iter().copied().any(|msym| {
                    let owner_sub = ctx.syms[msym]
                        .owner
                        .is_some_and(|mo| sym_encl.is_some_and(|se| is_subclass(ctx, mo, se)));
                    if !owner_sub {
                        return false;
                    }
                    let abs_mt = member_type(ctx, check_ty, msym);
                    is_subsignature(ctx, abs_mt, mtype)
                });
                if !already_subsumed {
                    abstracts.push(sym);
                }
            } else {
                // Multiple unrelated abstract methods -> not a functional interface.
                return Err(FunctionalIntfError::IncompatibleAbstracts(origin));
            }
        }
    }

    match abstracts.len() {
        0 => Err(FunctionalIntfError::NoAbstracts(origin)),
        1 => Ok(FunctionDescriptorInfo {
            sym: abstracts[0],
            merged_thrown: None,
        }),
        _ => {
            let Some((base_sym, all_thrown)) = merge_abstracts(ctx, &abstracts, origin_ty, false)
            else {
                return Err(FunctionalIntfError::IncompatibleDescs(origin));
            };
            Ok(FunctionDescriptorInfo {
                sym: base_sym,
                merged_thrown: Some(all_thrown),
            })
        }
    }
}

fn find_descriptor_info(
    ctx: &mut CompilerContext<'_>,
    origin: SymId,
) -> Option<FunctionDescriptorInfo> {
    find_descriptor_info_result(ctx, origin).ok()
}

/// Is `sym` a functional interface (JLS §9.8, `Types.isFunctionalInterface(TypeSymbol)`)?
pub(crate) fn is_functional_interface(ctx: &mut CompilerContext<'_>, sym: SymId) -> bool {
    find_descriptor_symbol(ctx, sym).is_some()
}

/// Is `ty` a functional interface type (`Types.isFunctionalInterface(Type)`)?
pub(crate) fn is_functional_interface_type(ctx: &mut CompilerContext<'_>, ty: TypeId) -> bool {
    find_descriptor_type(ctx, ty).is_some()
}

/// Find the single abstract method symbol of functional interface `sym`
/// (`Types.findDescriptorSymbol`).
pub(crate) fn find_descriptor_symbol(ctx: &mut CompilerContext<'_>, sym: SymId) -> Option<SymId> {
    find_descriptor_info(ctx, sym).map(|info| info.sym)
}

/// Find the instantiated function descriptor `MethodType` (or `ForAll`) of functional interface
/// type `ty` (`Types.findDescriptorType`), returning the exact `FunctionalIntfError` on failure.
pub(crate) fn find_descriptor_type_result(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
) -> Result<TypeId, FunctionalIntfError> {
    let Some(tsym) = ctx.types[ty].tsym else {
        return Err(FunctionalIntfError::NotInterfaceType(ty));
    };
    let info = find_descriptor_info_result(ctx, tsym)?;
    let site = remove_wildcards(ctx, ty);
    if is_intersection(ctx, site) {
        for comp in intersection_explicit_components(ctx, site) {
            if !check_valid_generic_type_bounds(ctx, comp) {
                return Err(FunctionalIntfError::NoSuitableInst(site));
            }
        }
    } else if !check_valid_generic_type_bounds(ctx, site) {
        return Err(FunctionalIntfError::NoSuitableInst(site));
    }
    let mt = member_type(ctx, site, info.sym);
    if let Some(thrown) = info.merged_thrown {
        Ok(create_method_type_with_thrown(ctx, mt, thrown))
    } else {
        Ok(mt)
    }
}

/// Find the instantiated function descriptor `MethodType` (or `ForAll`) of functional interface
/// type `ty` (`Types.findDescriptorType`).
pub(crate) fn find_descriptor_type(ctx: &mut CompilerContext<'_>, ty: TypeId) -> Option<TypeId> {
    find_descriptor_type_result(ctx, ty).ok()
}

fn check_valid_generic_type_bounds(ctx: &mut CompilerContext<'_>, ty: TypeId) -> bool {
    if ctx.types[ty].tag != TypeTag::Class || !is_parameterized(ctx, ty) {
        return true;
    }
    let Some(tsym) = ctx.types[ty].tsym else {
        return true;
    };
    ctx.complete(tsym);
    let formals = all_params(ctx, ctx.syms[tsym].ty);
    let actuals = all_params(ctx, ty);
    if formals.len() != actuals.len() {
        return false;
    }
    for (&formal, &actual) in formals.iter().zip(actuals.iter()) {
        if ctx.types[actual].tag == TypeTag::Error || contains_undet_var(ctx, actual) {
            continue;
        }
        let bound = subst(ctx, upper_bound(ctx, formal), &formals, &actuals);
        if contains_undet_var(ctx, bound) {
            continue;
        }
        let arg_upper = wild_upper_bound(ctx, actual);
        let mut ignored = false;
        if !is_subtype_unchecked(ctx, arg_upper, bound, &mut ignored) {
            return false;
        }
    }
    true
}

/// Compute non-wildcard parameterization of `site` (JLS §9.9, `Types.removeWildcards`).
pub(crate) fn remove_wildcards(ctx: &mut CompilerContext<'_>, site: TypeId) -> TypeId {
    if is_intersection(ctx, site) {
        let comps = intersection_explicit_components(ctx, site);
        if comps.is_empty() {
            return site;
        }
        let mut new_comps = Vec::with_capacity(comps.len());
        let mut changed = false;
        for c in comps {
            let c1 = remove_wildcards(ctx, c);
            if c1 != c {
                changed = true;
            }
            new_comps.push(c1);
        }
        if !changed {
            return site;
        }
        let rebuilt = make_intersection_type(ctx, new_comps);
        if let Some(old_sym) = ctx.types[site].tsym
            && (ctx.syms[old_sym].flags & flags::INTERFACE) != 0
            && let Some(new_sym) = ctx.types[rebuilt].tsym
        {
            ctx.syms[new_sym].flags |= flags::INTERFACE;
        }
        return rebuilt;
    }
    let actuals = type_args(ctx, site);
    if !actuals
        .iter()
        .any(|&a| ctx.types[a].tag == TypeTag::Wildcard)
    {
        return site;
    }
    let Some(tsym) = ctx.types[site].tsym else {
        return site;
    };
    ctx.complete(tsym);
    let decl_ty = ctx.syms[tsym].ty;
    let formals = type_args(ctx, decl_ty);
    if formals.len() != actuals.len() {
        return site;
    }
    let mut targs = Vec::with_capacity(formals.len());
    for (&formal, &actual) in formals.iter().zip(actuals.iter()) {
        let bound = upper_bound(ctx, formal);
        if let TypeKind::Wildcard { ty: w_ty, kind, .. } = ctx.types[actual].kind {
            if contains_any(ctx, bound, &formals) {
                targs.push(w_ty);
            } else {
                match kind {
                    BoundKind::Unbound => targs.push(bound),
                    BoundKind::Extends => targs.push(glb_pair(ctx, bound, w_ty)),
                    BoundKind::Super => targs.push(w_ty),
                }
            }
        } else {
            targs.push(actual);
        }
    }
    subst(ctx, decl_ty, &formals, &targs)
}

// ============================================================================
// 7. JVM Descriptors, Generic Signatures, Names & Type Codes
// ============================================================================

/// Return the flat name of `sym` (`Symbol.flatName`).
pub(crate) fn flat_name(ctx: &CompilerContext<'_>, sym: SymId) -> NameId {
    match &ctx.syms[sym].detail {
        SymKind::Class(c) => c.flatname,
        SymKind::Package(p) => p.fullname,
        _ => ctx.syms[sym].name,
    }
}

/// Return the qualified name of `sym` (`Symbol.getQualifiedName`).
pub(crate) fn qualified_name(ctx: &CompilerContext<'_>, sym: SymId) -> NameId {
    match &ctx.syms[sym].detail {
        SymKind::Class(c) => c.fullname,
        SymKind::Package(p) => p.fullname,
        _ => ctx.syms[sym].name,
    }
}

/// Return the slash-separated JVM internal binary name of `sym` (e.g. `java/util/Map$Entry`).
pub(crate) fn binary_name(ctx: &CompilerContext<'_>, sym: SymId) -> String {
    let flat = flat_name(ctx, sym);
    ctx.names.as_str(flat).replace('.', "/")
}

/// Return the JVMS §4.3 descriptor string for `ty` (erasing generic information).
pub(crate) fn jvm_descriptor(ctx: &mut CompilerContext<'_>, ty: TypeId) -> String {
    let erased = erasure(ctx, ty);
    let mut out = String::new();
    assemble_descriptor_rec(ctx, erased, &mut out, 0);
    out
}

fn assemble_descriptor_rec(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    out: &mut String,
    depth: usize,
) {
    if depth >= MAX_RECURSION_DEPTH {
        out.push_str("Ljava/lang/Object;");
        return;
    }
    match ctx.types[ty].tag {
        TypeTag::Byte => out.push('B'),
        TypeTag::Short => out.push('S'),
        TypeTag::Char => out.push('C'),
        TypeTag::Int => out.push('I'),
        TypeTag::Long => out.push('J'),
        TypeTag::Float => out.push('F'),
        TypeTag::Double => out.push('D'),
        TypeTag::Boolean => out.push('Z'),
        TypeTag::Void => out.push('V'),
        TypeTag::Class => {
            if is_compound(ctx, ty) {
                let erased = erasure(ctx, ty);
                if erased != ty {
                    assemble_descriptor_rec(ctx, erased, out, depth + 1);
                    return;
                }
                out.push_str("Ljava/lang/Object;");
                return;
            }
            out.push('L');
            if let Some(sym) = ctx.types[ty].tsym {
                out.push_str(&binary_name(ctx, sym));
            } else {
                out.push_str("java/lang/Object");
            }
            out.push(';');
        }
        TypeTag::Array => {
            out.push('[');
            if let Some(elem) = elemtype(ctx, ty) {
                assemble_descriptor_rec(ctx, elem, out, depth + 1);
            } else {
                out.push_str("Ljava/lang/Object;");
            }
        }
        TypeTag::Method => {
            let (args, ret) = match &ctx.types[ty].kind {
                TypeKind::Method(m) => (m.argtypes.clone(), m.restype),
                _ => return,
            };
            out.push('(');
            for arg in args {
                assemble_descriptor_rec(ctx, arg, out, depth + 1);
            }
            out.push(')');
            assemble_descriptor_rec(ctx, ret, out, depth + 1);
        }
        TypeTag::ForAll => {
            if let TypeKind::ForAll { qtype, .. } = ctx.types[ty].kind {
                assemble_descriptor_rec(ctx, qtype, out, depth + 1);
            }
        }
        TypeTag::TypeVar | TypeTag::Wildcard => {
            let erased = erasure(ctx, ty);
            if erased == ty {
                out.push_str("Ljava/lang/Object;");
            } else {
                assemble_descriptor_rec(ctx, erased, out, depth + 1);
            }
        }
        TypeTag::UndetVar => {
            if let TypeKind::UndetVar(ref u) = ctx.types[ty].kind {
                let target = u.inst.unwrap_or(u.qtype);
                let erased = erasure(ctx, target);
                assemble_descriptor_rec(ctx, erased, out, depth + 1);
            }
        }
        TypeTag::UninitializedThis | TypeTag::UninitializedObject => {
            if let TypeKind::Uninitialized { qtype, .. } = ctx.types[ty].kind {
                let erased = erasure(ctx, qtype);
                assemble_descriptor_rec(ctx, erased, out, depth + 1);
            }
        }
        TypeTag::Bot | TypeTag::Error => out.push_str("Ljava/lang/Object;"),
        TypeTag::Package | TypeTag::Module | TypeTag::Deferred | TypeTag::None => {}
    }
}

/// Return whether any type in `tys` is a type variable (`SignatureGenerator.hasTypeVar`).
pub(crate) fn has_type_var(ctx: &CompilerContext<'_>, tys: &[TypeId]) -> bool {
    tys.iter().any(|&t| ctx.types[t].tag == TypeTag::TypeVar)
}

/// Return the JVMS §4.7.9.1 generic signature for a field, parameter, return, or method type,
/// returning `None` when no `Signature` attribute is needed.
pub(crate) fn jvm_signature(ctx: &mut CompilerContext<'_>, ty: TypeId) -> Option<String> {
    let erased = erasure(ctx, ty);
    let needs_sig = !is_same_type(ctx, ty, erased)
        || (is_method_or_forall(ctx, ty) && has_type_var(ctx, &thrown_types(ctx, ty)));
    if !needs_sig {
        return None;
    }
    let mut out = String::new();
    assemble_sig(ctx, ty, &mut out);
    Some(out)
}

/// Return the JVMS §4.7.9.1 `ClassSignature` for a class declaration `sym`, returning `None`
/// when no `Signature` attribute is needed (`ClassWriter.writeClassFile` / `PoolWriter.classSig`).
pub(crate) fn jvm_class_signature(ctx: &mut CompilerContext<'_>, sym: SymId) -> Option<String> {
    ctx.complete(sym);
    let ty = ctx.syms[sym].ty;
    let typarams = type_args(ctx, ty);
    let sup = supertype(ctx, ty);
    let intfs = interfaces(ctx, ty);
    let sig_req = !typarams.is_empty()
        || !all_params(ctx, sup).is_empty()
        || intfs.iter().any(|&i| !all_params(ctx, i).is_empty());
    if !sig_req {
        return None;
    }
    let mut out = String::new();
    if !typarams.is_empty() {
        assemble_params_sig(ctx, &typarams, &mut out);
    }
    if sup == ctx.symtab.no_type {
        out.push_str("Ljava/lang/Object;");
    } else {
        assemble_sig(ctx, sup, &mut out);
    }
    for intf in intfs {
        assemble_sig(ctx, intf, &mut out);
    }
    Some(out)
}

/// Return the JVMS §4.7.9.1 `Signature` attribute string for any class, field, or method symbol.
pub(crate) fn jvm_symbol_signature(ctx: &mut CompilerContext<'_>, sym: SymId) -> Option<String> {
    if matches!(ctx.syms[sym].detail, SymKind::Class(_)) {
        jvm_class_signature(ctx, sym)
    } else {
        let ty = ctx.syms[sym].ty;
        jvm_signature(ctx, ty)
    }
}

/// Assemble the JVMS §4.7.9.1 generic signature for `ty` (`Types.SignatureGenerator.assembleSig`).
pub(crate) fn assemble_sig(ctx: &mut CompilerContext<'_>, ty: TypeId, out: &mut String) {
    assemble_sig_rec(ctx, ty, out, 0);
}

#[expect(
    clippy::too_many_lines,
    reason = "1:1 port of javac SignatureGenerator.assembleSig across all TypeTag variants"
)]
fn assemble_sig_rec(ctx: &mut CompilerContext<'_>, ty: TypeId, out: &mut String, depth: usize) {
    if depth >= MAX_RECURSION_DEPTH {
        out.push_str("Ljava/lang/Object;");
        return;
    }
    match ctx.types[ty].tag {
        TypeTag::Byte => out.push('B'),
        TypeTag::Short => out.push('S'),
        TypeTag::Char => out.push('C'),
        TypeTag::Int => out.push('I'),
        TypeTag::Long => out.push('J'),
        TypeTag::Float => out.push('F'),
        TypeTag::Double => out.push('D'),
        TypeTag::Boolean => out.push('Z'),
        TypeTag::Void => out.push('V'),
        TypeTag::Class => {
            if is_compound(ctx, ty) {
                let erased = erasure(ctx, ty);
                if erased == ty {
                    out.push_str("Ljava/lang/Object;");
                } else {
                    assemble_sig_rec(ctx, erased, out, depth + 1);
                }
                return;
            }
            out.push('L');
            assemble_class_sig_rec(ctx, ty, out, depth + 1);
            out.push(';');
        }
        TypeTag::Array => {
            out.push('[');
            if let Some(elem) = elemtype(ctx, ty) {
                assemble_sig_rec(ctx, elem, out, depth + 1);
            } else {
                out.push_str("Ljava/lang/Object;");
            }
        }
        TypeTag::Method => {
            let (args, ret, thrown) = match &ctx.types[ty].kind {
                TypeKind::Method(m) => (m.argtypes.clone(), m.restype, m.thrown.clone()),
                _ => return,
            };
            out.push('(');
            for arg in args {
                assemble_sig_rec(ctx, arg, out, depth + 1);
            }
            out.push(')');
            assemble_sig_rec(ctx, ret, out, depth + 1);
            if has_type_var(ctx, &thrown) {
                for th in thrown {
                    out.push('^');
                    assemble_sig_rec(ctx, th, out, depth + 1);
                }
            }
        }
        TypeTag::Wildcard => {
            if let TypeKind::Wildcard { ty: w_ty, kind, .. } = ctx.types[ty].kind {
                match kind {
                    BoundKind::Super => {
                        out.push('-');
                        assemble_sig_rec(ctx, w_ty, out, depth + 1);
                    }
                    BoundKind::Extends => {
                        out.push('+');
                        assemble_sig_rec(ctx, w_ty, out, depth + 1);
                    }
                    BoundKind::Unbound => out.push('*'),
                }
            }
        }
        TypeTag::TypeVar => {
            if is_captured(ctx, ty) {
                let ub = upper_bound(ctx, ty);
                assemble_sig_rec(ctx, ub, out, depth + 1);
                return;
            }
            out.push('T');
            if let Some(sym) = ctx.types[ty].tsym {
                out.push_str(ctx.names.as_str(ctx.syms[sym].name));
            }
            out.push(';');
        }
        TypeTag::ForAll => {
            if let TypeKind::ForAll { tvars, qtype } = &ctx.types[ty].kind {
                let tvars = tvars.clone();
                let qtype = *qtype;
                assemble_params_sig_rec(ctx, &tvars, out, depth + 1);
                assemble_sig_rec(ctx, qtype, out, depth + 1);
            }
        }
        TypeTag::UninitializedThis | TypeTag::UninitializedObject => {
            if let TypeKind::Uninitialized { qtype, .. } = ctx.types[ty].kind {
                let erased = erasure(ctx, qtype);
                assemble_sig_rec(ctx, erased, out, depth + 1);
            }
        }
        TypeTag::UndetVar => {
            if let TypeKind::UndetVar(ref u) = ctx.types[ty].kind {
                let target = u.inst.unwrap_or(u.qtype);
                assemble_sig_rec(ctx, target, out, depth + 1);
            }
        }
        TypeTag::Bot | TypeTag::Error => out.push_str("Ljava/lang/Object;"),
        TypeTag::Package | TypeTag::Module | TypeTag::Deferred | TypeTag::None => {}
    }
}

/// Assemble the class portion of a generic signature (`SignatureGenerator.assembleClassSig`).
pub(crate) fn assemble_class_sig(ctx: &mut CompilerContext<'_>, ty: TypeId, out: &mut String) {
    assemble_class_sig_rec(ctx, ty, out, 0);
}

fn assemble_class_sig_rec(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    out: &mut String,
    depth: usize,
) {
    let Some(c) = ctx.types[ty].tsym else {
        out.push_str("java/lang/Object");
        return;
    };
    let outer = enclosing_type(ctx, ty);
    if has_all_params(ctx, outer) && depth < MAX_RECURSION_DEPTH {
        let owner_is_mth = ctx.syms[c]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Mth);
        let raw_outer = owner_is_mth || ctx.syms[c].name == ctx.names.empty;
        let outer_to_emit = if raw_outer {
            erasure(ctx, outer)
        } else {
            outer
        };
        assemble_class_sig_rec(ctx, outer_to_emit, out, depth + 1);
        out.push(if raw_outer { '$' } else { '.' });
        if raw_outer {
            let c_flat = ctx.names.as_str(flat_name(ctx, c));
            let suffix = ctx.syms[c]
                .owner
                .and_then(|o| encl_class(ctx, o))
                .map(|ec| ctx.names.as_str(flat_name(ctx, ec)))
                .and_then(|prefix| c_flat.strip_prefix(prefix))
                .and_then(|rest| rest.strip_prefix('$'))
                .unwrap_or(ctx.names.as_str(ctx.syms[c].name));
            out.push_str(suffix);
        } else {
            out.push_str(ctx.names.as_str(ctx.syms[c].name));
        }
    } else {
        out.push_str(&binary_name(ctx, c));
    }
    let targs = type_args(ctx, ty);
    if !targs.is_empty() {
        out.push('<');
        for arg in targs {
            assemble_sig_rec(ctx, arg, out, depth + 1);
        }
        out.push('>');
    }
}

/// Assemble formal type parameter declarations (`SignatureGenerator.assembleParamsSig`).
pub(crate) fn assemble_params_sig(
    ctx: &mut CompilerContext<'_>,
    typarams: &[TypeId],
    out: &mut String,
) {
    assemble_params_sig_rec(ctx, typarams, out, 0);
}

fn assemble_params_sig_rec(
    ctx: &mut CompilerContext<'_>,
    typarams: &[TypeId],
    out: &mut String,
    depth: usize,
) {
    out.push('<');
    for &tvar in typarams {
        if let Some(sym) = ctx.types[tvar].tsym {
            out.push_str(ctx.names.as_str(ctx.syms[sym].name));
        }
        let bounds = get_bounds(ctx, tvar);
        if bounds.is_empty() {
            out.push_str(":Ljava/lang/Object;");
        } else {
            if ty_is_interface_complete(ctx, bounds[0]) {
                out.push(':');
            }
            for b in bounds {
                out.push(':');
                assemble_sig_rec(ctx, b, out, depth + 1);
            }
        }
    }
    out.push('>');
}

/// Return the JVM type code matching `Code.typecode` (`INT_CODE`, `LONG_CODE`, `FLOAT_CODE`,
/// `DOUBLE_CODE`, `OBJECT_CODE`, `BYTE_CODE`, `CHAR_CODE`, `SHORT_CODE`, `VOID_CODE`).
pub(crate) fn type_code(ctx: &CompilerContext<'_>, ty: TypeId) -> u8 {
    match ctx.types[ty].tag {
        TypeTag::Byte | TypeTag::Boolean => BYTE_CODE,
        TypeTag::Short => SHORT_CODE,
        TypeTag::Char => CHAR_CODE,
        TypeTag::Int => INT_CODE,
        TypeTag::Long => LONG_CODE,
        TypeTag::Float => FLOAT_CODE,
        TypeTag::Double => DOUBLE_CODE,
        TypeTag::Void | TypeTag::Package | TypeTag::Module | TypeTag::Deferred | TypeTag::None => {
            VOID_CODE
        }
        TypeTag::Class
        | TypeTag::Array
        | TypeTag::Method
        | TypeTag::Bot
        | TypeTag::TypeVar
        | TypeTag::Wildcard
        | TypeTag::ForAll
        | TypeTag::UndetVar
        | TypeTag::UninitializedThis
        | TypeTag::UninitializedObject
        | TypeTag::Error => OBJECT_CODE,
    }
}

/// Collapse sub-int type codes (`BYTE_CODE`, `SHORT_CODE`, `CHAR_CODE`) to `INT_CODE`
/// (`Code.truncate`).
pub(crate) fn truncate_type_code(tc: u8) -> u8 {
    match tc {
        BYTE_CODE | SHORT_CODE | CHAR_CODE => INT_CODE,
        _ => tc,
    }
}

/// JVM stack slot width for a type code (`Code.width`).
pub(crate) fn type_code_width(tc: u8) -> u16 {
    match tc {
        LONG_CODE | DOUBLE_CODE => 2,
        VOID_CODE => 0,
        _ => 1,
    }
}
