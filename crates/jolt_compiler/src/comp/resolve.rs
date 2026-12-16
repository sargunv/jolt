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
//! Rust port of OpenJDK javac 25.0.3 `comp/Resolve.java`.
//!
//! Implements lexical & member name lookup (`find_ident`, `find_ident_in_package`,
//! `find_ident_in_type`, `find_type`, `find_global_type`, `find_var`, `find_field`,
//! `find_member_type`, `load_class`), access control (`is_accessible`, including
//! JEP 181 nestmates and module exports), 3-phase overload resolution (`Basic` ->
//! `Box` -> `Vararity`) with JLS §15.12.2.5 specificity (including functional
//! argument specificity and varargs tie-breaking), diamond constructor inference
//! (`find_diamond`), method reference resolution (`resolve_method_reference`), and
//! javac diagnostic reporting.

#![expect(
    dead_code,
    reason = "complete 1:1 javac Resolve.java resolution engine and cross-module contracts"
)]

use crate::code::{
    Completer, Kind, KindSelector, ResolveErrorData, ScopeId, ScopeKind, SymData, SymId, SymKind,
    TypeId, TypeKind, TypeTag, flags, types,
};
use crate::comp::attr;
use crate::comp::deferred_attr::{self, DeferredAttrContext, DeferredAttrMode};
use crate::comp::env::EnvId;
use crate::comp::infer::{self, InferenceContext};
use crate::context::CompilerContext;
use crate::tree::{
    LambdaParamKind, OverloadKind, RefMode, ReferenceKind, TreeId, TreeKind, tree_info,
};
use crate::util::{NameId, Pos};

/// 3-phase method resolution order (JLS §15.12.2, `Resolve.MethodResolutionPhase`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MethodResolutionPhase {
    /// Phase 1: strict invocation (no boxing/unboxing, no varargs).
    Basic,
    /// Phase 2: loose invocation (boxing/unboxing allowed, no varargs).
    Box,
    /// Phase 3: variable arity invocation (boxing/unboxing + varargs).
    Vararity,
}

impl MethodResolutionPhase {
    pub(crate) fn is_boxing_required(self) -> bool {
        matches!(self, Self::Box | Self::Vararity)
    }

    pub(crate) fn is_varargs_required(self) -> bool {
        self == Self::Vararity
    }
}

/// Rich result of resolving a method or constructor invocation.
#[derive(Debug, Clone)]
pub(crate) struct MethodResolutionResult {
    pub(crate) sym: SymId,
    pub(crate) mtype: TypeId,
    pub(crate) phase: MethodResolutionPhase,
    pub(crate) varargs_element: Option<TypeId>,
    pub(crate) inf_ctx: InferenceContext,
    pub(crate) site: TypeId,
}

/// Rich result of resolving a method/constructor reference (`expr::name` / `Type::new`).
#[derive(Debug, Clone)]
pub(crate) struct MethodRefResolution {
    pub(crate) sym: SymId,
    pub(crate) mtype: TypeId,
    pub(crate) ref_kind: ReferenceKind,
    pub(crate) overload_kind: OverloadKind,
    pub(crate) varargs_element: Option<TypeId>,
}

// ============================================================================
// Resolution Error Sentinel Construction
// ============================================================================

fn make_resolve_error(
    ctx: &mut CompilerContext<'_>,
    kind: Kind,
    sym: Option<SymId>,
    candidates: Vec<SymId>,
    message: impl Into<String>,
) -> SymId {
    ctx.syms.alloc(SymData {
        kind,
        flags: 0,
        name: ctx.names.error,
        owner: Some(ctx.symtab.no_symbol),
        ty: ctx.symtab.err_type,
        erasure_field: None,
        completer: Completer::None,
        metadata: Default::default(),
        detail: SymKind::ResolveError(ResolveErrorData {
            sym,
            candidates,
            message: message.into(),
        }),
    })
}

fn absent_var(ctx: &mut CompilerContext<'_>) -> SymId {
    make_resolve_error(
        ctx,
        Kind::AbsentVar,
        None,
        Vec::new(),
        "cannot find variable",
    )
}

fn absent_type(ctx: &mut CompilerContext<'_>) -> SymId {
    make_resolve_error(ctx, Kind::AbsentTyp, None, Vec::new(), "cannot find type")
}

fn absent_method(ctx: &mut CompilerContext<'_>) -> SymId {
    make_resolve_error(ctx, Kind::AbsentMth, None, Vec::new(), "cannot find method")
}

fn static_error(ctx: &mut CompilerContext<'_>, sym: SymId) -> SymId {
    make_resolve_error(
        ctx,
        Kind::StaticErr,
        Some(sym),
        Vec::new(),
        "non-static symbol cannot be referenced from a static context",
    )
}

fn access_error(ctx: &mut CompilerContext<'_>, sym: SymId) -> SymId {
    make_resolve_error(
        ctx,
        Kind::Hidden,
        Some(sym),
        Vec::new(),
        "symbol has private or inaccessible access",
    )
}

fn ambiguous_error(ctx: &mut CompilerContext<'_>, s1: SymId, s2: SymId) -> SymId {
    make_resolve_error(
        ctx,
        Kind::Ambiguous,
        Some(s1),
        vec![s1, s2],
        "reference is ambiguous",
    )
}

fn wrong_method_error(ctx: &mut CompilerContext<'_>, sym: SymId, msg: impl Into<String>) -> SymId {
    make_resolve_error(ctx, Kind::WrongMth, Some(sym), vec![sym], msg)
}

fn wrong_methods_error(ctx: &mut CompilerContext<'_>, candidates: Vec<SymId>) -> SymId {
    let first = candidates.first().copied();
    make_resolve_error(
        ctx,
        Kind::WrongMths,
        first,
        candidates,
        "no suitable method found",
    )
}

fn is_valid_sym(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
    let k = ctx.syms[sym].kind;
    k != Kind::Nil && k != Kind::Err && !k.is_resolution_error()
}

fn is_error_or_absent(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
    !is_valid_sym(ctx, sym)
}

/// Combine two resolution results, picking the one with better (smaller) `Kind` precedence.
fn pick_better(ctx: &CompilerContext<'_>, a: SymId, b: SymId) -> SymId {
    let ka = ctx.syms[a].kind;
    let kb = ctx.syms[b].kind;
    if ka == Kind::Nil {
        return b;
    }
    if kb == Kind::Nil {
        return a;
    }
    if ka <= kb { a } else { b }
}

/// Combine resolution errors across phases (`BASIC` -> `BOX` -> `VARARITY`): prefer a later
/// phase's `WrongMth`/`WrongMths` diagnostic over an earlier phase's (except when any candidate
/// only failed with `"method is not varargs"`), matching javac `Resolve.lookupMethod`.
fn pick_phase_error(ctx: &CompilerContext<'_>, prev: SymId, next: SymId) -> SymId {
    let kn = ctx.syms[next].kind;
    if matches!(kn, Kind::WrongMth | Kind::WrongMths) {
        let has_not_varargs = match &ctx.syms[next].detail {
            SymKind::ResolveError(d) => {
                d.message == "method is not varargs"
                    || d.candidates.iter().any(|&c| match &ctx.syms[c].detail {
                        SymKind::ResolveError(cd) => cd.message == "method is not varargs",
                        _ => false,
                    })
            }
            _ => false,
        };
        if !has_not_varargs && matches!(ctx.syms[prev].kind, Kind::WrongMth | Kind::WrongMths) {
            return next;
        }
    }
    pick_better(ctx, prev, next)
}

// ============================================================================
// Enclosing Class / Package / Module Helpers
// ============================================================================

pub(crate) fn encl_class_sym(ctx: &CompilerContext<'_>, env: EnvId) -> Option<SymId> {
    let cdef = ctx.envs[env].encl_class;
    match ctx.trees[cdef].kind {
        TreeKind::ClassDecl { sym, .. } => sym,
        _ => None,
    }
}

pub(crate) fn outermost_class(ctx: &CompilerContext<'_>, mut sym: SymId) -> SymId {
    let mut last_class = sym;
    for _ in 0..64 {
        if matches!(ctx.syms[sym].detail, SymKind::Class(_)) {
            last_class = sym;
        }
        let Some(owner) = ctx.syms[sym].owner else {
            break;
        };
        if matches!(ctx.syms[owner].kind, Kind::Pck | Kind::Mdl | Kind::Nil) {
            break;
        }
        sym = owner;
    }
    last_class
}

pub(crate) fn packge_of(ctx: &CompilerContext<'_>, mut sym: SymId) -> Option<SymId> {
    for _ in 0..64 {
        if ctx.syms[sym].kind == Kind::Pck {
            return Some(sym);
        }
        sym = ctx.syms[sym].owner?;
    }
    None
}

fn module_of_pkg(ctx: &CompilerContext<'_>, pkg: SymId) -> Option<SymId> {
    match &ctx.syms[pkg].detail {
        SymKind::Package(p) => p.modle,
        _ => None,
    }
}

fn class_members_scope(ctx: &mut CompilerContext<'_>, csym: SymId) -> Option<ScopeId> {
    ctx.complete(csym);
    match &ctx.syms[csym].detail {
        SymKind::Class(c) => c.members_field,
        _ => None,
    }
}

fn package_members_scope(ctx: &mut CompilerContext<'_>, psym: SymId) -> Option<ScopeId> {
    ctx.complete(psym);
    match &ctx.syms[psym].detail {
        SymKind::Package(p) => p.members_field,
        _ => None,
    }
}

pub(crate) fn format_sym_name(ctx: &CompilerContext<'_>, sym: SymId) -> String {
    ctx.names.as_str(ctx.syms[sym].name).to_owned()
}

pub(crate) fn format_qualified_sym_name(ctx: &CompilerContext<'_>, sym: SymId) -> String {
    match ctx.syms[sym].kind {
        Kind::Typ => {
            if matches!(ctx.syms[sym].detail, SymKind::TypeVariable) {
                format_sym_name(ctx, sym)
            } else if ctx.syms[sym].name == ctx.names.empty {
                format_anonymous_class_name(ctx, sym, &mut Vec::new())
            } else if is_local_or_in_local(ctx, sym) {
                let mut parts = Vec::new();
                let mut cur = sym;
                for _ in 0..64 {
                    if ctx.syms[cur].kind != Kind::Typ {
                        break;
                    }
                    parts.push(format_sym_name(ctx, cur));
                    match ctx.syms[cur].owner {
                        Some(o) if ctx.syms[o].kind == Kind::Typ => cur = o,
                        _ => break,
                    }
                }
                parts.reverse();
                parts.join(".")
            } else {
                ctx.names.as_str(types::qualified_name(ctx, sym)).to_owned()
            }
        }
        Kind::Pck => match &ctx.syms[sym].detail {
            SymKind::Package(p) => ctx.names.as_str(p.fullname).to_owned(),
            _ => format_sym_name(ctx, sym),
        },
        _ => format_sym_name(ctx, sym),
    }
}

fn is_local_or_in_local(ctx: &CompilerContext<'_>, mut sym: SymId) -> bool {
    for _ in 0..64 {
        let Some(owner) = ctx.syms[sym].owner else {
            return false;
        };
        if matches!(ctx.syms[owner].kind, Kind::Mth | Kind::Var) {
            return true;
        }
        if matches!(ctx.syms[owner].kind, Kind::Pck | Kind::Mdl) {
            return false;
        }
        sym = owner;
    }
    false
}

fn format_anonymous_class_name(
    ctx: &CompilerContext<'_>,
    sym: SymId,
    captures: &mut Vec<TypeId>,
) -> String {
    let cty = ctx.syms[sym].ty;
    if let TypeKind::Class(ref c) = ctx.types[cty].kind {
        let base_ty = c
            .interfaces_field
            .as_ref()
            .and_then(|v| v.first().copied())
            .or(c.supertype_field);
        if let Some(bt) = base_ty
            && ctx.types[bt].tag == TypeTag::Class
        {
            return format!(
                "compiler.misc.anonymous.class: {}",
                format_type_name_cap(ctx, bt, None, captures)
            );
        }
    }
    if let SymKind::Class(ref c) = ctx.syms[sym].detail {
        return format!(
            "compiler.misc.anonymous.class: {}",
            ctx.names.as_str(c.flatname)
        );
    }
    "compiler.misc.anonymous.class: java.lang.Object".to_owned()
}

pub(crate) fn format_method_sig(ctx: &CompilerContext<'_>, sym: SymId) -> String {
    format_method_sig_with_tvars(ctx, sym, false)
}

pub(crate) fn format_method_sig_with_tvars(
    ctx: &CompilerContext<'_>,
    sym: SymId,
    include_tvars: bool,
) -> String {
    let mut captures = Vec::new();
    format_method_sig_with_type(ctx, sym, ctx.syms[sym].ty, include_tvars, &mut captures)
}

fn format_method_sig_with_type(
    ctx: &CompilerContext<'_>,
    sym: SymId,
    mtype: TypeId,
    include_tvars: bool,
    captures: &mut Vec<TypeId>,
) -> String {
    let tvar_prefix = if include_tvars
        && let TypeKind::ForAll { ref tvars, .. } = ctx.types[mtype].kind
        && !tvars.is_empty()
    {
        let ts: Vec<String> = tvars
            .iter()
            .map(|&t| format_type_name_cap(ctx, t, None, captures))
            .collect();
        format!("<{}>", ts.join(","))
    } else {
        String::new()
    };
    let name = if ctx.syms[sym].is_constructor(ctx.names.init) {
        ctx.syms[sym].owner.map_or_else(
            || "<init>".to_owned(),
            |o| {
                if include_tvars {
                    format_qualified_sym_name(ctx, o)
                } else {
                    format_sym_name(ctx, o)
                }
            },
        )
    } else {
        format_sym_name(ctx, sym)
    };
    let params = types::param_types(ctx, mtype);
    let is_varargs = (ctx.syms[sym].flags & flags::VARARGS) != 0;
    let last_idx = params.len().saturating_sub(1);
    let pstr: Vec<String> = params
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            if is_varargs
                && i == last_idx
                && let TypeKind::Array { elemtype } = ctx.types[p].kind
            {
                return format!("{}...", format_type_name_cap(ctx, elemtype, None, captures));
            }
            format_type_name_cap(ctx, p, None, captures)
        })
        .collect();
    format!("{tvar_prefix}{name}({})", pstr.join(","))
}

pub(crate) fn format_owner_for_diag(ctx: &CompilerContext<'_>, owner: SymId) -> String {
    if ctx.syms[owner].kind == Kind::Typ
        && ctx.syms[owner].name == ctx.names.empty
        && let SymKind::Class(ref c) = ctx.syms[owner].detail
    {
        return format!(
            "compiler.misc.anonymous.class: {}",
            ctx.names.as_str(c.flatname)
        );
    }
    format_qualified_sym_name(ctx, owner)
}

pub(crate) fn format_access_modifier(flags: u64) -> &'static str {
    match flags & flags::ACCESS_FLAGS {
        flags::PRIVATE => "private",
        flags::PROTECTED => "protected",
        flags::PUBLIC => "public",
        _ => "compiler.misc.not.def.public.cant.access",
    }
}

pub(crate) fn format_inconvertible_fragment(
    ctx: &CompilerContext<'_>,
    found: TypeId,
    req: TypeId,
) -> String {
    let mut captures = Vec::new();
    let f_str = format_type_name_cap(ctx, found, None, &mut captures);
    let r_str = format_type_name_cap(ctx, req, None, &mut captures);
    if ctx.types[found].tag.is_numeric() && ctx.types[req].tag.is_numeric() {
        format!("(compiler.misc.possible.loss.of.precision: {f_str}, {r_str})")
    } else {
        format!("(compiler.misc.inconvertible.types: {f_str}, {r_str})")
    }
}

/// Format a `FunctionalIntfError` as its exact OpenJDK diagnostic fragment
/// (`Types.findDescriptorInternal`, `Types.java:737-788`).
pub(crate) fn format_functional_intf_error(
    ctx: &CompilerContext<'_>,
    err: &types::FunctionalIntfError,
) -> String {
    let sym_name = |sym: SymId| -> String {
        if (ctx.syms[sym].flags & flags::COMPOUND) != 0 {
            format_type_name(ctx, ctx.syms[sym].ty)
        } else {
            format_qualified_sym_name(ctx, sym)
        }
    };
    match *err {
        types::FunctionalIntfError::NotInterface(origin) => {
            format!(
                "(compiler.misc.not.a.functional.intf: {})",
                sym_name(origin)
            )
        }
        types::FunctionalIntfError::NotInterfaceType(ty) => {
            format!(
                "(compiler.misc.not.a.functional.intf: {})",
                format_type_name(ctx, ty)
            )
        }
        types::FunctionalIntfError::NoAbstracts(origin) => {
            let name = sym_name(origin);
            let kind = kind_name_key(ctx, origin);
            format!(
                "(compiler.misc.not.a.functional.intf.1: {name}, (compiler.misc.no.abstracts: {kind}, {name}))"
            )
        }
        types::FunctionalIntfError::IncompatibleAbstracts(origin) => {
            let name = sym_name(origin);
            let kind = kind_name_key(ctx, origin);
            format!(
                "(compiler.misc.not.a.functional.intf.1: {name}, (compiler.misc.incompatible.abstracts: {kind}, {name}))"
            )
        }
        types::FunctionalIntfError::IncompatibleDescs(origin) => {
            let name = sym_name(origin);
            let kind = kind_name_key(ctx, origin);
            format!("(compiler.misc.incompatible.descs.in.functional.intf: {kind}, {name})")
        }
        types::FunctionalIntfError::NoSuitableInst(site) => {
            format!(
                "(compiler.misc.no.suitable.functional.intf.inst: {})",
                format_type_name(ctx, site)
            )
        }
    }
}

/// Exact 1:1 port of `Kinds.kindName(Symbol)`.
pub(crate) fn kind_name_key(ctx: &CompilerContext<'_>, sym: SymId) -> &'static str {
    let s = &ctx.syms[sym];
    match s.kind {
        Kind::Pck => "kindname.package",
        Kind::Mdl => "kindname.module",
        Kind::Typ => {
            if matches!(s.detail, SymKind::TypeVariable) {
                "kindname.type.variable"
            } else if (s.flags & flags::ENUM) != 0 {
                "kindname.enum"
            } else if (s.flags & flags::RECORD) != 0 {
                "kindname.record"
            } else if (s.flags & flags::ANNOTATION) != 0 {
                "kindname.class"
            } else if (s.flags & flags::INTERFACE) != 0 {
                "kindname.interface"
            } else {
                "kindname.class"
            }
        }
        Kind::Var => {
            if (s.flags & flags::RECORD) != 0
                && s.owner.is_some_and(|o| ctx.syms[o].kind == Kind::Typ)
            {
                "kindname.record.component"
            } else {
                "kindname.variable"
            }
        }
        Kind::Mth => {
            if (s.flags & flags::BLOCK) != 0 {
                if (s.flags & flags::STATIC) != 0 {
                    "kindname.static.init"
                } else {
                    "kindname.instance.init"
                }
            } else if s.name == ctx.names.init {
                "kindname.constructor"
            } else {
                "kindname.method"
            }
        }
        _ => "kindname.class",
    }
}

/// Exact 1:1 port of `Kinds.typeKindName(Type)`.
pub(crate) fn type_kind_name_key(ctx: &CompilerContext<'_>, ty: TypeId) -> &'static str {
    match ctx.types[ty].tag {
        TypeTag::TypeVar => "kindname.type.variable.bound",
        TypeTag::Package => "kindname.package",
        TypeTag::Class => {
            if types::is_intersection(ctx, ty) {
                "kindname.type.variable.bound"
            } else if let Some(tsym) = ctx.types[ty].tsym {
                let f = ctx.syms[tsym].flags;
                if (f & flags::ANNOTATION) != 0 {
                    "kindname.annotation"
                } else if (f & flags::INTERFACE) != 0 {
                    "kindname.interface"
                } else {
                    "kindname.class"
                }
            } else {
                "kindname.class"
            }
        }
        _ => "kindname.class",
    }
}

pub(crate) fn format_type_name(ctx: &CompilerContext<'_>, ty: TypeId) -> String {
    let mut captures = Vec::new();
    format_type_name_cap(ctx, ty, None, &mut captures)
}

fn format_type_name_cap(
    ctx: &CompilerContext<'_>,
    ty: TypeId,
    diag_pos: Option<Pos>,
    captures: &mut Vec<TypeId>,
) -> String {
    match &ctx.types[ty].kind {
        TypeKind::Primitive => format!("{:?}", ctx.types[ty].tag).to_lowercase(),
        TypeKind::Void => "void".to_owned(),
        TypeKind::Bottom => "compiler.misc.type.null".to_owned(),
        TypeKind::Array { elemtype } => {
            format!(
                "{}[]",
                format_type_name_cap(ctx, *elemtype, diag_pos, captures)
            )
        }
        TypeKind::Class(c) => {
            if types::is_compound(ctx, ty) || types::is_intersection(ctx, ty) {
                let mut parts = Vec::new();
                if let Some(st) = c.supertype_field
                    && ctx.types[st].tag == TypeTag::Class
                {
                    parts.push(format_type_name_cap(ctx, st, diag_pos, captures));
                }
                if let Some(ref ifaces) = c.interfaces_field {
                    for &iface in ifaces {
                        parts.push(format_type_name_cap(ctx, iface, diag_pos, captures));
                    }
                }
                if !parts.is_empty() {
                    return parts.join("&");
                }
            }
            if let Some(tsym) = ctx.types[ty].tsym {
                if ctx.syms[tsym].name == ctx.names.empty {
                    return format_anonymous_class_name(ctx, tsym, captures);
                }
                let owner_is_type = ctx.syms[tsym]
                    .owner
                    .is_some_and(|o| ctx.syms[o].kind == Kind::Typ);
                let base = if owner_is_type && ctx.types[c.outer_field].tag == TypeTag::Class {
                    format!(
                        "{}.{}",
                        format_type_name_cap(ctx, c.outer_field, diag_pos, captures),
                        format_sym_name(ctx, tsym)
                    )
                } else {
                    format_qualified_sym_name(ctx, tsym)
                };
                if c.typarams_field.is_empty() {
                    base
                } else {
                    let args: Vec<String> = c
                        .typarams_field
                        .iter()
                        .map(|&a| format_type_name_cap(ctx, a, diag_pos, captures))
                        .collect();
                    format!("{base}<{}>", args.join(","))
                }
            } else {
                "<class>".to_owned()
            }
        }
        TypeKind::TypeVar { .. } => ctx.types[ty]
            .tsym
            .map_or_else(|| "T".to_owned(), |s| format_sym_name(ctx, s)),
        TypeKind::Captured { wildcard, .. } => {
            let idx = match captures.iter().position(|&t| t == ty) {
                Some(i) => i + 1,
                None => {
                    captures.push(ty);
                    captures.len()
                }
            };
            format!(
                "compiler.misc.type.captureof: {idx}, {}",
                format_type_name_cap(ctx, *wildcard, diag_pos, captures)
            )
        }
        TypeKind::Wildcard {
            ty: inner, kind, ..
        } => match kind {
            crate::code::BoundKind::Unbound => "?".to_owned(),
            crate::code::BoundKind::Extends => {
                format!(
                    "? extends {}",
                    format_type_name_cap(ctx, *inner, diag_pos, captures)
                )
            }
            crate::code::BoundKind::Super => {
                format!(
                    "? super {}",
                    format_type_name_cap(ctx, *inner, diag_pos, captures)
                )
            }
        },
        TypeKind::Deferred { tree, .. } => {
            let inner = tree_info::skip_parens(&ctx.trees, *tree);
            if matches!(
                ctx.trees[inner].kind,
                TreeKind::Lambda { .. } | TreeKind::MemberReference { .. }
            ) && let Some(dpos) = diag_pos
                && let Some(src_idx) = ctx.log.current_source
                && let Some(src) = ctx.log.sources.get(src_idx)
            {
                let exp_pos = ctx.trees[*tree].pos;
                let (dline, _, _, _) = src.lines.location(&src.text, dpos);
                let (eline, ecol, _, _) = src.lines.location(&src.text, exp_pos);
                return if eline == dline {
                    format!("@{ecol}")
                } else {
                    format!("@{eline}:{ecol}")
                };
            }
            if let Some(real_ty) = ctx.trees[*tree].ty
                && ctx.types[real_ty].tag != TypeTag::Deferred
            {
                format_type_name_cap(ctx, real_ty, diag_pos, captures)
            } else {
                "<type>".to_owned()
            }
        }
        _ => "<type>".to_owned(),
    }
}

// ============================================================================
// Access Control (`Resolve.isAccessible`, JLS §6.6 + JEP 181 Nestmates + JPMS)
// ============================================================================

/// Check whether `sym` (accessed through qualifier type `site`) is accessible from `env`
/// (`Resolve.isAccessible`).
pub(crate) fn is_accessible(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    sym: SymId,
) -> bool {
    if !is_valid_sym(ctx, sym) {
        return true;
    }
    ctx.complete(sym);

    // Local variables, parameters, type variables, packages, modules are always accessible once in scope
    if matches!(
        ctx.syms[sym].kind,
        Kind::Pck | Kind::Mdl | Kind::Nil | Kind::Err
    ) {
        return true;
    }
    if matches!(ctx.syms[sym].detail, SymKind::TypeVariable) {
        return true;
    }

    let Some(owner) = ctx.syms[sym].owner else {
        return true;
    };

    // Local variable or parameter owned by a method
    if ctx.syms[owner].kind == Kind::Mth {
        return true;
    }

    let Some(cur_class) = encl_class_sym(ctx, env) else {
        return true;
    };

    let f = ctx.syms[sym].flags;
    let access = f & flags::ACCESS_FLAGS;

    // Package-owned top-level class: public or same package (+ module export check)
    if ctx.syms[owner].kind == Kind::Pck {
        if access == flags::PUBLIC {
            return is_package_accessible(ctx, env, owner);
        }
        return env_package(ctx, env, cur_class) == Some(owner);
    }

    // Class member (field, method, constructor, nested class)
    if !matches!(ctx.syms[owner].detail, SymKind::Class(_)) {
        return true;
    }

    // Built-in synthetic classes (Array, etc.) are always accessible
    if owner == ctx.symtab.array_class || owner == ctx.symtab.predef_class {
        return true;
    }

    // Check qualifier type `site` accessibility (`Resolve.isAccessible`, JLS §6.6.1):
    // accessing even a `public` member (e.g. `Object.hashCode()` or `Inner.value`) through an
    // inaccessible qualifier type `Api.Inner` is illegal!
    if site != ctx.symtab.no_type
        && ctx.types[site].tag == TypeTag::Class
        && let Some(site_sym) = ctx.types[site].tsym
        && !is_type_accessible(ctx, env, site_sym)
    {
        return false;
    }

    // Check enclosing owner type accessibility first (unless we are inside owner or subclass)
    if !is_type_accessible(ctx, env, owner) {
        // Still allow if `site` is a subclass of `owner` that IS accessible (JLS §6.6.1)
        let site_ok = ctx.types[site]
            .tsym
            .is_some_and(|s| s != owner && is_type_accessible(ctx, env, s));
        if !site_ok {
            return false;
        }
    }

    match access {
        flags::PUBLIC => true,
        flags::PRIVATE => {
            // Same top-level class (nestmates per JLS §6.6.1 / JEP 181),
            // and private members are not inherited by subclasses or type variables (JLS §4.4, §8.2).
            outermost_class(ctx, cur_class) == outermost_class(ctx, owner)
                && (site == ctx.symtab.no_type
                    || (ctx.types[site].tag != TypeTag::TypeVar
                        && ctx.types[site].tsym == Some(owner)))
        }
        flags::PROTECTED => {
            // Same package?
            if env_package(ctx, env, cur_class) == packge_of(ctx, owner) {
                return true;
            }
            // Same nest?
            if outermost_class(ctx, cur_class) == outermost_class(ctx, owner) {
                return true;
            }
            // JLS §6.6.2.2 / `Resolve.isAccessible` (`env.info.selectSuper && (sym.flags() & STATIC) == 0 && sym.kind != TYP`):
            // `super` member access and anonymous-subclass superclass constructor invocation (`new Super() {}`).
            if ctx.envs[env].info.select_super
                && (f & flags::STATIC) == 0
                && ctx.syms[sym].kind != Kind::Typ
            {
                return true;
            }
            // JLS §6.6.2.2: a protected constructor cannot be accessed from a different package
            // except via `super(...)` or an anonymous subclass (`select_super` above).
            if ctx.syms[sym].is_constructor(ctx.names.init) {
                return false;
            }
            // Subclass check (JLS §6.6.2): walk enclosing classes of `env`
            let is_static_or_type = (f & flags::STATIC) != 0 || ctx.syms[sym].kind == Kind::Typ;
            let mut cur = Some(cur_class);
            while let Some(c) = cur {
                if types::is_subclass(ctx, c, owner) {
                    if is_static_or_type || site == ctx.symtab.no_type {
                        return true;
                    }
                    // For instance field/method, qualifier type `site` must be a subtype of `c`
                    let site_base = types::skip_type_vars(ctx, site, false);
                    if let Some(site_sym) = ctx.types[site_base].tsym
                        && types::is_subclass(ctx, site_sym, c)
                    {
                        return true;
                    }
                }
                // Walk up enclosing classes across local/anonymous classes whose owner is a method/var.
                let mut next = ctx.syms[c].owner;
                cur = None;
                while let Some(o) = next {
                    match ctx.syms[o].kind {
                        Kind::Typ => {
                            cur = Some(o);
                            break;
                        }
                        Kind::Pck | Kind::Mdl => break,
                        _ => next = ctx.syms[o].owner,
                    }
                }
            }
            false
        }
        _ => {
            // Package-private (default access)
            env_package(ctx, env, cur_class) == packge_of(ctx, owner)
        }
    }
}

/// Package of `cur_class`, falling back to `env.toplevel.packge` when `cur_class` is `predef_class`
/// (e.g. in top-level `extends`/`implements` `base_clause` environments).
fn env_package(ctx: &CompilerContext<'_>, env: EnvId, cur_class: SymId) -> Option<SymId> {
    if cur_class == ctx.symtab.predef_class {
        match ctx.trees[ctx.envs[env].toplevel].kind {
            TreeKind::CompilationUnit { packge, .. } => packge,
            _ => None,
        }
    } else {
        packge_of(ctx, cur_class)
    }
}

/// Check if a class/type symbol `csym` itself is accessible from `env`.
fn is_type_accessible(ctx: &mut CompilerContext<'_>, env: EnvId, csym: SymId) -> bool {
    ctx.complete(csym);
    let Some(cur_class) = encl_class_sym(ctx, env) else {
        return true;
    };
    if csym == cur_class || outermost_class(ctx, cur_class) == outermost_class(ctx, csym) {
        return true;
    }
    let Some(owner) = ctx.syms[csym].owner else {
        return true;
    };
    let access = ctx.syms[csym].flags & flags::ACCESS_FLAGS;
    if ctx.syms[owner].kind == Kind::Pck {
        if access == flags::PUBLIC {
            return is_package_accessible(ctx, env, owner);
        }
        return env_package(ctx, env, cur_class) == Some(owner);
    }
    if matches!(ctx.syms[owner].detail, SymKind::Class(_)) {
        if !is_type_accessible(ctx, env, owner) {
            return false;
        }
        return match access {
            flags::PUBLIC => true,
            flags::PRIVATE => outermost_class(ctx, cur_class) == outermost_class(ctx, owner),
            flags::PROTECTED => {
                if env_package(ctx, env, cur_class) == packge_of(ctx, owner)
                    || outermost_class(ctx, cur_class) == outermost_class(ctx, owner)
                {
                    return true;
                }
                // Walk enclosing classes of `cur_class` (JLS §6.6.2): an inner class of a
                // subclass of `owner` may access `owner`'s protected member types.
                let mut cur = Some(cur_class);
                while let Some(c) = cur {
                    if types::is_subclass(ctx, c, owner) {
                        return true;
                    }
                    cur = ctx.syms[c]
                        .owner
                        .filter(|&o| matches!(ctx.syms[o].detail, SymKind::Class(_)));
                }
                false
            }
            _ => env_package(ctx, env, cur_class) == packge_of(ctx, owner),
        };
    }
    true
}

/// Check JPMS module exports for a package symbol.
fn is_package_accessible(ctx: &CompilerContext<'_>, env: EnvId, pkg: SymId) -> bool {
    let cur_mod = match ctx.trees[ctx.envs[env].toplevel].kind {
        TreeKind::CompilationUnit { modle, .. } => modle.unwrap_or(ctx.current_module),
        _ => ctx.current_module,
    };
    let Some(pkg_mod) = module_of_pkg(ctx, pkg) else {
        return true;
    };
    if pkg_mod == cur_mod || pkg_mod == ctx.symtab.unnamed_module || pkg_mod == ctx.symtab.no_module
    {
        return true;
    }
    if let SymKind::Module(m) = &ctx.syms[pkg_mod].detail {
        if m.is_unnamed || m.exports.is_empty() {
            // If module hasn't populated explicit export directives (e.g. classpath / java.base), allow
            return true;
        }
        for exp in &m.exports {
            if exp.package == pkg {
                return match &exp.modules {
                    None => true,
                    Some(targets) => targets.contains(&cur_mod),
                };
            }
        }
        return false;
    }
    true
}

// ============================================================================
// Class Loading (`Resolve.loadClass`)
// ============================================================================

/// Load a class symbol by its flat name (e.g. `java.lang.String` or `pkg.Outer$Inner`)
/// (`Resolve.loadClass`).
pub(crate) fn load_class(ctx: &mut CompilerContext<'_>, env: EnvId, name: NameId) -> SymId {
    if name == ctx.names.empty || name == ctx.names.error {
        return ctx.symtab.no_symbol;
    }

    // 1. Check source-compiled classes first (`Check.compiled`)
    if let Some(&csym) = ctx.compiled.get(&name) {
        return csym;
    }

    // 2. Check existing classes in visible package's module, current module, java.base, and unnamed module
    let cur_mod = match ctx.trees[ctx.envs[env].toplevel].kind {
        TreeKind::CompilationUnit { modle, .. } => modle.unwrap_or(ctx.current_module),
        _ => ctx.current_module,
    };
    let pkg_id = ctx.names.package_part(name);
    let visible_mod = match &ctx.syms[cur_mod].detail {
        SymKind::Module(m) => m
            .visible_packages
            .get(&pkg_id)
            .and_then(|&p| module_of_pkg(ctx, p)),
        _ => None,
    };
    for m in
        visible_mod
            .into_iter()
            .chain([cur_mod, ctx.symtab.java_base, ctx.symtab.unnamed_module])
    {
        if let Some(&csym) = ctx.symtab.classes.get(&(m, name)) {
            ctx.complete(csym);
            return csym;
        }
    }

    // 3. Load from classpath via ClassReader
    let name_str = ctx.names.as_str(name).to_owned();
    if let Some(csym) = crate::jvm::class_reader::load_class_by_flatname(ctx, &name_str) {
        return csym;
    }

    ctx.symtab.no_symbol
}

// ============================================================================
// Lexical & Member Lookup (`find_*`)
// ============================================================================

/// Look up an identifier in `env` matching any kind in `kind` (`Resolve.findIdent`).
pub(crate) fn find_ident(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    name: NameId,
    kind: KindSelector,
) -> SymId {
    let mut best = if kind.contains(KindSelector::VAR) || kind.contains(KindSelector::VAL) {
        absent_var(ctx)
    } else if kind.contains(KindSelector::TYP) {
        absent_type(ctx)
    } else {
        ctx.symtab.no_symbol
    };

    if kind.contains(KindSelector::VAR) || kind.contains(KindSelector::VAL) {
        let sym = find_var(ctx, env, name);
        if is_valid_sym(ctx, sym) {
            return sym;
        }
        best = pick_better(ctx, best, sym);
    }

    if kind.contains(KindSelector::TYP) {
        let sym = find_type(ctx, env, name);
        if is_valid_sym(ctx, sym) {
            return sym;
        }
        best = pick_better(ctx, best, sym);
        if matches!(
            ctx.syms[best].kind,
            Kind::StaticErr | Kind::Hidden | Kind::Ambiguous
        ) {
            return best;
        }
    }

    if kind.contains(KindSelector::PCK) {
        let sym = find_package(ctx, env, name);
        if is_valid_sym(ctx, sym) {
            return sym;
        }
        best = pick_better(ctx, best, sym);
    }

    best
}

/// Look up a top-level package by name (root package -> subpackage).
fn find_package(ctx: &mut CompilerContext<'_>, env: EnvId, name: NameId) -> SymId {
    find_ident_in_package(ctx, env, ctx.symtab.root_package, name, KindSelector::PCK)
}

/// Look up a type or subpackage inside package `pck` (`Resolve.findIdentInPackage`).
pub(crate) fn find_ident_in_package(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    pck: SymId,
    name: NameId,
    kind: KindSelector,
) -> SymId {
    let pkg_fullname = match &ctx.syms[pck].detail {
        SymKind::Package(p) => p.fullname,
        _ => return absent_type(ctx),
    };
    let fullname = if pkg_fullname == ctx.names.empty {
        name
    } else {
        ctx.names.append_sep(pkg_fullname, '.', name)
    };

    let mut best = absent_type(ctx);

    if kind.contains(KindSelector::TYP) {
        // Check package's member scope first (catches source classes in this package)
        if let Some(pscope) = package_members_scope(ctx, pck) {
            let mut first = None;
            let mut rest = Vec::new();
            ctx.scopes.for_each_by_name(pscope, name, &mut |sym| {
                if ctx.syms[sym].kind == Kind::Typ {
                    if first.is_none() {
                        first = Some(sym);
                    } else {
                        rest.push(sym);
                    }
                }
            });
            if let Some(first_sym) = first {
                for sym in std::iter::once(first_sym).chain(rest) {
                    if is_accessible(ctx, env, ctx.symtab.no_type, sym) {
                        return sym;
                    }
                    let ae = access_error(ctx, sym);
                    best = pick_better(ctx, best, ae);
                }
            }
        }
        // Try loading from classpath / compiled table (must be a top-level class owned by a package,
        // never a nested class accessed via its binary `$` flatname per JLS §13.1).
        let loaded = load_class(ctx, env, fullname);
        if is_valid_sym(ctx, loaded) && ctx.syms[loaded].kind == Kind::Typ {
            ctx.complete(loaded);
            if ctx.syms[loaded]
                .owner
                .is_some_and(|o| ctx.syms[o].kind == Kind::Pck)
                && ctx.syms[loaded].name == name
            {
                if is_accessible(ctx, env, ctx.symtab.no_type, loaded) {
                    return loaded;
                }
                let ae = access_error(ctx, loaded);
                best = pick_better(ctx, best, ae);
            }
        }
    }

    if kind.contains(KindSelector::PCK) {
        let cur_mod = match ctx.trees[ctx.envs[env].toplevel].kind {
            TreeKind::CompilationUnit { modle, .. } => modle.unwrap_or(ctx.current_module),
            _ => ctx.current_module,
        };
        // Check visible packages exported by any read module first so packages like
        // `java.util.logging` or `java.sql` retain their true owning module.
        let visible_pkg = match &ctx.syms[cur_mod].detail {
            SymKind::Module(m) => m.visible_packages.get(&fullname).copied(),
            _ => None,
        };
        if let Some(vpkg) = visible_pkg {
            ctx.complete(vpkg);
            return vpkg;
        }
        // Check existing packages across modules
        for m in [cur_mod, ctx.symtab.java_base, ctx.symtab.unnamed_module] {
            if let Some(&existing) = ctx.symtab.packages.get(&(m, fullname)) {
                ctx.complete(existing);
                if (ctx.syms[existing].flags & flags::EXISTS) != 0 {
                    return existing;
                }
            }
        }
        // Check package scope
        if let Some(pscope) = package_members_scope(ctx, pck) {
            let mut first = None;
            let mut rest = Vec::new();
            ctx.scopes.for_each_by_name(pscope, name, &mut |sym| {
                if ctx.syms[sym].kind == Kind::Pck {
                    if first.is_none() {
                        first = Some(sym);
                    } else {
                        rest.push(sym);
                    }
                }
            });
            if let Some(first_sym) = first {
                for sym in std::iter::once(first_sym).chain(rest) {
                    ctx.complete(sym);
                    if (ctx.syms[sym].flags & flags::EXISTS) != 0 {
                        return sym;
                    }
                }
            }
        }
        // Enter and return subpackage (matches `Resolve.findIdentInPackage`: intermediate
        // package prefixes like `org.apache` in `org.apache.log4j.Level` need not contain
        // direct `.class` files themselves). Never inherit `java.base` from a parent prefix
        // like `java` or `java.util`, because subpackages such as `java.sql` or
        // `java.util.logging` belong to other platform modules, not `java.base`.
        let subpkg = ctx.symtab.enter_package(
            cur_mod,
            fullname,
            &mut ctx.names,
            &mut ctx.types,
            &mut ctx.syms,
            &mut ctx.scopes,
        );
        ctx.complete(subpkg);
        return subpkg;
    }

    best
}

/// Look up a field or member type in receiver/qualifier type `site` (`Resolve.findIdentInType`).
pub(crate) fn find_ident_in_type(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    name: NameId,
    kind: KindSelector,
) -> SymId {
    if ctx.types[site].tag == TypeTag::Error {
        return ctx.symtab.err_symbol;
    }
    let mut best = absent_var(ctx);

    if kind.contains(KindSelector::VAR) || kind.contains(KindSelector::VAL) {
        let csym = ctx.types[site].tsym.unwrap_or(ctx.symtab.no_symbol);
        let sym = find_field(ctx, env, site, name, csym);
        if is_valid_sym(ctx, sym) {
            return sym;
        }
        best = pick_better(ctx, best, sym);
    }

    if kind.contains(KindSelector::TYP) {
        let csym = ctx.types[site].tsym.unwrap_or(ctx.symtab.no_symbol);
        let sym = find_member_type(ctx, env, site, name, csym);
        if is_valid_sym(ctx, sym) {
            return sym;
        }
        best = pick_better(ctx, best, sym);
    }

    best
}

/// Whether `env` introduces a static boundary relative to its enclosing environment
/// (`Resolve.isStatic`).
pub(crate) fn is_static_env(ctx: &CompilerContext<'_>, env: EnvId) -> bool {
    ctx.envs[env]
        .outer
        .is_some_and(|o| ctx.envs[env].info.static_level > ctx.envs[o].info.static_level)
}

/// Look up a type variable or local type in `env.info.scope` (`Resolve.findTypeVar`).
fn find_type_var(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    name: NameId,
    static_only: bool,
) -> SymId {
    let scope = ctx.envs[env].info.scope;
    if let Some(sym) = ctx
        .scopes
        .find_by_name(scope, name, &mut |sym| ctx.syms[sym].kind == Kind::Typ)
    {
        if matches!(ctx.syms[sym].detail, SymKind::TypeVariable)
            && (static_only
                || (is_static_env(ctx, env)
                    && ctx.syms[sym]
                        .owner
                        .is_some_and(|o| ctx.syms[o].kind == Kind::Typ)))
        {
            return static_error(ctx, sym);
        }
        return sym;
    }
    absent_type(ctx)
}

/// Look up an unqualified type name in `env` (`Resolve.findType`).
///
/// Follows exact JLS §6.5.5.1 order:
/// enclosing lexical scopes (local classes, type parameters) & member types ->
/// `find_global_type` (`toplevel_scope` -> `named_import_scope` -> current package ->
/// `star_import_scope` -> `java.lang`).
pub(crate) fn find_type(ctx: &mut CompilerContext<'_>, env: EnvId, name: NameId) -> SymId {
    if name == ctx.names.empty {
        return absent_type(ctx);
    }
    let mut best = absent_type(ctx);
    let mut static_only = false;
    let mut cur_env = Some(env);

    while let Some(e) = cur_env {
        // Stop before toplevel environment (handled by find_global_type)
        if ctx.envs[e].outer.is_none() {
            break;
        }

        // 1. Check lexical scope of `e` (type parameters, local classes) BEFORE updating `static_only`
        let tyvar = find_type_var(ctx, e, name, static_only);
        if is_static_env(ctx, e) {
            static_only = true;
        }

        // 2. Check immediate member types of `e`'s enclosing class
        let encl_sym = encl_class_sym(ctx, e);
        let mut sym = if let Some(csym) = encl_sym {
            let site = ctx.syms[csym].ty;
            find_immediate_member_type(ctx, e, site, name, csym)
        } else {
            absent_type(ctx)
        };

        // Return type variable / local class if found and either in baseClause,
        // no immediate member type shadows it, or it is a method type variable.
        if ctx.syms[tyvar].kind != Kind::AbsentTyp {
            let is_method_tyvar = is_valid_sym(ctx, tyvar)
                && ctx.syms[tyvar].kind == Kind::Typ
                && ctx.syms[tyvar]
                    .owner
                    .is_some_and(|o| ctx.syms[o].kind == Kind::Mth);
            if ctx.envs[env].base_clause || ctx.syms[sym].kind == Kind::AbsentTyp || is_method_tyvar
            {
                return tyvar;
            }
        }

        // 3. Check inherited member types if no immediate member matched
        if ctx.syms[sym].kind == Kind::AbsentTyp
            && let Some(csym) = encl_sym
        {
            let site = ctx.syms[csym].ty;
            sym = find_inherited_member_type(ctx, e, site, name, csym);
        }

        if let Some(csym) = encl_sym {
            // StaticError ONLY when enclosing class AND member's enclosing type are parameterized
            // (OpenJDK Resolve.findType).
            if static_only && is_valid_sym(ctx, sym) && ctx.syms[sym].kind == Kind::Typ {
                let sym_ty = ctx.syms[sym].ty;
                let encl_ty = types::enclosing_type(ctx, sym_ty);
                if ctx.types[sym_ty].tag == TypeTag::Class
                    && ctx.types[encl_ty].tag == TypeTag::Class
                    && types::is_parameterized(ctx, ctx.syms[csym].ty)
                    && types::is_parameterized(ctx, encl_ty)
                {
                    return static_error(ctx, sym);
                }
            }
            if is_valid_sym(ctx, sym) {
                return sym;
            }
            best = pick_better(ctx, best, sym);

            // If we are inside an enclosing class that is static (or an interface/enum/record),
            // outer type variables & parameterized inner classes cannot be accessed without an instance.
            let encl_for_static = if ctx.envs[e].base_clause {
                match ctx.trees[ctx.envs[e].tree].kind {
                    TreeKind::ClassDecl { sym: Some(s), .. } => s,
                    _ => csym,
                }
            } else {
                csym
            };
            if ctx.syms[encl_for_static].is_static() {
                static_only = true;
            }
        }

        cur_env = ctx.envs[e].outer;
    }

    // 4. Global type lookup in compilation unit
    let toplevel = ctx.envs[env].toplevel;
    let toplevel_scope = match ctx.trees[toplevel].kind {
        TreeKind::CompilationUnit { toplevel_scope, .. } => toplevel_scope,
        _ => None,
    };
    let global = find_global_type(ctx, env, toplevel_scope, name);
    if is_valid_sym(ctx, global) {
        return global;
    }
    pick_better(ctx, best, global)
}

/// Global type lookup (`Resolve.findGlobalType`):
/// 1. `toplevel_scope` (types declared in the same compilation unit)
/// 2. `named_import_scope` (single-type imports and single-static imports)
/// 3. Current package (`packge`)
/// 4. `star_import_scope` (wildcard imports + `java.lang`)
/// 5. Explicit fallback to `java.lang.<name>`
pub(crate) fn find_global_type(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    toplevel_scope: Option<ScopeId>,
    name: NameId,
) -> SymId {
    let mut best = absent_type(ctx);
    let toplevel = ctx.envs[env].toplevel;
    let (packge, named_import_scope, star_import_scope, module_import_scope) =
        match ctx.trees[toplevel].kind {
            TreeKind::CompilationUnit {
                packge,
                named_import_scope,
                star_import_scope,
                module_import_scope,
                ..
            } => (
                packge,
                named_import_scope,
                star_import_scope,
                module_import_scope,
            ),
            _ => (None, None, None, None),
        };

    // 1. Toplevel scope (declarations in current compilation unit)
    if let Some(ts) = toplevel_scope
        && let Some(sym) = ctx
            .scopes
            .find_by_name(ts, name, &mut |sym| ctx.syms[sym].kind == Kind::Typ)
    {
        ctx.complete(sym);
        return sym;
    }

    // 2. Named import scope (single-type & single-static imports)
    if let Some(nis) = named_import_scope {
        let mut first = None;
        let mut rest = Vec::new();
        ctx.scopes.for_each_by_name(nis, name, &mut |sym| {
            if ctx.syms[sym].kind == Kind::Typ {
                if first.is_none() {
                    first = Some(sym);
                } else {
                    rest.push(sym);
                }
            }
        });
        let mut found: Option<SymId> = None;
        if let Some(first_sym) = first {
            for sym in std::iter::once(first_sym).chain(rest) {
                if !is_accessible(ctx, env, ctx.symtab.no_type, sym) {
                    let ae = access_error(ctx, sym);
                    best = pick_better(ctx, best, ae);
                    continue;
                }
                if let Some(prev) = found {
                    if prev != sym {
                        return ambiguous_error(ctx, prev, sym);
                    }
                } else {
                    found = Some(sym);
                }
            }
        }
        if let Some(sym) = found {
            return sym;
        }
    }

    // 3. Current package
    if let Some(pkg) = packge {
        let sym = find_ident_in_package(ctx, env, pkg, name, KindSelector::TYP);
        if is_valid_sym(ctx, sym) {
            return sym;
        }
        best = pick_better(ctx, best, sym);
    }

    // 4. Star import scope (on-demand package & static imports, plus implicit `java.lang.*`),
    // followed by 4b. Module import scope (`import module M;`, strictly lower priority per JEP 511 / JLS §7.5.5).
    for scope_opt in [star_import_scope, module_import_scope] {
        let Some(sis) = scope_opt else {
            continue;
        };
        let sub_scopes: Vec<ScopeId> = match &ctx.scopes[sis].kind {
            ScopeKind::Compound { sub_scopes } => sub_scopes.clone(),
            _ => vec![sis],
        };
        let mut found: Option<SymId> = None;
        for sub in sub_scopes {
            let owner = ctx.scopes[sub].owner;
            if ctx.syms[owner].kind == Kind::Pck {
                // Probe package members AND classpath (handles lazy/unlisted JDK jimage packages)
                let sym = find_ident_in_package(ctx, env, owner, name, KindSelector::TYP);
                if is_valid_sym(ctx, sym) {
                    if let Some(prev) = found {
                        if prev != sym {
                            return ambiguous_error(ctx, prev, sym);
                        }
                    } else {
                        found = Some(sym);
                    }
                } else {
                    best = pick_better(ctx, best, sym);
                }
            } else {
                let mut first = None;
                let mut rest = Vec::new();
                ctx.scopes.for_each_by_name(sub, name, &mut |sym| {
                    if ctx.syms[sym].kind == Kind::Typ {
                        if first.is_none() {
                            first = Some(sym);
                        } else {
                            rest.push(sym);
                        }
                    }
                });
                if let Some(first_sym) = first {
                    for sym in std::iter::once(first_sym).chain(rest) {
                        if !is_accessible(ctx, env, ctx.symtab.no_type, sym) {
                            let ae = access_error(ctx, sym);
                            best = pick_better(ctx, best, ae);
                            continue;
                        }
                        if let Some(prev) = found {
                            if prev != sym {
                                return ambiguous_error(ctx, prev, sym);
                            }
                        } else {
                            found = Some(sym);
                        }
                    }
                }
            }
        }
        if let Some(sym) = found {
            return sym;
        }
    }

    // 5. Fallback to `java.lang.<name>` (implicit `import java.lang.*;`)
    let java_lang_name = ctx.names.append_sep(ctx.names.java_lang, '.', name);
    let jl = load_class(ctx, env, java_lang_name);
    if is_valid_sym(ctx, jl) {
        ctx.complete(jl);
        if ctx.syms[jl]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Pck)
            && ctx.syms[jl].name == name
            && is_accessible(ctx, env, ctx.symtab.no_type, jl)
        {
            return jl;
        }
    }

    best
}

/// Look up an unqualified variable (local, param, field, or static-imported field) in `env`
/// (`Resolve.findVar`).
pub(crate) fn find_var(ctx: &mut CompilerContext<'_>, env: EnvId, name: NameId) -> SymId {
    let mut best = absent_var(ctx);
    let mut static_only = false;
    let mut cur_env = Some(env);
    let mut is_innermost = true;

    while let Some(e) = cur_env {
        if ctx.envs[e].outer.is_none() {
            break;
        }
        let is_self_call = ctx.envs[e].info.is_self_call;
        let is_ctor_prologue = ctx.envs[e].info.is_ctor_prologue;

        // 1. Check lexical scope of `e` (locals, parameters, pattern bindings) BEFORE updating `static_only`
        let scope = ctx.envs[e].info.scope;
        if let Some(sym) = ctx.scopes.find_by_name(scope, name, &mut |sym| {
            ctx.syms[sym].kind == Kind::Var && (ctx.syms[sym].flags & flags::SYNTHETIC) == 0
        }) {
            if static_only {
                return static_error(ctx, sym);
            }
            return sym;
        }

        if is_static_env(ctx, e) {
            static_only = true;
        }

        // 2. Check fields of `e`'s enclosing class (and its supertypes)
        if let Some(csym) = encl_class_sym(ctx, e) {
            let site = ctx.syms[csym].ty;
            let sym = find_field(ctx, e, site, name, csym);
            if is_valid_sym(ctx, sym) {
                if !ctx.syms[sym].is_static() {
                    if static_only {
                        return static_error(ctx, sym);
                    } else if is_innermost && (is_self_call || is_ctor_prologue) {
                        // JEP 492 / JLS §8.8.7.1: referencing an instance field of `this` before super()/this()
                        return make_resolve_error(
                            ctx,
                            Kind::StaticErr,
                            Some(sym),
                            Vec::new(),
                            "cannot reference instance field before supertype constructor has been called",
                        );
                    }
                    return sym;
                }
                return sym;
            }
            best = pick_better(ctx, best, sym);

            if ctx.syms[csym].is_static() {
                static_only = true;
            }
        }

        is_innermost = false;
        cur_env = ctx.envs[e].outer;
    }

    // 3. Static imports (`named_import_scope`, then `star_import_scope`)
    let toplevel = ctx.envs[env].toplevel;
    let (named_import_scope, star_import_scope) = match ctx.trees[toplevel].kind {
        TreeKind::CompilationUnit {
            named_import_scope,
            star_import_scope,
            ..
        } => (named_import_scope, star_import_scope),
        _ => (None, None),
    };

    for import_scope in [named_import_scope, star_import_scope]
        .into_iter()
        .flatten()
    {
        let mut found: Option<(SymId, SymId)> = None;
        for (sym, origin) in import_scope_symbols_with_origin(ctx, import_scope, name) {
            if ctx.syms[sym].kind == Kind::Var {
                let access_site = if ctx.syms[origin].kind == Kind::Typ {
                    ctx.syms[origin].ty
                } else {
                    ctx.symtab.no_type
                };
                if !is_accessible(ctx, env, access_site, sym) {
                    let ae = access_error(ctx, sym);
                    best = pick_better(ctx, best, ae);
                    continue;
                }
                if let Some((prev, _)) = found {
                    if prev != sym {
                        return ambiguous_error(ctx, prev, sym);
                    }
                } else {
                    found = Some((sym, origin));
                }
            }
        }
        if let Some((sym, origin)) = found {
            if ctx.syms[origin].kind == Kind::Typ && ctx.syms[sym].owner != Some(origin) {
                return clone_sym_with_owner(ctx, sym, origin);
            }
            return sym;
        }
    }

    best
}

fn import_scope_symbols_with_origin(
    ctx: &CompilerContext<'_>,
    scope: ScopeId,
    name: NameId,
) -> Vec<(SymId, SymId)> {
    use crate::code::ScopeKind;
    let mut out = Vec::new();
    match &ctx.scopes[scope].kind {
        ScopeKind::Compound { sub_scopes } => {
            for &sub in sub_scopes {
                let origin = ctx.scopes[sub].owner;
                ctx.scopes
                    .for_each_by_name(sub, name, &mut |sym| out.push((sym, origin)));
            }
        }
        _ => {
            let origin = ctx.scopes[scope].owner;
            ctx.scopes
                .for_each_by_name(scope, name, &mut |sym| out.push((sym, origin)));
        }
    }
    out
}

fn clone_sym_with_owner(ctx: &mut CompilerContext<'_>, sym: SymId, new_owner: SymId) -> SymId {
    // Match `VarSymbol.clone(newOwner)` copying `data`: evaluate any pending lazy constant
    // initializer on `sym` before cloning so the cloned symbol preserves `const_value`
    // (and can be constant-folded and pruned in `Lower`).
    if ctx.syms[sym].kind == Kind::Var {
        let _ = crate::comp::attr::evaluate_const_value(ctx, sym);
    }
    let mut data = ctx.syms[sym].clone();
    data.owner = Some(new_owner);
    ctx.syms.alloc(data)
}

/// Look up field `name` in class `csym` (accessed through `site`), walking superclasses and
/// interfaces and detecting ambiguity (`Resolve.findField`).
pub(crate) fn find_field(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    name: NameId,
    csym: SymId,
) -> SymId {
    find_field_with_access_site(ctx, env, site, site, name, csym)
}

fn find_field_with_access_site(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    access_site: TypeId,
    target_ty: TypeId,
    name: NameId,
    csym: SymId,
) -> SymId {
    if ctx.types[target_ty].tag == TypeTag::Error {
        return ctx.symtab.err_symbol;
    }
    // Array `.length`
    if ctx.types[target_ty].tag == TypeTag::Array {
        if name == ctx.names.length {
            return ctx.symtab.length_var;
        }
        return find_field_rec(
            ctx,
            env,
            access_site,
            name,
            ctx.symtab.array_class,
            &mut Vec::new(),
        );
    }
    // TypeVar / Captured / Wildcard -> search upper bound, preserving `access_site` so private
    // members of the upper bound remain inaccessible through a type variable (JLS §4.4, §6.6.1).
    if matches!(
        ctx.types[target_ty].tag,
        TypeTag::TypeVar | TypeTag::Wildcard | TypeTag::UndetVar
    ) {
        let ub = types::upper_bound(ctx, target_ty);
        if ub != target_ty {
            let ubsym = ctx.types[ub].tsym.unwrap_or(ctx.symtab.no_symbol);
            return find_field_with_access_site(ctx, env, access_site, ub, name, ubsym);
        }
        return absent_var(ctx);
    }
    // Intersection type -> search superclass + all interfaces, preserving `access_site`
    if types::is_intersection(ctx, target_ty) {
        let mut best = absent_var(ctx);
        let st = types::supertype(ctx, target_ty);
        if st != ctx.symtab.no_type
            && let Some(ssym) = ctx.types[st].tsym
        {
            let found = find_field_with_access_site(ctx, env, access_site, st, name, ssym);
            best = combine_member(ctx, best, found);
        }
        for intf in types::interfaces(ctx, target_ty) {
            if let Some(isym) = ctx.types[intf].tsym {
                let found = find_field_with_access_site(ctx, env, access_site, intf, name, isym);
                best = combine_member(ctx, best, found);
            }
        }
        return best;
    }

    if csym == ctx.symtab.no_symbol {
        return absent_var(ctx);
    }
    find_field_rec(ctx, env, access_site, name, csym, &mut Vec::new())
}

fn find_field_rec(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    name: NameId,
    csym: SymId,
    visited: &mut Vec<SymId>,
) -> SymId {
    if visited.contains(&csym) {
        return absent_var(ctx);
    }
    visited.push(csym);
    let mut best = absent_var(ctx);

    // 1. Direct members of `csym`
    if let Some(mscope) = class_members_scope(ctx, csym)
        && let Some(sym) = ctx
            .scopes
            .find_by_name(mscope, name, &mut |sym| ctx.syms[sym].kind == Kind::Var)
    {
        if is_accessible(ctx, env, site, sym) {
            return sym;
        }
        return access_error(ctx, sym);
    }

    let ctype = ctx.syms[csym].ty;

    // 2. Superclass
    let st = types::supertype(ctx, ctype);
    if st != ctx.symtab.no_type
        && let Some(st_sym) = ctx.types[st].tsym
    {
        let mut res = find_field_rec(ctx, env, site, name, st_sym, visited);
        // JLS §8.2 / §8.3: a package-private field is only inherited by subclasses in the
        // same package as its declaring class (`Symbol.isInheritedIn`). If an intermediate
        // superclass in a foreign package sits between `csym` and the declaring class, the
        // field is not inherited through that chain.
        if ctx.syms[res].kind == Kind::Var
            && (ctx.syms[res].flags & flags::ACCESS_FLAGS) == 0
            && let Some(owner) = ctx.syms[res].owner
            && packge_of(ctx, csym) != packge_of(ctx, owner)
        {
            res = access_error(ctx, res);
        }
        best = combine_member(ctx, best, res);
    }

    // 3. Superinterfaces
    for intf in types::interfaces(ctx, ctype) {
        if let Some(isym) = ctx.types[intf].tsym {
            let res = find_field_rec(ctx, env, site, name, isym, visited);
            best = combine_member(ctx, best, res);
        }
    }

    best
}

/// Look up member type `name` in class `csym` (accessed through `site`), walking superclasses and
/// superinterfaces (`Resolve.findMemberType`).
pub(crate) fn find_member_type(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    name: NameId,
    csym: SymId,
) -> SymId {
    find_member_type_with_access_site(ctx, env, site, site, name, csym)
}

fn find_member_type_with_access_site(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    access_site: TypeId,
    target_ty: TypeId,
    name: NameId,
    csym: SymId,
) -> SymId {
    if ctx.types[target_ty].tag == TypeTag::Error {
        return ctx.symtab.err_symbol;
    }
    if matches!(
        ctx.types[target_ty].tag,
        TypeTag::TypeVar | TypeTag::Wildcard | TypeTag::UndetVar
    ) {
        let ub = types::upper_bound(ctx, target_ty);
        if ub != target_ty {
            let ubsym = ctx.types[ub].tsym.unwrap_or(ctx.symtab.no_symbol);
            return find_member_type_with_access_site(ctx, env, access_site, ub, name, ubsym);
        }
        return absent_type(ctx);
    }
    if types::is_intersection(ctx, target_ty) {
        let mut best = absent_type(ctx);
        let st = types::supertype(ctx, target_ty);
        if st != ctx.symtab.no_type
            && let Some(ssym) = ctx.types[st].tsym
        {
            let found = find_member_type_with_access_site(ctx, env, access_site, st, name, ssym);
            best = combine_member(ctx, best, found);
        }
        for intf in types::interfaces(ctx, target_ty) {
            if let Some(isym) = ctx.types[intf].tsym {
                let found =
                    find_member_type_with_access_site(ctx, env, access_site, intf, name, isym);
                best = combine_member(ctx, best, found);
            }
        }
        return best;
    }

    if csym == ctx.symtab.no_symbol {
        return absent_type(ctx);
    }
    find_member_type_rec(ctx, env, access_site, name, csym, &mut Vec::new())
}

/// Look up a direct (non-inherited) member type `name` declared on `csym`
/// (`Resolve.findImmediateMemberType`).
fn find_immediate_member_type(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    name: NameId,
    csym: SymId,
) -> SymId {
    // 1. Direct member types of `csym`
    if let Some(mscope) = class_members_scope(ctx, csym)
        && let Some(sym) = ctx
            .scopes
            .find_by_name(mscope, name, &mut |sym| ctx.syms[sym].kind == Kind::Typ)
    {
        if is_accessible(ctx, env, site, sym) {
            return sym;
        }
        return access_error(ctx, sym);
    }

    // 1b. Binary inner class fallback: try loading `<flatname>$<name>` directly from classpath
    let flat = types::flat_name(ctx, csym);
    if flat != ctx.names.empty {
        let inner_flat = ctx.names.append_sep(flat, '$', name);
        let loaded = load_class(ctx, env, inner_flat);
        if is_valid_sym(ctx, loaded) && ctx.syms[loaded].kind == Kind::Typ {
            if is_accessible(ctx, env, site, loaded) {
                return loaded;
            }
            return access_error(ctx, loaded);
        }
    }

    absent_type(ctx)
}

/// Look up an inherited member type `name` in the superclass and superinterfaces of `csym`
/// (`Resolve.findInheritedMemberType`).
fn find_inherited_member_type(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    name: NameId,
    csym: SymId,
) -> SymId {
    let mut visited = vec![csym];
    let mut best = absent_type(ctx);
    let ctype = ctx.syms[csym].ty;

    let st = types::supertype(ctx, ctype);
    if st != ctx.symtab.no_type
        && let Some(st_sym) = ctx.types[st].tsym
    {
        let res = find_member_type_rec(ctx, env, site, name, st_sym, &mut visited);
        best = combine_member(ctx, best, res);
    }

    for intf in types::interfaces(ctx, ctype) {
        if ctx.syms[best].kind == Kind::Ambiguous {
            break;
        }
        if let Some(isym) = ctx.types[intf].tsym {
            let res = find_member_type_rec(ctx, env, site, name, isym, &mut visited);
            best = combine_type_member(ctx, best, res);
        }
    }

    best
}

fn find_member_type_rec(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    name: NameId,
    csym: SymId,
    visited: &mut Vec<SymId>,
) -> SymId {
    if visited.contains(&csym) {
        return absent_type(ctx);
    }
    visited.push(csym);
    let imm = find_immediate_member_type(ctx, env, site, name, csym);
    if ctx.syms[imm].kind != Kind::AbsentTyp {
        return imm;
    }

    let mut best = absent_type(ctx);
    let ctype = ctx.syms[csym].ty;

    // 2. Superclass
    let st = types::supertype(ctx, ctype);
    if st != ctx.symtab.no_type
        && let Some(st_sym) = ctx.types[st].tsym
    {
        let res = find_member_type_rec(ctx, env, site, name, st_sym, visited);
        best = combine_type_member(ctx, best, res);
    }

    // 3. Superinterfaces
    for intf in types::interfaces(ctx, ctype) {
        if ctx.syms[best].kind == Kind::Ambiguous {
            break;
        }
        if let Some(isym) = ctx.types[intf].tsym {
            let res = find_member_type_rec(ctx, env, site, name, isym, visited);
            best = combine_type_member(ctx, best, res);
        }
    }

    best
}

/// Merge two inherited member-type lookup results matching OpenJDK
/// `Resolve.findInheritedMemberType` (line 2316): an unambiguous superclass type
/// wins over an ambiguous interface branch because `!sym.kind.isResolutionError()`
/// is false for `Kind::Ambiguous`.
fn combine_type_member(ctx: &mut CompilerContext<'_>, a: SymId, b: SymId) -> SymId {
    let a_valid = is_valid_sym(ctx, a);
    let b_valid = is_valid_sym(ctx, b);
    if a_valid && b_valid {
        if a == b {
            a
        } else {
            ambiguous_error(ctx, a, b)
        }
    } else if a_valid {
        a
    } else if b_valid {
        b
    } else {
        pick_better(ctx, a, b)
    }
}

/// Merge two field lookup results from different inheritance branches matching OpenJDK
/// `Resolve.findField` (line 1478), where `AmbiguityError.exists()` is true.
fn combine_member(ctx: &mut CompilerContext<'_>, a: SymId, b: SymId) -> SymId {
    if ctx.syms[a].kind == Kind::Ambiguous {
        return a;
    }
    if ctx.syms[b].kind == Kind::Ambiguous {
        if is_valid_sym(ctx, a)
            && let SymKind::ResolveError(ref d) = ctx.syms[b].detail
            && let Some(&b0) = d.candidates.first()
            && b0 != a
        {
            return ambiguous_error(ctx, a, b0);
        }
        return b;
    }
    let a_valid = is_valid_sym(ctx, a);
    let b_valid = is_valid_sym(ctx, b);
    if a_valid && b_valid {
        if a == b {
            a
        } else {
            ambiguous_error(ctx, a, b)
        }
    } else if a_valid {
        a
    } else if b_valid {
        b
    } else {
        pick_better(ctx, a, b)
    }
}

// ============================================================================
// Method & Constructor Overload Resolution (`find_method`, `find_fun`, `select_best`, `most_specific`)
// ============================================================================

/// Candidate match produced by `raw_instantiate` / `check_method`.
#[derive(Debug, Clone)]
struct CandidateMatch {
    sym: SymId,
    mtype: TypeId,
    varargs_element: Option<TypeId>,
    inf_ctx: InferenceContext,
    is_varargs: bool,
}

/// JLS §15.12.2.1 potential compatibility check for a non-pertinent lambda during
/// `Speculative` overload applicability: verifies functional interface, parameter arity, and
/// void/value compatibility without attributing the lambda body.
fn check_implicit_lambda_potential_compat(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    formal_ty: TypeId,
) -> Result<(), String> {
    if matches!(
        ctx.types[formal_ty].tag,
        TypeTag::TypeVar | TypeTag::UndetVar | TypeTag::Error | TypeTag::None
    ) {
        return Ok(());
    }
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    let TreeKind::Lambda {
        ref params, body, ..
    } = ctx.trees[inner].kind
    else {
        return Ok(());
    };
    let param_count = params.len();
    let desc_ty = match types::find_descriptor_type_result(ctx, formal_ty) {
        Ok(d) => d,
        Err(err) => return Err(format_functional_intf_error(ctx, &err)),
    };
    if matches!(ctx.types[desc_ty].kind, TypeKind::ForAll { .. }) {
        return Err("(compiler.misc.illegal.generic.lambda)".to_owned());
    }
    let desc_params = types::param_types(ctx, desc_ty);
    if desc_params.len() != param_count {
        return Err("(compiler.misc.incompatible.arg.types.in.lambda)".to_owned());
    }
    let desc_ret = types::return_type(ctx, desc_ty);
    let is_block = matches!(ctx.trees[body].kind, TreeKind::Block { .. });
    if ctx.types[desc_ret].tag == TypeTag::Void {
        if is_block {
            if lambda_block_has_value_return(ctx, body) {
                return Err("(compiler.misc.incompatible.ret.type.in.lambda: (compiler.misc.unexpected.ret.val))".to_owned());
            }
        } else if !is_lambda_stmt_expr(ctx, body) {
            return Err("(compiler.misc.bad.stmt.expr.in.lambda)".to_owned());
        }
    } else if is_block
        && (lambda_block_has_void_return(ctx, body)
            || (!lambda_block_has_value_return(ctx, body)
                && !lambda_block_always_throws(ctx, body)))
    {
        return Err(format!(
            "(compiler.misc.incompatible.ret.type.in.lambda: (compiler.misc.missing.ret.val: {}))",
            format_type_name(ctx, desc_ret)
        ));
    }
    Ok(())
}

fn lambda_block_always_throws(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    match &ctx.trees[tree].kind {
        TreeKind::Throw { .. } => true,
        TreeKind::Block { stats, .. } => stats.iter().any(|&s| lambda_block_always_throws(ctx, s)),
        _ => false,
    }
}

fn is_lambda_stmt_expr(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    matches!(
        ctx.trees[inner].kind,
        TreeKind::Assign { .. }
            | TreeKind::AssignOp { .. }
            | TreeKind::Apply { .. }
            | TreeKind::NewClass { .. }
            | TreeKind::Unary {
                op: crate::tree::UnaryOp::PreInc
                    | crate::tree::UnaryOp::PreDec
                    | crate::tree::UnaryOp::PostInc
                    | crate::tree::UnaryOp::PostDec,
                ..
            }
    )
}

fn lambda_block_has_value_return(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    match &ctx.trees[tree].kind {
        TreeKind::Return { expr: Some(_) } => true,
        TreeKind::Return { expr: None } | TreeKind::Lambda { .. } | TreeKind::ClassDecl { .. } => {
            false
        }
        TreeKind::Block { stats, .. } => {
            stats.iter().any(|&s| lambda_block_has_value_return(ctx, s))
        }
        TreeKind::If {
            thenpart, elsepart, ..
        } => {
            lambda_block_has_value_return(ctx, *thenpart)
                || elsepart.is_some_and(|e| lambda_block_has_value_return(ctx, e))
        }
        TreeKind::WhileLoop { body, .. }
        | TreeKind::DoWhileLoop { body, .. }
        | TreeKind::ForLoop { body, .. }
        | TreeKind::EnhancedForLoop { body, .. }
        | TreeKind::LabeledStatement { body, .. }
        | TreeKind::Synchronized { body, .. }
        | TreeKind::Catch { body, .. } => lambda_block_has_value_return(ctx, *body),
        TreeKind::Try {
            body,
            catchers,
            finalizer,
            ..
        } => {
            lambda_block_has_value_return(ctx, *body)
                || catchers
                    .iter()
                    .any(|&c| lambda_block_has_value_return(ctx, c))
                || finalizer.is_some_and(|f| lambda_block_has_value_return(ctx, f))
        }
        TreeKind::Switch { cases, .. } => cases.iter().any(|&c| {
            if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
                stats.iter().any(|&s| lambda_block_has_value_return(ctx, s))
            } else {
                false
            }
        }),
        _ => false,
    }
}

fn lambda_block_has_void_return(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    match &ctx.trees[tree].kind {
        TreeKind::Return { expr: None } => true,
        TreeKind::Return { expr: Some(_) }
        | TreeKind::Lambda { .. }
        | TreeKind::ClassDecl { .. } => false,
        TreeKind::Block { stats, .. } => {
            stats.iter().any(|&s| lambda_block_has_void_return(ctx, s))
        }
        TreeKind::If {
            thenpart, elsepart, ..
        } => {
            lambda_block_has_void_return(ctx, *thenpart)
                || elsepart.is_some_and(|e| lambda_block_has_void_return(ctx, e))
        }
        TreeKind::WhileLoop { body, .. }
        | TreeKind::DoWhileLoop { body, .. }
        | TreeKind::ForLoop { body, .. }
        | TreeKind::EnhancedForLoop { body, .. }
        | TreeKind::LabeledStatement { body, .. }
        | TreeKind::Synchronized { body, .. }
        | TreeKind::Catch { body, .. } => lambda_block_has_void_return(ctx, *body),
        TreeKind::Try {
            body,
            catchers,
            finalizer,
            ..
        } => {
            lambda_block_has_void_return(ctx, *body)
                || catchers
                    .iter()
                    .any(|&c| lambda_block_has_void_return(ctx, c))
                || finalizer.is_some_and(|f| lambda_block_has_void_return(ctx, f))
        }
        TreeKind::Switch { cases, .. } => cases.iter().any(|&c| {
            if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
                stats.iter().any(|&s| lambda_block_has_void_return(ctx, s))
            } else {
                false
            }
        }),
        _ => false,
    }
}

/// Strip synthetic prefix (`extra_params`) and suffix (`captured_locals`) injected into a
/// constructor's `MethodType` when its declaring class was already lowered by `Lower` under
/// `BY_TODO` policy before a sibling top-level class was attributed.
fn source_constructor_type(ctx: &mut CompilerContext<'_>, sym: SymId, mtype: TypeId) -> TypeId {
    if !ctx.syms[sym].is_constructor(ctx.names.init) {
        return mtype;
    }
    let (extra_len, user_len, cap_len) = match &ctx.syms[sym].detail {
        SymKind::Method(m) => (
            m.extra_params.len(),
            m.params.len(),
            m.captured_locals.len(),
        ),
        _ => (0, 0, 0),
    };
    if extra_len == 0 && cap_len == 0 {
        return mtype;
    }
    match &ctx.types[mtype].kind {
        TypeKind::Method(mt) if mt.argtypes.len() == extra_len + user_len + cap_len => {
            let end = mt.argtypes.len() - cap_len;
            let argtypes = mt.argtypes[extra_len..end].to_vec();
            let restype = mt.restype;
            let thrown = mt.thrown.clone();
            ctx.types
                .alloc_method(argtypes, restype, thrown, ctx.symtab.method_class)
        }
        TypeKind::ForAll { tvars, qtype } => {
            let qtype = *qtype;
            let tvars = tvars.clone();
            let inner = source_constructor_type(ctx, sym, qtype);
            if inner == qtype {
                mtype
            } else {
                ctx.types.alloc_forall(tvars, inner)
            }
        }
        _ => mtype,
    }
}

/// Instantiate and check candidate method `sym` on `site` against `argtypes`, `typeargtypes`, and
/// optional target type `pt` (`Resolve.rawInstantiate`).
#[expect(
    clippy::too_many_arguments,
    reason = "matches javac Resolve.rawInstantiate"
)]
pub(crate) fn raw_instantiate(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    sym: SymId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    allow_boxing: bool,
    use_varargs: bool,
    pt: Option<TypeId>,
    mode: DeferredAttrMode,
) -> Result<(TypeId, InferenceContext, Option<TypeId>), String> {
    ctx.complete(sym);

    if use_varargs && (ctx.syms[sym].flags & flags::VARARGS) == 0 {
        return Err("method is not varargs".to_owned());
    }

    // Handle `@PolymorphicSignature` methods (e.g. `MethodHandle.invoke` / `invokeExact`)
    if types::is_signature_polymorphic(ctx, sym) {
        let resolved_args: Vec<TypeId> = argtypes
            .iter()
            .map(|&arg_ty| {
                if let Some(arg_tree) = deferred_attr::deferred_tree(ctx, arg_ty) {
                    match mode {
                        DeferredAttrMode::Speculative => {
                            deferred_attr::attrib_speculative(
                                ctx,
                                arg_tree,
                                env,
                                ctx.symtab.no_type,
                            )
                            .0
                        }
                        DeferredAttrMode::Check => attr::attrib_expr(ctx, arg_tree, env),
                    }
                } else {
                    arg_ty
                }
            })
            .collect();
        let target_pt = pt.unwrap_or(ctx.symtab.no_type);
        let poly_mt =
            infer::instantiate_polymorphic_signature_call(ctx, sym, &resolved_args, target_pt);
        return Ok((poly_mt, InferenceContext::empty(), None));
    }

    let raw_mtype = types::member_type(ctx, site, sym);
    let mut mtype = source_constructor_type(ctx, sym, raw_mtype);
    let mut is_forall = matches!(ctx.types[mtype].kind, TypeKind::ForAll { .. });

    // If explicit type arguments are provided for a generic method, validate count/bounds and
    // substitute them up front so argument mismatches report exact substituted formal types
    // (`Resolve.rawInstantiate`, JLS §15.12.2.2).
    if is_forall && !typeargtypes.is_empty() {
        mtype = apply_explicit_typeargs(ctx, mtype, typeargtypes)?;
        is_forall = false;
    }

    let formals = types::param_types(ctx, mtype);
    if !use_varargs {
        if formals.len() != argtypes.len() {
            return Err(format_arg_length_mismatch(
                ctx,
                mtype,
                is_forall,
                typeargtypes,
            ));
        }
    } else if formals.is_empty() || argtypes.len() + 1 < formals.len() {
        return Err(check_varargs_prefix_or_length_mismatch(
            ctx,
            mtype,
            is_forall,
            &formals,
            argtypes,
            typeargtypes,
            allow_boxing,
        ));
    }

    // Build DeferredAttrContext for any `TypeKind::Deferred` poly arguments
    let phase = if use_varargs {
        MethodResolutionPhase::Vararity
    } else if allow_boxing {
        MethodResolutionPhase::Box
    } else {
        MethodResolutionPhase::Basic
    };
    let mut deferred_ctx = DeferredAttrContext::new(mode, sym, phase);
    let fixed_len = if use_varargs {
        formals.len() - 1
    } else {
        formals.len()
    };
    let varargs_elem_raw = if use_varargs {
        types::elemtype(ctx, formals[fixed_len])
    } else {
        None
    };

    for (i, &arg_ty) in argtypes.iter().enumerate() {
        if let Some(arg_tree) = deferred_attr::deferred_tree(ctx, arg_ty) {
            let formal_ty = if i < fixed_len {
                formals[i]
            } else if let Some(ve) = varargs_elem_raw {
                ve
            } else {
                return Err("varargs parameter is not an array type".to_owned());
            };
            let arg_inner = tree_info::skip_parens(&ctx.trees, arg_tree);
            if mode == DeferredAttrMode::Speculative
                && matches!(ctx.trees[arg_inner].kind, TreeKind::Lambda { .. })
                && !deferred_attr::is_pertinent_to_applicability(ctx, arg_tree)
            {
                if let Err(reason) =
                    check_implicit_lambda_potential_compat(ctx, arg_tree, formal_ty)
                {
                    return Err(format_implicit_lambda_mismatch(
                        ctx,
                        mtype,
                        is_forall,
                        typeargtypes,
                        use_varargs,
                        reason,
                    ));
                }
                continue;
            }
            deferred_ctx.add_deferred(arg_tree, env, formal_ty);
        }
    }

    if is_forall {
        let dctx_opt = if deferred_ctx.is_empty() {
            None
        } else {
            Some(&mut deferred_ctx)
        };
        let (inst_mt, inf_ctx) = infer::instantiate_method(
            ctx,
            mtype,
            argtypes,
            typeargtypes,
            pt,
            allow_boxing,
            use_varargs,
            dctx_opt,
            None,
        )
        .map_err(|e| {
            format_forall_inference_error(
                ctx,
                mtype,
                &formals,
                fixed_len,
                varargs_elem_raw,
                argtypes,
                typeargtypes,
                use_varargs,
                e.message,
            )
        })?;
        let ve = if use_varargs {
            types::param_types(ctx, inst_mt)
                .last()
                .and_then(|&last| types::elemtype(ctx, last))
        } else {
            None
        };
        return Ok((inst_mt, inf_ctx, ve));
    }

    raw_instantiate_non_generic(
        ctx,
        sym,
        mtype,
        &formals,
        fixed_len,
        varargs_elem_raw,
        argtypes,
        allow_boxing,
        use_varargs,
        &mut deferred_ctx,
    )
}

#[inline(never)]
fn apply_explicit_typeargs(
    ctx: &mut CompilerContext<'_>,
    mtype: TypeId,
    typeargtypes: &[TypeId],
) -> Result<TypeId, String> {
    let (tvars, qtype) = match &ctx.types[mtype].kind {
        TypeKind::ForAll { tvars, qtype } => {
            if typeargtypes.len() != tvars.len() {
                return Err(format!(
                    "(compiler.misc.wrong.number.type.args: {})",
                    tvars.len()
                ));
            }
            (tvars.clone(), *qtype)
        }
        _ => return Ok(mtype),
    };
    for (&actual_ta, &tvar) in typeargtypes.iter().zip(tvars.iter()) {
        if ctx.types[actual_ta].tag == TypeTag::Error {
            continue;
        }
        let raw_bound = types::upper_bound(ctx, tvar);
        let bound = types::subst(ctx, raw_bound, &tvars, typeargtypes);
        let mut warn = false;
        if !types::is_subtype_unchecked(ctx, actual_ta, bound, &mut warn) {
            return Err(format!(
                "(compiler.misc.explicit.param.do.not.conform.to.bounds: {}, {})",
                format_type_name(ctx, actual_ta),
                format_type_name(ctx, bound)
            ));
        }
    }
    Ok(types::subst(ctx, qtype, &tvars, typeargtypes))
}

#[inline(never)]
fn format_forall_tvars(ctx: &CompilerContext<'_>, mtype: TypeId) -> String {
    if let TypeKind::ForAll { ref tvars, .. } = ctx.types[mtype].kind {
        tvars
            .iter()
            .map(|&t| format_type_name(ctx, t))
            .collect::<Vec<_>>()
            .join(",")
    } else {
        String::new()
    }
}

#[inline(never)]
fn format_arg_length_mismatch(
    ctx: &CompilerContext<'_>,
    mtype: TypeId,
    is_forall: bool,
    typeargtypes: &[TypeId],
) -> String {
    if is_forall && typeargtypes.is_empty() {
        let forall_tvars_str = format_forall_tvars(ctx, mtype);
        format!("(compiler.misc.infer.arg.length.mismatch: {forall_tvars_str})")
    } else {
        "(compiler.misc.arg.length.mismatch)".to_owned()
    }
}

#[inline(never)]
fn check_varargs_prefix_or_length_mismatch(
    ctx: &mut CompilerContext<'_>,
    mtype: TypeId,
    is_forall: bool,
    formals: &[TypeId],
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    allow_boxing: bool,
) -> String {
    if !is_forall && !formals.is_empty() {
        let mut inf_tmp = InferenceContext::empty();
        let mut w_tmp = false;
        for (i, &actual) in argtypes.iter().enumerate() {
            if i + 1 >= formals.len() {
                break;
            }
            let formal = formals[i];
            if !infer::check_structural_invocation_arg(
                ctx,
                actual,
                formal,
                allow_boxing,
                &mut inf_tmp,
                &mut w_tmp,
            ) {
                let frag = format_inconvertible_fragment(ctx, actual, formal);
                return format!("(compiler.misc.no.conforming.assignment.exists: {frag})");
            }
        }
    }
    format_arg_length_mismatch(ctx, mtype, is_forall, typeargtypes)
}

#[inline(never)]
fn format_implicit_lambda_mismatch(
    ctx: &CompilerContext<'_>,
    mtype: TypeId,
    is_forall: bool,
    typeargtypes: &[TypeId],
    use_varargs: bool,
    reason: String,
) -> String {
    let forall_tvars_str = format_forall_tvars(ctx, mtype);
    if is_forall && typeargtypes.is_empty() && !forall_tvars_str.is_empty() {
        format!(
            "(compiler.misc.infer.no.conforming.assignment.exists: {forall_tvars_str}, {reason})"
        )
    } else if use_varargs {
        format!("(compiler.misc.varargs.argument.mismatch: {reason})")
    } else {
        format!("(compiler.misc.no.conforming.assignment.exists: {reason})")
    }
}

#[inline(never)]
#[expect(clippy::too_many_arguments, reason = "cold inference error formatter")]
fn format_forall_inference_error(
    ctx: &mut CompilerContext<'_>,
    mtype: TypeId,
    formals: &[TypeId],
    fixed_len: usize,
    varargs_elem_raw: Option<TypeId>,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    use_varargs: bool,
    message: String,
) -> String {
    let forall_tvars = if let TypeKind::ForAll { ref tvars, .. } = ctx.types[mtype].kind {
        tvars.clone()
    } else {
        Vec::new()
    };
    let tvars_str = forall_tvars
        .iter()
        .map(|&t| format_type_name(ctx, t))
        .collect::<Vec<_>>()
        .join(",");
    if message.starts_with("(compiler.misc.infer.")
        || message.starts_with("(compiler.misc.no.conforming.")
        || message.starts_with("(compiler.misc.varargs.")
        || message.starts_with("(compiler.misc.arg.length.")
        || message.starts_with("(compiler.misc.incompatible.bounds:")
        || message.starts_with("(compiler.misc.incompatible.eq.bounds:")
    {
        message
    } else if message.starts_with("(compiler.misc.") {
        if !tvars_str.is_empty() && typeargtypes.is_empty() {
            format!("(compiler.misc.infer.no.conforming.assignment.exists: {tvars_str}, {message})")
        } else if use_varargs {
            format!("(compiler.misc.varargs.argument.mismatch: {message})")
        } else {
            format!("(compiler.misc.no.conforming.assignment.exists: {message})")
        }
    } else if !tvars_str.is_empty() && typeargtypes.is_empty() {
        for (i, &actual) in argtypes.iter().enumerate() {
            let formal = if i < fixed_len {
                formals[i]
            } else if let Some(ve) = varargs_elem_raw {
                ve
            } else {
                break;
            };
            if !matches!(ctx.types[actual].tag, TypeTag::Deferred | TypeTag::Error)
                && !forall_tvars
                    .iter()
                    .any(|&tv| types::contains_type(ctx, formal, tv))
                && !types::is_assignable(ctx, actual, formal, &mut false)
            {
                let frag = format_inconvertible_fragment(ctx, actual, formal);
                return format!(
                    "(compiler.misc.infer.no.conforming.assignment.exists: {tvars_str}, {frag})"
                );
            }
        }
        message
    } else {
        message
    }
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "non-generic helper for raw_instantiate"
)]
fn raw_instantiate_non_generic(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    mtype: TypeId,
    formals: &[TypeId],
    fixed_len: usize,
    varargs_elem_raw: Option<TypeId>,
    argtypes: &[TypeId],
    allow_boxing: bool,
    use_varargs: bool,
    deferred_ctx: &mut DeferredAttrContext,
) -> Result<(TypeId, InferenceContext, Option<TypeId>), String> {
    let mut inf_ctx = InferenceContext::empty();
    let mut warn = false;
    for (i, &actual) in argtypes.iter().enumerate() {
        let is_va_arg = use_varargs && i >= fixed_len;
        let formal = if i < fixed_len {
            formals[i]
        } else if let Some(ve) = varargs_elem_raw {
            ve
        } else {
            return Err("(compiler.misc.arg.length.mismatch)".to_owned());
        };
        if !infer::check_structural_invocation_arg(
            ctx,
            actual,
            formal,
            allow_boxing,
            &mut inf_ctx,
            &mut warn,
        ) {
            if is_va_arg {
                let frag = format_inconvertible_fragment(ctx, actual, formal);
                return Err(format!("(compiler.misc.varargs.argument.mismatch: {frag})"));
            }
            if !use_varargs
                && (ctx.syms[sym].flags & flags::VARARGS) != 0
                && i + 1 == formals.len()
                && !matches!(ctx.types[actual].tag, TypeTag::Array | TypeTag::Bot)
                && let Some(va_elem) = types::elemtype(ctx, formal)
                && !infer::check_structural_invocation_arg(
                    ctx,
                    actual,
                    va_elem,
                    true,
                    &mut inf_ctx,
                    &mut warn,
                )
            {
                let frag = format_inconvertible_fragment(ctx, actual, va_elem);
                return Err(format!("(compiler.misc.varargs.argument.mismatch: {frag})"));
            }
            let frag = format_inconvertible_fragment(ctx, actual, formal);
            return Err(format!(
                "(compiler.misc.no.conforming.assignment.exists: {frag})"
            ));
        }
    }

    if !deferred_ctx.is_empty() {
        deferred_ctx.complete(ctx, &mut inf_ctx).map_err(|e| {
            if e.message.starts_with("(compiler.misc.no.conforming.")
                || e.message.starts_with("(compiler.misc.varargs.")
                || e.message.starts_with("(compiler.misc.infer.")
            {
                e.message
            } else if e.message.starts_with("(compiler.misc.") {
                if use_varargs {
                    format!("(compiler.misc.varargs.argument.mismatch: {})", e.message)
                } else {
                    format!(
                        "(compiler.misc.no.conforming.assignment.exists: {})",
                        e.message
                    )
                }
            } else {
                e.message
            }
        })?;
    }

    inf_ctx.unchecked |= warn;
    let final_mtype = if inf_ctx.unchecked
        && let TypeKind::Method(ref m) = ctx.types[mtype].kind
    {
        let restype = m.restype;
        let argtypes = m.argtypes.clone();
        let thrown = m.thrown.clone();
        let erased_ret = types::erasure(ctx, restype);
        let erased_thrown = types::erasure_list(ctx, &thrown);
        ctx.types
            .alloc_method(argtypes, erased_ret, erased_thrown, ctx.symtab.method_class)
    } else {
        mtype
    };
    Ok((final_mtype, inf_ctx, varargs_elem_raw))
}

/// Check a single candidate method `sym` for applicability and accessibility (`Resolve.selectBest`).
/// Matches OpenJDK `Resolve.java:1608-1636`: argument applicability (`raw_instantiate`) is checked
/// BEFORE accessibility (`is_accessible`) so an inaccessible overload with mismatched arguments
/// reports inapplicable arguments rather than an access error.
#[expect(
    clippy::too_many_arguments,
    reason = "matches javac Resolve.checkMethod"
)]
pub(crate) fn check_method(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    sym: SymId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    allow_boxing: bool,
    use_varargs: bool,
) -> Result<(TypeId, InferenceContext, Option<TypeId>), SymId> {
    let instantiated = raw_instantiate(
        ctx,
        env,
        site,
        sym,
        argtypes,
        typeargtypes,
        allow_boxing,
        use_varargs,
        None,
        DeferredAttrMode::Speculative,
    )
    .map_err(|msg| wrong_method_error(ctx, sym, msg))?;
    if !is_accessible(ctx, env, site, sym) {
        return Err(access_error(ctx, sym));
    }
    Ok(instantiated)
}

/// Compare two applicable candidate methods `m1` and `m2` and select the more specific one
/// (`Resolve.mostSpecific`, JLS §15.12.2.5).
///
/// Returns `m1`, `m2`, or `Kind::Ambiguous`.
#[expect(
    clippy::too_many_arguments,
    reason = "matches javac Resolve.mostSpecific"
)]
pub(crate) fn most_specific(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    m1: SymId,
    m2: SymId,
    argtypes: &[TypeId],
    allow_boxing: bool,
    use_varargs: bool,
) -> SymId {
    if m1 == m2 {
        return m1;
    }

    // 1:1 with `Resolve.mostSpecific` (`case AMBIGUOUS:`): compare `m1` against every
    // existing ambiguous candidate in `m2` instead of letting a 3rd candidate overwrite ambiguity.
    if ctx.syms[m2].kind == Kind::Ambiguous {
        let amb_syms: Vec<SymId> = match &ctx.syms[m2].detail {
            SymKind::ResolveError(d) => d.candidates.clone(),
            _ => Vec::new(),
        };
        let mut m1_beats_all = !amb_syms.is_empty();
        let mut all_beat_m1 = !amb_syms.is_empty();
        for &s in &amb_syms {
            let winner = most_specific(ctx, env, site, m1, s, argtypes, allow_boxing, use_varargs);
            m1_beats_all &= winner == m1;
            all_beat_m1 &= winner == s;
        }
        if m1_beats_all {
            return m1;
        }
        if !all_beat_m1
            && let SymKind::ResolveError(ref mut d) = ctx.syms[m2].detail
            && !d.candidates.contains(&m1)
        {
            d.candidates.push(m1);
        }
        return m2;
    }

    // If one directly overrides the other on `site`, the overriding method wins (unless one is
    // strictly more specific by return type)
    let m1_overrides_m2 = m1_overrides(ctx, m1, m2);
    let m2_overrides_m1 = m1_overrides(ctx, m2, m1);
    if m1_overrides_m2 && !m2_overrides_m1 {
        return m1;
    }
    if m2_overrides_m1 && !m1_overrides_m2 {
        return m2;
    }

    let mt1 = types::member_type(ctx, site, m1);
    let mt2 = types::member_type(ctx, site, m2);

    let m1_more = is_more_specific(ctx, env, site, m1, mt1, m2, mt2, argtypes, use_varargs);
    let m2_more = is_more_specific(ctx, env, site, m2, mt2, m1, mt1, argtypes, use_varargs);

    if m1_more && !m2_more {
        return m1;
    }
    if m2_more && !m1_more {
        return m2;
    }

    // JLS §15.12.2.5 tie-breaking when both are equally specific with override-equivalent
    // signatures at `site`:
    // - If exactly one method is concrete (neither `abstract` nor `default`), it wins
    //   (even when declared signatures differ in erasure, e.g. `Base<String>`'s
    //   `abstract apply(T)` vs concrete `apply(String)`).
    // - If both are concrete, the call is ambiguous (e.g. `Pick<String>` with concrete
    //   `pick(T)` and concrete `pick(String)`).
    // - If both are `abstract` or `default` and have override-equivalent declared signatures,
    //   choose by return type / class-over-interface / arbitrary choice.
    let site_override_equiv =
        types::is_subsignature(ctx, mt1, mt2) || types::is_subsignature(ctx, mt2, mt1);
    if m1_more && m2_more && site_override_equiv {
        let m1_concrete = (ctx.syms[m1].flags & (flags::ABSTRACT | flags::DEFAULT)) == 0;
        let m2_concrete = (ctx.syms[m2].flags & (flags::ABSTRACT | flags::DEFAULT)) == 0;
        if m1_concrete && !m2_concrete {
            return m1;
        }
        if m2_concrete && !m1_concrete {
            return m2;
        }

        let decl_override_equiv = types::is_subsignature(ctx, ctx.syms[m1].ty, ctx.syms[m2].ty)
            || types::is_subsignature(ctx, ctx.syms[m2].ty, ctx.syms[m1].ty);
        if !m1_concrete && !m2_concrete && decl_override_equiv {
            let r1 = types::return_type(ctx, mt1);
            let r2 = types::return_type(ctx, mt2);
            let m1_abstract = (ctx.syms[m1].flags & flags::ABSTRACT) != 0;
            let m2_abstract = (ctx.syms[m2].flags & flags::ABSTRACT) != 0;

            // Non-abstract (default) beats abstract
            if !m1_abstract && m2_abstract {
                return m1;
            }
            if !m2_abstract && m1_abstract {
                return m2;
            }
            // More specific return type wins
            let r1_sub_r2 = types::is_subtype(ctx, r1, r2);
            let r2_sub_r1 = types::is_subtype(ctx, r2, r1);
            if r1_sub_r2 && !r2_sub_r1 {
                return m1;
            }
            if r2_sub_r1 && !r1_sub_r2 {
                return m2;
            }
            // Class method beats interface method
            let o1_intf = ctx.syms[m1]
                .owner
                .is_some_and(|o| ctx.syms[o].is_interface());
            let o2_intf = ctx.syms[m2]
                .owner
                .is_some_and(|o| ctx.syms[o].is_interface());
            if !o1_intf && o2_intf {
                return m1;
            }
            if !o2_intf && o1_intf {
                return m2;
            }
            // Both abstract/default with identical erased signatures: arbitrary choice per JLS §15.12.2.5
            let _ = allow_boxing;
            return m1;
        }
    }

    ambiguous_error(ctx, m1, m2)
}

fn m1_overrides(ctx: &mut CompilerContext<'_>, m1: SymId, m2: SymId) -> bool {
    let Some(o1) = ctx.syms[m1].owner else {
        return false;
    };
    let Some(o2) = ctx.syms[m2].owner else {
        return false;
    };
    if o1 == o2 {
        return false;
    }
    // Match `Resolve.mostSpecific` (lines 1715-1724): an interface method (e.g.
    // `Comparator.equals`) never overrides a class method (e.g. `Object.equals`).
    (!ctx.syms[o1].is_interface() || ctx.syms[o2].is_interface())
        && types::is_subclass(ctx, o1, o2)
        && types::overrides(ctx, m1, m2, o1)
}

/// Check if `m1` (with type `mt1`) is strictly more specific than `m2` (with type `mt2`)
/// per JLS §15.12.2.5, including:
/// - Subtyping of formal parameter types (instantiating `m2`'s type parameters if generic)
/// - Varargs tie-breaking (expanding trailing varargs element types + comparing array types)
/// - Functional expression argument specificity (explicit lambdas & exact method refs)
#[expect(
    clippy::too_many_arguments,
    reason = "JLS 15.12.2.5 pairwise specificity check"
)]
fn is_more_specific(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    _site: TypeId,
    m1: SymId,
    mt1: TypeId,
    m2: SymId,
    mt2: TypeId,
    argtypes: &[TypeId],
    use_varargs: bool,
) -> bool {
    let p1 = types::param_types(ctx, mt1);
    let p2 = types::param_types(ctx, mt2);

    // Build expanded parameter lists of length `k`
    let (exp1, exp2) = if !use_varargs {
        if p1.len() != p2.len() {
            return false;
        }
        (p1, p2)
    } else {
        // JLS §15.12.2.5 variable-arity specificity:
        // Expand both parameter lists to `max(argtypes.len(), max(p1.len(), p2.len()))`
        // (and when `argtypes.len() == p1.len() == p2.len()`, compare array component types).
        let is_va1 = (ctx.syms[m1].flags & flags::VARARGS) != 0;
        let is_va2 = (ctx.syms[m2].flags & flags::VARARGS) != 0;
        if !is_va1 || !is_va2 {
            return !is_va1 && is_va2;
        }
        let k = argtypes.len().max(p1.len()).max(p2.len());
        let e1 = expand_varargs_params(ctx, &p1, k);
        let e2 = expand_varargs_params(ctx, &p2, k);
        if e1.len() != e2.len() {
            return false;
        }
        (e1, e2)
    };

    // If `m2` is generic (`ForAll`), create an InferenceContext for `m2`'s type variables so we
    // check `S_i <: T_i[alpha]` with `m1`'s type variables treated as fixed rigid types!
    let mt2_tvars = match &ctx.types[mt2].kind {
        TypeKind::ForAll { tvars, .. } => Some(tvars.clone()),
        _ => None,
    };
    let mut inf_ctx = match mt2_tvars {
        Some(ref tvars) => InferenceContext::new(ctx, tvars),
        None => InferenceContext::empty(),
    };

    for i in 0..exp1.len() {
        let s_i = exp1[i];
        let t_i = exp2[i];

        // Check if corresponding argument is a functional expression (lambda / method ref)
        // for JLS §15.12.2.5 functional-interface specificity!
        if let Some(&arg_ty) = argtypes.get(i)
            && let Some(arg_tree) = deferred_attr::deferred_tree(ctx, arg_ty)
            && is_functional_expr(ctx, arg_tree)
        {
            if !is_more_specific_functional_arg(ctx, env, arg_tree, s_i, t_i, &mut inf_ctx) {
                return false;
            }
            continue;
        }

        let t_u = inf_ctx.as_undet_var(ctx, t_i);
        // No boxing in JLS §15.12.2.5 specificity check!
        if types::is_primitive(ctx, s_i) != types::is_primitive(ctx, t_u) {
            return false;
        }
        if !types::is_subtype(ctx, s_i, t_u) {
            return false;
        }
    }

    if !inf_ctx.is_empty()
        && (inf_ctx.do_incorporation(ctx).is_err()
            || inf_ctx.solve(ctx).is_err()
            || inf_ctx.check_bounds(ctx).is_err())
    {
        return false;
    }

    // For varargs tie-breaking: if `p1.len() > p2.len()`, `m1` has more fixed params (already
    // checked via expanded types, and if types are equal, more fixed params wins).
    true
}

fn expand_varargs_params(
    ctx: &CompilerContext<'_>,
    params: &[TypeId],
    target_len: usize,
) -> Vec<TypeId> {
    if params.is_empty() {
        return Vec::new();
    }
    let fixed_len = params.len() - 1;
    let Some(elem) = types::elemtype(ctx, params[fixed_len]) else {
        return params.to_vec();
    };
    let mut out = Vec::with_capacity(target_len);
    let prefix = fixed_len.min(target_len);
    out.extend_from_slice(&params[..prefix]);
    out.resize(target_len, elem);
    out
}

fn is_functional_expr(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    match &ctx.trees[inner].kind {
        TreeKind::Lambda { .. } | TreeKind::MemberReference { .. } => true,
        TreeKind::Conditional {
            truepart,
            falsepart,
            ..
        } => is_functional_expr(ctx, *truepart) && is_functional_expr(ctx, *falsepart),
        _ => false,
    }
}

/// Ground a functional interface target type for JLS §15.12.2.5 specificity:
/// `? super L` yields `L` (exact contravariant ground type per JLS §9.9), while
/// `? extends U` and `?` undergo capture conversion so existential wildcards do not
/// falsely equate to concrete parameter types (`functional-bad-capture`).
fn ground_fi_for_specificity(ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
    if ctx.types[ty].tag != TypeTag::Class || types::is_compound(ctx, ty) {
        return ty;
    }
    let TypeKind::Class(ref c) = ctx.types[ty].kind else {
        return ty;
    };
    let has_super_wc = c.typarams_field.iter().any(|&a| {
        matches!(
            ctx.types[a].kind,
            TypeKind::Wildcard {
                kind: crate::code::BoundKind::Super,
                ..
            }
        )
    });
    let replaced = if has_super_wc {
        let outer = c.outer_field;
        let tsym = ctx.types[ty].tsym.unwrap_or(ctx.symtab.no_symbol);
        let new_args: Vec<TypeId> = c
            .typarams_field
            .clone()
            .into_iter()
            .map(|a| match ctx.types[a].kind {
                TypeKind::Wildcard {
                    ty: wty,
                    kind: crate::code::BoundKind::Super,
                    ..
                } => wty,
                _ => a,
            })
            .collect();
        ctx.types.alloc_class(outer, new_args, tsym)
    } else {
        ty
    };
    types::capture(ctx, replaced)
}

/// Collect all return expression trees of a lambda body without descending into nested lambdas or classes.
fn collect_lambda_return_expr_trees(ctx: &CompilerContext<'_>, body: TreeId) -> Vec<TreeId> {
    let mut out = Vec::new();
    fn walk_stmt(ctx: &CompilerContext<'_>, id: TreeId, out: &mut Vec<TreeId>) {
        match &ctx.trees[id].kind {
            TreeKind::Return { expr: Some(e) } => out.push(*e),
            TreeKind::Lambda { .. } | TreeKind::ClassDecl { .. } => {}
            TreeKind::Block { stats, .. } => {
                for &s in stats {
                    walk_stmt(ctx, s, out);
                }
            }
            TreeKind::If {
                thenpart, elsepart, ..
            } => {
                walk_stmt(ctx, *thenpart, out);
                if let Some(ep) = elsepart {
                    walk_stmt(ctx, *ep, out);
                }
            }
            TreeKind::WhileLoop { body, .. }
            | TreeKind::DoWhileLoop { body, .. }
            | TreeKind::ForLoop { body, .. }
            | TreeKind::EnhancedForLoop { body, .. }
            | TreeKind::LabeledStatement { body, .. }
            | TreeKind::Synchronized { body, .. }
            | TreeKind::Catch { body, .. } => walk_stmt(ctx, *body, out),
            TreeKind::Try {
                body,
                catchers,
                finalizer,
                ..
            } => {
                walk_stmt(ctx, *body, out);
                for &c in catchers {
                    walk_stmt(ctx, c, out);
                }
                if let Some(fin) = finalizer {
                    walk_stmt(ctx, *fin, out);
                }
            }
            TreeKind::Switch { cases, .. } => {
                for &c in cases {
                    if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
                        for &s in stats {
                            walk_stmt(ctx, s, out);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if matches!(ctx.trees[body].kind, TreeKind::Block { .. }) {
        walk_stmt(ctx, body, &mut out);
    } else {
        out.push(body);
    }
    out
}

/// JLS §15.12.2.5 functional expression specificity:
/// Given functional interface formal types `s_i` (of `m1`) and `t_i` (of `m2`):
/// 1. If `s_i <: t_i`, `s_i` is more specific.
/// 2. For poly conditionals/switches, every branch must be more specific for `s_i` than `t_i`.
/// 3. Otherwise, for explicitly typed lambdas or exact method references, compare captured
///    descriptors with identical parameter types (checking generic descriptor type-var escape,
///    primitive vs reference return expressions, and nested functional return expressions).
fn is_more_specific_functional_arg(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    arg_tree: TreeId,
    s_i: TypeId,
    t_i: TypeId,
    inf_ctx: &mut InferenceContext,
) -> bool {
    let t_u = inf_ctx.as_undet_var(ctx, t_i);
    if types::is_subtype(ctx, s_i, t_u) {
        return true;
    }

    let inner = tree_info::skip_parens(&ctx.trees, arg_tree);
    if let TreeKind::Conditional {
        truepart,
        falsepart,
        ..
    } = ctx.trees[inner].kind
    {
        return is_more_specific_functional_arg(ctx, env, truepart, s_i, t_i, inf_ctx)
            && is_more_specific_functional_arg(ctx, env, falsepart, s_i, t_i, inf_ctx);
    }

    // JLS §15.12.2.5: ground `? super L` -> `L` and capture `? extends U` / `?` before extracting descriptors
    let s_cap = ground_fi_for_specificity(ctx, s_i);
    let t_cap = ground_fi_for_specificity(ctx, t_i);
    let Some(d1) = types::find_descriptor_type(ctx, s_cap) else {
        return false;
    };
    let Some(d2) = types::find_descriptor_type(ctx, t_cap) else {
        return false;
    };

    // Only applies to explicitly typed lambdas or exact method references (JLS §15.12.2.5)
    let eligible = match ctx.trees[inner].kind {
        TreeKind::Lambda { param_kind, .. } => param_kind == LambdaParamKind::Explicit,
        TreeKind::MemberReference { .. } => {
            deferred_attr::is_exact_method_reference(ctx, inner, env)
        }
        _ => false,
    };
    if !eligible {
        return false;
    }

    let (tvars1_len, m1_ty) = match &ctx.types[d1].kind {
        TypeKind::ForAll { tvars, qtype } => (tvars.len(), *qtype),
        _ => (0, d1),
    };
    let (tvars2_len, m2_ty) = match &ctx.types[d2].kind {
        TypeKind::ForAll { tvars, qtype } => (tvars.len(), *qtype),
        _ => (0, d2),
    };
    if tvars1_len != tvars2_len {
        return false;
    }
    let tvars1 = if tvars1_len > 0 {
        match &ctx.types[d1].kind {
            TypeKind::ForAll { tvars, .. } => tvars.clone(),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let m2_adapted = if !tvars1.is_empty() {
        let tvars2 = match &ctx.types[d2].kind {
            TypeKind::ForAll { tvars, .. } => tvars.clone(),
            _ => Vec::new(),
        };
        // JLS §15.12.2.5: adapt d2's type parameters to d1's and verify identical bounds.
        for (&tv1, &tv2) in tvars1.iter().zip(tvars2.iter()) {
            let b1 = types::upper_bound(ctx, tv1);
            let b2 = types::subst(ctx, types::upper_bound(ctx, tv2), &tvars2, &tvars1);
            let b2_u = inf_ctx.as_undet_var(ctx, b2);
            if !types::is_same_type(ctx, b1, b2_u) {
                return false;
            }
        }
        types::subst(ctx, m2_ty, &tvars2, &tvars1)
    } else {
        m2_ty
    };

    let p1 = types::param_types(ctx, m1_ty);
    let p2 = types::param_types(ctx, m2_adapted);
    if p1.len() != p2.len() {
        return false;
    }
    // Parameter types must be identical
    for (&a, &b) in p1.iter().zip(p2.iter()) {
        let bu = inf_ctx.as_undet_var(ctx, b);
        if !types::is_same_type(ctx, a, bu) {
            return false;
        }
    }

    let r1 = types::return_type(ctx, m1_ty);
    let r2 = types::return_type(ctx, m2_adapted);

    // Helper: ensure none of descriptor's local type variables `tvars1` escaped into `inf_ctx` bounds
    let check_no_tvar_escape = |ctx: &CompilerContext<'_>, inf_ctx: &InferenceContext| -> bool {
        if tvars1.is_empty() {
            return true;
        }
        for &uv in &inf_ctx.undetvars {
            if let TypeKind::UndetVar(ref d) = ctx.types[uv].kind {
                for &b in
                    d.eq.iter()
                        .chain(d.lower.iter())
                        .chain(d.upper.iter())
                        .chain(d.inst.iter())
                {
                    if tvars1.iter().any(|&tv| types::contains(ctx, b, tv)) {
                        return false;
                    }
                }
            }
        }
        true
    };

    // Value-returning beats void-returning
    if ctx.types[r2].tag == TypeTag::Void {
        return check_no_tvar_escape(ctx, inf_ctx);
    }
    if ctx.types[r1].tag == TypeTag::Void {
        return false;
    }

    let r2_u = inf_ctx.as_undet_var(ctx, r2);
    if types::is_primitive(ctx, r1) != types::is_primitive(ctx, r2_u) {
        // JLS §15.12.2.5: primitive return wins iff all result expressions are primitive;
        // reference return wins iff all result expressions are reference types.
        let (spec_ty, cloned, diags) =
            deferred_attr::attrib_speculative_with_tree(ctx, arg_tree, env, s_i);
        if deferred_attr::has_error_diag(&diags) || ctx.types[spec_ty].tag == TypeTag::Error {
            return false;
        }
        let cloned_inner = tree_info::skip_parens(&ctx.trees, cloned);
        let res_types: Vec<TypeId> = match &ctx.trees[cloned_inner].kind {
            TreeKind::MemberReference {
                mode,
                expr,
                referent_type,
                ..
            } => {
                if *mode == RefMode::New {
                    ctx.trees[*expr].ty.into_iter().collect()
                } else {
                    referent_type
                        .map(|mt| types::return_type(ctx, mt))
                        .into_iter()
                        .collect()
                }
            }
            TreeKind::Lambda { body, .. } => collect_lambda_return_expr_trees(ctx, *body)
                .into_iter()
                .filter_map(|e| ctx.trees[e].ty)
                .collect(),
            _ => Vec::new(),
        };
        if res_types.is_empty() {
            return false;
        }
        let want_prim = types::is_primitive(ctx, r1);
        let matches_kind = if want_prim {
            res_types.iter().all(|&t| types::is_primitive(ctx, t))
        } else {
            res_types.iter().all(|&t| {
                !types::is_primitive(ctx, t)
                    && ctx.types[t].tag != TypeTag::Void
                    && ctx.types[t].tag != TypeTag::Error
            })
        };
        return matches_kind && check_no_tvar_escape(ctx, inf_ctx);
    }

    if types::is_subtype(ctx, r1, r2_u) {
        return check_no_tvar_escape(ctx, inf_ctx);
    }

    // JLS §15.12.2.5: if `r1` and `r2` are both functional interface types and `arg_tree` is an
    // explicitly typed lambda, recursively check each return expression against `(r1, r2)`.
    if let TreeKind::Lambda { body, .. } = ctx.trees[inner].kind
        && types::find_descriptor_type(ctx, r1).is_some()
        && types::find_descriptor_type(ctx, r2).is_some()
    {
        let ret_exprs = collect_lambda_return_expr_trees(ctx, body);
        if !ret_exprs.is_empty()
            && ret_exprs.iter().all(|&e| {
                is_functional_expr(ctx, e)
                    && is_more_specific_functional_arg(ctx, env, e, r1, r2, inf_ctx)
            })
        {
            return check_no_tvar_escape(ctx, inf_ctx);
        }
    }

    false
}

/// Return true if `sym` is not overridden in `site` (`Resolve.notOverriddenIn`).
/// Ensures an overridden superclass method (e.g. varargs overridden by array param) is not
/// selected over the overriding subclass method.
fn not_overridden_in(ctx: &mut CompilerContext<'_>, site: TypeId, sym: SymId) -> bool {
    if ctx.syms[sym].kind != Kind::Mth
        || ctx.syms[sym].is_constructor(ctx.names.init)
        || ctx.syms[sym].is_static()
    {
        return true;
    }
    let skipped_site = types::skip_type_vars(ctx, site, false);
    let Some(site_tsym) = ctx.types[skipped_site].tsym else {
        return true;
    };
    let Some(s2) = types::implementation(ctx, sym, site_tsym, true) else {
        return true;
    };
    if s2 == sym || ctx.syms[sym].owner == ctx.syms[s2].owner {
        return true;
    }
    let sym_owner_is_intf = ctx.syms[sym]
        .owner
        .is_some_and(|o| ctx.syms[o].is_interface());
    let s2_owner_is_object = ctx.syms[s2].owner == ctx.types[ctx.symtab.object_type].tsym;
    if sym_owner_is_intf && s2_owner_is_object {
        return true;
    }
    let mt_s2 = types::member_type(ctx, site, s2);
    let mt_sym = types::member_type(ctx, site, sym);
    !types::is_subsignature(ctx, mt_s2, mt_sym)
}

/// Update `best_so_far` with newly found candidate `sym` (`Resolve.selectBest`).
#[expect(
    clippy::too_many_arguments,
    reason = "matches javac Resolve.selectBest"
)]
pub(crate) fn select_best(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    sym: SymId,
    best_so_far: SymId,
    allow_boxing: bool,
    use_varargs: bool,
) -> SymId {
    if ctx.syms[sym].kind != Kind::Mth {
        return best_so_far;
    }
    if sym == best_so_far {
        return best_so_far;
    }
    // Skip synthetic bridge methods during source overload resolution (JLS §15.12.2)
    if (ctx.syms[sym].flags & flags::BRIDGE) != 0 {
        return best_so_far;
    }
    // Skip methods overridden in `site` (e.g. superclass varargs overridden by subclass array)
    if !not_overridden_in(ctx, site, sym) {
        return best_so_far;
    }

    match check_method(
        ctx,
        env,
        site,
        sym,
        argtypes,
        typeargtypes,
        allow_boxing,
        use_varargs,
    ) {
        Ok(_) => {
            if !is_valid_sym(ctx, best_so_far) && ctx.syms[best_so_far].kind != Kind::Ambiguous {
                sym
            } else {
                most_specific(
                    ctx,
                    env,
                    site,
                    sym,
                    best_so_far,
                    argtypes,
                    allow_boxing,
                    use_varargs,
                )
            }
        }
        Err(err_sym) => {
            if is_valid_sym(ctx, best_so_far) || ctx.syms[best_so_far].kind == Kind::Ambiguous {
                best_so_far
            } else if matches!(ctx.syms[best_so_far].kind, Kind::WrongMth | Kind::Hidden)
                && matches!(ctx.syms[err_sym].kind, Kind::WrongMth | Kind::Hidden)
            {
                wrong_methods_error(ctx, vec![best_so_far, err_sym])
            } else if ctx.syms[best_so_far].kind == Kind::WrongMths
                && matches!(ctx.syms[err_sym].kind, Kind::WrongMth | Kind::Hidden)
            {
                let mut cands = Vec::new();
                if let SymKind::ResolveError(d) = &ctx.syms[best_so_far].detail {
                    cands.extend_from_slice(&d.candidates);
                }
                cands.push(err_sym);
                wrong_methods_error(ctx, cands)
            } else {
                pick_better(ctx, best_so_far, err_sym)
            }
        }
    }
}

/// Find the best matching method named `name` on `site` for a single resolution phase
/// (`Resolve.findMethod`).
#[expect(
    clippy::too_many_arguments,
    reason = "matches javac Resolve.findMethod"
)]
pub(crate) fn find_method(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    name: NameId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    allow_boxing: bool,
    use_varargs: bool,
) -> SymId {
    find_method_with_access_site(
        ctx,
        env,
        site,
        site,
        name,
        argtypes,
        typeargtypes,
        allow_boxing,
        use_varargs,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "matches javac Resolve.findMethod preserving original access site"
)]
fn find_method_with_access_site(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    access_site: TypeId,
    target_ty: TypeId,
    name: NameId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    allow_boxing: bool,
    use_varargs: bool,
) -> SymId {
    if ctx.types[target_ty].tag == TypeTag::Error {
        return ctx.symtab.err_symbol;
    }

    // Handle array types (methods of `Array` like `clone()` and `Object`)
    if ctx.types[target_ty].tag == TypeTag::Array {
        let mut best = absent_method(ctx);
        let mut visited = Vec::new();
        best = find_method_in_class(
            ctx,
            env,
            access_site,
            name,
            argtypes,
            typeargtypes,
            ctx.symtab.array_class,
            best,
            allow_boxing,
            use_varargs,
            &mut visited,
        );
        return best;
    }

    // Handle TypeVar / Captured / Wildcard -> search upper bound, preserving `access_site` so
    // private members of the upper bound remain inaccessible through a type variable (JLS §4.4, §6.6.1).
    if matches!(
        ctx.types[target_ty].tag,
        TypeTag::TypeVar | TypeTag::Wildcard | TypeTag::UndetVar
    ) {
        let ub = types::upper_bound(ctx, target_ty);
        if ub != target_ty {
            return find_method_with_access_site(
                ctx,
                env,
                access_site,
                ub,
                name,
                argtypes,
                typeargtypes,
                allow_boxing,
                use_varargs,
            );
        }
        return absent_method(ctx);
    }

    // Handle intersection types -> search class supertype first, then interfaces;
    // concrete class methods (e.g. `Object.equals`) win over abstract interface declarations
    // (matching javac `Resolve.findMethod` lines 1900-1924).
    if types::is_intersection(ctx, target_ty) {
        let mut best = absent_method(ctx);
        let mut visited = Vec::new();
        let st = types::supertype(ctx, target_ty);
        if st != ctx.symtab.no_type
            && let Some(ssym) = ctx.types[st].tsym
        {
            best = find_method_in_class(
                ctx,
                env,
                access_site,
                name,
                argtypes,
                typeargtypes,
                ssym,
                best,
                allow_boxing,
                use_varargs,
                &mut visited,
            );
        }
        let concrete = if is_valid_sym(ctx, best) && (ctx.syms[best].flags & flags::ABSTRACT) == 0 {
            Some(best)
        } else {
            None
        };
        for intf in types::interfaces(ctx, target_ty) {
            if let Some(isym) = ctx.types[intf].tsym {
                best = find_method_in_class(
                    ctx,
                    env,
                    access_site,
                    name,
                    argtypes,
                    typeargtypes,
                    isym,
                    best,
                    allow_boxing,
                    use_varargs,
                    &mut visited,
                );
                if let Some(c) = concrete
                    && best != c
                    && is_valid_sym(ctx, best)
                    && types::is_subsignature(ctx, ctx.syms[c].ty, ctx.syms[best].ty)
                {
                    best = c;
                }
            }
        }
        return best;
    }

    let Some(csym) = ctx.types[target_ty].tsym else {
        return absent_method(ctx);
    };
    let best = absent_method(ctx);
    let mut visited = Vec::new();
    find_method_in_class(
        ctx,
        env,
        access_site,
        name,
        argtypes,
        typeargtypes,
        csym,
        best,
        allow_boxing,
        use_varargs,
        &mut visited,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "recursive class hierarchy method search"
)]
fn find_method_in_class(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    name: NameId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    csym: SymId,
    mut best: SymId,
    allow_boxing: bool,
    use_varargs: bool,
    visited: &mut Vec<SymId>,
) -> SymId {
    if visited.contains(&csym) {
        return best;
    }
    visited.push(csym);
    let is_ctor = name == ctx.names.init;

    // 1. Direct methods in `csym`
    if let Some(mscope) = class_members_scope(ctx, csym) {
        let csym_is_interface = ctx.syms[csym].is_interface();
        let site_is_not_csym = ctx.types[site].tsym != Some(csym);
        let mut first = None;
        let mut rest = Vec::new();
        ctx.scopes.for_each_by_name(mscope, name, &mut |sym| {
            if ctx.syms[sym].kind == Kind::Mth {
                // Private methods on supertypes and static methods on superinterfaces are NOT
                // inherited by subtypes (`Resolve.selectBest` -> `sym.isInheritedIn`, JLS §8.2, §8.4.8, §9.2).
                let sym_is_noninherited = site_is_not_csym
                    && ((ctx.syms[sym].flags & flags::PRIVATE) != 0
                        || (ctx.syms[sym].is_static() && csym_is_interface));
                if !sym_is_noninherited {
                    if first.is_none() {
                        first = Some(sym);
                    } else {
                        rest.push(sym);
                    }
                }
            }
        });
        if let Some(first_sym) = first {
            for sym in std::iter::once(first_sym).chain(rest) {
                best = select_best(
                    ctx,
                    env,
                    site,
                    argtypes,
                    typeargtypes,
                    sym,
                    best,
                    allow_boxing,
                    use_varargs,
                );
            }
        }
    }

    // Constructors are never inherited
    if is_ctor {
        return best;
    }

    let ctype = ctx.syms[csym].ty;

    // 2. Superclass (non-interface only; interfaces fall back to `java.lang.Object` in step 4
    //    matching `Resolve.findMethod` lines 1926-1938).
    if !ctx.syms[csym].is_interface() {
        let st = types::supertype(ctx, ctype);
        if st != ctx.symtab.no_type
            && let Some(st_sym) = ctx.types[st].tsym
        {
            best = find_method_in_class(
                ctx,
                env,
                site,
                name,
                argtypes,
                typeargtypes,
                st_sym,
                best,
                allow_boxing,
                use_varargs,
                visited,
            );
        }
    }

    // 3. Superinterfaces (matching `Resolve.findMethod` lines 1900-1925: a concrete class
    //    method found in the class/superclass chain wins over an override-equivalent interface
    //    method).
    let concrete = if !ctx.syms[csym].is_interface()
        && is_valid_sym(ctx, best)
        && (ctx.syms[best].flags & flags::ABSTRACT) == 0
    {
        Some(best)
    } else {
        None
    };
    for intf in types::interfaces(ctx, ctype) {
        if let Some(isym) = ctx.types[intf].tsym {
            best = find_method_in_class(
                ctx,
                env,
                site,
                name,
                argtypes,
                typeargtypes,
                isym,
                best,
                allow_boxing,
                use_varargs,
                visited,
            );
            if let Some(c) = concrete
                && best != c
                && is_valid_sym(ctx, best)
                && types::is_subsignature(ctx, ctx.syms[c].ty, ctx.syms[best].ty)
            {
                best = c;
            }
        }
    }

    // 4. Interface fallback to `java.lang.Object` (`Resolve.findMethod` lines 1926-1938):
    // when looking up a method on an interface (not an intersection) and no interface method
    // matched, search `Object` and clone the matched symbol with `owner = csym` (the interface).
    let site_is_csym = ctx.types[site].tsym == Some(csym) || {
        let skipped = types::skip_type_vars(ctx, site, false);
        ctx.types[skipped].tsym == Some(csym)
    };
    if ctx.syms[csym].is_interface()
        && site_is_csym
        && !is_valid_sym(ctx, best)
        && ctx.syms[best].kind != Kind::Ambiguous
        && let Some(obj_sym) = ctx.types[ctx.symtab.object_type].tsym
    {
        let obj_best = find_method_in_class(
            ctx,
            env,
            site,
            name,
            argtypes,
            typeargtypes,
            obj_sym,
            best,
            allow_boxing,
            use_varargs,
            visited,
        );
        if is_valid_sym(ctx, obj_best) && ctx.syms[obj_best].owner == Some(obj_sym) {
            best = clone_sym_with_owner(ctx, obj_best, csym);
        } else {
            best = obj_best;
        }
    }

    best
}

/// Find an unqualified method call `name(args)` walking enclosing classes and static imports
/// (`Resolve.findFun`).
pub(crate) fn find_fun(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    name: NameId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    allow_boxing: bool,
    use_varargs: bool,
) -> (SymId, TypeId) {
    let mut best = absent_method(ctx);
    let mut best_site = ctx.symtab.no_type;
    let mut static_only = false;
    let mut cur_env = Some(env);
    let mut is_innermost = true;

    while let Some(e) = cur_env {
        if ctx.envs[e].outer.is_none() {
            break;
        }
        if is_static_env(ctx, e) {
            static_only = true;
        }
        let is_self_call = ctx.envs[e].info.is_self_call;
        let is_ctor_prologue = ctx.envs[e].info.is_ctor_prologue;

        if let Some(csym) = encl_class_sym(ctx, e) {
            let site = ctx.syms[csym].ty;
            // Pass the call-site `env` (not outer class `e`) so deferred arguments are
            // attributed in the inner method's lexical scope (seeing locals/params/bindings).
            let sym = find_method(
                ctx,
                env,
                site,
                name,
                argtypes,
                typeargtypes,
                allow_boxing,
                use_varargs,
            );
            if is_valid_sym(ctx, sym) {
                if !ctx.syms[sym].is_static() {
                    if static_only {
                        let se = static_error(ctx, sym);
                        best = pick_better(ctx, best, se);
                    } else if is_innermost && (is_self_call || is_ctor_prologue) {
                        let err = make_resolve_error(
                            ctx,
                            Kind::StaticErr,
                            Some(sym),
                            Vec::new(),
                            "cannot reference instance method before supertype constructor has been called",
                        );
                        return (err, site);
                    } else {
                        return (sym, site);
                    }
                } else {
                    return (sym, site);
                }
            } else {
                // JLS §15.12.1: if an enclosing class declares ANY method with `name`, do NOT
                // continue searching outer classes even if arguments didn't match!
                let prev = best;
                best = pick_better(ctx, best, sym);
                if best != prev {
                    best_site = site;
                }
                if matches!(
                    ctx.syms[sym].kind,
                    Kind::WrongMth | Kind::WrongMths | Kind::Ambiguous
                ) {
                    return (best, site);
                }
            }

            if ctx.syms[csym].is_static() {
                static_only = true;
            }
        }

        is_innermost = false;
        cur_env = ctx.envs[e].outer;
    }

    // Check static imports (`named_import_scope`, then `star_import_scope`)
    let toplevel = ctx.envs[env].toplevel;
    let (named_import_scope, star_import_scope) = match ctx.trees[toplevel].kind {
        TreeKind::CompilationUnit {
            named_import_scope,
            star_import_scope,
            ..
        } => (named_import_scope, star_import_scope),
        _ => (None, None),
    };

    for import_scope in [named_import_scope, star_import_scope]
        .into_iter()
        .flatten()
    {
        let mut import_best = absent_method(ctx);
        let mut first_origins: Vec<(SymId, SymId)> = Vec::new();
        for (sym, origin) in import_scope_symbols_with_origin(ctx, import_scope, name) {
            if ctx.syms[sym].kind == Kind::Mth {
                let effective_origin = if ctx.syms[origin].kind == Kind::Typ {
                    Some(origin)
                } else {
                    ctx.syms[sym].owner
                };
                if let Some(eo) = effective_origin
                    && !first_origins.iter().any(|&(s, _)| s == sym)
                {
                    first_origins.push((sym, eo));
                }
                let owner_site = effective_origin.map_or(ctx.symtab.no_type, |o| ctx.syms[o].ty);
                import_best = select_best(
                    ctx,
                    env,
                    owner_site,
                    argtypes,
                    typeargtypes,
                    sym,
                    import_best,
                    allow_boxing,
                    use_varargs,
                );
            }
        }
        if is_valid_sym(ctx, import_best) {
            let origin = first_origins
                .iter()
                .find(|&&(s, _)| s == import_best)
                .map(|&(_, o)| o)
                .or(ctx.syms[import_best].owner);
            let final_sym = if let Some(o) = origin
                && ctx.syms[o].kind == Kind::Typ
                && ctx.syms[import_best].owner != Some(o)
            {
                clone_sym_with_owner(ctx, import_best, o)
            } else {
                import_best
            };
            let owner_site = origin.map_or(ctx.symtab.no_type, |o| ctx.syms[o].ty);
            return (final_sym, owner_site);
        }
        best = pick_better(ctx, best, import_best);
    }

    (best, best_site)
}

// ============================================================================
// High-level 3-Phase Entry Points (`resolve_method`, `resolve_constructor`, `find_diamond`, `resolve_method_reference`)
// ============================================================================

/// 3-phase method resolution returning `SymId` (pinned cross-module contract signature).
pub(crate) fn resolve_method(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    site: TypeId,
    name: NameId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
) -> SymId {
    let res = resolve_qualified_method(ctx, pos, env, site, name, argtypes, typeargtypes, None);
    res.sym
}

/// Full 3-phase qualified method resolution (`BASIC` -> `BOX` -> `VARARITY`) with target type `pt`
/// and final `DeferredAttrMode::Check` instantiation on the winning method.
#[expect(
    clippy::too_many_arguments,
    reason = "complete 3-phase qualified method resolution"
)]
pub(crate) fn resolve_qualified_method(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    site: TypeId,
    name: NameId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    pt: Option<TypeId>,
) -> MethodResolutionResult {
    if ctx.types[site].tag == TypeTag::Error {
        return MethodResolutionResult {
            sym: ctx.symtab.err_symbol,
            mtype: ctx.symtab.err_type,
            phase: MethodResolutionPhase::Basic,
            varargs_element: None,
            inf_ctx: InferenceContext::empty(),
            site,
        };
    }

    let cache_key = (ctx.envs[env].info.speculative_implicit_lambda_depth == 0
        && name != ctx.names.init
        && matches!(
            &ctx.trees[ctx.envs[env].tree].kind,
            TreeKind::Apply { meth, args, .. }
                if args.len() == argtypes.len()
                    && ctx.trees[*meth].pos == pos
                    && matches!(ctx.trees[*meth].kind, TreeKind::Select { name: mn, .. } if mn == name)
        ))
    .then(|| ctx.canonical_tree(ctx.envs[env].tree));

    if let Some(key) = cache_key
        && let Some(&(sym, cached_site, phase)) = ctx.overload_cache.get(&key)
        && cached_site == site
    {
        return finalize_method_match(ctx, pos, env, site, sym, argtypes, typeargtypes, phase, pt);
    }

    let phases = [
        MethodResolutionPhase::Basic,
        MethodResolutionPhase::Box,
        MethodResolutionPhase::Vararity,
    ];

    let mut best_err = absent_method(ctx);
    let mut ambig_phase = MethodResolutionPhase::Basic;
    for phase in phases {
        let sym = find_method(
            ctx,
            env,
            site,
            name,
            argtypes,
            typeargtypes,
            phase.is_boxing_required(),
            phase.is_varargs_required(),
        );
        if is_valid_sym(ctx, sym) {
            if let Some(key) = cache_key {
                ctx.overload_cache.insert(key, (sym, site, phase));
            }
            return finalize_method_match(
                ctx,
                pos,
                env,
                site,
                sym,
                argtypes,
                typeargtypes,
                phase,
                pt,
            );
        }
        best_err = pick_phase_error(ctx, best_err, sym);
        if ctx.syms[sym].kind == Kind::Ambiguous {
            ambig_phase = phase;
            break;
        }
    }

    let ambig_first = if ctx.syms[best_err].kind == Kind::Ambiguous
        && let SymKind::ResolveError(ref data) = ctx.syms[best_err].detail
    {
        data.candidates
            .first()
            .copied()
            .filter(|&c| ctx.syms[c].kind == Kind::Mth)
    } else {
        None
    };
    let reported = access_base(ctx, best_err, pos, site, name, true, argtypes, typeargtypes);
    if let Some(first_cand) = ambig_first {
        return finalize_method_match(
            ctx,
            pos,
            env,
            site,
            first_cand,
            argtypes,
            typeargtypes,
            ambig_phase,
            pt,
        );
    }
    MethodResolutionResult {
        sym: reported,
        mtype: ctx.symtab.err_type,
        phase: MethodResolutionPhase::Basic,
        varargs_element: None,
        inf_ctx: InferenceContext::empty(),
        site,
    }
}

/// Full 3-phase unqualified method resolution (`BASIC` -> `BOX` -> `VARARITY`).
pub(crate) fn resolve_unqualified_method(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    name: NameId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    pt: Option<TypeId>,
) -> MethodResolutionResult {
    let cache_key = (ctx.envs[env].info.speculative_implicit_lambda_depth == 0
        && name != ctx.names.init
        && matches!(
            &ctx.trees[ctx.envs[env].tree].kind,
            TreeKind::Apply { meth, args, .. }
                if args.len() == argtypes.len()
                    && ctx.trees[*meth].pos == pos
                    && matches!(ctx.trees[*meth].kind, TreeKind::Ident { name: mn, .. } if mn == name)
        ))
    .then(|| ctx.canonical_tree(ctx.envs[env].tree));

    if let Some(key) = cache_key
        && let Some(&(sym, site, phase)) = ctx.overload_cache.get(&key)
    {
        return finalize_method_match(ctx, pos, env, site, sym, argtypes, typeargtypes, phase, pt);
    }

    let phases = [
        MethodResolutionPhase::Basic,
        MethodResolutionPhase::Box,
        MethodResolutionPhase::Vararity,
    ];

    let mut best_err = absent_method(ctx);
    let mut err_site = encl_class_sym(ctx, env).map_or(ctx.symtab.no_type, |c| ctx.syms[c].ty);
    let mut ambig_phase = MethodResolutionPhase::Basic;

    for phase in phases {
        let (sym, site) = find_fun(
            ctx,
            env,
            name,
            argtypes,
            typeargtypes,
            phase.is_boxing_required(),
            phase.is_varargs_required(),
        );
        if is_valid_sym(ctx, sym) {
            if let Some(key) = cache_key {
                ctx.overload_cache.insert(key, (sym, site, phase));
            }
            return finalize_method_match(
                ctx,
                pos,
                env,
                site,
                sym,
                argtypes,
                typeargtypes,
                phase,
                pt,
            );
        }
        let prev = best_err;
        best_err = pick_phase_error(ctx, best_err, sym);
        if best_err != prev && site != ctx.symtab.no_type {
            err_site = site;
        }
        if ctx.syms[sym].kind == Kind::Ambiguous {
            ambig_phase = phase;
            break;
        }
    }

    let ambig_first = if ctx.syms[best_err].kind == Kind::Ambiguous
        && let SymKind::ResolveError(ref data) = ctx.syms[best_err].detail
    {
        data.candidates
            .first()
            .copied()
            .filter(|&c| ctx.syms[c].kind == Kind::Mth)
    } else {
        None
    };
    let reported = access_base(
        ctx,
        best_err,
        pos,
        err_site,
        name,
        false,
        argtypes,
        typeargtypes,
    );
    if let Some(first_cand) = ambig_first {
        return finalize_method_match(
            ctx,
            pos,
            env,
            err_site,
            first_cand,
            argtypes,
            typeargtypes,
            ambig_phase,
            pt,
        );
    }
    MethodResolutionResult {
        sym: reported,
        mtype: ctx.symtab.err_type,
        phase: MethodResolutionPhase::Basic,
        varargs_element: None,
        inf_ctx: InferenceContext::empty(),
        site: err_site,
    }
}

/// Check whether the erased runtime array element type of a varargs call is accessible at `env`
/// (`Resolve.varargsAccessible`).
fn is_varargs_elem_accessible(ctx: &mut CompilerContext<'_>, env: EnvId, elem_ty: TypeId) -> bool {
    let mut t = types::erasure(ctx, elem_ty);
    while let Some(inner) = types::elemtype(ctx, t) {
        t = inner;
    }
    if ctx.types[t].tag == TypeTag::Class
        && let Some(tsym) = ctx.types[t].tsym
    {
        return is_type_accessible(ctx, env, tsym);
    }
    true
}

/// Run final `DeferredAttrMode::Check` instantiation on the winning method symbol `sym`,
/// incorporating target type `pt` and attributing all deferred arguments for real!
#[expect(
    clippy::too_many_arguments,
    reason = "finalizes winning overload with target pt"
)]
fn finalize_method_match(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    site: TypeId,
    sym: SymId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    phase: MethodResolutionPhase,
    pt: Option<TypeId>,
) -> MethodResolutionResult {
    let raw_mt_for_diag = types::member_type(ctx, site, sym);
    let inferred_tvars_str: Option<String> = if typeargtypes.is_empty()
        && let TypeKind::ForAll { ref tvars, .. } = ctx.types[raw_mt_for_diag].kind
        && !tvars.is_empty()
    {
        Some(
            tvars
                .iter()
                .map(|&t| format_type_name(ctx, t))
                .collect::<Vec<_>>()
                .join(","),
        )
    } else {
        None
    };

    let tree_pos = ctx.trees[ctx.envs[env].tree].pos;
    let check_diag_pos = if tree_pos != 0 { tree_pos } else { pos };

    let has_functional_deferred_arg = argtypes.iter().any(|&a| {
        deferred_attr::deferred_tree(ctx, a).is_some_and(|t| {
            let inner = tree_info::skip_parens(&ctx.trees, t);
            matches!(
                ctx.trees[inner].kind,
                TreeKind::Lambda { .. } | TreeKind::MemberReference { .. }
            )
        })
    });
    let should_intercept_diags = inferred_tvars_str.is_some() || has_functional_deferred_arg;

    if should_intercept_diags {
        ctx.log.push_deferred();
    }
    let errs_before = ctx.log.nerrors();
    let inst_mode = if ctx.envs[env].info.is_speculative && pt.is_some() {
        DeferredAttrMode::Speculative
    } else {
        DeferredAttrMode::Check
    };
    let inst_res = raw_instantiate(
        ctx,
        env,
        site,
        sym,
        argtypes,
        typeargtypes,
        phase.is_boxing_required(),
        phase.is_varargs_required(),
        pt,
        inst_mode,
    );
    let check_diags = if should_intercept_diags {
        ctx.log.pop_deferred()
    } else {
        Vec::new()
    };

    let (wrapped_infer_error, had_replayed_error) = finalize_method_match_diags(
        ctx,
        check_diag_pos,
        site,
        sym,
        argtypes,
        typeargtypes,
        phase,
        should_intercept_diags,
        inferred_tvars_str.as_deref(),
        errs_before,
        inst_res.is_err(),
        check_diags,
    );

    match inst_res {
        Ok((mtype, inf_ctx, varargs_element)) => {
            if phase.is_varargs_required()
                && !ctx.envs[env].info.is_speculative
                && let Some(ve) = varargs_element
                && !is_varargs_elem_accessible(ctx, env, ve)
            {
                report_inaccessible_varargs_elem(
                    ctx,
                    pos,
                    env,
                    site,
                    sym,
                    argtypes,
                    typeargtypes,
                    ve,
                );
            }
            MethodResolutionResult {
                sym,
                mtype,
                phase,
                varargs_element,
                inf_ctx,
                site,
            }
        }
        Err(msg) => {
            if !wrapped_infer_error && !had_replayed_error {
                let err_sym = wrong_method_error(ctx, sym, msg);
                let _ = access_base(
                    ctx,
                    err_sym,
                    check_diag_pos,
                    site,
                    ctx.syms[sym].name,
                    true,
                    argtypes,
                    typeargtypes,
                );
            }
            MethodResolutionResult {
                sym,
                mtype: types::member_type(ctx, site, sym),
                phase,
                varargs_element: None,
                inf_ctx: InferenceContext::empty(),
                site,
            }
        }
    }
}

#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "cold diagnostic helper for finalize_method_match"
)]
fn finalize_method_match_diags(
    ctx: &mut CompilerContext<'_>,
    check_diag_pos: Pos,
    site: TypeId,
    sym: SymId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    phase: MethodResolutionPhase,
    should_intercept_diags: bool,
    inferred_tvars_str: Option<&str>,
    errs_before: usize,
    inst_err: bool,
    check_diags: Vec<crate::util::Diagnostic>,
) -> (bool, bool) {
    let mut wrapped_infer_error = false;
    let mut had_replayed_error = ctx.log.nerrors() > errs_before;
    let any_deferred_arg_err = inst_err
        || argtypes.iter().any(|&a| {
            deferred_attr::deferred_tree(ctx, a).is_some_and(|t| {
                ctx.trees[t]
                    .ty
                    .is_some_and(|ty| ctx.types[ty].tag == TypeTag::Error)
            })
        });
    if should_intercept_diags
        && (inferred_tvars_str.is_some() || any_deferred_arg_err)
        && let Some(incompat_frag) = check_diags.iter().find_map(|d| {
            if d.kind == crate::util::DiagnosticKind::Error
                && d.key.as_deref() == Some("compiler.err.prob.found.req")
                && let Some(first_arg) = d.raw_args.first()
                && first_arg.starts_with("(compiler.misc.incompatible.")
            {
                Some(first_arg.clone())
            } else {
                None
            }
        })
    {
        let non_err: Vec<_> = check_diags
            .into_iter()
            .filter(|d| d.kind != crate::util::DiagnosticKind::Error)
            .collect();
        ctx.log.report_deferred(non_err);
        if let Some(tvars_str) = inferred_tvars_str {
            let frag = format!(
                "(compiler.misc.infer.no.conforming.assignment.exists: {tvars_str}, {incompat_frag})"
            );
            ctx.log.error(
                check_diag_pos,
                "compiler.err.prob.found.req",
                vec![frag.clone()],
                format!("incompatible types: {frag}"),
            );
        } else {
            let reason = if phase.is_varargs_required() {
                format!("(compiler.misc.varargs.argument.mismatch: {incompat_frag})")
            } else {
                format!("(compiler.misc.no.conforming.assignment.exists: {incompat_frag})")
            };
            let err_sym = wrong_method_error(ctx, sym, reason);
            let _ = access_base(
                ctx,
                err_sym,
                check_diag_pos,
                site,
                ctx.syms[sym].name,
                true,
                argtypes,
                typeargtypes,
            );
        }
        wrapped_infer_error = true;
    } else if should_intercept_diags {
        had_replayed_error |= deferred_attr::has_error_diag(&check_diags);
        ctx.log.report_deferred(check_diags);
    }
    (wrapped_infer_error, had_replayed_error)
}

#[inline(never)]
#[expect(clippy::too_many_arguments, reason = "cold varargs diagnostic helper")]
fn report_inaccessible_varargs_elem(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    site: TypeId,
    sym: SymId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    ve: TypeId,
) {
    let loc = encl_class_sym(ctx, env).unwrap_or(ctx.symtab.no_symbol);
    let frag = format!(
        "(compiler.misc.inaccessible.varargs.type: {}, {}, {})",
        format_type_name(ctx, ve),
        kind_name_key(ctx, loc),
        format_qualified_sym_name(ctx, loc)
    );
    let raw_mt = types::member_type(ctx, site, sym);
    let is_inferred_generic =
        matches!(ctx.types[raw_mt].kind, TypeKind::ForAll { .. }) && typeargtypes.is_empty();
    let va_pos = ctx.trees[ctx.envs[env].tree].pos;
    let diag_pos = if va_pos != 0 { va_pos } else { pos };
    if is_inferred_generic {
        ctx.log.error(
            diag_pos,
            "compiler.err.prob.found.req",
            vec![frag.clone()],
            format!("varargs element type is inaccessible: {frag}"),
        );
    } else {
        let formal_params = types::param_types(ctx, ctx.syms[sym].ty);
        let formals_str = if formal_params.is_empty() {
            "compiler.misc.no.args".to_owned()
        } else {
            formal_params
                .iter()
                .map(|&p| format_type_name(ctx, p))
                .collect::<Vec<_>>()
                .join(",")
        };
        let actuals_str = if argtypes.is_empty() {
            "compiler.misc.no.args".to_owned()
        } else {
            argtypes
                .iter()
                .map(|&a| format_type_name(ctx, a))
                .collect::<Vec<_>>()
                .join(",")
        };
        let owner = ctx.syms[sym].owner.unwrap_or(ctx.symtab.no_symbol);
        ctx.log.error(
            diag_pos,
            "compiler.err.cant.apply.symbol",
            vec![
                kind_name_key(ctx, sym).to_owned(),
                format_sym_name(ctx, sym),
                formals_str,
                actuals_str,
                kind_name_key(ctx, owner).to_owned(),
                format_qualified_sym_name(ctx, owner),
                frag,
            ],
            format!(
                "cannot apply method {}: varargs element type is inaccessible",
                format_sym_name(ctx, sym)
            ),
        );
    }
}

/// 3-phase constructor resolution returning `SymId` (pinned cross-module contract signature).
pub(crate) fn resolve_constructor(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    site: TypeId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
) -> SymId {
    let res = resolve_constructor_full(ctx, pos, env, site, argtypes, typeargtypes, None);
    res.sym
}

/// Full 3-phase constructor resolution (`Resolve.resolveConstructor`).
pub(crate) fn resolve_constructor_full(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    site: TypeId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    pt: Option<TypeId>,
) -> MethodResolutionResult {
    let init_name = ctx.names.init;
    resolve_qualified_method(ctx, pos, env, site, init_name, argtypes, typeargtypes, pt)
}

/// Diamond constructor inference (`new Foo<>(args)`, JLS §15.9.3 / `Resolve.findDiamond`).
///
/// Combines `csym`'s class type parameters with each constructor's own type parameters into a
/// synthetic `ForAll` method returning `csym.ty`, runs 3-phase overload resolution with target
/// type `pt`, and returns `(inferred_class_type, constructor_resolution_result)`.
pub(crate) fn find_diamond(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    raw_site: TypeId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    pt: Option<TypeId>,
) -> (TypeId, MethodResolutionResult) {
    let Some(csym) = ctx.types[raw_site].tsym else {
        let res = resolve_constructor_full(ctx, pos, env, raw_site, argtypes, typeargtypes, pt);
        return (raw_site, res);
    };
    ctx.complete(csym);
    let decl_ty = ctx.syms[csym].ty;
    let class_tvars = types::type_args(ctx, decl_ty);

    // If the class is not generic, fall back to normal constructor resolution
    if class_tvars.is_empty() {
        let res = resolve_constructor_full(ctx, pos, env, raw_site, argtypes, typeargtypes, pt);
        return (raw_site, res);
    }

    // Alpha-rename `class_tvars` to fresh TypeVars so diamond inference variables never collide
    // with rigid enclosing class type parameters when `new C<>(...)` is written inside `C<T>`.
    let fresh_class_tvars: Vec<TypeId> = class_tvars
        .iter()
        .map(|&tv| {
            let name = ctx.types[tv]
                .tsym
                .map_or(ctx.names.empty, |s| ctx.syms[s].name);
            let tsym = ctx.syms.alloc(SymData {
                kind: Kind::Typ,
                flags: 0,
                name,
                owner: Some(csym),
                ty: ctx.symtab.no_type,
                erasure_field: None,
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::TypeVariable,
            });
            let ftv = ctx.types.alloc(crate::code::TypeData {
                tag: TypeTag::TypeVar,
                tsym: Some(tsym),
                metadata: Default::default(),
                kind: TypeKind::TypeVar {
                    bound: Some(ctx.symtab.object_type),
                    lower: ctx.symtab.bot_type,
                },
            });
            ctx.syms[tsym].ty = ftv;
            ftv
        })
        .collect();
    let raw_outer = types::enclosing_type(ctx, raw_site);
    let decl_outer = types::enclosing_type(ctx, decl_ty);
    let base_outer = if ctx.types[raw_outer].tag == TypeTag::Class {
        raw_outer
    } else {
        decl_outer
    };
    let outer_from = if base_outer != decl_outer && ctx.types[decl_outer].tag == TypeTag::Class {
        types::all_params(ctx, decl_outer)
    } else {
        Vec::new()
    };
    let outer_to = if !outer_from.is_empty() {
        types::all_params(ctx, base_outer)
    } else {
        Vec::new()
    };
    for (&old_tv, &new_tv) in class_tvars.iter().zip(fresh_class_tvars.iter()) {
        let mut ub = types::upper_bound(ctx, old_tv);
        if !outer_from.is_empty() && outer_from.len() == outer_to.len() {
            ub = types::subst(ctx, ub, &outer_from, &outer_to);
        }
        let new_ub = types::subst(ctx, ub, &class_tvars, &fresh_class_tvars);
        if let TypeKind::TypeVar { ref mut bound, .. } = ctx.types[new_tv].kind {
            *bound = Some(new_ub);
        }
    }
    let fresh_decl_ty = ctx
        .types
        .alloc_class(base_outer, fresh_class_tvars.clone(), csym);

    // Collect accessible constructors of `csym`
    let mut ctors = Vec::new();
    if let Some(scope) = class_members_scope(ctx, csym) {
        ctx.scopes
            .for_each_by_name(scope, ctx.names.init, &mut |s| {
                if ctx.syms[s].kind == Kind::Mth {
                    ctors.push(s);
                }
            });
    }

    let phases = [
        MethodResolutionPhase::Basic,
        MethodResolutionPhase::Box,
        MethodResolutionPhase::Vararity,
    ];

    for phase in phases {
        let mut winning: Option<(
            SymId,
            SymId,
            TypeId,
            TypeId,
            Option<TypeId>,
            InferenceContext,
        )> = None;
        for &ctor in &ctors {
            if !is_accessible(ctx, env, decl_ty, ctor) {
                continue;
            }
            if phase.is_varargs_required() && (ctx.syms[ctor].flags & flags::VARARGS) == 0 {
                continue;
            }
            let ctor_mt = types::member_type(ctx, fresh_decl_ty, ctor);
            let (ctor_tvars, base_mt) = match &ctx.types[ctor_mt].kind {
                TypeKind::ForAll { tvars, qtype } => {
                    if !typeargtypes.is_empty() && typeargtypes.len() != tvars.len() {
                        continue;
                    }
                    (tvars.clone(), *qtype)
                }
                _ => {
                    if !typeargtypes.is_empty() {
                        continue;
                    }
                    (Vec::new(), ctor_mt)
                }
            };

            // Build synthetic diamond constructor type: `<FreshClassTVars, CtorTVars>(params) -> BaseOuter.DeclClass<FreshClassTVars>`
            let synth_params: Vec<TypeId> = types::param_types(ctx, base_mt);
            let synth_thrown: Vec<TypeId> = types::thrown_types(ctx, base_mt);
            let synth_base = ctx.types.alloc_method(
                synth_params.clone(),
                fresh_decl_ty,
                synth_thrown,
                ctx.symtab.method_class,
            );

            // If explicit constructor typeargs were given, substitute them first so only fresh_class_tvars are inferred
            let (infer_tvars, synth_qtype) = if !typeargtypes.is_empty() {
                let sub = types::subst(ctx, synth_base, &ctor_tvars, typeargtypes);
                (fresh_class_tvars.clone(), sub)
            } else {
                let mut all_tvars = fresh_class_tvars.clone();
                all_tvars.extend_from_slice(&ctor_tvars);
                (all_tvars, synth_base)
            };
            let synth_forall = ctx.types.alloc_forall(infer_tvars, synth_qtype);

            // Check applicability speculatively first
            let mut dctx = DeferredAttrContext::new(DeferredAttrMode::Speculative, ctor, phase);
            let fixed_len = if phase.is_varargs_required() {
                synth_params.len().saturating_sub(1)
            } else {
                synth_params.len()
            };
            let va_elem_raw = if phase.is_varargs_required() {
                synth_params.last().and_then(|&p| types::elemtype(ctx, p))
            } else {
                None
            };
            for (i, &at) in argtypes.iter().enumerate() {
                if let Some(tree) = deferred_attr::deferred_tree(ctx, at) {
                    let f = if i < fixed_len {
                        synth_params[i]
                    } else if let Some(ve) = va_elem_raw {
                        ve
                    } else {
                        continue;
                    };
                    dctx.add_deferred(tree, env, f);
                }
            }
            let dctx_opt = if dctx.is_empty() {
                None
            } else {
                Some(&mut dctx)
            };

            let _suppress_prop = deferred_attr::SuppressVarPropagationGuard::push();
            if let Ok((inst_synth, inf_ctx)) = infer::instantiate_method(
                ctx,
                synth_forall,
                argtypes,
                &[],
                pt,
                phase.is_boxing_required(),
                phase.is_varargs_required(),
                dctx_opt,
                None,
            ) {
                let inferred_class_ty = types::return_type(ctx, inst_synth);
                let va_elem = if phase.is_varargs_required() {
                    types::param_types(ctx, inst_synth)
                        .last()
                        .and_then(|&last| types::elemtype(ctx, last))
                } else {
                    None
                };
                // Synthesize a temporary MethodSymbol with `synth_forall` (matching
                // `Resolve.findDiamond` line 3073) so `most_specific` compares the
                // generic diamond constructors `<T> C(T)` vs `<T> C(Number)` rather than
                // the target-instantiated `C<Integer>(Integer)` vs `C<Integer>(Number)`!
                let mut synth_data = ctx.syms[ctor].clone();
                synth_data.ty = synth_forall;
                let synth_sym = ctx.syms.alloc(synth_data);

                if let Some((_, prev_synth_sym, ..)) = winning {
                    let chosen = most_specific(
                        ctx,
                        env,
                        decl_ty,
                        synth_sym,
                        prev_synth_sym,
                        argtypes,
                        phase.is_boxing_required(),
                        phase.is_varargs_required(),
                    );
                    if chosen == synth_sym {
                        winning = Some((
                            ctor,
                            synth_sym,
                            inferred_class_ty,
                            inst_synth,
                            va_elem,
                            inf_ctx,
                        ));
                    }
                } else {
                    winning = Some((
                        ctor,
                        synth_sym,
                        inferred_class_ty,
                        inst_synth,
                        va_elem,
                        inf_ctx,
                    ));
                }
            }
        }

        if let Some((ctor, synth_sym, spec_inferred_class_ty, _spec_mt, _va, _ic)) = winning {
            // Finalize the winning synthetic diamond constructor directly in `Check` mode
            // (1:1 with OpenJDK `Attr.visitNewClass` lines 2869-2890: `checkId(tree, site, constructor, ...)`).
            // Attributing deferred arguments against `synth_sym` on `fresh_decl_ty` with `pt` ensures
            // they see the inferred parameterized formal types BEFORE any JLS §15.12.2.6 unchecked
            // return-type erasure turns the diamond result into a raw type.
            // Anonymous diamond classes (`new C<>(...) { ... }`) must solve their class type
            // variables immediately because `Attr::visitNewClass` enters the anonymous subclass
            // body right after `find_diamond` returns.
            let is_anon_diamond = matches!(
                ctx.trees[ctx.envs[env].tree].kind,
                TreeKind::NewClass { def: Some(_), .. }
            );
            let _suppress_anon_prop =
                is_anon_diamond.then(deferred_attr::SuppressVarPropagationGuard::push);
            let mut final_res = finalize_method_match(
                ctx,
                pos,
                env,
                fresh_decl_ty,
                synth_sym,
                argtypes,
                &[],
                phase,
                pt,
            );
            let final_class_ty = if ctx.types[final_res.mtype].tag == TypeTag::Method {
                types::return_type(ctx, final_res.mtype)
            } else {
                spec_inferred_class_ty
            };
            final_res.sym = ctor;
            if let TypeKind::Method(ref m) = ctx.types[final_res.mtype].kind {
                let args = m.argtypes.clone();
                let thrown = m.thrown.clone();
                final_res.mtype = ctx.types.alloc_method(
                    args,
                    ctx.symtab.void_type,
                    thrown,
                    ctx.symtab.method_class,
                );
            }
            return (final_class_ty, final_res);
        }
    }

    // Fallback error reporting
    let res = resolve_constructor_full(ctx, pos, env, raw_site, argtypes, typeargtypes, pt);
    (raw_site, res)
}

/// Resolve a method or constructor reference (`expr::name` or `Type::new`) against functional
/// descriptor `desc_type` (`Resolve.resolveMethodReference`, JLS §15.13.1).
#[expect(
    clippy::too_many_arguments,
    reason = "complete JLS 15.13.1 method reference resolution"
)]
pub(crate) fn resolve_method_reference(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    mode: RefMode,
    recv_is_type: bool,
    recv_is_super: bool,
    site: TypeId,
    name: NameId,
    typeargtypes: &[TypeId],
    desc_type: TypeId,
) -> MethodRefResolution {
    // Referent resolution inside a method reference must solve its own type variables against
    // the descriptor rather than propagating them into an enclosing poly call's inference context.
    let _suppress_prop = deferred_attr::SuppressVarPropagationGuard::push();
    // Capture wildcard receiver types for bound instance method references
    // (`Resolve.getMemberReference:3090`, e.g. `Constructor<?> c; c::newInstance`).
    let site = if !recv_is_type && ctx.types[site].tag == TypeTag::Class {
        types::capture(ctx, site)
    } else {
        site
    };
    let desc_params = types::param_types(ctx, desc_type);
    let desc_ret = types::return_type(ctx, desc_type);
    let pt = if ctx.types[desc_ret].tag == TypeTag::Void {
        None
    } else {
        Some(desc_ret)
    };

    // Case 1: Array constructor reference `T[]::new`
    if mode == RefMode::New && ctx.types[site].tag == TypeTag::Array {
        let int_t = ctx.symtab.int_type;
        let mtype = ctx
            .types
            .alloc_method(vec![int_t], site, Vec::new(), ctx.symtab.method_class);
        if desc_params.len() != 1 || !types::is_convertible(ctx, desc_params[0], int_t, &mut false)
        {
            ctx.log.error(
                pos,
                "compiler.err.cant.apply.symbol",
                vec![
                    "new".to_owned(),
                    "array constructor takes single int parameter".to_owned(),
                ],
                "invalid array constructor reference".to_owned(),
            );
        }
        return MethodRefResolution {
            sym: ctx.symtab.array_class,
            mtype,
            ref_kind: ReferenceKind::ArrayCtor,
            overload_kind: OverloadKind::Unoverloaded,
            varargs_element: None,
        };
    }

    // Case 2: Class constructor reference `ClassName::new`
    if mode == RefMode::New {
        // JLS §15.13.1: raw class constructor reference cannot have explicit type arguments
        if types::is_raw(ctx, site) && !typeargtypes.is_empty() {
            ctx.log.error(
                pos,
                "compiler.err.invalid.mref",
                vec!["kindname.constructor".to_owned()],
                "invalid constructor reference: raw type cannot have explicit type arguments"
                    .to_owned(),
            );
            return MethodRefResolution {
                sym: ctx.symtab.err_symbol,
                mtype: ctx.symtab.err_type,
                ref_kind: ReferenceKind::Toplevel,
                overload_kind: OverloadKind::Error,
                varargs_element: None,
            };
        }
        // JLS §15.13.1: wildcard type argument is not allowed in class constructor reference
        if types::type_args(ctx, site)
            .iter()
            .any(|&ta| ctx.types[ta].tag == TypeTag::Wildcard)
        {
            ctx.log.error(
                pos,
                "compiler.err.type.found.req",
                vec![format_type_name(ctx, site), "kindname.class".to_owned()],
                "unexpected type: wildcard cannot be instantiated in constructor reference"
                    .to_owned(),
            );
            return MethodRefResolution {
                sym: ctx.symtab.err_symbol,
                mtype: ctx.symtab.err_type,
                ref_kind: ReferenceKind::Toplevel,
                overload_kind: OverloadKind::Error,
                varargs_element: None,
            };
        }
        let csym = ctx.types[site].tsym.unwrap_or(ctx.symtab.no_symbol);
        let is_inner_nonstatic = csym != ctx.symtab.no_symbol
            && !ctx.syms[csym].is_static()
            && ctx.syms[csym]
                .owner
                .is_some_and(|o| matches!(ctx.syms[o].detail, SymKind::Class(_)));
        let ref_kind = if is_inner_nonstatic {
            ReferenceKind::ImplicitInner
        } else {
            ReferenceKind::Toplevel
        };

        // Handle diamond / raw constructor reference `ArrayList::new` when target returns `ArrayList<String>`
        let target_site = if types::is_raw(ctx, site) && pt.is_some() {
            let (inferred_ty, res) =
                find_diamond(ctx, pos, env, site, &desc_params, typeargtypes, pt);
            let _ = inferred_ty;
            let overload_kind = classify_overload_kind(ctx, site, ctx.names.init);
            return MethodRefResolution {
                sym: res.sym,
                mtype: res.mtype,
                ref_kind,
                overload_kind,
                varargs_element: res.varargs_element,
            };
        } else {
            site
        };

        let res =
            resolve_constructor_full(ctx, pos, env, target_site, &desc_params, typeargtypes, pt);
        let overload_kind = classify_overload_kind(ctx, target_site, ctx.names.init);
        return MethodRefResolution {
            sym: res.sym,
            mtype: res.mtype,
            ref_kind,
            overload_kind,
            varargs_element: res.varargs_element,
        };
    }

    // Case 3: Method reference (`expr::m`, `super::m`, `Type::m`)
    let overload_kind = classify_overload_kind(ctx, site, name);

    if !recv_is_type {
        // Bound (`expr::m`) or Super (`super::m`)
        ctx.log.push_deferred();
        let res =
            resolve_qualified_method(ctx, pos, env, site, name, &desc_params, typeargtypes, pt);
        let bound_diags = ctx.log.pop_deferred();
        if !is_valid_sym(ctx, res.sym) {
            if matches!(ctx.syms[res.sym].kind, Kind::AbsentMth | Kind::AbsentVar) {
                ctx.log.error(
                    pos,
                    "compiler.err.invalid.mref",
                    vec!["kindname.method".to_owned()],
                    format!(
                        "invalid method reference: cannot find symbol {} in {}",
                        ctx.names.as_str(name),
                        format_type_name(ctx, site)
                    ),
                );
            } else {
                ctx.log.report_deferred(bound_diags);
            }
            return MethodRefResolution {
                sym: res.sym,
                mtype: res.mtype,
                ref_kind: ReferenceKind::Bound,
                overload_kind: OverloadKind::Error,
                varargs_element: None,
            };
        }
        ctx.log.report_deferred(bound_diags);
        // JLS §15.13.1: a static method cannot be referenced via an expression receiver (`expr::staticMethod`).
        if !recv_is_super && ctx.syms[res.sym].is_static() {
            ctx.log.error(
                pos,
                "compiler.err.prob.found.req",
                vec![format!(
                    "(compiler.misc.invalid.mref: kindname.method, (compiler.misc.static.bound.mref: {}))",
                    ctx.names.as_str(name)
                )],
                format!(
                    "incompatible types: invalid method reference (static method {} cannot be referenced from expression)",
                    ctx.names.as_str(name)
                ),
            );
            return MethodRefResolution {
                sym: ctx.symtab.err_symbol,
                mtype: ctx.symtab.err_type,
                ref_kind: ReferenceKind::Static,
                overload_kind: OverloadKind::Error,
                varargs_element: None,
            };
        }
        let ref_kind = if recv_is_super {
            ReferenceKind::Super
        } else {
            ReferenceKind::Bound
        };
        return MethodRefResolution {
            sym: res.sym,
            mtype: res.mtype,
            ref_kind,
            overload_kind,
            varargs_element: res.varargs_element,
        };
    }

    // Receiver is a ReferenceType `T::m` (JLS §15.13.1):
    // Two searches:
    //   Search 1 (static): T.m(p1, ..., pn)
    //   Search 2 (unbound instance): if n >= 1 and p1 is compatible with T, p1.m(p2, ..., pn)
    ctx.log.push_deferred();
    let static_res =
        resolve_qualified_method(ctx, pos, env, site, name, &desc_params, typeargtypes, pt);
    let static_diags = ctx.log.pop_deferred();
    let static_ok = is_valid_sym(ctx, static_res.sym)
        && ctx.syms[static_res.sym].is_static()
        && !deferred_attr::has_error_diag(&static_diags);

    let mut unbound_ok = false;
    let mut unbound_res: Option<MethodResolutionResult> = None;
    let mut second_lookup_site: Option<(TypeId, &[TypeId])> = None;
    if let Some((&first_param, rest_params)) = desc_params.split_first() {
        let erased_fp = types::erasure(ctx, first_param);
        let erased_site = types::erasure(ctx, site);
        let compat = types::is_subtype(ctx, first_param, site)
            || types::is_subtype(ctx, erased_fp, erased_site);
        if compat {
            let site_is_unparam_decl = ctx.types[site]
                .tsym
                .is_some_and(|s| ctx.syms[s].ty == site && !types::type_args(ctx, site).is_empty());
            let lookup_site = if types::is_raw(ctx, site) || site_is_unparam_decl {
                ctx.types[site]
                    .tsym
                    .and_then(|s| types::as_super(ctx, first_param, s))
                    .unwrap_or(first_param)
            } else {
                site
            };
            let lookup_site = if ctx.types[lookup_site].tag == TypeTag::Class {
                types::capture(ctx, lookup_site)
            } else {
                lookup_site
            };
            second_lookup_site = Some((lookup_site, rest_params));
            ctx.log.push_deferred();
            let ures = resolve_qualified_method(
                ctx,
                pos,
                env,
                lookup_site,
                name,
                rest_params,
                typeargtypes,
                pt,
            );
            let udiags = ctx.log.pop_deferred();
            if is_valid_sym(ctx, ures.sym)
                && !ctx.syms[ures.sym].is_static()
                && !deferred_attr::has_error_diag(&udiags)
            {
                unbound_ok = true;
                unbound_res = Some(ures);
            }
        }
    }

    // JLS §15.13.1: first search succeeds only if NO non-static method is applicable for second search;
    // second search succeeds only if NO static method is applicable for first search.
    let mixed_conflict_on_first = static_ok
        && !unbound_ok
        && second_lookup_site.is_some_and(|(ls, rp)| {
            has_applicable_method_with_staticness(ctx, env, ls, name, rp, typeargtypes, false)
        });
    let mixed_conflict_on_second = unbound_ok
        && !static_ok
        && has_applicable_method_with_staticness(
            ctx,
            env,
            site,
            name,
            &desc_params,
            typeargtypes,
            true,
        );

    if mixed_conflict_on_first || mixed_conflict_on_second {
        ctx.log.error(
            pos,
            "compiler.err.prob.found.req",
            vec![format!(
                "(compiler.misc.invalid.mref: kindname.method, (compiler.misc.ref.ambiguous: {}))",
                ctx.names.as_str(name)
            )],
            format!(
                "incompatible types: invalid method reference ({} matches both static and instance methods)",
                ctx.names.as_str(name)
            ),
        );
        return MethodRefResolution {
            sym: ctx.symtab.err_symbol,
            mtype: ctx.symtab.err_type,
            ref_kind: ReferenceKind::Static,
            overload_kind: OverloadKind::Error,
            varargs_element: None,
        };
    }

    if static_ok && unbound_ok {
        ctx.log.error(
            pos,
            "compiler.err.ref.ambiguous",
            vec![ctx.names.as_str(name).to_owned()],
            format!(
                "reference to {} is ambiguous (matches both static and instance methods)",
                ctx.names.as_str(name)
            ),
        );
        return MethodRefResolution {
            sym: ctx.symtab.err_symbol,
            mtype: ctx.symtab.err_type,
            ref_kind: ReferenceKind::Static,
            overload_kind: OverloadKind::Error,
            varargs_element: None,
        };
    }
    if static_ok {
        // JLS §15.13.1: static method cannot be referenced via an explicitly parameterized type qualifier
        if types::is_parameterized(ctx, site)
            && ctx.types[site].tsym.is_none_or(|s| site != ctx.syms[s].ty)
        {
            ctx.log.error(
                pos,
                "compiler.err.invalid.mref",
                vec!["kindname.method".to_owned()],
                format!(
                    "invalid method reference: static method {} referenced through parameterized qualifier {}",
                    ctx.names.as_str(name),
                    format_type_name(ctx, site)
                ),
            );
            return MethodRefResolution {
                sym: ctx.symtab.err_symbol,
                mtype: ctx.symtab.err_type,
                ref_kind: ReferenceKind::Static,
                overload_kind: OverloadKind::Error,
                varargs_element: None,
            };
        }
        return MethodRefResolution {
            sym: static_res.sym,
            mtype: static_res.mtype,
            ref_kind: ReferenceKind::Static,
            overload_kind,
            varargs_element: static_res.varargs_element,
        };
    }
    if let Some(ures) = unbound_res {
        return MethodRefResolution {
            sym: ures.sym,
            mtype: ures.mtype,
            ref_kind: ReferenceKind::Unbound,
            overload_kind,
            varargs_element: ures.varargs_element,
        };
    }

    // Neither succeeded: report diagnostic
    ctx.log.report_deferred(static_diags);
    if ctx.log.nerrors() == 0 {
        ctx.log.error(
            pos,
            "compiler.err.cant.resolve.location",
            vec![
                ctx.names.as_str(name).to_owned(),
                format_type_name(ctx, site),
            ],
            format!(
                "invalid method reference: cannot find symbol {} in {}",
                ctx.names.as_str(name),
                format_type_name(ctx, site)
            ),
        );
    }
    MethodRefResolution {
        sym: ctx.symtab.err_symbol,
        mtype: ctx.symtab.err_type,
        ref_kind: ReferenceKind::Static,
        overload_kind: OverloadKind::Error,
        varargs_element: None,
    }
}

/// Check whether `site` has at least one accessible method named `name` with `is_static() == want_static`
/// that is applicable to `(argtypes, typeargtypes)` in any resolution phase (JLS §15.13.1).
fn has_applicable_method_with_staticness(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    site: TypeId,
    name: NameId,
    argtypes: &[TypeId],
    typeargtypes: &[TypeId],
    want_static: bool,
) -> bool {
    let members = types::members_closure_symbols(ctx, site, false);
    for sym in members {
        if ctx.syms[sym].kind != Kind::Mth
            || ctx.syms[sym].name != name
            || ctx.syms[sym].is_static() != want_static
            || (ctx.syms[sym].flags & (flags::BRIDGE | flags::SYNTHETIC)) != 0
        {
            continue;
        }
        if !is_accessible(ctx, env, site, sym) {
            continue;
        }
        for (allow_boxing, use_varargs) in [(false, false), (true, false), (true, true)] {
            ctx.log.push_deferred();
            let ok = check_method(
                ctx,
                env,
                site,
                sym,
                argtypes,
                typeargtypes,
                allow_boxing,
                use_varargs,
            )
            .is_ok();
            let diags = ctx.log.pop_deferred();
            if ok && !deferred_attr::has_error_diag(&diags) {
                return true;
            }
        }
    }
    false
}

/// Classify whether `site` has 0 (`Error`), 1 non-generic (`Unoverloaded`), or multiple/generic
/// (`Overloaded`) methods named `name` (JLS §15.13.1 exact vs inexact method references).
fn classify_overload_kind(
    ctx: &mut CompilerContext<'_>,
    site: TypeId,
    name: NameId,
) -> OverloadKind {
    let Some(csym) = ctx.types[site].tsym else {
        return OverloadKind::Error;
    };
    let mut count = 0usize;
    let mut has_generic_or_varargs = false;
    let mut visited = Vec::new();
    count_methods_by_name(
        ctx,
        csym,
        name,
        &mut count,
        &mut has_generic_or_varargs,
        &mut visited,
    );
    if count == 0 {
        OverloadKind::Error
    } else if count == 1 && !has_generic_or_varargs {
        OverloadKind::Unoverloaded
    } else {
        OverloadKind::Overloaded
    }
}

fn count_methods_by_name(
    ctx: &mut CompilerContext<'_>,
    csym: SymId,
    name: NameId,
    count: &mut usize,
    has_generic_or_varargs: &mut bool,
    visited: &mut Vec<SymId>,
) {
    if visited.contains(&csym) {
        return;
    }
    visited.push(csym);
    if let Some(mscope) = class_members_scope(ctx, csym) {
        ctx.scopes.for_each_by_name(mscope, name, &mut |sym| {
            if ctx.syms[sym].kind == Kind::Mth && (ctx.syms[sym].flags & flags::BRIDGE) == 0 {
                *count += 1;
                if matches!(ctx.types[ctx.syms[sym].ty].kind, TypeKind::ForAll { .. })
                    || (ctx.syms[sym].flags & flags::VARARGS) != 0
                {
                    *has_generic_or_varargs = true;
                }
            }
        });
    }
    if name == ctx.names.init {
        return;
    }
    let ctype = ctx.syms[csym].ty;
    let st = types::supertype(ctx, ctype);
    if st != ctx.symtab.no_type
        && let Some(st_sym) = ctx.types[st].tsym
    {
        count_methods_by_name(ctx, st_sym, name, count, has_generic_or_varargs, visited);
    }
    for intf in types::interfaces(ctx, ctype) {
        if let Some(isym) = ctx.types[intf].tsym {
            count_methods_by_name(ctx, isym, name, count, has_generic_or_varargs, visited);
        }
    }
}

// ============================================================================
// High-Level Resolve + Diagnostic Reporting (`resolve_ident`, `resolve_self`, `access_base`)
// ============================================================================

/// Resolve an identifier and report exact javac diagnostics on failure (`Resolve.resolveIdent`).
pub(crate) fn resolve_ident(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    name: NameId,
    kind: KindSelector,
) -> SymId {
    let sym = find_ident(ctx, env, name, kind);
    if is_valid_sym(ctx, sym) {
        return sym;
    }
    let site = encl_class_sym(ctx, env).map_or(ctx.symtab.no_type, |c| ctx.syms[c].ty);
    access_base(ctx, sym, pos, site, name, false, &[], &[])
}

/// Report an access error for an inaccessible type symbol `sym` (`Resolve.reportAccess`).
pub(crate) fn report_inaccessible_type(ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) {
    let ae = access_error(ctx, sym);
    let name = ctx.syms[sym].name;
    let site = ctx.syms[sym]
        .owner
        .map_or(ctx.symtab.no_type, |o| ctx.syms[o].ty);
    access_base(ctx, ae, pos, site, name, false, &[], &[]);
}

/// Resolve `this` or `super` in `env` (`Resolve.resolveSelf`).
pub(crate) fn resolve_self(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    csym: SymId,
    name: NameId,
) -> SymId {
    let mut cur_env = Some(env);
    let mut static_only = false;
    while let Some(e) = cur_env {
        if ctx.envs[e].outer.is_none() {
            break;
        }
        if is_static_env(ctx, e) {
            static_only = true;
        }
        if let Some(ec) = encl_class_sym(ctx, e)
            && ec == csym
        {
            if static_only {
                let nstr = ctx.names.as_str(name).to_owned();
                ctx.log.error(
                    pos,
                    "compiler.err.non-static.cant.be.ref",
                    vec!["kindname.variable".to_owned(), nstr.clone()],
                    format!(
                        "non-static variable {nstr} cannot be referenced from a static context"
                    ),
                );
                return ctx.symtab.err_symbol;
            }
            if ctx.envs[e].info.is_self_call || ctx.envs[e].info.is_ctor_prologue {
                ctx.log.error(
                    pos,
                    "compiler.err.cant.ref.before.ctor.called",
                    vec![ctx.names.as_str(name).to_owned()],
                    format!(
                        "cannot reference {} before supertype constructor has been called",
                        ctx.names.as_str(name)
                    ),
                );
                return ctx.symtab.err_symbol;
            }
            return csym;
        }
        if let Some(ec) = encl_class_sym(ctx, e)
            && ctx.syms[ec].is_static()
        {
            static_only = true;
        }
        cur_env = ctx.envs[e].outer;
    }

    ctx.log.error(
        pos,
        "compiler.err.not.encl.class",
        vec![format_sym_name(ctx, csym)],
        format!("not an enclosing class: {}", format_sym_name(ctx, csym)),
    );
    ctx.symtab.err_symbol
}

/// Check that an unqualified instantiation `new Inner(...)` of a non-static inner class
/// has an accessible, post-`super()` enclosing instance of `encl_sym` (`Attr.checkNewInnerClass`).
pub(crate) fn check_enclosing_instance(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    encl_sym: SymId,
) {
    let mut cur_env = Some(env);
    let mut static_only = false;
    while let Some(e) = cur_env {
        if ctx.envs[e].outer.is_none() {
            break;
        }
        if is_static_env(ctx, e) {
            static_only = true;
        }
        if let Some(ec) = encl_class_sym(ctx, e)
            && (ec == encl_sym || types::is_subclass(ctx, ec, encl_sym))
        {
            if static_only {
                ctx.log.error(
                    pos,
                    "compiler.err.non-static.cant.be.ref",
                    vec!["kindname.variable".to_owned(), "this".to_owned()],
                    "non-static variable this cannot be referenced from a static context"
                        .to_owned(),
                );
            } else if ctx.envs[e].info.is_self_call || ctx.envs[e].info.is_ctor_prologue {
                ctx.log.error(
                    pos,
                    "compiler.err.cant.ref.before.ctor.called",
                    vec!["this".to_owned()],
                    "cannot reference this before supertype constructor has been called".to_owned(),
                );
            }
            return;
        }
        if let Some(ec) = encl_class_sym(ctx, e)
            && ctx.syms[ec].is_static()
        {
            static_only = true;
        }
        cur_env = ctx.envs[e].outer;
    }
}

/// Report a `ResolveError` sentinel symbol using exact javac diagnostic keys (`Resolve.accessBase`).
#[expect(
    clippy::too_many_arguments,
    reason = "matches javac Resolve.accessBase diagnostic reporting"
)]
pub(crate) fn access_base(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    pos: Pos,
    site: TypeId,
    name: NameId,
    qualified: bool,
    argtypes: &[TypeId],
    _typeargtypes: &[TypeId],
) -> SymId {
    if is_valid_sym(ctx, sym) || ctx.syms[sym].kind == Kind::Err {
        return sym;
    }

    // Suppress cascading errors if `site` or any argtype is already erroneous
    if (site != ctx.symtab.no_type && ctx.types[site].tag == TypeTag::Error)
        || argtypes.iter().any(|&t| ctx.types[t].tag == TypeTag::Error)
    {
        return ctx.symtab.err_symbol;
    }

    let name_str = ctx.names.as_str(name).to_owned();
    let site_str = if site != ctx.symtab.no_type {
        format_type_name(ctx, site)
    } else {
        String::new()
    };

    let (kind, err_sym, candidates, msg) = match &ctx.syms[sym].detail {
        SymKind::ResolveError(d) => (
            ctx.syms[sym].kind,
            d.sym,
            d.candidates.clone(),
            d.message.clone(),
        ),
        _ => (ctx.syms[sym].kind, None, Vec::new(), String::new()),
    };

    match kind {
        Kind::Hidden => {
            let target_name = err_sym.map_or_else(
                || name_str.clone(),
                |s| match ctx.syms[s].kind {
                    Kind::Mth => format_method_sig_with_tvars(ctx, s, true),
                    Kind::Typ => format_qualified_sym_name(ctx, s),
                    _ => format_sym_name(ctx, s),
                },
            );
            let access_flags = err_sym.map_or(0, |s| ctx.syms[s].flags & flags::ACCESS_FLAGS);
            let owner_name = err_sym
                .and_then(|s| ctx.syms[s].owner)
                .map_or_else(|| site_str.clone(), |o| format_owner_for_diag(ctx, o));
            if access_flags == flags::PUBLIC {
                ctx.log.error(
                    pos,
                    "compiler.err.not.def.access.class.intf.cant.access",
                    vec![target_name.clone(), owner_name.clone()],
                    format!("{target_name} in {owner_name} is defined in an inaccessible class or interface"),
                );
            } else if access_flags == flags::PRIVATE || access_flags == flags::PROTECTED {
                let access_str =
                    err_sym.map_or("private", |s| format_access_modifier(ctx.syms[s].flags));
                ctx.log.error(
                    pos,
                    "compiler.err.report.access",
                    vec![
                        target_name.clone(),
                        access_str.to_owned(),
                        owner_name.clone(),
                    ],
                    format!("{target_name} has {access_str} access in {owner_name}"),
                );
            } else {
                ctx.log.error(
                    pos,
                    "compiler.err.not.def.public.cant.access",
                    vec![target_name.clone(), owner_name.clone()],
                    format!("{target_name} is not public in {owner_name}; cannot be accessed from outside package"),
                );
            }
        }
        Kind::StaticErr => {
            if msg.contains("before supertype constructor") {
                let target_disp = err_sym.map_or_else(
                    || name_str.clone(),
                    |s| match ctx.syms[s].kind {
                        Kind::Mth => format_method_sig(ctx, s),
                        _ => format_sym_name(ctx, s),
                    },
                );
                ctx.log.error(
                    pos,
                    "compiler.err.cant.ref.before.ctor.called",
                    vec![target_disp.clone()],
                    format!("cannot reference {target_disp} before supertype constructor has been called"),
                );
            } else {
                let (kname, sdisp) = err_sym.map_or_else(
                    || ("kindname.variable", name_str.clone()),
                    |s| {
                        let d = match ctx.syms[s].kind {
                            Kind::Mth => format_method_sig_with_tvars(ctx, s, true),
                            Kind::Typ => format_qualified_sym_name(ctx, s),
                            _ => format_sym_name(ctx, s),
                        };
                        (kind_name_key(ctx, s), d)
                    },
                );
                ctx.log.error(
                    pos,
                    "compiler.err.non-static.cant.be.ref",
                    vec![kname.to_owned(), sdisp.clone()],
                    format!("non-static symbol {sdisp} cannot be referenced from a static context"),
                );
            }
        }
        Kind::Ambiguous => {
            let sym_for_diag = |s: SymId| -> (String, String, String) {
                let k = kind_name_key(ctx, s).to_owned();
                let sig = match ctx.syms[s].kind {
                    Kind::Mth => format_method_sig_with_tvars(ctx, s, true),
                    Kind::Typ => format_qualified_sym_name(ctx, s),
                    _ => format_sym_name(ctx, s),
                };
                let owner = ctx.syms[s]
                    .owner
                    .map_or_else(|| site_str.clone(), |o| format_owner_for_diag(ctx, o));
                (k, sig, owner)
            };
            if candidates.len() >= 2 {
                let (k1, s1, o1) = sym_for_diag(candidates[0]);
                let (k2, s2, o2) = sym_for_diag(candidates[1]);
                let ref_name = if name == ctx.names.init {
                    ctx.syms[candidates[0]]
                        .owner
                        .map_or_else(|| name_str.clone(), |o| format_sym_name(ctx, o))
                } else {
                    name_str.clone()
                };
                ctx.log.error(
                    pos,
                    "compiler.err.ref.ambiguous",
                    vec![ref_name.clone(), k1, s1, o1, k2, s2, o2],
                    format!("reference to {ref_name} is ambiguous"),
                );
            } else {
                ctx.log.error(
                    pos,
                    "compiler.err.ref.ambiguous",
                    vec![name_str.clone()],
                    format!("reference to {name_str} is ambiguous"),
                );
            }
        }
        Kind::WrongMth => {
            let msym = err_sym.unwrap_or(ctx.symtab.no_symbol);
            let m_kind = if msym != ctx.symtab.no_symbol {
                kind_name_key(ctx, msym)
            } else if name == ctx.names.init {
                "kindname.constructor"
            } else {
                "kindname.method"
            };
            let m_name = if name == ctx.names.init {
                ctx.syms[msym]
                    .owner
                    .map_or_else(|| name_str.clone(), |o| format_sym_name(ctx, o))
            } else {
                name_str.clone()
            };
            let owner_sym = ctx.syms[msym].owner;
            let (owner_kind, owner_disp) = if let Some(o) = owner_sym {
                let ot = ctx.syms[o].ty;
                (kind_name_key(ctx, o).to_owned(), format_type_name(ctx, ot))
            } else if site != ctx.symtab.no_type {
                (type_kind_name_key(ctx, site).to_owned(), site_str.clone())
            } else {
                ("kindname.class".to_owned(), site_str.clone())
            };
            let is_noargs_key = msg.starts_with("(compiler.misc.wrong.number.type.args:")
                || msg.starts_with("(compiler.misc.explicit.param.do.not.conform.to.bounds:");
            if is_noargs_key {
                ctx.log.error(
                    pos,
                    "compiler.err.cant.apply.symbol.noargs",
                    vec![
                        m_kind.to_owned(),
                        m_name.clone(),
                        owner_kind,
                        owner_disp.clone(),
                        msg.clone(),
                    ],
                    format!("method {m_name} in {owner_disp} cannot be applied: {msg}"),
                );
            } else {
                let mut captures = Vec::new();
                let formal_params = if msym != ctx.symtab.no_symbol {
                    let mt = if site != ctx.symtab.no_type {
                        let raw_mt = types::member_type(ctx, site, msym);
                        source_constructor_type(ctx, msym, raw_mt)
                    } else {
                        ctx.syms[msym].ty
                    };
                    types::param_types(ctx, mt)
                } else {
                    Vec::new()
                };
                let formals_str = if formal_params.is_empty() {
                    "compiler.misc.no.args".to_owned()
                } else {
                    formal_params
                        .iter()
                        .map(|&p| format_type_name_cap(ctx, p, Some(pos), &mut captures))
                        .collect::<Vec<_>>()
                        .join(",")
                };
                let actuals_str = if argtypes.is_empty() {
                    "compiler.misc.no.args".to_owned()
                } else {
                    argtypes
                        .iter()
                        .map(|&a| format_type_name_cap(ctx, a, Some(pos), &mut captures))
                        .collect::<Vec<_>>()
                        .join(",")
                };
                let final_msg = if captures.len() >= 2
                    && formal_params.len() == argtypes.len()
                    && msg.starts_with(
                        "(compiler.misc.no.conforming.assignment.exists: (compiler.misc.inconvertible.types:",
                    ) {
                    formal_params
                        .iter()
                        .zip(argtypes.iter())
                        .find(|&(&f, &a)| !types::is_assignable(ctx, a, f, &mut false))
                        .map_or_else(
                            || msg.clone(),
                            |(&f, &a)| {
                                // Match javac `Resolve.MethodResultInfo.U(found)`:
                                // `types.cvarUpperBound(found)` when `found != pt`.
                                let a_u = if a != f
                                    && matches!(ctx.types[a].kind, TypeKind::Captured { .. })
                                {
                                    types::upper_bound(ctx, a)
                                } else {
                                    a
                                };
                                let a_str =
                                    format_type_name_cap(ctx, a_u, Some(pos), &mut captures);
                                let f_str = format_type_name_cap(ctx, f, Some(pos), &mut captures);
                                format!(
                                    "(compiler.misc.no.conforming.assignment.exists: (compiler.misc.inconvertible.types: {a_str}, {f_str}))"
                                )
                            },
                        )
                } else {
                    msg.clone()
                };
                ctx.log.error(
                    pos,
                    "compiler.err.cant.apply.symbol",
                    vec![
                        m_kind.to_owned(),
                        m_name.clone(),
                        formals_str,
                        actuals_str.clone(),
                        owner_kind,
                        owner_disp.clone(),
                        final_msg.clone(),
                    ],
                    format!(
                        "method {m_name} in {owner_disp} cannot be applied to given types ({actuals_str}): {final_msg}"
                    ),
                );
            }
        }
        Kind::WrongMths => {
            let is_ctor = name == ctx.names.init;
            let m_kind = if is_ctor {
                "kindname.constructor"
            } else {
                "kindname.method"
            };
            let m_name = if is_ctor {
                ctx.types[site]
                    .tsym
                    .map_or_else(|| name_str.clone(), |o| format_sym_name(ctx, o))
            } else {
                name_str.clone()
            };
            let mut captures = Vec::new();
            let actuals_str = if argtypes.is_empty() {
                "compiler.misc.no.args".to_owned()
            } else {
                argtypes
                    .iter()
                    .map(|&a| format_type_name_cap(ctx, a, Some(pos), &mut captures))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let mut details = Vec::new();
            for &cand in candidates.iter().rev() {
                let (ckind, csym_opt, cmsg) = match &ctx.syms[cand].detail {
                    SymKind::ResolveError(d) => (ctx.syms[cand].kind, d.sym, d.message.clone()),
                    _ => (Kind::Mth, Some(cand), String::new()),
                };
                let Some(csym) = csym_opt else { continue };
                let ck = kind_name_key(ctx, csym);
                let owner_disp = ctx.syms[csym]
                    .owner
                    .map_or_else(|| site_str.clone(), |o| format_owner_for_diag(ctx, o));
                let cmt = if site != ctx.symtab.no_type {
                    let raw_mt = types::member_type(ctx, site, csym);
                    source_constructor_type(ctx, csym, raw_mt)
                } else {
                    ctx.syms[csym].ty
                };
                let sig = format_method_sig_with_type(ctx, csym, cmt, true, &mut captures);
                let reason = if ckind == Kind::Hidden {
                    let af = ctx.syms[csym].flags & flags::ACCESS_FLAGS;
                    if af == flags::PUBLIC {
                        format!(
                            "(compiler.misc.not.def.access.class.intf.cant.access: {sig}, {owner_disp})"
                        )
                    } else if af == flags::PRIVATE || af == flags::PROTECTED {
                        let acc = format_access_modifier(ctx.syms[csym].flags);
                        format!("(compiler.misc.report.access: {sig}, {acc}, {owner_disp})")
                    } else {
                        format!("(compiler.misc.not.def.public.cant.access: {sig}, {owner_disp})")
                    }
                } else {
                    cmsg
                };
                details.push(format!(
                    "(compiler.misc.inapplicable.method: {ck}, {owner_disp}, {sig}, {reason})"
                ));
            }
            ctx.log.error(
                pos,
                "compiler.err.cant.apply.symbols",
                vec![
                    m_kind.to_owned(),
                    m_name.clone(),
                    format!("{actuals_str},{{{}}}", details.join(",")),
                ],
                format!(
                    "no suitable method found for {m_name}({actuals_str}) ({} candidates)",
                    candidates.len()
                ),
            );
        }
        Kind::AbsentVar | Kind::AbsentTyp | Kind::AbsentMth | Kind::Nil => {
            let absent_kind = match kind {
                Kind::AbsentVar => "kindname.variable",
                Kind::AbsentTyp => "kindname.class",
                Kind::AbsentMth => "kindname.method",
                _ => "kindname.variable",
            };
            let targs_str = _typeargtypes
                .iter()
                .map(|&t| format_type_name(ctx, t))
                .collect::<Vec<_>>()
                .join(",");
            let args_str = argtypes
                .iter()
                .map(|&a| format_type_name(ctx, a))
                .collect::<Vec<_>>()
                .join(",");
            if qualified || site != ctx.symtab.no_type {
                let loc_kind = type_kind_name_key(ctx, site);
                let loc = format!("(compiler.misc.location: {loc_kind}, {site_str}, null)");
                let err_key = if kind == Kind::AbsentMth {
                    "compiler.err.cant.resolve.location.args"
                } else {
                    "compiler.err.cant.resolve.location"
                };
                ctx.log.error(
                    pos,
                    err_key,
                    vec![
                        absent_kind.to_owned(),
                        name_str.clone(),
                        targs_str,
                        args_str,
                        loc,
                    ],
                    format!("cannot find symbol: {name_str} in {site_str}"),
                );
            } else {
                ctx.log.error(
                    pos,
                    "compiler.err.cant.resolve",
                    vec![
                        absent_kind.to_owned(),
                        name_str.clone(),
                        targs_str,
                        args_str,
                    ],
                    format!("cannot find symbol: {name_str}"),
                );
            }
        }
        _ => {
            ctx.log.error(
                pos,
                "compiler.err.cant.resolve",
                vec![
                    "kindname.variable".to_owned(),
                    name_str.clone(),
                    String::new(),
                    String::new(),
                ],
                format!("cannot resolve symbol: {name_str}"),
            );
        }
    }

    ctx.symtab.err_symbol
}
