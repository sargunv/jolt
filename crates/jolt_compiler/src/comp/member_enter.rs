/*
 * Copyright (c) 2003, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
//! Rust port of OpenJDK javac 25.0.3 `comp/MemberEnter.java`.

#![expect(dead_code, reason = "cross-module contract signatures")]

use crate::code::{
    Completer, Kind, MethodSymData, SymData, SymId, SymKind, TypeId, TypeKind, TypeTag, VarSymData,
    flags, types,
};
use crate::comp::env::EnvId;
use crate::comp::{annotate, attr, check, enter};
use crate::context::CompilerContext;
use crate::tree::{BinaryOp, TreeId, TreeKind, UnaryOp, tree_info};

/// Enter a single member declaration (`MethodDecl`, `VarDecl`, `Erroneous`) into `env`
/// (`MemberEnter.memberEnter`).
pub(crate) fn member_enter(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) {
    match ctx.trees[tree].kind {
        TreeKind::MethodDecl { .. } => visit_method_def(ctx, tree, env),
        TreeKind::VarDecl { .. } => visit_var_def(ctx, tree, env),
        TreeKind::Erroneous { ref errs } => {
            let errs = errs.clone();
            member_enter_list(ctx, &errs, env);
        }
        _ => {}
    }
}

/// Enter a list of member declarations into `env` (`MemberEnter.memberEnter(List)`).
pub(crate) fn member_enter_list(ctx: &mut CompilerContext<'_>, trees: &[TreeId], env: EnvId) {
    for &t in trees {
        member_enter(ctx, t, env);
    }
}

/// Create a fresh environment for a method declaration / body (`MemberEnter.methodEnv`).
///
/// Creates a nested method scope owned by `tree.sym` and increments `static_level`
/// for `static` methods.
pub(crate) fn method_env(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> EnvId {
    let parent_scope = ctx.envs[env].info.scope;
    let msym = match ctx.trees[tree].kind {
        TreeKind::MethodDecl { sym: Some(s), .. } => s,
        _ => ctx.scopes[parent_scope].owner,
    };
    let mscope = ctx.scopes.create_writeable(msym, Some(parent_scope));
    let mut info = ctx.envs[env].info.clone();
    info.scope = mscope;

    if let TreeKind::MethodDecl {
        mods,
        sym: Some(ms),
        ..
    } = ctx.trees[tree].kind
    {
        let mty = ctx.syms[ms].ty;
        if ctx.types[mty].tag != TypeTag::None {
            info.return_result = Some(types::return_type(ctx, mty));
        }
        let mflags = ctx.syms[ms].flags | tree_info::flags(&ctx.trees, mods);
        if (mflags & flags::STATIC) != 0 {
            info.static_level += 1;
        }
    }

    let local_env = ctx.envs.dup(env, tree, info);
    ctx.envs[local_env].encl_method = Some(tree);
    local_env
}

/// Create a method body environment pre-populated with its type parameters and formal
/// parameters (`MemberEnter.getMethodEnv`).
pub(crate) fn get_method_env(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> EnvId {
    let menv = method_env(ctx, tree, env);
    let scope = ctx.envs[menv].info.scope;
    if let TreeKind::MethodDecl {
        ref typarams,
        ref params,
        ..
    } = ctx.trees[tree].kind
    {
        let typarams = typarams.clone();
        let params = params.clone();
        for tp in typarams {
            if let Some(ty) = ctx.trees[tp].ty
                && let Some(tsym) = ctx.types[ty].tsym
            {
                let name = ctx.syms[tsym].name;
                ctx.scopes.enter_if_absent(scope, name, tsym);
            }
        }
        for p in params {
            if let TreeKind::VarDecl {
                name,
                sym: Some(vsym),
                ..
            } = ctx.trees[p].kind
                && name != ctx.names.empty
            {
                ctx.scopes.enter_if_absent(scope, name, vsym);
            }
        }
    }
    menv
}

/// Create a fresh environment for a field or variable initializer (`MemberEnter.initEnv`).
pub(crate) fn init_env(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> EnvId {
    let mut info = ctx.envs[env].info.clone();
    if let TreeKind::VarDecl {
        mods,
        sym: Some(vsym),
        ..
    } = ctx.trees[tree].kind
    {
        if ctx.syms[vsym]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Typ)
        {
            info.scope = ctx
                .scopes
                .create_writeable(vsym, Some(ctx.envs[env].info.scope));
        }
        let mflags = tree_info::flags(&ctx.trees, mods);
        let encl_is_intf = match ctx.trees[ctx.envs[env].encl_class].kind {
            TreeKind::ClassDecl {
                sym: Some(csym), ..
            } => (ctx.syms[csym].flags & flags::INTERFACE) != 0,
            _ => false,
        };
        if (mflags & flags::STATIC) != 0 || (encl_is_intf && ctx.envs[env].encl_method.is_none()) {
            info.static_level += 1;
        }
    }
    ctx.envs.dup(env, tree, info)
}

// =========================================================================
// Method & variable entry (`visitMethodDef`, `visitVarDef`, `signature`)
// =========================================================================

fn visit_method_def(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) {
    let pos = ctx.trees[tree].pos;
    let (mods_tree, name, restype, typarams, recvparam, params, thrown, default_value) =
        match &ctx.trees[tree].kind {
            TreeKind::MethodDecl {
                mods,
                name,
                restype,
                typarams,
                recvparam,
                params,
                thrown,
                default_value,
                ..
            } => (
                *mods,
                *name,
                *restype,
                typarams.clone(),
                *recvparam,
                params.clone(),
                thrown.clone(),
                *default_value,
            ),
            _ => return,
        };

    let (mods_flags, mods_annotations) = match &ctx.trees[mods_tree].kind {
        TreeKind::Modifiers { flags, annotations } => (*flags, annotations.clone()),
        _ => (0, Vec::new()),
    };

    let encl_scope = enter::enter_scope(ctx, env);
    let owner = ctx.scopes[encl_scope].owner;

    let msym = ctx.syms.alloc(SymData {
        kind: Kind::Mth,
        flags: 0,
        name,
        owner: Some(owner),
        ty: ctx.symtab.no_type,
        erasure_field: None,
        completer: Completer::None,
        metadata: Default::default(),
        detail: SymKind::Method(MethodSymData::default()),
    });

    let checked_flags = check::check_flags(ctx, pos, mods_flags, msym, tree);
    ctx.syms[msym].flags = checked_flags;

    if let TreeKind::MethodDecl { ref mut sym, .. } = ctx.trees[tree].kind {
        *sym = Some(msym);
    }

    // If this is a default interface method, mark the enclosing interface with `DEFAULT`.
    if (mods_flags & flags::DEFAULT) != 0 {
        ctx.syms[owner].flags |= flags::DEFAULT;
    }

    let local_env = method_env(ctx, tree, env);

    // Compute the method signature (`ForAll` if generic, else `MethodType`).
    let mtype = signature(
        ctx, msym, &typarams, &params, restype, recvparam, &thrown, local_env,
    );
    ctx.syms[msym].ty = mtype;
    ctx.trees[tree].ty = Some(mtype);

    if types::is_signature_polymorphic(ctx, msym) {
        ctx.syms[msym].flags |= flags::SIGNATURE_POLYMORPHIC;
    }

    // Record parameter symbols on `MethodSymData.params` and check `VARARGS` on last param.
    let mut param_syms = Vec::with_capacity(params.len());
    let mut last_param_mods: Option<TreeId> = None;
    for &p in &params {
        if let TreeKind::VarDecl {
            mods: pmods,
            sym: Some(psym),
            ..
        } = ctx.trees[p].kind
        {
            param_syms.push(psym);
            last_param_mods = Some(pmods);
        }
    }
    if let SymKind::Method(ref mut mdata) = ctx.syms[msym].detail {
        mdata.params = param_syms;
    }
    if let Some(last_mods) = last_param_mods
        && (tree_info::flags(&ctx.trees, last_mods) & flags::VARARGS) != 0
    {
        ctx.syms[msym].flags |= flags::VARARGS;
    }

    // Enter into class scope after checking uniqueness.
    if check::check_unique(ctx, pos, msym, encl_scope) {
        ctx.scopes.enter(encl_scope, name, msym);
    }

    // Schedule declaration annotations and annotation-element default value.
    annotate::annotate_later(ctx, &mods_annotations, local_env, msym);
    if let Some(dv) = default_value {
        annotate::annotate_default_value_later(ctx, dv, local_env, msym);
    }
}

/// Construct method type from method signature (`MemberEnter.signature`).
#[expect(
    clippy::too_many_arguments,
    reason = "matches javac MemberEnter.signature"
)]
fn signature(
    ctx: &mut CompilerContext<'_>,
    msym: SymId,
    typarams: &[TreeId],
    params: &[TreeId],
    restype: Option<TreeId>,
    recvparam: Option<TreeId>,
    thrown: &[TreeId],
    env: EnvId,
) -> TypeId {
    // 1. Enter and attribute method type parameters.
    let tvars = enter::class_enter_list(ctx, typarams, Some(env));
    if !typarams.is_empty() {
        attr::attrib_type_variables(ctx, typarams, env, true);
    }

    // 2. Enter and attribute formal value parameters.
    let mut argtypes = Vec::with_capacity(params.len());
    for &p in params {
        member_enter(ctx, p, env);
        let pty = match ctx.trees[p].kind {
            TreeKind::VarDecl {
                vartype: Some(vt),
                sym,
                ..
            } => ctx.trees[vt]
                .ty
                .or_else(|| sym.map(|s| ctx.syms[s].ty))
                .unwrap_or(ctx.symtab.err_type),
            TreeKind::VarDecl { sym: Some(s), .. } => ctx.syms[s].ty,
            _ => ctx.symtab.err_type,
        };
        argtypes.push(pty);
    }

    // 3. Attribute return type (`void` for constructors).
    let res_ty = match restype {
        None => ctx.symtab.void_type,
        Some(rt) => ctx.trees[rt]
            .ty
            .unwrap_or_else(|| attr::attrib_type(ctx, rt, env)),
    };

    // 4. Attribute optional receiver parameter (`T this`).
    let recv_ty = recvparam.map(|rp| {
        member_enter(ctx, rp, env);
        match ctx.trees[rp].kind {
            TreeKind::VarDecl {
                vartype: Some(vt),
                sym,
                ..
            } => ctx.trees[vt]
                .ty
                .or_else(|| sym.map(|s| ctx.syms[s].ty))
                .unwrap_or(ctx.symtab.err_type),
            _ => ctx.symtab.err_type,
        }
    });

    // 5. Attribute thrown exception types.
    let mut thrown_types = Vec::with_capacity(thrown.len());
    for &exc_tree in thrown {
        let mut exc = attr::attrib_type(ctx, exc_tree, env);
        if ctx.types[exc].tag != TypeTag::TypeVar {
            exc = check::check_class_type(ctx, ctx.trees[exc_tree].pos, exc);
        } else if let Some(tsym) = ctx.types[exc].tsym
            && ctx.syms[tsym].owner == Some(msym)
        {
            // Mark method type variable used in `throws` clause.
            ctx.syms[tsym].flags |= flags::THROWS;
        }
        thrown_types.push(exc);
    }

    let mtype = ctx
        .types
        .alloc_method(argtypes, res_ty, thrown_types, ctx.symtab.method_class);
    if let Some(rt) = recv_ty
        && let TypeKind::Method(ref mut mdata) = ctx.types[mtype].kind
    {
        mdata.recvtype = Some(rt);
    }

    if tvars.is_empty() {
        mtype
    } else {
        ctx.types.alloc_forall(tvars, mtype)
    }
}

fn visit_var_def(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) {
    let pos = ctx.trees[tree].pos;
    let (mods_tree, name, nameexpr, vartype_tree, init_tree) = match ctx.trees[tree].kind {
        TreeKind::VarDecl {
            mods,
            name,
            nameexpr,
            vartype,
            init,
            ..
        } => (mods, name, nameexpr, vartype, init),
        _ => return,
    };

    let (mods_flags, mods_annotations) = match &ctx.trees[mods_tree].kind {
        TreeKind::Modifiers { flags, annotations } => (*flags, annotations.clone()),
        _ => (0, Vec::new()),
    };

    let scope_owner = ctx.scopes[ctx.envs[env].info.scope].owner;
    let local_env = if (mods_flags & flags::STATIC) != 0
        || (ctx.syms[scope_owner].flags & flags::INTERFACE) != 0
    {
        let mut info = ctx.envs[env].info.clone();
        info.static_level += 1;
        ctx.envs.dup(env, tree, info)
    } else {
        env
    };

    // Attribute variable type.
    let mut vty = if let Some(vt) = vartype_tree {
        let is_enum_const = (mods_flags & flags::ENUM) != 0
            && init_tree.is_some_and(|i| matches!(ctx.trees[i].kind, TreeKind::NewClass { .. }));
        if is_enum_const {
            // Enum constant's type is the enclosing enum class (`attr.attribIdentAsEnumType`).
            let encl_sym = match ctx.trees[ctx.envs[env].encl_class].kind {
                TreeKind::ClassDecl {
                    sym: Some(csym), ..
                } => Some(csym),
                _ => None,
            };
            if let Some(csym) = encl_sym {
                let cty = ctx.syms[csym].ty;
                ctx.trees[vt].ty = Some(cty);
                if let TreeKind::Ident { ref mut sym, .. } = ctx.trees[vt].kind {
                    *sym = Some(csym);
                }
                cty
            } else {
                attr::attrib_type(ctx, vt, local_env)
            }
        } else {
            let ty = ctx.trees[vt]
                .ty
                .unwrap_or_else(|| attr::attrib_type(ctx, vt, local_env));
            if let Some(ne) = nameexpr {
                // Receiver parameter validation (`MemberEnter.checkReceiver`).
                let _ = attr::attrib_expr(ctx, ne, local_env);
            }
            ty
        }
    } else if ctx.syms[scope_owner].kind == Kind::Mth {
        // Implicitly typed lambda parameter
        ctx.symtab.no_type
    } else {
        ctx.symtab.err_type
    };

    // Ensure varargs parameter has an array type (`cst_bridge` wraps `T...` in `TypeArray`,
    // and synthetic varargs params without `TypeArray` are wrapped here).
    if (mods_flags & flags::VARARGS) != 0
        && ctx.types[vty].tag != TypeTag::Array
        && !types::is_erroneous(ctx, vty)
    {
        vty = types::make_array_type(ctx, vty);
        if let Some(vt) = vartype_tree {
            ctx.trees[vt].ty = Some(vty);
        }
    }

    let encl_scope = enter::enter_scope(ctx, env);
    let owner = ctx.scopes[encl_scope].owner;

    let is_record_component = (mods_flags
        & (flags::PRIVATE | flags::FINAL | flags::GENERATED_MEMBER | flags::RECORD))
        == (flags::PRIVATE | flags::FINAL | flags::GENERATED_MEMBER | flags::RECORD);

    let vsym = ctx.syms.alloc(SymData {
        kind: Kind::Var,
        flags: 0,
        name,
        owner: Some(owner),
        ty: vty,
        erasure_field: None,
        completer: Completer::None,
        metadata: Default::default(),
        detail: SymKind::Var(VarSymData {
            pos,
            adr: -1,
            const_value: None,
            is_const_evaluating: false,
            is_record_component,
            is_param: (mods_flags & flags::PARAMETER) != 0,
            is_binding: (mods_flags & flags::MATCH_BINDING) != 0,
            accessor: None,
            dynamic: None,
        }),
    });

    let mut checked_flags = check::check_flags(ctx, pos, mods_flags, vsym, tree);
    if init_tree.is_some() {
        checked_flags |= flags::HASINIT;
    }
    ctx.syms[vsym].flags = checked_flags;

    if let TreeKind::VarDecl { ref mut sym, .. } = ctx.trees[tree].kind {
        *sym = Some(vsym);
    }
    ctx.trees[tree].ty = Some(vty);

    // Register lazy compile-time constant evaluation (`MemberEnter.visitVarDef`,
    // `VarSymbol.setLazyConstValue`) so forward and cross-class references to `final`
    // constant fields evaluate on demand before their enclosing class body is attributed.
    if let Some(init) = init_tree
        && (checked_flags & flags::FINAL) != 0
        && needs_lazy_const_value(ctx, init)
    {
        let ienv = init_env(ctx, tree, env);
        ctx.envs[ienv].info.encl_var = Some(vsym);
        ctx.syms.set_lazy_const(
            vsym,
            crate::code::symbol::LazyConstInit {
                init_env: ienv,
                decl_tree: tree,
            },
        );
    }

    // Unnamed variables (`_`) are not entered into scope.
    let is_unnamed = name == ctx.names.empty;
    if !is_unnamed {
        let is_gen_record_ctor_param = ctx.syms[owner].kind == Kind::Mth
            && (ctx.syms[owner].flags & (flags::GENERATEDCONSTR | flags::RECORD))
                == (flags::GENERATEDCONSTR | flags::RECORD);
        if is_gen_record_ctor_param {
            ctx.scopes.enter(encl_scope, name, vsym);
        } else if check::check_unique(ctx, pos, vsym, encl_scope) {
            check::check_transparent_var(ctx, pos, vsym, encl_scope);
            ctx.scopes.enter(encl_scope, name, vsym);
        } else if ctx.syms[owner].kind == Kind::Mth
            || (checked_flags
                & (flags::PRIVATE | flags::FINAL | flags::GENERATED_MEMBER | flags::RECORD))
                == (flags::PRIVATE | flags::FINAL | flags::GENERATED_MEMBER | flags::RECORD)
        {
            // Parameters and record backing fields are still entered for downstream recovery.
            ctx.scopes.enter(encl_scope, name, vsym);
        }
    }

    annotate::annotate_later(ctx, &mods_annotations, local_env, vsym);
}

/// Check whether an initializer expression could be a JLS §15.28 compile-time constant
/// expression (`MemberEnter.needsLazyConstValue`).
pub(crate) fn needs_lazy_const_value(ctx: &CompilerContext<'_>, expr: TreeId) -> bool {
    match ctx.trees[expr].kind {
        TreeKind::Literal { .. } | TreeKind::Ident { .. } => true,
        TreeKind::Parens { expr: inner } | TreeKind::TypeCast { expr: inner, .. } => {
            needs_lazy_const_value(ctx, inner)
        }
        TreeKind::Select { selected, .. } => needs_lazy_const_value(ctx, selected),
        TreeKind::Unary { op, arg, .. } => {
            matches!(
                op,
                UnaryOp::Pos | UnaryOp::Neg | UnaryOp::Not | UnaryOp::Compl
            ) && needs_lazy_const_value(ctx, arg)
        }
        TreeKind::Binary { op, lhs, rhs, .. } => {
            matches!(
                op,
                BinaryOp::Plus
                    | BinaryOp::Minus
                    | BinaryOp::Mul
                    | BinaryOp::Div
                    | BinaryOp::Mod
                    | BinaryOp::Sl
                    | BinaryOp::Sr
                    | BinaryOp::Usr
                    | BinaryOp::Lt
                    | BinaryOp::Le
                    | BinaryOp::Gt
                    | BinaryOp::Ge
                    | BinaryOp::Eq
                    | BinaryOp::Ne
                    | BinaryOp::BitAnd
                    | BinaryOp::BitXor
                    | BinaryOp::BitOr
                    | BinaryOp::And
                    | BinaryOp::Or
            ) && needs_lazy_const_value(ctx, lhs)
                && needs_lazy_const_value(ctx, rhs)
        }
        TreeKind::Conditional {
            cond,
            truepart,
            falsepart,
            ..
        } => {
            needs_lazy_const_value(ctx, cond)
                && needs_lazy_const_value(ctx, truepart)
                && needs_lazy_const_value(ctx, falsepart)
        }
        _ => false,
    }
}
