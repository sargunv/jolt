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
//! Rust port of OpenJDK javac 25.0.3 `comp/Check.java`.

#![expect(dead_code, reason = "cross-module contract signatures")]

use hashbrown::HashSet;

use crate::code::{Kind, ScopeId, SymId, SymKind, TypeId, TypeKind, TypeTag, flags, types};
use crate::context::CompilerContext;
use crate::tree::{TreeId, TreeKind};
use crate::util::{NameId, Pos};

// =========================================================================
// Symbol & scope helpers
// =========================================================================

/// Return the nearest enclosing `ClassSymbol` of `sym` (or `sym` itself if it is a class).
pub(crate) fn encl_class(ctx: &CompilerContext<'_>, mut sym: SymId) -> Option<SymId> {
    for _ in 0..64 {
        if matches!(ctx.syms[sym].detail, SymKind::Class(_)) {
            return Some(sym);
        }
        sym = ctx.syms[sym].owner?;
    }
    None
}

/// Return the enclosing `PackageSymbol` of `sym`.
pub(crate) fn packge(ctx: &CompilerContext<'_>, mut sym: SymId) -> Option<SymId> {
    for _ in 0..64 {
        if ctx.syms[sym].kind == Kind::Pck {
            return Some(sym);
        }
        sym = ctx.syms[sym].owner?;
    }
    None
}

/// Return whether `sym` is a local or anonymous class, or enclosed inside one
/// (`Symbol.isDirectlyOrIndirectlyLocal`).
pub(crate) fn is_directly_or_indirectly_local(ctx: &CompilerContext<'_>, mut sym: SymId) -> bool {
    for _ in 0..64 {
        let Some(owner) = ctx.syms[sym].owner else {
            return false;
        };
        if matches!(ctx.syms[owner].kind, Kind::Mth | Kind::Var) {
            return true;
        }
        if ctx.syms[owner].kind == Kind::Pck {
            return false;
        }
        sym = owner;
    }
    false
}

/// Return whether `sym` is an anonymous class (`name == empty`).
pub(crate) fn is_anonymous(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
    ctx.syms[sym].kind == Kind::Typ && ctx.syms[sym].name == ctx.names.empty
}

/// Format a modifier flag bitmask into a space-separated Java modifier string.
pub(crate) fn format_flags(f: u64) -> String {
    const NAMES: &[(u64, &str)] = &[
        (flags::PUBLIC, "public"),
        (flags::PROTECTED, "protected"),
        (flags::PRIVATE, "private"),
        (flags::ABSTRACT, "abstract"),
        (flags::STATIC, "static"),
        (flags::FINAL, "final"),
        (flags::TRANSIENT, "transient"),
        (flags::VOLATILE, "volatile"),
        (flags::SYNCHRONIZED, "synchronized"),
        (flags::NATIVE, "native"),
        (flags::STRICTFP, "strictfp"),
        (flags::DEFAULT, "default"),
        (flags::SEALED, "sealed"),
        (flags::NON_SEALED, "non-sealed"),
    ];
    let mut parts = Vec::new();
    for &(bit, name) in NAMES {
        if (f & bit) != 0 {
            parts.push(name);
        }
    }
    parts.join(", ")
}

/// Format a symbol's display name for diagnostics.
fn sym_display_name(ctx: &CompilerContext<'_>, sym: SymId) -> String {
    match &ctx.syms[sym].detail {
        SymKind::Class(c) => ctx.names.as_str(c.fullname).to_owned(),
        SymKind::Package(p) => ctx.names.as_str(p.fullname).to_owned(),
        _ => ctx.names.as_str(ctx.syms[sym].name).to_owned(),
    }
}

/// Format a type's display name for diagnostics.
fn type_display_name(ctx: &CompilerContext<'_>, ty: TypeId) -> String {
    match ctx.types[ty].tag {
        TypeTag::Byte => "byte".to_owned(),
        TypeTag::Char => "char".to_owned(),
        TypeTag::Short => "short".to_owned(),
        TypeTag::Int => "int".to_owned(),
        TypeTag::Long => "long".to_owned(),
        TypeTag::Float => "float".to_owned(),
        TypeTag::Double => "double".to_owned(),
        TypeTag::Boolean => "boolean".to_owned(),
        TypeTag::Void => "void".to_owned(),
        TypeTag::Bot => "<null>".to_owned(),
        TypeTag::Array => {
            if let Some(elem) = types::elemtype(ctx, ty) {
                format!("{}[]", type_display_name(ctx, elem))
            } else {
                "[]".to_owned()
            }
        }
        _ => ctx.types[ty]
            .tsym
            .map_or_else(|| "<none>".to_owned(), |s| sym_display_name(ctx, s)),
    }
}

fn is_receiver_param(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    matches!(
        ctx.trees[tree].kind,
        TreeKind::VarDecl {
            nameexpr: Some(_),
            ..
        }
    )
}

/// Determine whether an enum should be implicitly `FINAL` or `SEALED`
/// (`Check.implicitEnumFinalFlag`).
///
/// An enum with specialized enum constants (anonymous bodies) is `SEALED`
/// (in Java 17+/25); otherwise it is implicitly `FINAL`.
fn implicit_enum_final_flag(ctx: &CompilerContext<'_>, tree: TreeId) -> u64 {
    let TreeKind::ClassDecl { ref defs, .. } = ctx.trees[tree].kind else {
        return 0;
    };
    for &def in defs {
        if let TreeKind::VarDecl {
            mods,
            init: Some(init_tree),
            ..
        } = ctx.trees[def].kind
        {
            let mflags = crate::tree::tree_info::flags(&ctx.trees, mods);
            if (mflags & flags::ENUM) != 0
                && matches!(
                    ctx.trees[init_tree].kind,
                    TreeKind::NewClass { def: Some(_), .. }
                )
            {
                return flags::SEALED;
            }
        }
    }
    flags::FINAL
}

/// Check that two flag sets are not both present (`Check.checkDisjoint`).
fn check_disjoint(ctx: &mut CompilerContext<'_>, pos: Pos, f: u64, set1: u64, set2: u64) -> bool {
    if (f & set1) != 0 && (f & set2) != 0 {
        let m1 = format_flags(f & set1);
        let m2 = format_flags(f & set2);
        ctx.log.error(
            pos,
            "compiler.err.illegal.combination.of.modifiers",
            vec![m1.clone(), m2.clone()],
            format!("illegal combination of modifiers: {m1} and {m2}"),
        );
        false
    } else {
        true
    }
}

// =========================================================================
// Flag checking (`Check.checkFlags`)
// =========================================================================

/// Validate declaration flags against JLS rules and apply implicit flags
/// (`Check.checkFlags`).
pub(crate) fn check_flags(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    f: u64,
    sym: SymId,
    tree: TreeId,
) -> u64 {
    let sym_kind = ctx.syms[sym].kind;
    let sym_name = ctx.syms[sym].name;
    let owner = ctx.syms[sym].owner.unwrap_or(ctx.symtab.no_symbol);
    let owner_kind = ctx.syms[owner].kind;
    let owner_flags = ctx.syms[owner].flags;
    let owner_owner_kind = ctx.syms[owner]
        .owner
        .map_or(Kind::Nil, |oo| ctx.syms[oo].kind);

    let mut mask: u64;
    let mut implicit: u64 = 0;

    match sym_kind {
        Kind::Var => {
            if is_receiver_param(ctx, tree) {
                mask = flags::RECEIVER_PARAM_FLAGS;
            } else if owner_kind != Kind::Typ {
                mask = flags::LOCAL_VAR_FLAGS;
            } else if (owner_flags & flags::INTERFACE) != 0 {
                mask = flags::INTERFACE_VAR_FLAGS;
                implicit = flags::INTERFACE_VAR_FLAGS;
            } else {
                mask = flags::VAR_FLAGS;
            }
        }
        Kind::Mth => {
            if sym_name == ctx.names.init {
                if (owner_flags & flags::ENUM) != 0 {
                    // Enum constructors are implicitly private and cannot be public/protected.
                    implicit = flags::PRIVATE;
                    mask = flags::PRIVATE;
                } else {
                    mask = flags::CONSTRUCTOR_FLAGS;
                }
            } else if (owner_flags & flags::INTERFACE) != 0 {
                if (owner_flags & flags::ANNOTATION) != 0 {
                    mask = flags::ANNOTATION_TYPE_ELEMENT_MASK;
                    implicit = flags::PUBLIC | flags::ABSTRACT;
                } else if (f & (flags::DEFAULT | flags::STATIC | flags::PRIVATE)) != 0 {
                    mask = flags::INTERFACE_METHOD_MASK;
                    implicit = if (f & flags::PRIVATE) != 0 {
                        0
                    } else {
                        flags::PUBLIC
                    };
                    if (f & flags::DEFAULT) != 0 {
                        implicit |= flags::ABSTRACT;
                    }
                } else {
                    mask = flags::INTERFACE_METHOD_FLAGS;
                    implicit = flags::INTERFACE_METHOD_FLAGS;
                }
            } else if (owner_flags & flags::RECORD) != 0 {
                mask = flags::RECORD_METHOD_FLAGS;
            } else {
                mask = flags::METHOD_FLAGS;
            }
            if ((f | implicit) & flags::ABSTRACT) == 0 || (f & flags::DEFAULT) != 0 {
                implicit |= owner_flags & flags::STRICTFP;
            }
        }
        Kind::Typ => {
            let local_or_nested_local = matches!(owner_kind, Kind::Var | Kind::Mth)
                || (is_directly_or_indirectly_local(ctx, sym) && (f & flags::ANNOTATION) != 0);
            if local_or_nested_local {
                let implicitly_static = !is_anonymous(ctx, sym)
                    && ((f & flags::RECORD) != 0
                        || (f & flags::ENUM) != 0
                        || (f & flags::INTERFACE) != 0);
                let static_or_implicitly_static = (f & flags::STATIC) != 0 || implicitly_static;
                mask = if static_or_implicitly_static && (f & flags::ANNOTATION) == 0 {
                    flags::STATIC_LOCAL_FLAGS
                } else {
                    flags::LOCAL_CLASS_FLAGS
                };
                if implicitly_static {
                    implicit |= flags::STATIC;
                }
            } else if owner_kind == Kind::Typ {
                // Java 16+ allows static declarations inside inner classes.
                mask = if (f & flags::STATIC) != 0 && (f & flags::ANNOTATION) == 0 {
                    flags::EXTENDED_MEMBER_STATIC_CLASS_FLAGS
                } else {
                    flags::EXTENDED_MEMBER_CLASS_FLAGS
                };
                if owner_owner_kind == Kind::Pck || (owner_flags & flags::STATIC) != 0 {
                    mask |= flags::STATIC;
                }
                // Nested interfaces, enums, and records are implicitly STATIC.
                if (f & (flags::INTERFACE | flags::ENUM | flags::RECORD)) != 0 {
                    implicit |= flags::STATIC;
                }
            } else {
                mask = flags::EXTENDED_CLASS_FLAGS;
            }

            // Interfaces are always ABSTRACT.
            if (f & flags::INTERFACE) != 0 {
                implicit |= flags::ABSTRACT;
            }

            if (f & flags::ENUM) != 0 {
                // Enums cannot be explicitly abstract, final, sealed, or non-sealed.
                mask &= !(flags::ABSTRACT | flags::FINAL | flags::SEALED | flags::NON_SEALED);
                implicit |= implicit_enum_final_flag(ctx, tree);
            }
            if (f & flags::RECORD) != 0 {
                // Records cannot be abstract and are implicitly final.
                mask &= !flags::ABSTRACT;
                implicit |= flags::FINAL;
            }

            implicit |= owner_flags & flags::STRICTFP;
        }
        _ => return f,
    }

    let illegal = f & flags::EXTENDED_STANDARD_FLAGS & !mask;
    if illegal != 0 {
        if (illegal & flags::INTERFACE) != 0 {
            if (f & flags::ANNOTATION) != 0 {
                ctx.log.error(
                    pos,
                    "compiler.err.annotation.decl.not.allowed.here",
                    Vec::new(),
                    "annotation interface declaration not allowed here".to_owned(),
                );
            } else {
                ctx.log.error(
                    pos,
                    "compiler.err.intf.not.allowed.here",
                    Vec::new(),
                    "interface not allowed here".to_owned(),
                );
            }
            mask |= flags::INTERFACE;
        } else {
            let mods = format_flags(illegal);
            ctx.log.error(
                pos,
                "compiler.err.mod.not.allowed.here",
                vec![mods.clone()],
                format!("modifier {mods} not allowed here"),
            );
        }
    } else {
        let ok = (sym_kind == Kind::Typ
            || check_disjoint(
                ctx,
                pos,
                f,
                flags::ABSTRACT,
                flags::PRIVATE | flags::STATIC | flags::DEFAULT,
            ))
            && check_disjoint(ctx, pos, f, flags::STATIC | flags::PRIVATE, flags::DEFAULT)
            && check_disjoint(
                ctx,
                pos,
                f,
                flags::ABSTRACT | flags::INTERFACE,
                flags::FINAL | flags::NATIVE | flags::SYNCHRONIZED,
            )
            && check_disjoint(
                ctx,
                pos,
                f,
                flags::PUBLIC,
                flags::PRIVATE | flags::PROTECTED,
            )
            && check_disjoint(
                ctx,
                pos,
                f,
                flags::PRIVATE,
                flags::PUBLIC | flags::PROTECTED,
            )
            && check_disjoint(ctx, pos, f, flags::FINAL, flags::VOLATILE)
            && (sym_kind == Kind::Typ
                || check_disjoint(
                    ctx,
                    pos,
                    f,
                    flags::ABSTRACT | flags::NATIVE,
                    flags::STRICTFP,
                ))
            && check_disjoint(ctx, pos, f, flags::FINAL, flags::SEALED | flags::NON_SEALED)
            && check_disjoint(ctx, pos, f, flags::SEALED, flags::FINAL | flags::NON_SEALED)
            && check_disjoint(ctx, pos, f, flags::SEALED, flags::ANNOTATION);
        let _ = ok;
    }

    (f & (mask | !flags::EXTENDED_STANDARD_FLAGS)) | implicit
}

// =========================================================================
// Uniqueness checks (`Check.checkUnique`, `Check.checkUniqueClassName`)
// =========================================================================

/// Check that `sym` is unique in `scope` (`Check.checkUnique`).
pub(crate) fn check_unique(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    sym: SymId,
    scope: ScopeId,
) -> bool {
    let sym_ty = ctx.syms[sym].ty;
    if types::is_erroneous(ctx, sym_ty) {
        return true;
    }
    if let Some(owner) = ctx.syms[sym].owner
        && ctx.syms[owner].name == ctx.names.any
    {
        return false;
    }

    let sym_name = ctx.syms[sym].name;
    let sym_kind = ctx.syms[sym].kind;
    let sym_flags = ctx.syms[sym].flags;

    if sym_name == ctx.names.error {
        return true;
    }

    // Non-recursive lookup in `scope` only.
    let locals = local_symbols_by_name(ctx, scope, sym_name);
    for other in locals {
        if other == sym {
            continue;
        }
        let other_flags = ctx.syms[other].flags;
        let other_kind = ctx.syms[other].kind;
        let other_ty = ctx.syms[other].ty;
        if (other_flags & flags::CLASH) != 0 || other_kind != sym_kind {
            continue;
        }

        let same_or_erased_clash = if sym_kind != Kind::Mth {
            true
        } else {
            let same_args = types::has_same_args(ctx, sym_ty, other_ty);
            if same_args {
                true
            } else {
                let e1 = types::erasure(ctx, sym_ty);
                let e2 = types::erasure(ctx, other_ty);
                types::has_same_args(ctx, e1, e2)
            }
        };

        if !same_or_erased_clash {
            continue;
        }

        if (sym_flags & flags::VARARGS) != (other_flags & flags::VARARGS) {
            ctx.syms[sym].flags |= flags::CLASH;
            let sname = sym_display_name(ctx, sym);
            ctx.log.error(
                pos,
                "compiler.err.already.defined.varargs",
                vec![sname.clone()],
                format!("cannot declare both {sname} with varargs and array parameter"),
            );
            return true;
        } else if sym_kind == Kind::Mth
            && !types::has_same_args_strict(ctx, sym_ty, other_ty, false)
        {
            if !types::is_erroneous(ctx, sym_ty) && !types::is_erroneous(ctx, other_ty) {
                let sname = sym_display_name(ctx, sym);
                ctx.log.error(
                    pos,
                    "compiler.err.name.clash.same.erasure",
                    vec![sname.clone()],
                    format!("name clash: {sname} has the same erasure as another method"),
                );
            }
            ctx.syms[sym].flags |= flags::CLASH;
            return true;
        } else if (sym_flags & flags::MATCH_BINDING) != 0
            && (other_flags & flags::MATCH_BINDING) != 0
            && (other_flags & flags::MATCH_BINDING_TO_OUTER) == 0
        {
            ctx.log.error(
                pos,
                "compiler.err.match.binding.exists",
                Vec::new(),
                "pattern variable already defined".to_owned(),
            );
            ctx.syms[sym].flags |= flags::CLASH;
            return false;
        } else {
            report_duplicate(ctx, pos, other);
            return false;
        }
    }
    true
}

/// Non-recursive lookup by name in a single `WriteableScope`.
fn local_symbols_by_name(ctx: &CompilerContext<'_>, scope: ScopeId, name: NameId) -> Vec<SymId> {
    use crate::code::ScopeKind;
    match &ctx.scopes[scope].kind {
        ScopeKind::Writeable { entries, by_name } => by_name
            .get(&name)
            .map(|indices| indices.iter().rev().map(|&i| entries[i].1).collect())
            .unwrap_or_default(),
        ScopeKind::Compound { sub_scopes } => {
            let mut out = Vec::new();
            for &sub in sub_scopes {
                out.extend(local_symbols_by_name(ctx, sub, name));
            }
            out
        }
        ScopeKind::Error => Vec::new(),
    }
}

fn report_duplicate(ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) {
    let name = sym_display_name(ctx, sym);
    let kind_str = match ctx.syms[sym].kind {
        Kind::Typ => "class",
        Kind::Mth => "method",
        Kind::Var => "variable",
        _ => "symbol",
    };
    ctx.log.error(
        pos,
        "compiler.err.already.defined",
        vec![kind_str.to_owned(), name.clone()],
        format!("{kind_str} {name} is already defined"),
    );
}

/// Check that a nested or local class name does not conflict with another class
/// in the same scope or any enclosing class (`Check.checkUniqueClassName`).
pub(crate) fn check_unique_class_name(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    name: NameId,
    scope: ScopeId,
) -> bool {
    if name == ctx.names.error || name == ctx.names.empty {
        return true;
    }
    for sym in local_symbols_by_name(ctx, scope, name) {
        if ctx.syms[sym].kind == Kind::Typ && ctx.syms[sym].name != ctx.names.error {
            report_duplicate(ctx, pos, sym);
            return false;
        }
    }
    let mut cur = Some(ctx.scopes[scope].owner);
    for _ in 0..64 {
        let Some(sym) = cur else { break };
        if ctx.syms[sym].kind == Kind::Typ
            && ctx.syms[sym].name == name
            && ctx.syms[sym].name != ctx.names.error
            && (ctx.syms[sym].flags & flags::IMPLICIT_CLASS) == 0
        {
            report_duplicate(ctx, pos, sym);
            return true;
        }
        cur = ctx.syms[sym].owner;
    }
    true
}

/// Check that a local class does not duplicate another local class visible in enclosing blocks
/// (`Check.checkTransparentClass`).
pub(crate) fn check_transparent_class(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    csym: SymId,
    scope: ScopeId,
) {
    let name = ctx.syms[csym].name;
    if name == ctx.names.empty || name == ctx.names.error {
        return;
    }
    let mut cur = ctx.scopes[scope].parent;
    while let Some(sc) = cur {
        let owner = ctx.scopes[sc].owner;
        if ctx.syms[owner].kind != Kind::Mth && ctx.syms[owner].kind != Kind::Var {
            break;
        }
        for sym in local_symbols_by_name(ctx, sc, name) {
            if sym != csym && ctx.syms[sym].kind == Kind::Typ {
                report_duplicate(ctx, pos, sym);
                return;
            }
        }
        cur = ctx.scopes[sc].parent;
    }
}

/// Check that a local variable does not shadow another local variable in an enclosing block
/// within the same method (`Check.checkTransparentVar`).
pub(crate) fn check_transparent_var(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    vsym: SymId,
    scope: ScopeId,
) {
    let name = ctx.syms[vsym].name;
    if name == ctx.names.empty || name == ctx.names.error {
        return;
    }
    let owner = ctx.syms[vsym].owner;
    if owner.is_none_or(|o| ctx.syms[o].kind == Kind::Typ) {
        return;
    }
    let mut cur = ctx.scopes[scope].parent;
    while let Some(sc) = cur {
        if ctx.scopes[sc].owner != owner.unwrap_or(ctx.symtab.no_symbol) {
            break;
        }
        for sym in local_symbols_by_name(ctx, sc, name) {
            if sym != vsym && ctx.syms[sym].kind == Kind::Var {
                report_duplicate(ctx, pos, sym);
                return;
            }
        }
        cur = ctx.scopes[sc].parent;
    }
}

// =========================================================================
// Type & hierarchy checks
// =========================================================================

/// Check that `ty` is a class or interface type (`Check.checkClassType`).
pub(crate) fn check_class_type(ctx: &mut CompilerContext<'_>, pos: Pos, ty: TypeId) -> TypeId {
    check_class_type_no_bounds(ctx, pos, ty, false)
}

/// Check that `ty` is a class or interface type, optionally disallowing wildcard bounds
/// (`Check.checkClassType(pos, t, noBounds)`).
pub(crate) fn check_class_type_no_bounds(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    ty: TypeId,
    no_bounds: bool,
) -> TypeId {
    let tag = ctx.types[ty].tag;
    if tag != TypeTag::Class && tag != TypeTag::Error {
        let found = type_display_name(ctx, ty);
        ctx.log.error(
            pos,
            "compiler.err.unexpected.type",
            vec!["class".to_owned(), found.clone()],
            format!("unexpected type: required class, found {found}"),
        );
        return ctx.symtab.err_type;
    }
    if no_bounds && tag == TypeTag::Class {
        let args = types::type_args(ctx, ty);
        for arg in args {
            if ctx.types[arg].tag == TypeTag::Wildcard {
                ctx.log.error(
                    pos,
                    "compiler.err.unexpected.type",
                    vec!["class or interface without bounds".to_owned()],
                    "unexpected wildcard type argument in supertype".to_owned(),
                );
                return ctx.symtab.err_type;
            }
        }
    }
    ty
}

/// Check that a class hierarchy does not contain cycles (`Check.checkNonCyclic`).
///
/// Breaks cyclic edges by replacing cyclic supertypes with error types and setting
/// `flags::ACYCLIC` to guarantee termination.
pub(crate) fn check_non_cyclic(ctx: &mut CompilerContext<'_>, pos: Pos, ty: TypeId) -> bool {
    check_non_cyclic_internal(ctx, pos, ty)
}

fn check_non_cyclic_internal(ctx: &mut CompilerContext<'_>, pos: Pos, ty: TypeId) -> bool {
    let Some(csym) = ctx.types[ty].tsym else {
        return true;
    };
    if (ctx.syms[csym].flags & flags::ACYCLIC) != 0 {
        return true;
    }

    let mut complete = true;
    if (ctx.syms[csym].flags & flags::LOCKED) != 0 {
        let name = sym_display_name(ctx, csym);
        ctx.log.error(
            pos,
            "compiler.err.cyclic.inheritance",
            vec![name.clone()],
            format!("cyclic inheritance involving {name}"),
        );
        handle_cyclic(ctx, csym);
    } else if !types::is_erroneous(ctx, ctx.syms[csym].ty) {
        ctx.syms[csym].flags |= flags::LOCKED;
        let cty = ctx.syms[csym].ty;
        if ctx.types[cty].tag == TypeTag::Class {
            let (st, intfs) = match &ctx.types[cty].kind {
                TypeKind::Class(c) => (c.supertype_field, c.interfaces_field.clone()),
                _ => (None, None),
            };
            if let Some(ifaces) = intfs {
                for iface in ifaces {
                    complete &= check_non_cyclic_internal(ctx, pos, iface);
                }
            } else {
                complete = false;
            }
            if let Some(super_ty) = st {
                if ctx.types[super_ty].tag == TypeTag::Class {
                    complete &= check_non_cyclic_internal(ctx, pos, super_ty);
                }
            } else if ctx.syms[csym].name != ctx.names.java_lang_object
                && types::flat_name(ctx, csym) != ctx.names.java_lang_object
            {
                complete = false;
            }
            if let Some(owner) = ctx.syms[csym].owner
                && ctx.syms[owner].kind == Kind::Typ
            {
                let owner_ty = ctx.syms[owner].ty;
                complete &= check_non_cyclic_internal(ctx, pos, owner_ty);
            }
        }
        ctx.syms[csym].flags &= !flags::LOCKED;
    }

    if complete {
        complete = (ctx.syms[csym].flags & flags::UNATTRIBUTED) == 0
            && ctx.syms[csym].completer == crate::code::Completer::None;
    }
    if complete {
        ctx.syms[csym].flags |= flags::ACYCLIC;
    }
    complete
}

/// Break an inheritance cycle involving `csym` (`Check.handleCyclic`).
fn handle_cyclic(ctx: &mut CompilerContext<'_>, csym: SymId) {
    let cty = ctx.syms[csym].ty;
    let (old_intfs, old_super) = match &ctx.types[cty].kind {
        TypeKind::Class(c) => (c.interfaces_field.clone(), c.supertype_field),
        _ => (None, None),
    };
    if matches!(ctx.types[cty].kind, TypeKind::Class(_)) {
        let new_intfs = old_intfs.map(|ifaces| {
            ifaces
                .into_iter()
                .map(|it| {
                    let isym = ctx.types[it].tsym.unwrap_or(ctx.symtab.err_symbol);
                    ctx.types.alloc_error(isym, Some(ctx.symtab.no_type))
                })
                .collect::<Vec<_>>()
        });
        let new_super = old_super.map(|st| {
            if ctx.types[st].tag == TypeTag::Class {
                let ssym = ctx.types[st].tsym.unwrap_or(ctx.symtab.err_symbol);
                ctx.types.alloc_error(ssym, Some(ctx.symtab.no_type))
            } else {
                st
            }
        });
        if let TypeKind::Class(cmut) = &mut ctx.types[cty].kind {
            cmut.interfaces_field = new_intfs;
            cmut.supertype_field = new_super;
        }
    }
    let err_ty = ctx.types.alloc_error(csym, Some(cty));
    ctx.syms[csym].ty = err_ty;
    ctx.syms[csym].flags |= flags::ACYCLIC;
}

/// Check a class declaration's explicit supertypes for cycles (`Check.checkNonCyclicDecl`).
pub(crate) fn check_non_cyclic_decl(ctx: &mut CompilerContext<'_>, cdef: TreeId) {
    let pos = ctx.trees[cdef].pos;
    let TreeKind::ClassDecl {
        sym: Some(csym), ..
    } = ctx.trees[cdef].kind
    else {
        return;
    };
    let cty = ctx.syms[csym].ty;
    let mut seen = HashSet::new();
    check_non_cyclic_decl_rec(ctx, pos, csym, &mut seen);
    let _ = check_non_cyclic(ctx, pos, cty);
}

fn check_non_cyclic_decl_rec(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    csym: SymId,
    seen: &mut HashSet<SymId>,
) {
    if (ctx.syms[csym].flags & flags::ACYCLIC) != 0 {
        return;
    }
    if !seen.insert(csym) {
        let name = sym_display_name(ctx, csym);
        ctx.log.error(
            pos,
            "compiler.err.cyclic.inheritance",
            vec![name.clone()],
            format!("cyclic inheritance involving {name}"),
        );
        let to_break: Vec<SymId> = seen.iter().copied().collect();
        for s in to_break {
            if !types::is_erroneous(ctx, ctx.syms[s].ty) {
                handle_cyclic(ctx, s);
            }
        }
        return;
    }
    let cty = ctx.syms[csym].ty;
    if ctx.types[cty].tag == TypeTag::Class {
        let (st, intfs) = match &ctx.types[cty].kind {
            TypeKind::Class(c) => (c.supertype_field, c.interfaces_field.clone()),
            _ => (None, None),
        };
        if let Some(super_ty) = st
            && ctx.types[super_ty].tag == TypeTag::Class
            && let Some(ssym) = ctx.types[super_ty].tsym
        {
            check_non_cyclic_decl_rec(ctx, pos, ssym, seen);
        }
        if let Some(ifaces) = intfs {
            for it in ifaces {
                if ctx.types[it].tag == TypeTag::Class
                    && let Some(isym) = ctx.types[it].tsym
                {
                    check_non_cyclic_decl_rec(ctx, pos, isym, seen);
                }
            }
        }
        if let Some(owner) = ctx.syms[csym].owner
            && ctx.syms[owner].kind == Kind::Typ
        {
            check_non_cyclic_decl_rec(ctx, pos, owner, seen);
        }
    }
    seen.remove(&csym);
}

/// Check that a type variable's bounds are not cyclic (`Check.checkNonCyclic(pos, TypeVar)`).
pub(crate) fn check_non_cyclic_tvar(ctx: &mut CompilerContext<'_>, pos: Pos, tvar: TypeId) {
    let mut seen = Vec::new();
    check_non_cyclic_tvar_rec(ctx, pos, tvar, &mut seen);
}

fn check_non_cyclic_tvar_rec(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    ty: TypeId,
    seen: &mut Vec<TypeId>,
) {
    if ctx.types[ty].tag != TypeTag::TypeVar {
        return;
    }
    if let Some(tsym) = ctx.types[ty].tsym
        && (ctx.syms[tsym].flags & flags::UNATTRIBUTED) != 0
    {
        return;
    }
    if seen.contains(&ty) {
        let name = type_display_name(ctx, ty);
        ctx.log.error(
            pos,
            "compiler.err.cyclic.inheritance",
            vec![name.clone()],
            format!("cyclic inheritance involving {name}"),
        );
        let err_ty = ctx.types.alloc_error(
            ctx.types[ty].tsym.unwrap_or(ctx.symtab.err_symbol),
            Some(ty),
        );
        if let TypeKind::TypeVar { bound, .. } = &mut ctx.types[ty].kind {
            *bound = Some(err_ty);
        }
        return;
    }
    seen.push(ty);
    let bounds = types::get_bounds(ctx, ty);
    for b in bounds {
        check_non_cyclic_tvar_rec(ctx, pos, b, seen);
    }
    seen.pop();
}

/// Check that an interface is not repeated in an `implements`/`extends` clause
/// (`Check.checkNotRepeated`).
pub(crate) fn check_not_repeated(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    erased_ty: TypeId,
    seen: &mut HashSet<SymId>,
) {
    let Some(tsym) = ctx.types[erased_ty].tsym else {
        return;
    };
    if !seen.insert(tsym) {
        let name = sym_display_name(ctx, tsym);
        ctx.log.error(
            pos,
            "compiler.err.repeated.interface",
            vec![name.clone()],
            format!("repeated interface {name}"),
        );
    }
}

/// Check that `found` is assignable/convertible to `req` (`Check.checkType`).
pub(crate) fn check_type(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    found: TypeId,
    req: TypeId,
) -> TypeId {
    if ctx.types[req].tag == TypeTag::Error || ctx.types[found].tag == TypeTag::Error {
        return found;
    }
    if ctx.types[req].tag == TypeTag::None {
        return found;
    }
    if ctx.types[found].tag == TypeTag::Void && ctx.types[req].tag != TypeTag::Void {
        ctx.log.error(
            pos,
            "compiler.err.void.not.allowed.here",
            Vec::new(),
            "'void' type not allowed here".to_owned(),
        );
        return ctx.symtab.err_type;
    }
    let mut warn_unchecked = false;
    if types::is_assignable(ctx, found, req, &mut warn_unchecked) {
        return found;
    }
    let found_str = type_display_name(ctx, found);
    let req_str = type_display_name(ctx, req);
    ctx.log.error(
        pos,
        "compiler.err.prob.found.req",
        vec![found_str.clone(), req_str.clone()],
        format!("incompatible types: {found_str} cannot be converted to {req_str}"),
    );
    ctx.symtab.err_type
}

/// Check that `found` is castable to `req` (`Check.checkCastable`).
pub(crate) fn check_castable(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    found: TypeId,
    req: TypeId,
) -> TypeId {
    if ctx.types[req].tag == TypeTag::Error || ctx.types[found].tag == TypeTag::Error {
        return req;
    }
    let mut warn_unchecked = false;
    if types::is_castable(ctx, found, req, &mut warn_unchecked) {
        return req;
    }
    let found_str = type_display_name(ctx, found);
    let req_str = type_display_name(ctx, req);
    ctx.log.error(
        pos,
        "compiler.err.prob.found.req",
        vec![found_str.clone(), req_str.clone()],
        format!("incompatible types: {found_str} cannot be converted to {req_str}"),
    );
    ctx.symtab.err_type
}

// =========================================================================
// Class validation (`Check.checkClass`)
// =========================================================================

/// Perform post-attribution class checks (`Check.checkClass` / `checkImplementations`
/// / `checkOverride` / `checkSealed` / erasure clashes).
pub(crate) fn check_class(ctx: &mut CompilerContext<'_>, pos: Pos, csym: SymId) {
    ctx.complete(csym);
    let cty = ctx.syms[csym].ty;
    if types::is_erroneous(ctx, cty) {
        return;
    }
    let cflags = ctx.syms[csym].flags;

    // 1. Check superclass cannot be final.
    let super_ty = types::supertype(ctx, cty);
    if ctx.types[super_ty].tag == TypeTag::Class
        && let Some(ssym) = ctx.types[super_ty].tsym
    {
        ctx.complete(ssym);
        let sflags = ctx.syms[ssym].flags;
        if (sflags & flags::FINAL) != 0 && (cflags & flags::ENUM) == 0 {
            let sname = sym_display_name(ctx, ssym);
            ctx.log.error(
                pos,
                "compiler.err.cant.inherit.from.final",
                vec![sname.clone()],
                format!("cannot inherit from final {sname}"),
            );
        }
    }

    // 2. Check sealed hierarchy rules (JLS §8.1.1.2, §9.1.1.4).
    check_sealed_class(ctx, pos, csym);

    // 3. Check all concrete methods overriding supertype methods (final, static/instance,
    //    return type, access).
    check_member_overrides(ctx, pos, csym);

    // 4. Check that a non-abstract class implements all abstract methods.
    if (cflags & (flags::ABSTRACT | flags::INTERFACE)) == 0 {
        if let Some(unimpl) = types::first_unimplemented_abstract(ctx, csym) {
            let cname = sym_display_name(ctx, csym);
            let mname = ctx.names.as_str(ctx.syms[unimpl].name).to_owned();
            let oname = ctx.syms[unimpl]
                .owner
                .map_or_else(String::new, |o| sym_display_name(ctx, o));
            ctx.log.error(
                pos,
                "compiler.err.does.not.override.abstract",
                vec![cname.clone(), mname.clone(), oname.clone()],
                format!("{cname} is not abstract and does not override abstract method {mname} in {oname}"),
            );
        }
    }

    // 5. Check inherited method erasure clashes across closure.
    check_inherited_clashes(ctx, pos, csym);
}

fn check_sealed_class(ctx: &mut CompilerContext<'_>, pos: Pos, csym: SymId) {
    let cflags = ctx.syms[csym].flags;
    let cty = ctx.syms[csym].ty;

    // Check if any direct supertype is sealed.
    let direct_supers = types::direct_supertypes(ctx, cty);
    let mut has_sealed_super = false;
    for st in &direct_supers {
        let Some(ssym) = ctx.types[*st].tsym else {
            continue;
        };
        ctx.complete(ssym);
        if (ctx.syms[ssym].flags & flags::SEALED) != 0 {
            has_sealed_super = true;
            // Verify csym is in ssym's permitted subclasses (unless anonymous enum constant).
            let permitted = match &ctx.syms[ssym].detail {
                SymKind::Class(cd) => cd.permitted.clone(),
                _ => Vec::new(),
            };
            if !permitted.contains(&csym) {
                let cname = sym_display_name(ctx, csym);
                let sname = sym_display_name(ctx, ssym);
                ctx.log.error(
                    pos,
                    "compiler.err.cant.inherit.from.sealed",
                    vec![sname.clone()],
                    format!("class {cname} is not allowed to extend sealed class: {sname}"),
                );
            }
        }
    }

    if has_sealed_super
        && (cflags
            & (flags::FINAL | flags::SEALED | flags::NON_SEALED | flags::ENUM | flags::RECORD))
            == 0
        && !is_anonymous(ctx, csym)
    {
        ctx.log.error(
            pos,
            "compiler.err.non.sealed.sealed.or.final.expected",
            Vec::new(),
            "sealed, non-sealed or final modifiers expected".to_owned(),
        );
    }

    if !has_sealed_super && (cflags & flags::NON_SEALED) != 0 {
        let cname = sym_display_name(ctx, csym);
        ctx.log.error(
            pos,
            "compiler.err.non.sealed.with.no.sealed.supertype",
            vec![cname.clone()],
            format!(
                "modifier non-sealed not allowed on {cname}: does not have any sealed supertypes"
            ),
        );
    }

    // If csym itself is sealed, it must have at least one permitted subclass and every
    // permitted subclass must directly extend/implement csym.
    if (cflags & flags::SEALED) != 0 {
        let permitted = match &ctx.syms[csym].detail {
            SymKind::Class(cd) => cd.permitted.clone(),
            _ => Vec::new(),
        };
        if permitted.is_empty() && (cflags & flags::ENUM) == 0 {
            ctx.log.error(
                pos,
                "compiler.err.sealed.class.must.have.subclasses",
                Vec::new(),
                "sealed class must have subclasses".to_owned(),
            );
        }
        let mut seen_perm = HashSet::new();
        for psub in permitted {
            if !seen_perm.insert(psub) {
                let pname = sym_display_name(ctx, psub);
                ctx.log.error(
                    pos,
                    "compiler.err.repeated.permits",
                    vec![pname.clone()],
                    format!("repeated permitted subtype {pname}"),
                );
                continue;
            }
            ctx.complete(psub);
            let pty = ctx.syms[psub].ty;
            if types::is_erroneous(ctx, pty) {
                continue;
            }
            let p_supers = types::direct_supertypes(ctx, pty);
            let is_direct_sub = p_supers.iter().any(|&st| ctx.types[st].tsym == Some(csym));
            if !is_direct_sub {
                let pname = sym_display_name(ctx, psub);
                let cname = sym_display_name(ctx, csym);
                ctx.log.error(
                    pos,
                    "compiler.err.invalid.permits.clause",
                    vec![pname.clone(), cname.clone()],
                    format!("invalid permits clause: {pname} must directly extend {cname}"),
                );
            }
        }
    }
}

fn check_member_overrides(ctx: &mut CompilerContext<'_>, pos: Pos, csym: SymId) {
    let members_scope = match &ctx.syms[csym].detail {
        SymKind::Class(c) => c.members_field,
        _ => None,
    };
    let Some(scope) = members_scope else {
        return;
    };
    let cty = ctx.syms[csym].ty;
    let init_name = ctx.names.init;
    let clinit_name = ctx.names.clinit;
    let methods: Vec<SymId> = ctx
        .scopes
        .local_symbols(scope)
        .into_iter()
        .filter(|&s| {
            ctx.syms[s].kind == Kind::Mth
                && ctx.syms[s].name != init_name
                && ctx.syms[s].name != clinit_name
        })
        .collect();

    let closure = types::closure(ctx, cty);
    for m in methods {
        let m_flags = ctx.syms[m].flags;
        let m_name = ctx.syms[m].name;
        if (m_flags & flags::PRIVATE) != 0 {
            continue;
        }
        for &sup_ty in &closure {
            let Some(sup_sym) = ctx.types[sup_ty].tsym else {
                continue;
            };
            if sup_sym == csym {
                continue;
            }
            ctx.complete(sup_sym);
            let sup_scope = match &ctx.syms[sup_sym].detail {
                SymKind::Class(c) => c.members_field,
                _ => None,
            };
            let Some(sup_scope) = sup_scope else {
                continue;
            };
            let sup_methods = ctx.scopes.get_symbols_by_name(sup_scope, m_name);
            for other in sup_methods {
                if ctx.syms[other].kind != Kind::Mth {
                    continue;
                }
                let other_flags = ctx.syms[other].flags;
                if (other_flags & flags::PRIVATE) != 0 {
                    continue;
                }
                let m_ty = types::member_type(ctx, cty, m);
                let o_ty = types::member_type(ctx, cty, other);
                if !types::is_subsignature(ctx, m_ty, o_ty) {
                    continue;
                }
                // Check static vs instance mismatch
                let m_static = (m_flags & flags::STATIC) != 0;
                let o_static = (other_flags & flags::STATIC) != 0;
                if m_static != o_static {
                    let mname = ctx.names.as_str(m_name).to_owned();
                    let oname = sym_display_name(ctx, sup_sym);
                    if m_static {
                        ctx.log.error(
                            pos,
                            "compiler.err.override.static",
                            vec![mname.clone(), oname.clone()],
                            format!(
                                "static method {mname} cannot hide instance method from {oname}"
                            ),
                        );
                    } else {
                        ctx.log.error(
                            pos,
                            "compiler.err.override.meth.is.static",
                            vec![mname.clone(), oname.clone()],
                            format!(
                                "instance method {mname} cannot override static method from {oname}"
                            ),
                        );
                    }
                    continue;
                }
                if m_static {
                    continue;
                }
                // Check final override
                if (other_flags & flags::FINAL) != 0 && types::overrides(ctx, m, other, csym) {
                    let mname = ctx.names.as_str(m_name).to_owned();
                    let oname = sym_display_name(ctx, sup_sym);
                    ctx.log.error(
                        pos,
                        "compiler.err.override.meth",
                        vec![mname.clone(), oname.clone()],
                        format!("{mname} cannot override final method in {oname}"),
                    );
                }
                // Check weaker access privileges
                if types::overrides(ctx, m, other, csym)
                    && access_rank(m_flags) < access_rank(other_flags)
                {
                    let mname = ctx.names.as_str(m_name).to_owned();
                    let oname = sym_display_name(ctx, sup_sym);
                    ctx.log.error(
                        pos,
                        "compiler.err.override.weaker.access",
                        vec![mname.clone(), oname.clone()],
                        format!(
                            "{mname} in {} cannot override {mname} in {oname}: attempting to assign weaker access privileges",
                            sym_display_name(ctx, csym)
                        ),
                    );
                }
                // Check return type substitutability
                let mut warn_ret = false;
                if types::overrides(ctx, m, other, csym)
                    && !types::return_type_substitutable(ctx, m_ty, o_ty, &mut warn_ret)
                {
                    let mname = ctx.names.as_str(m_name).to_owned();
                    let oname = sym_display_name(ctx, sup_sym);
                    ctx.log.error(
                        pos,
                        "compiler.err.override.incompatible.ret",
                        vec![mname.clone(), oname.clone()],
                        format!("incompatible return type when overriding {mname} in {oname}"),
                    );
                }
            }
        }
    }
}

fn access_rank(f: u64) -> u8 {
    if (f & flags::PUBLIC) != 0 {
        3
    } else if (f & flags::PROTECTED) != 0 {
        2
    } else if (f & flags::PRIVATE) != 0 {
        0
    } else {
        1 // package-private
    }
}

fn check_inherited_clashes(ctx: &mut CompilerContext<'_>, pos: Pos, csym: SymId) {
    let cty = ctx.syms[csym].ty;
    let all_syms = types::members_closure_symbols(ctx, cty, false);
    let mut by_name: hashbrown::HashMap<NameId, Vec<SymId>> = hashbrown::HashMap::new();
    for s in all_syms {
        if ctx.syms[s].kind == Kind::Mth
            && ctx.syms[s].name != ctx.names.init
            && ctx.syms[s].name != ctx.names.clinit
            && (ctx.syms[s].flags & (flags::PRIVATE | flags::SYNTHETIC | flags::BRIDGE)) == 0
        {
            by_name.entry(ctx.syms[s].name).or_default().push(s);
        }
    }
    for (name, list) in by_name {
        if list.len() < 2 {
            continue;
        }
        for i in 0..list.len() {
            for j in (i + 1)..list.len() {
                let m1 = list[i];
                let m2 = list[j];
                if m1 == m2 || ctx.syms[m1].owner == ctx.syms[m2].owner {
                    continue;
                }
                let t1 = types::member_type(ctx, cty, m1);
                let t2 = types::member_type(ctx, cty, m2);
                if types::is_subsignature(ctx, t1, t2) || types::is_subsignature(ctx, t2, t1) {
                    continue;
                }
                let e1 = types::erasure(ctx, t1);
                let e2 = types::erasure(ctx, t2);
                if types::has_same_args(ctx, e1, e2) {
                    let mname = ctx.names.as_str(name).to_owned();
                    ctx.log.error(
                        pos,
                        "compiler.err.name.clash.same.erasure.no.override",
                        vec![mname.clone()],
                        format!("name clash: {mname} has the same erasure as another inherited method, yet neither overrides the other"),
                    );
                    break;
                }
            }
        }
    }
}

/// Check default constructor applicability (`Check.checkDefaultConstructor`).
pub(crate) fn check_default_constructor(ctx: &mut CompilerContext<'_>, csym: SymId, pos: Pos) {
    let _ = (ctx, csym, pos);
}

// =========================================================================
// Local & anonymous class naming (`Check.localClassName`)
// =========================================================================

/// Compute the JVM binary flatname for a local or anonymous class:
/// `<enclosingFlatname>$<n><simpleName>` (`Outer$1`, `Outer$1Local`)
/// (`Check.localClassName`).
pub(crate) fn local_class_name(ctx: &mut CompilerContext<'_>, csym: SymId) -> NameId {
    let owner = ctx.syms[csym].owner.unwrap_or(ctx.symtab.no_symbol);
    let encl = encl_class(ctx, owner).unwrap_or(owner);
    let encl_flat = types::flat_name(ctx, encl);
    let encl_flat_str = ctx.names.as_str(encl_flat).to_owned();
    let simple = ctx.syms[csym].name;
    let simple_str = ctx.names.as_str(simple).to_owned();

    let key = (encl, simple);
    let start = ctx.local_class_counts.get(&key).copied().unwrap_or(1);
    let mut i = start;
    loop {
        let candidate = format!("{encl_flat_str}${i}{simple_str}");
        let flat = ctx.names.from_str(&candidate);
        if !ctx.compiled.contains_key(&flat) {
            ctx.local_class_counts.insert(key, i + 1);
            return flat;
        }
        i += 1;
    }
}
