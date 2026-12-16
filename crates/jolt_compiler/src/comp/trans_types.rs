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
//! Rust port of OpenJDK javac 25.0.3 `comp/TransTypes.java`.
//!
//! Translates generic Java ASTs into erased JVM-typed ASTs while preserving
//! generic signatures on symbols for `ClassWriter`:
//! - Inserts synthetic `TypeCast` (`checkcast`) nodes via [`TransTypes::coerce`] /
//!   [`TransTypes::retype`] wherever erasure widens a type.
//! - Synthesizes `SYNTHETIC | BRIDGE` forwarding methods in javac's exact
//!   superclass-then-interface order ([`TransTypes::add_bridges`]).
//! - Converts member references requiring adaptation (varargs, `super`, array ops,
//!   inner constructors, intersection/union params, cross-package protected) into
//!   lambdas before `LambdaToMethod`.

use hashbrown::HashSet;

use crate::code::{
    Completer, Kind, MethodSymData, SymData, SymId, SymKind, TypeId, TypeKind, TypeTag, VarSymData,
    flags, types,
};
use crate::comp::env::EnvId;
use crate::context::CompilerContext;
use crate::tree::{
    LambdaParamKind, PolyKind, RefMode, ReferenceKind, TreeId, TreeKind, TreeNode, UnaryOp,
    tree_info,
};
use crate::util::Pos;

/// Entry point called by `JavaCompiler.desugar` (`TransTypes.translateTopLevelClass`).
pub(crate) fn translate_toplevel_class(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
) -> TreeId {
    // Match `JavaCompiler.desugar`: `make.at(Position.FIRSTPOS)` before translating each
    // top-level class so `Gen`'s root `TreeMaker.pos` starts at `0` (line 1) for every
    // top-level unit unless updated by `Attr.makeNullCheck` during desugaring.
    ctx.trees.root_make_pos = 0;
    let mut tt = TransTypes {
        env,
        pt: None,
        return_type: None,
        current_class: None,
        poly_return_override: None,
        poly_sig_cache: Vec::new(),
    };
    tt.translate(ctx, tree, None)
}

struct TransTypes {
    env: EnvId,
    pt: Option<TypeId>,
    return_type: Option<TypeId>,
    current_class: Option<SymId>,
    /// Target return type for a direct signature-polymorphic `Apply` inside `Exec` (`void`)
    /// or `TypeCast` (`erasure(cast.clazz.ty)`), matching `Infer.instantiatePolymorphicSignatureInstance`.
    poly_return_override: Option<(TreeId, TypeId)>,
    /// Cache of synthetic `@PolymorphicSignature` `MethodSymbol` instances keyed by
    /// `(base_sym, erased_ret, implicit_arg_types)` matching `Resolve.findPolymorphicSignatureInstance`
    /// + `Infer.ImplicitArgType` (`visitClassType` erases class types; `TypeVar` stays un-erased).
    poly_sig_cache: Vec<(SymId, TypeId, Vec<TypeId>, SymId)>,
}

// ============================================================================
// Type tree synthesis & coercion helpers
// ============================================================================

/// Build a typed AST representing an erased type (`TreeMaker.Type`).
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
            let elem_tree = make_type_tree(ctx, pos, elemtype);
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ty),
                kind: TreeKind::TypeArray {
                    elemtype: elem_tree,
                },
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

/// Strip compile-time constant metadata to obtain the base type (`Type.baseType`).
fn base_type(ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
    if ctx.types[ty].metadata.const_value.is_none() {
        return ty;
    }
    let tag = ctx.types[ty].tag;
    if let Some(p) = ctx.symtab.primitive_type(tag) {
        return p;
    }
    if let Some(tsym) = ctx.types[ty].tsym {
        return ctx.syms[tsym].ty;
    }
    ty
}

/// Compute and cache the erased type of a symbol (`Symbol.erasure(Types)`).
fn sym_erasure(ctx: &mut CompilerContext<'_>, sym: SymId) -> TypeId {
    if let Some(e) = ctx.syms[sym].erasure_field {
        return e;
    }
    let ty = ctx.syms[sym].ty;
    let e = types::erasure(ctx, ty);
    ctx.syms[sym].erasure_field = Some(e);
    e
}

fn packge_of(ctx: &CompilerContext<'_>, mut sym: SymId) -> Option<SymId> {
    for _ in 0..64 {
        if ctx.syms[sym].kind == Kind::Pck {
            return Some(sym);
        }
        sym = ctx.syms[sym].owner?;
    }
    None
}

fn is_inner_or_local_class(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
    if !matches!(ctx.syms[sym].detail, SymKind::Class(_)) {
        return false;
    }
    if (ctx.syms[sym].flags & flags::STATIC) != 0 {
        return false;
    }
    if let Some(owner) = ctx.syms[sym].owner {
        matches!(ctx.syms[owner].kind, Kind::Typ | Kind::Mth | Kind::Var)
            && !ctx.syms[owner].is_interface()
    } else {
        false
    }
}

fn make_null_check(ctx: &mut CompilerContext<'_>, expr: TreeId) -> TreeId {
    let pos = ctx.trees[expr].pos;
    let ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
    let op_sym = crate::comp::operators::resolve_unary(ctx, pos, UnaryOp::NullChk, ty);
    ctx.trees.alloc(TreeNode {
        pos,
        end_pos: pos,
        ty: Some(ty),
        kind: TreeKind::Unary {
            op: UnaryOp::NullChk,
            arg: expr,
            operator: Some(op_sym),
        },
    })
}

impl TransTypes {
    /// Insert a synthetic `(target) tree` cast unless `tree.ty` already equals `target` (`TransTypes.cast`).
    fn cast(&self, ctx: &mut CompilerContext<'_>, tree: TreeId, target: TypeId) -> TreeId {
        let tree_ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.no_type);
        if types::is_same_type(ctx, tree_ty, target) {
            return tree;
        }
        let pos = ctx.trees[tree].pos;
        // Match `TransTypes.cast`: a synthetic cast to an inaccessible type is a compile-time error
        // (`compiler.err.report.access`), e.g. casting `Box<Outer.Shown>.get()` to `private Outer.Hidden`.
        let mut elem = target;
        while let TypeKind::Array { elemtype } = ctx.types[elem].kind {
            elem = elemtype;
        }
        if ctx.types[elem].tag == TypeTag::Class
            && let Some(tsym) = ctx.types[elem].tsym
            && (ctx.syms[tsym].flags & flags::COMPOUND) == 0
            && ctx.syms[tsym].name != ctx.names.empty
            && !crate::comp::resolve::is_accessible(ctx, self.env, ctx.symtab.no_type, tsym)
        {
            crate::comp::resolve::report_inaccessible_type(ctx, pos, tsym);
        }
        let clazz = make_type_tree(ctx, pos, target);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(target),
            kind: TreeKind::TypeCast { clazz, expr: tree },
        })
    }

    /// Coerce `tree` to erased `target` unless already assignable (`TransTypes.coerce`).
    fn coerce(&self, ctx: &mut CompilerContext<'_>, tree: TreeId, target: TypeId) -> TreeId {
        let Some(tree_ty) = ctx.trees[tree].ty else {
            return tree;
        };
        if matches!(
            ctx.types[tree_ty].tag,
            TypeTag::None | TypeTag::Void | TypeTag::Error | TypeTag::Bot
        ) || matches!(
            ctx.types[target].tag,
            TypeTag::None | TypeTag::Void | TypeTag::Error
        ) {
            return tree;
        }
        let btarget = base_type(ctx, target);
        if types::is_primitive(ctx, tree_ty) == types::is_primitive(ctx, btarget) {
            let mut warn = false;
            if types::is_assignable(ctx, tree_ty, btarget, &mut warn) {
                tree
            } else {
                self.cast(ctx, tree, btarget)
            }
        } else {
            tree
        }
    }

    /// Retype `tree` to `erased_type` and coerce to `target` if needed (`TransTypes.retype`).
    fn retype(
        &self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        erased_type: TypeId,
        target: Option<TypeId>,
    ) -> TreeId {
        if !types::is_primitive(ctx, erased_type) {
            let effective_target = match target {
                Some(t) if types::is_primitive(ctx, t) => {
                    ctx.trees[tree].ty.map(|orig| types::erasure(ctx, orig))
                }
                other => other,
            };
            ctx.trees[tree].ty = Some(erased_type);
            if let Some(t) = effective_target {
                return self.coerce(ctx, tree, t);
            }
        }
        tree
    }

    /// Translate argument list with corresponding erased parameter target types (`TransTypes.translateArgs`).
    fn translate_args(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        args: Vec<TreeId>,
        parameters: &[TypeId],
        varargs_element: Option<TypeId>,
    ) -> Vec<TreeId> {
        if parameters.is_empty() {
            return args
                .into_iter()
                .map(|a| self.translate(ctx, a, None))
                .collect();
        }
        let mut out = Vec::with_capacity(args.len());
        let fixed_count = if varargs_element.is_some() {
            parameters.len().saturating_sub(1)
        } else {
            parameters.len()
        };
        for (i, arg) in args.into_iter().enumerate() {
            let target = if i < fixed_count {
                Some(parameters[i])
            } else if let Some(ve) = varargs_element {
                Some(ve)
            } else {
                parameters.last().copied()
            };
            out.push(self.translate(ctx, arg, target));
        }
        out
    }

    // ========================================================================
    // Bridge method synthesis (`TransTypes.addBridges` / `addBridgeIfNeeded` / `addBridge`)
    // ========================================================================

    /// Find existing method in `origin` or its superclasses matching `meth`'s exact erased signature
    /// (`MethodSymbol.binaryImplementation`).
    fn binary_implementation(
        ctx: &mut CompilerContext<'_>,
        meth: SymId,
        origin: SymId,
    ) -> Option<SymId> {
        let meth_name = ctx.syms[meth].name;
        let meth_erasure = sym_erasure(ctx, meth);
        let meth_params = types::param_types(ctx, meth_erasure);
        let meth_ret = types::return_type(ctx, meth_erasure);

        let mut cur_ty = ctx.syms[origin].ty;
        for _ in 0..64 {
            let Some(csym) = ctx.types[cur_ty].tsym else {
                break;
            };
            ctx.complete(csym);
            let scope = match &ctx.syms[csym].detail {
                SymKind::Class(c) => c.members_field,
                _ => None,
            };
            if let Some(sc) = scope {
                for cand in ctx.scopes.get_symbols_by_name(sc, meth_name) {
                    if ctx.syms[cand].kind != Kind::Mth {
                        continue;
                    }
                    if (ctx.syms[cand].flags & flags::STATIC) != 0 {
                        continue;
                    }
                    let cand_erasure = sym_erasure(ctx, cand);
                    let cand_params = types::param_types(ctx, cand_erasure);
                    let cand_ret = types::return_type(ctx, cand_erasure);
                    if cand_params.len() == meth_params.len()
                        && cand_params
                            .iter()
                            .zip(meth_params.iter())
                            .all(|(&a, &b)| types::is_same_type(ctx, a, b))
                        && types::is_same_type(ctx, cand_ret, meth_ret)
                    {
                        return Some(cand);
                    }
                }
            }
            let st = types::supertype(ctx, cur_ty);
            if ctx.types[st].tag != TypeTag::Class || st == cur_ty {
                break;
            }
            cur_ty = st;
        }
        None
    }

    fn is_same_member_when_erased(
        ctx: &mut CompilerContext<'_>,
        dest: TypeId,
        method: SymId,
        method_erasure: TypeId,
    ) -> bool {
        let mty = types::member_type(ctx, dest, method);
        let emty = types::erasure(ctx, mty);
        types::is_same_type(ctx, emty, method_erasure)
    }

    fn is_bridge_needed(
        ctx: &mut CompilerContext<'_>,
        method: SymId,
        impl_sym: SymId,
        dest: TypeId,
    ) -> bool {
        if impl_sym != method {
            let method_erasure = sym_erasure(ctx, method);
            if !Self::is_same_member_when_erased(ctx, dest, method, method_erasure) {
                return true;
            }
            let impl_erasure = sym_erasure(ctx, impl_sym);
            if !Self::is_same_member_when_erased(ctx, dest, impl_sym, impl_erasure) {
                return true;
            }
            !types::is_same_type(ctx, impl_erasure, method_erasure)
        } else {
            if (ctx.syms[method].flags & flags::ABSTRACT) != 0 {
                return false;
            }
            let method_erasure = sym_erasure(ctx, method);
            !Self::is_same_member_when_erased(ctx, dest, method, method_erasure)
        }
    }

    fn add_bridge(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        meth: SymId,
        impl_sym: SymId,
        origin: SymId,
        bridges: &mut Vec<TreeId>,
    ) {
        let impl_erasure = sym_erasure(ctx, impl_sym);
        let bridge_ty = sym_erasure(ctx, meth);
        let impl_flags = ctx.syms[impl_sym].flags;
        let bridge_flags = (impl_flags & flags::ACCESS_FLAGS)
            | flags::SYNTHETIC
            | flags::BRIDGE
            | if ctx.syms[origin].is_interface() {
                flags::DEFAULT
            } else {
                0
            };

        let meth_name = ctx.syms[meth].name;
        let bridge_arg_types = types::param_types(ctx, bridge_ty);
        let bridge_ret_type = types::return_type(ctx, bridge_ty);
        let impl_arg_types = types::param_types(ctx, impl_erasure);
        let impl_ret_type = types::return_type(ctx, impl_erasure);

        let impl_params = match &ctx.syms[impl_sym].detail {
            SymKind::Method(m) => m.params.clone(),
            _ => Vec::new(),
        };

        let bridge_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: bridge_flags,
            name: meth_name,
            owner: Some(origin),
            ty: bridge_ty,
            erasure_field: Some(bridge_ty),
            completer: Completer::None,
            metadata: ctx.syms[impl_sym].metadata.clone(),
            detail: SymKind::Method(MethodSymData::default()),
        });

        // Create synthetic parameter symbols and `VarDecl`s.
        let mut param_syms = Vec::with_capacity(bridge_arg_types.len());
        let mut param_trees = Vec::with_capacity(bridge_arg_types.len());
        let mut arg_idents = Vec::with_capacity(bridge_arg_types.len());
        for (i, &arg_ty) in bridge_arg_types.iter().enumerate() {
            let pname = if let Some(&ip) = impl_params.get(i) {
                ctx.syms[ip].name
            } else {
                ctx.names.from_str(&format!("x${i}"))
            };
            let pflags = impl_params.get(i).map_or(0, |&ip| ctx.syms[ip].flags)
                | flags::SYNTHETIC
                | flags::PARAMETER;
            let pmeta = impl_params
                .get(i)
                .map(|&ip| ctx.syms[ip].metadata.clone())
                .unwrap_or_default();
            let psym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: pflags,
                name: pname,
                owner: Some(bridge_sym),
                ty: arg_ty,
                erasure_field: Some(arg_ty),
                completer: Completer::None,
                metadata: pmeta,
                detail: SymKind::Var(VarSymData {
                    pos,
                    is_param: true,
                    ..Default::default()
                }),
            });
            param_syms.push(psym);

            let pmods = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Modifiers {
                    flags: pflags,
                    annotations: Vec::new(),
                },
            ));
            let ptype_tree = make_type_tree(ctx, pos, arg_ty);
            let pdecl = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(arg_ty),
                kind: TreeKind::VarDecl {
                    mods: pmods,
                    name: pname,
                    nameexpr: None,
                    vartype: Some(ptype_tree),
                    init: None,
                    sym: Some(psym),
                },
            });
            param_trees.push(pdecl);

            let ident = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(arg_ty),
                kind: TreeKind::Ident {
                    name: pname,
                    sym: Some(psym),
                },
            });
            let coerced_arg = if let Some(&impl_arg_ty) = impl_arg_types.get(i) {
                self.coerce(ctx, ident, impl_arg_ty)
            } else {
                ident
            };
            arg_idents.push(coerced_arg);
        }

        if let SymKind::Method(ref mut m) = ctx.syms[bridge_sym].detail {
            m.params = param_syms;
        }

        // Receiver: `this` if `impl` is declared on `origin`, else `super` (which causes `invokespecial`).
        // Matches `TreeMaker.This(t)` / `TreeMaker.Super(t, owner)` using a `VarSymbol` (not a
        // `ClassSymbol`, which `Gen.visitSelect` treats as a `super` dispatch!).
        let receiver = if ctx.syms[impl_sym].owner == Some(origin) {
            let origin_erased = sym_erasure(ctx, origin);
            let this_sym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::FINAL | flags::HASINIT,
                name: ctx.names._this,
                owner: Some(origin),
                ty: origin_erased,
                erasure_field: Some(origin_erased),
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
                ty: Some(origin_erased),
                kind: TreeKind::Ident {
                    name: ctx.names._this,
                    sym: Some(this_sym),
                },
            })
        } else {
            let st = types::supertype(ctx, ctx.syms[origin].ty);
            let st_sym = ctx.types[st].tsym.unwrap_or(origin);
            let st_erased = sym_erasure(ctx, st_sym);
            let super_sym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::FINAL | flags::HASINIT,
                name: ctx.names._super,
                owner: Some(origin),
                ty: st_erased,
                erasure_field: Some(st_erased),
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
                ty: Some(st_erased),
                kind: TreeKind::Ident {
                    name: ctx.names._super,
                    sym: Some(super_sym),
                },
            })
        };

        let select = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(impl_erasure),
            kind: TreeKind::Select {
                selected: receiver,
                name: ctx.syms[impl_sym].name,
                sym: Some(impl_sym),
            },
        });
        let call = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(impl_ret_type),
            kind: TreeKind::Apply {
                typeargs: Vec::new(),
                meth: select,
                args: arg_idents,
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        });

        let stat = if ctx.types[impl_ret_type].tag == TypeTag::Void {
            ctx.trees
                .alloc(TreeNode::new(pos, TreeKind::Exec { expr: call }))
        } else {
            let ret_val = self.coerce(ctx, call, bridge_ret_type);
            ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Return {
                    expr: Some(ret_val),
                },
            ))
        };

        let body = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![stat],
                endpos: pos,
            },
        });
        let mmods = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Modifiers {
                flags: bridge_flags,
                annotations: Vec::new(),
            },
        ));
        let restype = make_type_tree(ctx, pos, bridge_ret_type);
        let md = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(bridge_ty),
            kind: TreeKind::MethodDecl {
                mods: mmods,
                name: meth_name,
                restype: Some(restype),
                typarams: Vec::new(),
                recvparam: None,
                params: param_trees,
                thrown: Vec::new(),
                body: Some(body),
                default_value: None,
                sym: Some(bridge_sym),
            },
        });

        bridges.push(md);

        if let SymKind::Class(ref cdata) = ctx.syms[origin].detail
            && let Some(scope) = cdata.members_field
        {
            ctx.scopes.enter(scope, meth_name, bridge_sym);
        }
    }

    fn add_bridge_if_needed(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        sym: SymId,
        origin: SymId,
        bridges: &mut Vec<TreeId>,
    ) {
        if ctx.syms[sym].kind != Kind::Mth
            || ctx.syms[sym].name == ctx.names.init
            || (ctx.syms[sym].flags & (flags::PRIVATE | flags::STATIC | flags::SYNTHETIC)) != 0
            || !types::is_member_of(ctx, sym, origin)
        {
            return;
        }
        let bridge = Self::binary_implementation(ctx, sym, origin);
        let impl_sym = types::implementation(ctx, sym, origin, true);
        let needs_check = match bridge {
            None => true,
            Some(b) if b == sym => true,
            Some(b) => impl_sym.is_some_and(|imp| {
                let b_owner = ctx.syms[b].owner;
                let imp_owner = ctx.syms[imp].owner;
                match (b_owner, imp_owner) {
                    (Some(bo), Some(io)) => !types::is_subclass(ctx, bo, io),
                    _ => false,
                }
            }),
        };
        if !needs_check {
            return;
        }
        let origin_ty = ctx.syms[origin].ty;
        if let Some(imp) = impl_sym {
            if bridge != Some(imp) && Self::is_bridge_needed(ctx, sym, imp, origin_ty) {
                self.add_bridge(ctx, pos, sym, imp, origin, bridges);
            } else if imp == sym
                && ctx.syms[imp].owner != Some(origin)
                && (ctx.syms[imp].flags & flags::FINAL) == 0
                && (ctx.syms[sym].flags & (flags::ABSTRACT | flags::PUBLIC)) == flags::PUBLIC
                && (ctx.syms[origin].flags & flags::PUBLIC)
                    > ctx.syms[imp]
                        .owner
                        .map_or(0, |o| ctx.syms[o].flags & flags::PUBLIC)
            {
                // Reflection visibility bridge for public method inherited from package-private superclass.
                self.add_bridge(ctx, pos, sym, imp, origin, bridges);
            }
        }
    }

    fn add_bridges_from_type(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        i_sym: SymId,
        origin: SymId,
        bridges: &mut Vec<TreeId>,
        visited: &mut HashSet<SymId>,
    ) {
        if !visited.insert(i_sym) {
            return;
        }
        ctx.complete(i_sym);
        let members = match &ctx.syms[i_sym].detail {
            SymKind::Class(c) => c
                .members_field
                .map(|sc| ctx.scopes.local_symbols(sc))
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        // Match javac's `Scope.getSymbols(NON_RECURSIVE)` order (reverse insertion order).
        for sym in members.into_iter().rev() {
            self.add_bridge_if_needed(ctx, pos, sym, origin, bridges);
        }
        let i_ty = ctx.syms[i_sym].ty;
        let intfs = types::interfaces(ctx, i_ty);
        for intf in intfs {
            if let Some(isym) = ctx.types[intf].tsym {
                self.add_bridges_from_type(ctx, pos, isym, origin, bridges, visited);
            }
        }
    }

    /// Add all bridges for `origin` in exact javac order: superclass chain first, then direct interfaces.
    fn add_bridges(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        origin: SymId,
        bridges: &mut Vec<TreeId>,
    ) {
        let mut visited = HashSet::new();
        let origin_ty = ctx.syms[origin].ty;
        let mut st = types::supertype(ctx, origin_ty);
        let mut depth = 0;
        while ctx.types[st].tag == TypeTag::Class && depth < 64 {
            depth += 1;
            if let Some(st_sym) = ctx.types[st].tsym {
                self.add_bridges_from_type(ctx, pos, st_sym, origin, bridges, &mut visited);
            }
            let next = types::supertype(ctx, st);
            if next == st {
                break;
            }
            st = next;
        }
        let intfs = types::interfaces(ctx, origin_ty);
        for intf in intfs {
            if let Some(isym) = ctx.types[intf].tsym {
                self.add_bridges_from_type(ctx, pos, isym, origin, bridges, &mut visited);
            }
        }
    }

    // ========================================================================
    // Class & AST translation
    // ========================================================================

    fn translate_class(&mut self, ctx: &mut CompilerContext<'_>, csym: SymId) {
        // Process superclass before derived class so superclass bridges exist first.
        let cty = ctx.syms[csym].ty;
        let st = types::supertype(ctx, cty);
        if ctx.types[st].tag == TypeTag::Class
            && let Some(st_sym) = ctx.types[st].tsym
            && st_sym != csym
            && ctx.class_defs.contains_key(&st_sym)
        {
            self.translate_class(ctx, st_sym);
        }

        if (ctx.syms[csym].flags & flags::TYPE_TRANSLATED) != 0 {
            return;
        }
        let Some(&class_tree) = ctx.class_defs.get(&csym) else {
            return;
        };
        ctx.syms[csym].flags |= flags::TYPE_TRANSLATED;

        let prev_class = self.current_class;
        let prev_env = self.env;
        let prev_pt = self.pt;
        let prev_ret = self.return_type;
        self.current_class = Some(csym);
        if let Some(&cenv) = ctx.type_envs.get(&csym) {
            self.env = cenv;
        }
        self.pt = None;
        self.return_type = None;

        let (mods, extending, implementing, defs, pos) = match ctx.trees[class_tree].kind.clone() {
            TreeKind::ClassDecl {
                mods,
                extending,
                implementing,
                defs,
                ..
            } => (
                mods,
                extending,
                implementing,
                defs,
                ctx.trees[class_tree].pos,
            ),
            _ => {
                self.current_class = prev_class;
                self.pt = prev_pt;
                self.return_type = prev_ret;
                return;
            }
        };

        let bridge_pos = match &ctx.trees[mods].kind {
            TreeKind::Modifiers { flags, annotations }
                if (*flags != 0 || !annotations.is_empty()) && ctx.trees[mods].pos >= 0 =>
            {
                ctx.trees[mods].pos
            }
            _ => pos,
        };

        let new_extending = extending.map(|e| self.translate(ctx, e, None));
        let new_implementing: Vec<TreeId> = implementing
            .into_iter()
            .map(|i| self.translate(ctx, i, None))
            .collect();
        let mut new_defs: Vec<TreeId> = defs
            .into_iter()
            .map(|d| self.translate(ctx, d, None))
            .collect();

        let mut bridges = Vec::new();
        self.add_bridges(ctx, bridge_pos, csym, &mut bridges);
        new_defs.extend(bridges);

        let erased_cty = types::erasure(ctx, cty);
        ctx.trees[class_tree].ty = Some(erased_cty);
        if let TreeKind::ClassDecl {
            ref mut typarams,
            extending: ref mut ext_slot,
            implementing: ref mut impl_slot,
            defs: ref mut defs_slot,
            ..
        } = ctx.trees[class_tree].kind
        {
            typarams.clear();
            *ext_slot = new_extending;
            *impl_slot = new_implementing;
            *defs_slot = new_defs;
        }

        self.current_class = prev_class;
        self.env = prev_env;
        self.pt = prev_pt;
        self.return_type = prev_ret;
    }

    fn translate_list(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        trees: Vec<TreeId>,
        pt: Option<TypeId>,
    ) -> Vec<TreeId> {
        trees
            .into_iter()
            .map(|t| self.translate(ctx, t, pt))
            .collect()
    }

    fn translate(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        pt: Option<TypeId>,
    ) -> TreeId {
        let prev_pt = self.pt;
        self.pt = pt;
        let res = self.visit(ctx, tree);
        self.pt = prev_pt;
        res
    }

    #[expect(
        clippy::too_many_lines,
        reason = "1:1 javac TransTypes.java visitor dispatch across all JCTree variants"
    )]
    fn visit(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        let pt = self.pt;
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl { sym, .. } => {
                if let Some(csym) = sym {
                    self.translate_class(ctx, csym);
                }
                tree
            }
            TreeKind::MethodDecl {
                restype,
                recvparam,
                params,
                thrown,
                body,
                sym,
                ..
            } => {
                let prev_ret = self.return_type;
                let method_erasure = sym
                    .map(|s| sym_erasure(ctx, s))
                    .or_else(|| ctx.trees[tree].ty.map(|t| types::erasure(ctx, t)));
                let ret_ty = method_erasure.map(|m| types::return_type(ctx, m));
                self.return_type = ret_ty;

                let new_restype = restype.map(|r| self.translate(ctx, r, None));
                let new_recvparam = recvparam.map(|r| self.translate(ctx, r, None));
                let new_params = self.translate_list(ctx, params, None);
                let new_thrown = self.translate_list(ctx, thrown, None);
                let new_body = body.map(|b| self.translate(ctx, b, ret_ty));

                if let Some(m_erased) = method_erasure {
                    ctx.trees[tree].ty = Some(m_erased);
                }
                if let TreeKind::MethodDecl {
                    restype: ref mut rs,
                    typarams: ref mut tp,
                    recvparam: ref mut rp,
                    params: ref mut ps,
                    thrown: ref mut th,
                    body: ref mut bd,
                    ..
                } = ctx.trees[tree].kind
                {
                    *rs = new_restype;
                    tp.clear();
                    *rp = new_recvparam;
                    *ps = new_params;
                    *th = new_thrown;
                    *bd = new_body;
                }
                self.return_type = prev_ret;
                tree
            }
            TreeKind::VarDecl {
                vartype, init, sym, ..
            } => {
                let new_vartype = vartype.map(|vt| self.translate(ctx, vt, None));
                let var_erasure = sym
                    .map(|s| sym_erasure(ctx, s))
                    .or_else(|| ctx.trees[tree].ty.map(|t| types::erasure(ctx, t)));
                let new_init = init.map(|e| self.translate(ctx, e, var_erasure));
                if let Some(ve) = var_erasure {
                    ctx.trees[tree].ty = Some(ve);
                }
                if let TreeKind::VarDecl {
                    vartype: ref mut vt,
                    init: ref mut ini,
                    ..
                } = ctx.trees[tree].kind
                {
                    *vt = new_vartype;
                    *ini = new_init;
                }
                tree
            }
            TreeKind::Block { stats, .. } => {
                let new_stats = self.translate_list(ctx, stats, pt);
                if let TreeKind::Block {
                    stats: ref mut s, ..
                } = ctx.trees[tree].kind
                {
                    *s = new_stats;
                }
                tree
            }
            TreeKind::DoWhileLoop { body, cond } => {
                let new_body = self.translate(ctx, body, None);
                let new_cond = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
                if let TreeKind::DoWhileLoop {
                    body: ref mut b,
                    cond: ref mut c,
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                    *c = new_cond;
                }
                tree
            }
            TreeKind::WhileLoop { cond, body } => {
                let new_cond = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
                let new_body = self.translate(ctx, body, None);
                if let TreeKind::WhileLoop {
                    cond: ref mut c,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *c = new_cond;
                    *b = new_body;
                }
                tree
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                let new_init = self.translate_list(ctx, init, None);
                let new_cond = cond.map(|c| self.translate(ctx, c, Some(ctx.symtab.boolean_type)));
                let new_step = self.translate_list(ctx, step, None);
                let new_body = self.translate(ctx, body, None);
                if let TreeKind::ForLoop {
                    init: ref mut i,
                    cond: ref mut c,
                    step: ref mut s,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *i = new_init;
                    *c = new_cond;
                    *s = new_step;
                    *b = new_body;
                }
                tree
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                let new_var = self.translate(ctx, var, None);
                let iterable_ty = ctx.trees[expr].ty;
                let expr_erased = iterable_ty.map(|t| types::erasure(ctx, t));
                let new_expr = self.translate(ctx, expr, expr_erased);
                // Preserve generic Iterable type for `Lower` so it knows the Iterator element type!
                if let Some(orig_ty) = iterable_ty
                    && let Some(new_ty) = ctx.trees[new_expr].ty
                    && types::elemtype(ctx, new_ty).is_none()
                {
                    ctx.trees[new_expr].ty = Some(orig_ty);
                }
                let new_body = self.translate(ctx, body, None);
                if let TreeKind::EnhancedForLoop {
                    var: ref mut v,
                    expr: ref mut e,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *v = new_var;
                    *e = new_expr;
                    *b = new_body;
                }
                tree
            }
            TreeKind::LabeledStatement { body, .. } => {
                let new_body = self.translate(ctx, body, None);
                if let TreeKind::LabeledStatement {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                }
                tree
            }
            TreeKind::Switch {
                selector, cases, ..
            } => {
                let sel_pt = ctx.trees[selector].ty.map(|t| types::erasure(ctx, t));
                let new_sel = self.translate(ctx, selector, sel_pt);
                let new_cases = self.translate_list(ctx, cases, None);
                if let TreeKind::Switch {
                    selector: ref mut s,
                    cases: ref mut cs,
                    ..
                } = ctx.trees[tree].kind
                {
                    *s = new_sel;
                    *cs = new_cases;
                }
                tree
            }
            TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                let sel_pt = ctx.trees[selector].ty.map(|t| types::erasure(ctx, t));
                let new_sel = self.translate(ctx, selector, sel_pt);
                let sw_erased = ctx.trees[tree]
                    .ty
                    .map(|t| types::erasure(ctx, t))
                    .unwrap_or(ctx.symtab.object_type);
                let new_cases = self.translate_list(ctx, cases, Some(sw_erased));
                if let TreeKind::SwitchExpression {
                    selector: ref mut s,
                    cases: ref mut cs,
                    ..
                } = ctx.trees[tree].kind
                {
                    *s = new_sel;
                    *cs = new_cases;
                }
                ctx.trees[tree].ty = Some(sw_erased);
                self.retype(ctx, tree, sw_erased, pt)
            }
            TreeKind::Case {
                labels,
                guard,
                stats,
                ..
            } => {
                let new_labels = self.translate_list(ctx, labels, None);
                let new_guard =
                    guard.map(|g| self.translate(ctx, g, Some(ctx.symtab.boolean_type)));
                let new_stats = self.translate_list(ctx, stats, pt);
                if let TreeKind::Case {
                    labels: ref mut ls,
                    guard: ref mut gd,
                    stats: ref mut ss,
                    ..
                } = ctx.trees[tree].kind
                {
                    *ls = new_labels;
                    *gd = new_guard;
                    *ss = new_stats;
                }
                tree
            }
            TreeKind::ConstantCaseLabel { expr } => {
                let new_expr = self.translate(ctx, expr, None);
                if let TreeKind::ConstantCaseLabel { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::PatternCaseLabel { pat } => {
                let new_pat = self.translate(ctx, pat, None);
                if let TreeKind::PatternCaseLabel { pat: ref mut p } = ctx.trees[tree].kind {
                    *p = new_pat;
                }
                tree
            }
            TreeKind::BindingPattern { var } => {
                let new_var = self.translate(ctx, var, None);
                if let TreeKind::BindingPattern { var: ref mut v } = ctx.trees[tree].kind {
                    *v = new_var;
                }
                if let Some(ty) = ctx.trees[tree].ty {
                    ctx.trees[tree].ty = Some(types::erasure(ctx, ty));
                }
                tree
            }
            TreeKind::RecordPattern {
                deconstructor,
                nested,
                record,
                ..
            } => {
                // Record full instantiated component types before erasing for `TransPatterns`.
                let mut full_comp_types = Vec::new();
                if let Some(rec_sym) = record
                    && let Some(pat_ty) = ctx.trees[tree].ty
                {
                    let comps = match &ctx.syms[rec_sym].detail {
                        SymKind::Class(c) => c.record_components.clone(),
                        _ => Vec::new(),
                    };
                    for rc in comps {
                        full_comp_types.push(types::member_type(ctx, pat_ty, rc));
                    }
                }
                let new_decon = self.translate(ctx, deconstructor, None);
                let new_nested = self.translate_list(ctx, nested, None);
                if let TreeKind::RecordPattern {
                    deconstructor: ref mut d,
                    nested: ref mut n,
                    full_component_types: ref mut fct,
                    ..
                } = ctx.trees[tree].kind
                {
                    *d = new_decon;
                    *n = new_nested;
                    if !full_comp_types.is_empty() {
                        *fct = full_comp_types;
                    }
                }
                if let Some(ty) = ctx.trees[tree].ty {
                    ctx.trees[tree].ty = Some(types::erasure(ctx, ty));
                }
                tree
            }
            TreeKind::Synchronized { lock, body } => {
                let lock_pt = ctx.trees[lock].ty.map(|t| types::erasure(ctx, t));
                let new_lock = self.translate(ctx, lock, lock_pt);
                let new_body = self.translate(ctx, body, None);
                if let TreeKind::Synchronized {
                    lock: ref mut l,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *l = new_lock;
                    *b = new_body;
                }
                tree
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                let ac_ty = Some(ctx.symtab.auto_closeable_type);
                let new_res: Vec<TreeId> = resources
                    .into_iter()
                    .map(|r| {
                        let rpt = if matches!(ctx.trees[r].kind, TreeKind::VarDecl { .. }) {
                            None
                        } else {
                            ac_ty
                        };
                        self.translate(ctx, r, rpt)
                    })
                    .collect();
                let new_body = self.translate(ctx, body, None);
                let new_catchers = self.translate_list(ctx, catchers, None);
                let new_fin = finalizer.map(|f| self.translate(ctx, f, None));
                if let TreeKind::Try {
                    resources: ref mut rs,
                    body: ref mut bd,
                    catchers: ref mut cs,
                    finalizer: ref mut fnz,
                    ..
                } = ctx.trees[tree].kind
                {
                    *rs = new_res;
                    *bd = new_body;
                    *cs = new_catchers;
                    *fnz = new_fin;
                }
                tree
            }
            TreeKind::Catch { param, body } => {
                let new_param = self.translate(ctx, param, None);
                let new_body = self.translate(ctx, body, None);
                if let TreeKind::Catch {
                    param: ref mut p,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *p = new_param;
                    *b = new_body;
                }
                tree
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let branch_erased = ctx.trees[tree]
                    .ty
                    .map(|t| {
                        let e = types::erasure(ctx, t);
                        base_type(ctx, e)
                    })
                    .unwrap_or(ctx.symtab.object_type);
                let new_cond = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
                let new_true = self.translate(ctx, truepart, Some(branch_erased));
                let new_false = self.translate(ctx, falsepart, Some(branch_erased));
                let all_const = [new_cond, new_true, new_false].iter().all(|&sub| {
                    ctx.trees[sub]
                        .ty
                        .is_some_and(|t| ctx.types[t].metadata.const_value.is_some())
                });
                let cond_erased = ctx.trees[tree]
                    .ty
                    .map(|t| {
                        let e = types::erasure(ctx, t);
                        if all_const { e } else { base_type(ctx, e) }
                    })
                    .unwrap_or(ctx.symtab.object_type);
                if let TreeKind::Conditional {
                    cond: ref mut c,
                    truepart: ref mut tp,
                    falsepart: ref mut fp,
                    ..
                } = ctx.trees[tree].kind
                {
                    *c = new_cond;
                    *tp = new_true;
                    *fp = new_false;
                }
                ctx.trees[tree].ty = Some(cond_erased);
                self.retype(ctx, tree, cond_erased, pt)
            }
            TreeKind::If { .. } => {
                let mut frames: Vec<TreeId> = Vec::new();
                let mut cur = tree;
                let mut tail_else: Option<TreeId> = None;
                loop {
                    let TreeKind::If {
                        cond,
                        thenpart,
                        elsepart,
                    } = ctx.trees[cur].kind
                    else {
                        unreachable!();
                    };
                    let new_cond = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
                    let new_then = self.translate(ctx, thenpart, None);
                    if let TreeKind::If {
                        cond: ref mut c,
                        thenpart: ref mut t,
                        ..
                    } = ctx.trees[cur].kind
                    {
                        *c = new_cond;
                        *t = new_then;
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
                let mut acc = tail_else;
                for if_tree in frames.into_iter().rev() {
                    if let TreeKind::If {
                        elsepart: ref mut el,
                        ..
                    } = ctx.trees[if_tree].kind
                    {
                        *el = acc;
                    }
                    acc = Some(if_tree);
                }
                tree
            }
            TreeKind::Exec { expr } => {
                let inner = tree_info::skip_parens(&ctx.trees, expr);
                let prev_poly = self.poly_return_override;
                if matches!(ctx.trees[inner].kind, TreeKind::Apply { .. }) {
                    self.poly_return_override = Some((inner, ctx.symtab.void_type));
                }
                let new_expr = self.translate(ctx, expr, None);
                self.poly_return_override = prev_poly;
                if let TreeKind::Exec { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Return { expr } => {
                let new_expr = expr.map(|e| {
                    let rpt = self
                        .return_type
                        .filter(|&rt| ctx.types[rt].tag != TypeTag::Void);
                    self.translate(ctx, e, rpt)
                });
                if let TreeKind::Return { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Yield { value, .. } => {
                let val_pt = ctx.trees[value].ty.map(|t| types::erasure(ctx, t));
                let mut new_val = self.translate(ctx, value, val_pt);
                if let Some(vt) = ctx.trees[new_val].ty {
                    let evt = types::erasure(ctx, vt);
                    ctx.trees[new_val].ty = Some(evt);
                    new_val = self.retype(ctx, new_val, evt, pt);
                }
                if let TreeKind::Yield {
                    value: ref mut v, ..
                } = ctx.trees[tree].kind
                {
                    *v = new_val;
                }
                tree
            }
            TreeKind::Throw { expr } => {
                let ept = ctx.trees[expr].ty.map(|t| types::erasure(ctx, t));
                let new_expr = self.translate(ctx, expr, ept);
                if let TreeKind::Throw { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Assert { cond, detail } => {
                let new_cond = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
                let new_detail = detail.map(|d| {
                    let dpt = ctx.trees[d].ty.map(|t| types::erasure(ctx, t));
                    self.translate(ctx, d, dpt)
                });
                if let TreeKind::Assert {
                    cond: ref mut c,
                    detail: ref mut d,
                } = ctx.trees[tree].kind
                {
                    *c = new_cond;
                    *d = new_detail;
                }
                tree
            }
            TreeKind::Apply { .. } | TreeKind::Indexed { .. } | TreeKind::Select { .. } => {
                self.translate_postfix_chain(ctx, tree, pt)
            }
            TreeKind::NewClass {
                encl,
                clazz,
                args,
                def,
                constructor,
                varargs_element,
                constructor_type,
                ..
            } => {
                let mut new_encl = encl;
                let mut new_args = args;
                let mut prepended_encl_ty: Option<TypeId> = None;
                if let Some(e) = new_encl {
                    if def.is_none() {
                        let ept = ctx.trees[e].ty.map(|t| types::erasure(ctx, t));
                        new_encl = Some(self.translate(ctx, e, ept));
                    } else {
                        prepended_encl_ty = ctx.trees[e].ty.map(|t| types::erasure(ctx, t));
                        let checked = make_null_check(ctx, e);
                        new_args.insert(0, checked);
                        new_encl = None;
                    }
                }

                let erased_ctor_ty = constructor_type.map(|ct| types::erasure(ctx, ct));
                let mut argtypes = if let Some(ect) = erased_ctor_ty {
                    types::param_types(ctx, ect)
                } else if let Some(csym) = constructor {
                    let se = sym_erasure(ctx, csym);
                    types::param_types(ctx, se)
                } else {
                    Vec::new()
                };
                if let Some(encl_ty) = prepended_encl_ty {
                    let def_sym = def.and_then(|d| match ctx.trees[d].kind {
                        TreeKind::ClassDecl { sym, .. } => sym,
                        _ => None,
                    });
                    if constructor.and_then(|c| ctx.syms[c].owner) != def_sym {
                        argtypes.insert(0, encl_ty);
                    }
                }

                // Match `Attr.visitNewClass` + `TypeEnter.getDefaultConstructorHelper`:
                // Non-diamond anonymous classes implementing an interface (`new I<T>() {}`) use
                // `BasicConstructorHelper` (no `ANONCONSTR`), whereas diamond interface anonymous
                // classes (`new I<>() {}`) and class-extending anonymous classes use
                // `AnonClassConstructorHelper` (`ANONCONSTR`, omitting `<init>` Signature).
                if let Some(def_tree) = def
                    && let TreeKind::ClassDecl {
                        sym: Some(dsym),
                        defs: ref anon_defs,
                        ..
                    } = ctx.trees[def_tree].kind
                {
                    let anon_defs = anon_defs.clone();
                    if !types::interfaces(ctx, ctx.syms[dsym].ty).is_empty()
                        && !crate::comp::deferred_attr::is_diamond(ctx, clazz)
                    {
                        for mem in anon_defs {
                            if let TreeKind::MethodDecl {
                                name,
                                sym: Some(msym),
                                ..
                            } = ctx.trees[mem].kind
                                && name == ctx.names.init
                            {
                                ctx.syms[msym].flags &= !flags::ANONCONSTR;
                            }
                        }
                    }
                }

                let new_clazz = self.translate(ctx, clazz, None);
                let new_ve = varargs_element.map(|v| types::erasure(ctx, v));
                let new_args = self.translate_args(ctx, new_args, &argtypes, new_ve);
                let new_def = def.map(|d| self.translate(ctx, d, None));

                if let TreeKind::NewClass {
                    encl: ref mut en,
                    clazz: ref mut cl,
                    args: ref mut ar,
                    def: ref mut df,
                    varargs_element: ref mut ve,
                    constructor_type: ref mut ct,
                    ..
                } = ctx.trees[tree].kind
                {
                    *en = new_encl;
                    *cl = new_clazz;
                    *ar = new_args;
                    *df = new_def;
                    *ve = new_ve;
                    if erased_ctor_ty.is_some() {
                        *ct = erased_ctor_ty;
                    }
                }
                if let Some(ty) = ctx.trees[tree].ty {
                    ctx.trees[tree].ty = Some(types::erasure(ctx, ty));
                }
                tree
            }
            TreeKind::NewArray {
                elemtype,
                dims,
                elems,
                ..
            } => {
                let new_elemtype = elemtype.map(|e| self.translate(ctx, e, None));
                let new_dims = self.translate_list(ctx, dims, Some(ctx.symtab.int_type));
                let arr_ty = ctx.trees[tree].ty;
                let elem_pt = arr_ty
                    .and_then(|t| types::elemtype(ctx, t))
                    .map(|e| types::erasure(ctx, e));
                let new_elems = elems.map(|es| self.translate_list(ctx, es, elem_pt));
                if let TreeKind::NewArray {
                    elemtype: ref mut et,
                    dims: ref mut ds,
                    elems: ref mut el,
                    ..
                } = ctx.trees[tree].kind
                {
                    *et = new_elemtype;
                    *ds = new_dims;
                    *el = new_elems;
                }
                if let Some(ty) = arr_ty {
                    ctx.trees[tree].ty = Some(types::erasure(ctx, ty));
                }
                tree
            }
            TreeKind::Lambda {
                params,
                body,
                targets,
                ..
            } => {
                let prev_ret = self.return_type;
                let target_ty = targets.first().copied().or(ctx.trees[tree].ty);
                let ret_ty = target_ty
                    .and_then(|t| types::find_descriptor_type(ctx, t))
                    .map(|d| {
                        let ed = types::erasure(ctx, d);
                        types::return_type(ctx, ed)
                    });
                self.return_type = ret_ty;

                let new_params = self.translate_list(ctx, params, None);
                let body_pt = match ctx.trees[body].kind {
                    TreeKind::Block { .. } => None,
                    _ => ret_ty.filter(|&rt| ctx.types[rt].tag != TypeTag::Void),
                };
                let new_body = self.translate(ctx, body, body_pt);

                if let TreeKind::Lambda {
                    params: ref mut ps,
                    body: ref mut bd,
                    ..
                } = ctx.trees[tree].kind
                {
                    *ps = new_params;
                    *bd = new_body;
                }
                if let Some(ty) = ctx.trees[tree].ty {
                    let new_ty = if types::is_intersection(ctx, ty) {
                        let intfs = types::interfaces(ctx, ty);
                        if let TreeKind::Lambda {
                            targets: ref mut ts,
                            ..
                        } = ctx.trees[tree].kind
                            && ts.len() <= 1
                            && !intfs.is_empty()
                        {
                            let mut expanded = Vec::with_capacity(1 + intfs.len());
                            expanded.push(ty);
                            expanded.extend(intfs);
                            *ts = expanded;
                        }
                        ctx.types[ty]
                            .tsym
                            .and_then(|s| types::find_descriptor_symbol(ctx, s))
                            .and_then(|d| ctx.syms[d].owner)
                            .map(|o| types::erasure(ctx, ctx.syms[o].ty))
                            .unwrap_or_else(|| types::erasure(ctx, ty))
                    } else {
                        types::erasure(ctx, ty)
                    };
                    ctx.trees[tree].ty = Some(new_ty);
                }
                self.return_type = prev_ret;
                tree
            }
            TreeKind::MemberReference {
                mode,
                name,
                expr,
                sym,
                varargs_element,
                kind,
                referent_type,
                targets,
                ..
            } => {
                if self.mref_needs_conversion_to_lambda(
                    ctx,
                    tree,
                    mode,
                    sym,
                    varargs_element,
                    kind,
                    &targets,
                ) {
                    let lam = self.convert_mref_to_lambda(
                        ctx,
                        tree,
                        mode,
                        name,
                        expr,
                        sym,
                        varargs_element,
                        kind,
                        referent_type,
                        &targets,
                    );
                    return self.translate(ctx, lam, pt);
                }
                let expr_ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
                let skipped = types::skip_type_vars(ctx, expr_ty, false);
                let receiver_target = if types::is_compound(ctx, skipped) {
                    sym.and_then(|s| ctx.syms[s].owner)
                        .map(|o| types::erasure(ctx, ctx.syms[o].ty))
                        .unwrap_or_else(|| types::erasure(ctx, skipped))
                } else {
                    types::erasure(ctx, skipped)
                };
                let new_expr = if kind == Some(ReferenceKind::Unbound) {
                    make_type_tree(ctx, ctx.trees[expr].pos, receiver_target)
                } else {
                    self.translate(ctx, expr, Some(receiver_target))
                };
                if let TreeKind::MemberReference {
                    expr: ref mut e, ..
                } = ctx.trees[tree].kind
                {
                    *e = new_expr;
                }
                if let Some(ty) = ctx.trees[tree].ty {
                    let new_ty = if types::is_intersection(ctx, ty) {
                        let intfs = types::interfaces(ctx, ty);
                        if let TreeKind::MemberReference {
                            targets: ref mut ts,
                            ..
                        } = ctx.trees[tree].kind
                            && ts.len() <= 1
                            && !intfs.is_empty()
                        {
                            let mut expanded = Vec::with_capacity(1 + intfs.len());
                            expanded.push(ty);
                            expanded.extend(intfs);
                            *ts = expanded;
                        }
                        ctx.types[ty]
                            .tsym
                            .and_then(|s| types::find_descriptor_symbol(ctx, s))
                            .and_then(|d| ctx.syms[d].owner)
                            .map(|o| types::erasure(ctx, ctx.syms[o].ty))
                            .unwrap_or_else(|| types::erasure(ctx, ty))
                    } else {
                        types::erasure(ctx, ty)
                    };
                    ctx.trees[tree].ty = Some(new_ty);
                }
                tree
            }
            TreeKind::Parens { expr } => {
                let new_expr = self.translate(ctx, expr, pt);
                let new_ty = ctx.trees[new_expr].ty.map(|t| types::erasure(ctx, t));
                if let TreeKind::Parens { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                ctx.trees[tree].ty = new_ty;
                tree
            }
            TreeKind::Assign { lhs, rhs } => {
                let new_lhs = self.translate(ctx, lhs, None);
                let lhs_erased = ctx.trees[new_lhs]
                    .ty
                    .map(|t| types::erasure(ctx, t))
                    .unwrap_or(ctx.symtab.object_type);
                let new_rhs = self.translate(ctx, rhs, Some(lhs_erased));
                if let TreeKind::Assign {
                    lhs: ref mut l,
                    rhs: ref mut r,
                } = ctx.trees[tree].kind
                {
                    *l = new_lhs;
                    *r = new_rhs;
                }
                ctx.trees[tree].ty = Some(lhs_erased);
                self.retype(ctx, tree, lhs_erased, pt)
            }
            TreeKind::AssignOp {
                lhs, rhs, operator, ..
            } => {
                let new_lhs = self.translate(ctx, lhs, None);
                let rhs_pt = operator
                    .and_then(|op| types::param_types(ctx, ctx.syms[op].ty).get(1).copied());
                let new_rhs = self.translate(ctx, rhs, rhs_pt);
                if let TreeKind::AssignOp {
                    lhs: ref mut l,
                    rhs: ref mut r,
                    ..
                } = ctx.trees[tree].kind
                {
                    *l = new_lhs;
                    *r = new_rhs;
                }
                if let Some(ty) = ctx.trees[tree].ty {
                    ctx.trees[tree].ty = Some(types::erasure(ctx, ty));
                }
                tree
            }
            TreeKind::Unary { op, arg, operator } => {
                let arg_pt = if op == UnaryOp::NullChk {
                    ctx.trees[tree].ty
                } else {
                    operator.and_then(|s| types::param_types(ctx, ctx.syms[s].ty).first().copied())
                };
                let new_arg = self.translate(ctx, arg, arg_pt);
                if let TreeKind::Unary { arg: ref mut a, .. } = ctx.trees[tree].kind {
                    *a = new_arg;
                }
                if let Some(ty) = ctx.trees[tree].ty
                    && ctx.types[ty].metadata.const_value.is_some()
                    && ctx.trees[new_arg]
                        .ty
                        .is_none_or(|t| ctx.types[t].metadata.const_value.is_none())
                {
                    ctx.trees[tree].ty = Some(base_type(ctx, ty));
                }
                tree
            }
            TreeKind::Binary { .. } => {
                let mut steps: Vec<(TreeId, Option<TypeId>, Option<TypeId>, TreeId)> = Vec::new();
                let mut cur = tree;
                let base = loop {
                    if let TreeKind::Binary {
                        lhs, rhs, operator, ..
                    } = ctx.trees[cur].kind
                    {
                        let op_params = operator
                            .map(|s| types::param_types(ctx, ctx.syms[s].ty))
                            .unwrap_or_default();
                        steps.push((
                            cur,
                            op_params.first().copied(),
                            op_params.get(1).copied(),
                            rhs,
                        ));
                        cur = lhs;
                    } else {
                        break cur;
                    }
                };
                let first_lhs_pt = steps.last().and_then(|s| s.1);
                let mut cur_lhs = self.translate(ctx, base, first_lhs_pt);
                for (bin_tree, _lhs_pt, rhs_pt, rhs) in steps.into_iter().rev() {
                    let new_rhs = self.translate(ctx, rhs, rhs_pt);
                    if let TreeKind::Binary {
                        lhs: ref mut l,
                        rhs: ref mut r,
                        ..
                    } = ctx.trees[bin_tree].kind
                    {
                        *l = cur_lhs;
                        *r = new_rhs;
                    }
                    if let Some(ty) = ctx.trees[bin_tree].ty
                        && ctx.types[ty].metadata.const_value.is_some()
                    {
                        let both_const = [cur_lhs, new_rhs].iter().all(|&sub| {
                            ctx.trees[sub]
                                .ty
                                .is_some_and(|t| ctx.types[t].metadata.const_value.is_some())
                        });
                        if !both_const {
                            ctx.trees[bin_tree].ty = Some(base_type(ctx, ty));
                        }
                    }
                    cur_lhs = bin_tree;
                }
                cur_lhs
            }
            TreeKind::TypeCast { clazz, expr } => {
                let new_clazz = self.translate(ctx, clazz, None);
                let orig_target = ctx.trees[tree].ty.unwrap_or(ctx.symtab.object_type);
                let erased_target = types::erasure(ctx, orig_target);
                ctx.trees[tree].ty = Some(erased_target);
                let inner = tree_info::skip_parens(&ctx.trees, expr);
                let prev_poly = self.poly_return_override;
                if matches!(ctx.trees[inner].kind, TreeKind::Apply { .. }) {
                    self.poly_return_override = Some((inner, erased_target));
                }
                let mut new_expr = self.translate(ctx, expr, Some(erased_target));
                self.poly_return_override = prev_poly;
                // Avoid double identical cast `(T)(T)x`.
                if new_expr != expr
                    && let TreeKind::TypeCast { expr: inner, .. } = ctx.trees[new_expr].kind
                    && let Some(cty) = ctx.trees[new_expr].ty
                    && types::is_same_type(ctx, cty, erased_target)
                {
                    new_expr = inner;
                }
                // Intersection type cast: cast to every explicit secondary bound too (`TransTypes.visitTypeCast`).
                if types::is_intersection(ctx, orig_target) {
                    let bounds = types::intersection_explicit_components(ctx, orig_target);
                    for b in bounds {
                        let eb = types::erasure(ctx, b);
                        if !types::is_same_type(ctx, eb, erased_target)
                            && pt.is_none_or(|p| !types::is_same_type(ctx, eb, p))
                        {
                            new_expr = self.coerce(ctx, new_expr, eb);
                        }
                    }
                }
                if let TreeKind::TypeCast {
                    clazz: ref mut cl,
                    expr: ref mut ex,
                } = ctx.trees[tree].kind
                {
                    *cl = new_clazz;
                    *ex = new_expr;
                }
                let final_target = if ctx.types[erased_target].metadata.const_value.is_some()
                    && ctx.trees[new_expr]
                        .ty
                        .is_none_or(|t| ctx.types[t].metadata.const_value.is_none())
                {
                    let stripped = base_type(ctx, erased_target);
                    ctx.trees[tree].ty = Some(stripped);
                    stripped
                } else {
                    erased_target
                };
                self.retype(ctx, tree, final_target, pt)
            }
            TreeKind::InstanceOf { expr, pattern } => {
                let new_pat = self.translate(ctx, pattern, None);
                let new_expr = self.translate(ctx, expr, None);
                if let TreeKind::InstanceOf {
                    expr: ref mut ex,
                    pattern: ref mut pat,
                } = ctx.trees[tree].kind
                {
                    *ex = new_expr;
                    *pat = new_pat;
                }
                tree
            }
            TreeKind::Ident { sym, .. } => {
                let Some(s) = sym else {
                    if let Some(ty) = ctx.trees[tree].ty {
                        ctx.trees[tree].ty = Some(types::erasure(ctx, ty));
                    }
                    return tree;
                };
                let et = sym_erasure(ctx, s);
                if ctx.syms[s].kind == Kind::Typ
                    && ctx.types[ctx.syms[s].ty].tag == TypeTag::TypeVar
                {
                    return make_type_tree(ctx, ctx.trees[tree].pos, et);
                }
                if ctx.trees[tree]
                    .ty
                    .is_some_and(|t| ctx.types[t].metadata.const_value.is_some())
                {
                    return tree;
                }
                if ctx.syms[s].kind == Kind::Var {
                    return self.retype(ctx, tree, et, pt);
                }
                if let Some(ty) = ctx.trees[tree].ty {
                    ctx.trees[tree].ty = Some(types::erasure(ctx, ty));
                }
                tree
            }
            TreeKind::TypeArray { elemtype } => {
                let new_elem = self.translate(ctx, elemtype, None);
                if let TreeKind::TypeArray {
                    elemtype: ref mut e,
                } = ctx.trees[tree].kind
                {
                    *e = new_elem;
                }
                if let Some(ty) = ctx.trees[tree].ty {
                    ctx.trees[tree].ty = Some(types::erasure(ctx, ty));
                }
                tree
            }
            TreeKind::TypeApply { clazz, .. } => self.translate(ctx, clazz, None),
            TreeKind::AnnotatedType {
                underlying_type, ..
            } => {
                let new_u = self.translate(ctx, underlying_type, None);
                if let TreeKind::AnnotatedType {
                    underlying_type: ref mut u,
                    ..
                } = ctx.trees[tree].kind
                {
                    *u = new_u;
                }
                ctx.trees[tree].ty = ctx.trees[new_u].ty;
                tree
            }
            TreeKind::TypeIntersection { bounds } => {
                let new_bounds = self.translate_list(ctx, bounds, None);
                if let TreeKind::TypeIntersection { bounds: ref mut bs } = ctx.trees[tree].kind {
                    *bs = new_bounds;
                }
                if let Some(ty) = ctx.trees[tree].ty {
                    ctx.trees[tree].ty = Some(types::erasure(ctx, ty));
                }
                tree
            }
            TreeKind::LetExpr { defs, expr } => {
                let new_defs = self.translate_list(ctx, defs, None);
                let new_expr = self.translate(ctx, expr, pt);
                if let TreeKind::LetExpr {
                    defs: ref mut ds,
                    expr: ref mut ex,
                } = ctx.trees[tree].kind
                {
                    *ds = new_defs;
                    *ex = new_expr;
                }
                ctx.trees[tree].ty = ctx.trees[new_expr].ty;
                tree
            }
            _ => tree,
        }
    }

    /// Iteratively translate a left-recursive postfix/receiver chain (`Apply`, `Indexed`, `Select`)
    /// in O(1) call stack.
    #[inline(never)]
    fn translate_postfix_chain(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        root: TreeId,
        outer_pt: Option<TypeId>,
    ) -> TreeId {
        enum Step {
            Apply {
                tree: TreeId,
                pt: Option<TypeId>,
            },
            Indexed {
                tree: TreeId,
                index: TreeId,
                pt: Option<TypeId>,
            },
            Select {
                tree: TreeId,
                sym: Option<SymId>,
                is_compound: bool,
                pt: Option<TypeId>,
            },
        }

        let mut steps: Vec<Step> = Vec::new();
        let mut cur = root;
        let mut cur_pt = outer_pt;
        let base = loop {
            match ctx.trees[cur].kind {
                TreeKind::Apply { meth, .. } => {
                    steps.push(Step::Apply {
                        tree: cur,
                        pt: cur_pt,
                    });
                    cur = meth;
                    cur_pt = None;
                }
                TreeKind::Indexed { indexed, index } => {
                    let idx_pt = ctx.trees[indexed].ty.map(|t| types::erasure(ctx, t));
                    steps.push(Step::Indexed {
                        tree: cur,
                        index,
                        pt: cur_pt,
                    });
                    cur = indexed;
                    cur_pt = idx_pt;
                }
                TreeKind::Select { selected, sym, .. } => {
                    let sel_ty = ctx.trees[selected].ty.unwrap_or(ctx.symtab.object_type);
                    let skipped = types::skip_type_vars(ctx, sel_ty, false);
                    let is_compound = types::is_compound(ctx, skipped);
                    let child_pt = if is_compound {
                        Some(types::erasure(ctx, sel_ty))
                    } else {
                        Some(types::erasure(ctx, skipped))
                    };
                    steps.push(Step::Select {
                        tree: cur,
                        sym,
                        is_compound,
                        pt: cur_pt,
                    });
                    cur = selected;
                    cur_pt = child_pt;
                }
                _ => break cur,
            }
        };

        let mut acc = self.translate(ctx, base, cur_pt);

        for step in steps.into_iter().rev() {
            acc = match step {
                Step::Apply { tree, pt } => {
                    let (args, varargs_element) = match &ctx.trees[tree].kind {
                        TreeKind::Apply {
                            args,
                            varargs_element,
                            ..
                        } => (args.clone(), *varargs_element),
                        _ => unreachable!(),
                    };
                    let new_meth = acc;
                    let meth_sym = tree_info::symbol(&ctx.trees, new_meth);
                    let is_sig_poly =
                        meth_sym.is_some_and(|s| types::is_signature_polymorphic(ctx, s));
                    let mut poly_ret_override: Option<TypeId> = None;
                    let mt = if is_sig_poly
                        && let Some(msym) = meth_sym
                        && let Some(poly_ty) = ctx.trees[new_meth].ty
                    {
                        let mut poly_mt = types::erasure(ctx, poly_ty);
                        if let Some((target_apply, override_ret)) = self.poly_return_override
                            && target_apply == tree
                        {
                            let decl_ret = types::return_type(ctx, ctx.syms[msym].ty);
                            if types::is_same_type(ctx, decl_ret, ctx.symtab.object_type) {
                                let p_args = types::param_types(ctx, poly_mt);
                                let p_thrown = types::thrown_types(ctx, poly_mt);
                                poly_mt = ctx.types.alloc_method(
                                    p_args,
                                    override_ret,
                                    p_thrown,
                                    ctx.symtab.method_class,
                                );
                                ctx.trees[new_meth].ty = Some(poly_mt);
                                poly_ret_override = Some(override_ret);
                            }
                        }
                        // Match `Resolve.findPolymorphicSignatureInstance` + `Infer.ImplicitArgType`:
                        // class-typed arguments are erased, `null` becomes `java.lang.Void`, while
                        // type-variable arguments remain un-erased in the dedup key so calls like
                        // `KEY.set(this, Object)` and `VALUE.set(this, V)` get distinct `HYPOTHETICAL`
                        // method symbols (and therefore distinct CP `Methodref` entries in `PoolWriter`).
                        let implicit_args: Vec<TypeId> = args
                            .iter()
                            .map(|&a| {
                                let aty = ctx.trees[a].ty.unwrap_or(ctx.symtab.object_type);
                                match ctx.types[aty].tag {
                                    TypeTag::Class => types::erasure(ctx, aty),
                                    TypeTag::Bot => ctx.symtab.boxed_void_type,
                                    _ => aty,
                                }
                            })
                            .collect();
                        let cache_ret = types::return_type(ctx, poly_mt);
                        let poly_sym = if let Some(&(_, _, _, existing)) = self
                            .poly_sig_cache
                            .iter()
                            .find(|&&(bsym, cret, ref cargs, _)| {
                                bsym == msym
                                    && types::is_same_type(ctx, cret, cache_ret)
                                    && cargs.len() == implicit_args.len()
                                    && cargs
                                        .iter()
                                        .zip(implicit_args.iter())
                                        .all(|(&x, &y)| types::is_same_type(ctx, x, y))
                            }) {
                            existing
                        } else {
                            let mut cloned = ctx.syms[msym].clone();
                            cloned.flags |= flags::HYPOTHETICAL;
                            cloned.ty = poly_mt;
                            cloned.erasure_field = Some(poly_mt);
                            let ps = ctx.syms.alloc(cloned);
                            self.poly_sig_cache
                                .push((msym, cache_ret, implicit_args, ps));
                            ps
                        };
                        match ctx.trees[new_meth].kind {
                            TreeKind::Select { ref mut sym, .. }
                            | TreeKind::Ident { ref mut sym, .. } => {
                                *sym = Some(poly_sym);
                            }
                            _ => {}
                        }
                        poly_mt
                    } else {
                        meth_sym
                            .map(|s| sym_erasure(ctx, s))
                            .or_else(|| ctx.trees[new_meth].ty.map(|t| types::erasure(ctx, t)))
                            .unwrap_or(ctx.symtab.no_type)
                    };

                    let mut argtypes = if !is_sig_poly {
                        ctx.trees[new_meth]
                            .ty
                            .map(|t| types::param_types(ctx, t))
                            .filter(|p| !p.is_empty())
                            .unwrap_or_else(|| types::param_types(ctx, mt))
                    } else {
                        types::param_types(ctx, mt)
                    };
                    if let Some(msym) = meth_sym
                        && ctx.syms[msym].name == ctx.names.init
                        && ctx.syms[msym].owner == ctx.types[ctx.symtab.enum_type].tsym
                        && argtypes.len() >= 2
                    {
                        argtypes = argtypes[2..].to_vec();
                    }

                    let new_ve = if is_sig_poly {
                        None
                    } else {
                        varargs_element.map(|v| types::erasure(ctx, v))
                    };
                    let new_args = self.translate_args(ctx, args, &argtypes, new_ve);

                    if let TreeKind::Apply {
                        meth: ref mut m,
                        args: ref mut a,
                        varargs_element: ref mut ve,
                        ..
                    } = ctx.trees[tree].kind
                    {
                        *m = new_meth;
                        *a = new_args;
                        *ve = new_ve;
                    }
                    let erased_tree_ty = poly_ret_override.unwrap_or_else(|| {
                        ctx.trees[tree]
                            .ty
                            .map(|t| types::erasure(ctx, t))
                            .unwrap_or_else(|| types::return_type(ctx, mt))
                    });
                    ctx.trees[tree].ty = Some(erased_tree_ty);
                    let erased_ret = types::return_type(ctx, mt);
                    self.retype(ctx, tree, erased_ret, pt)
                }
                Step::Indexed { tree, index, pt } => {
                    let new_indexed = acc;
                    let new_index = self.translate(ctx, index, Some(ctx.symtab.int_type));
                    if let TreeKind::Indexed {
                        indexed: ref mut arr,
                        index: ref mut idx,
                    } = ctx.trees[tree].kind
                    {
                        *arr = new_indexed;
                        *idx = new_index;
                    }
                    let arr_elem = ctx.trees[new_indexed]
                        .ty
                        .and_then(|t| types::elemtype(ctx, t))
                        .or_else(|| ctx.trees[tree].ty.map(|t| types::erasure(ctx, t)))
                        .unwrap_or(ctx.symtab.object_type);
                    self.retype(ctx, tree, arr_elem, pt)
                }
                Step::Select {
                    tree,
                    sym,
                    is_compound,
                    pt,
                } => {
                    let new_selected = if is_compound {
                        if let Some(owner) = sym.and_then(|s| ctx.syms[s].owner) {
                            let owner_erased = types::erasure(ctx, ctx.syms[owner].ty);
                            self.coerce(ctx, acc, owner_erased)
                        } else {
                            acc
                        }
                    } else {
                        acc
                    };
                    if let TreeKind::Select {
                        selected: ref mut s,
                        ..
                    } = ctx.trees[tree].kind
                    {
                        *s = new_selected;
                    }
                    if ctx.trees[tree]
                        .ty
                        .is_some_and(|t| ctx.types[t].metadata.const_value.is_some())
                    {
                        tree
                    } else if let Some(s) = sym
                        && ctx.syms[s].kind == Kind::Var
                    {
                        let et = sym_erasure(ctx, s);
                        self.retype(ctx, tree, et, pt)
                    } else {
                        if let Some(ty) = ctx.trees[tree].ty {
                            ctx.trees[tree].ty = Some(types::erasure(ctx, ty));
                        }
                        tree
                    }
                }
            };
        }

        acc
    }

    // ========================================================================
    // MemberReference -> Lambda conversion (`TransTypes.MemberReferenceToLambda`)
    // ========================================================================

    #[expect(
        clippy::too_many_arguments,
        reason = "matches javac TransTypes.MemberReferenceToLambda"
    )]
    fn mref_needs_conversion_to_lambda(
        &self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        mode: RefMode,
        sym: Option<SymId>,
        varargs_element: Option<TypeId>,
        kind: Option<ReferenceKind>,
        targets: &[TypeId],
    ) -> bool {
        if varargs_element.is_some() {
            return true;
        }
        if kind == Some(ReferenceKind::Super) {
            return true;
        }
        let Some(msym) = sym else {
            return false;
        };
        if ctx.syms[msym].owner == Some(ctx.symtab.array_class) {
            return true;
        }
        if let Some(cur) = self.current_class {
            if (ctx.syms[msym].flags & flags::PROTECTED) != 0
                && packge_of(ctx, msym) != packge_of(ctx, cur)
            {
                return true;
            }
            if let Some(owner) = ctx.syms[msym].owner
                && !Self::is_owner_accessible(ctx, owner, cur)
            {
                return true;
            }
        }
        if mode == RefMode::New
            && kind != Some(ReferenceKind::ArrayCtor)
            && let Some(owner) = ctx.syms[msym].owner
            && is_inner_or_local_class(ctx, owner)
        {
            return true;
        }
        let target_ty = targets.first().copied().or(ctx.trees[tree].ty);
        if let Some(tty) = target_ty
            && let Some(desc) = types::find_descriptor_type(ctx, tty)
        {
            for p in types::param_types(ctx, desc) {
                if Self::is_intersection_or_union(ctx, p) {
                    return true;
                }
            }
        }
        false
    }

    /// Mirror `Attr.visitReference` (`that.ownerAccessible = rs.isAccessible(localEnv, that.sym.enclClass())`)
    /// and `TransTypes.receiverAccessible`: when a method reference's declaring class is not
    /// accessible from `cur` (e.g. a `public` method inherited from a package-private superclass
    /// in another package), the reference must be bridged through a synthetic lambda method so
    /// `LambdaMetafactory` does not emit a `CONSTANT_MethodHandle` naming the inaccessible owner.
    fn is_owner_accessible(ctx: &mut CompilerContext<'_>, owner: SymId, cur: SymId) -> bool {
        let mut c = owner;
        for _ in 0..64 {
            if ctx.syms[c].kind == Kind::Typ && matches!(ctx.syms[c].detail, SymKind::Class(_)) {
                break;
            }
            match ctx.syms[c].owner {
                Some(o) => c = o,
                None => return true,
            }
        }
        if ctx.syms[c].kind != Kind::Typ {
            return true;
        }
        if let Some(c_owner) = ctx.syms[c].owner
            && ctx.syms[c_owner].kind == Kind::Typ
            && !Self::is_owner_accessible(ctx, c_owner, cur)
        {
            return false;
        }
        match ctx.syms[c].flags & flags::ACCESS_FLAGS {
            flags::PUBLIC => {
                // Check JPMS package export accessibility (matching `Resolve.isAccessible` /
                // `Resolve.isPackageAccessible`): a `public` class in an unexported package
                // of another named module is inaccessible to `cur` and must be bridged.
                if let Some(pkg) = packge_of(ctx, c)
                    && let SymKind::Package(pd) = &ctx.syms[pkg].detail
                    && let Some(pkg_mod) = pd.modle
                {
                    let cur_mod = packge_of(ctx, cur)
                        .and_then(|p| match &ctx.syms[p].detail {
                            SymKind::Package(cpd) => cpd.modle,
                            _ => None,
                        })
                        .unwrap_or(ctx.current_module);
                    if pkg_mod != cur_mod
                        && pkg_mod != ctx.symtab.unnamed_module
                        && pkg_mod != ctx.symtab.no_module
                        && let SymKind::Module(m) = &ctx.syms[pkg_mod].detail
                        && !m.is_unnamed
                        && !m.exports.is_empty()
                    {
                        let pkg_name = pd.fullname;
                        let exported = m.exports.iter().any(|exp| {
                            let same_pkg = exp.package == pkg
                                || matches!(
                                    &ctx.syms[exp.package].detail,
                                    SymKind::Package(epd) if epd.fullname == pkg_name
                                );
                            same_pkg
                                && match &exp.modules {
                                    None => true,
                                    Some(targets) => targets.contains(&cur_mod),
                                }
                        });
                        if !exported {
                            return false;
                        }
                    }
                }
                true
            }
            flags::PRIVATE => {
                let outermost = |ctx: &CompilerContext<'_>, mut s: SymId| {
                    let mut last = s;
                    for _ in 0..64 {
                        if ctx.syms[s].kind == Kind::Typ {
                            last = s;
                        }
                        match ctx.syms[s].owner {
                            Some(o) if ctx.syms[o].kind != Kind::Pck => s = o,
                            _ => break,
                        }
                    }
                    last
                };
                outermost(ctx, cur) == outermost(ctx, c)
            }
            flags::PROTECTED => {
                if packge_of(ctx, cur) == packge_of(ctx, c) {
                    return true;
                }
                let Some(c_owner) = ctx.syms[c].owner else {
                    return false;
                };
                let mut walk = cur;
                for _ in 0..64 {
                    if types::is_subclass(ctx, walk, c_owner) {
                        return true;
                    }
                    match ctx.syms[walk].owner {
                        Some(o) if ctx.syms[o].kind == Kind::Typ => walk = o,
                        _ => break,
                    }
                }
                false
            }
            0 => packge_of(ctx, cur) == packge_of(ctx, c),
            _ => true,
        }
    }

    fn is_intersection_or_union(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
        match &ctx.types[ty].kind {
            TypeKind::Class(c) => c.is_intersection || c.is_union,
            TypeKind::TypeVar { .. } | TypeKind::Captured { .. } => {
                let ub = types::upper_bound(ctx, ty);
                ub != ty && Self::is_intersection_or_union(ctx, ub)
            }
            _ => false,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "matches javac TransTypes.MemberReferenceToLambda"
    )]
    fn convert_mref_to_lambda(
        &self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        mode: RefMode,
        name: crate::util::NameId,
        expr: TreeId,
        sym: Option<SymId>,
        varargs_element: Option<TypeId>,
        kind: Option<ReferenceKind>,
        referent_type: Option<TypeId>,
        targets: &[TypeId],
    ) -> TreeId {
        let pos = ctx.trees[tree].pos;
        let tree_ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.object_type);
        let target_ty = targets.first().copied().unwrap_or(tree_ty);
        let desc = types::find_descriptor_type(ctx, target_ty);
        let desc_ptypes = desc.map(|d| types::param_types(ctx, d)).unwrap_or_default();

        let owner = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: 0,
            name: ctx.names.empty,
            owner: self.current_class,
            ty: ctx.symtab.no_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });

        let mut params: Vec<TreeId> = Vec::new();
        let mut args: Vec<TreeId> = Vec::new();
        let mut receiver_var: Option<SymId> = None;
        let mut receiver_init: Option<TreeId> = None;
        let mut desc_idx = 0usize;

        let make_param =
            |ctx: &mut CompilerContext<'_>, pname: &str, pty: TypeId| -> (SymId, TreeId) {
                let n = ctx.names.from_str(pname);
                let vsym = ctx.syms.alloc(SymData {
                    kind: Kind::Var,
                    flags: flags::PARAMETER | flags::SYNTHETIC,
                    name: n,
                    owner: Some(owner),
                    ty: pty,
                    erasure_field: None,
                    completer: Completer::None,
                    metadata: Default::default(),
                    detail: SymKind::Var(VarSymData {
                        pos,
                        is_param: true,
                        ..Default::default()
                    }),
                });
                let mods = ctx.trees.alloc(TreeNode::new(
                    pos,
                    TreeKind::Modifiers {
                        flags: flags::PARAMETER | flags::SYNTHETIC,
                        annotations: Vec::new(),
                    },
                ));
                let vtype = make_type_tree(ctx, pos, pty);
                let vd = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(pty),
                    kind: TreeKind::VarDecl {
                        mods,
                        name: n,
                        nameexpr: None,
                        vartype: Some(vtype),
                        init: None,
                        sym: Some(vsym),
                    },
                });
                (vsym, vd)
            };

        match kind {
            Some(ReferenceKind::Bound) => {
                let expr_ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
                let n = ctx.names.from_str("rec$");
                let rsym = ctx.syms.alloc(SymData {
                    kind: Kind::Var,
                    flags: flags::SYNTHETIC,
                    name: n,
                    owner: Some(owner),
                    ty: expr_ty,
                    erasure_field: None,
                    completer: Completer::None,
                    metadata: Default::default(),
                    detail: SymKind::Var(VarSymData {
                        pos,
                        ..Default::default()
                    }),
                });
                receiver_var = Some(rsym);
                receiver_init = Some(make_null_check(ctx, expr));
            }
            Some(ReferenceKind::Unbound) => {
                if let Some(&rty) = desc_ptypes.first() {
                    let (rsym, rdecl) = make_param(ctx, "rec$", rty);
                    params.push(rdecl);
                    receiver_var = Some(rsym);
                    desc_idx = 1;
                }
            }
            _ => {}
        }

        let impl_ptypes = sym
            .map(|s| types::param_types(ctx, ctx.syms[s].ty))
            .unwrap_or_default();
        let last = if varargs_element.is_some() {
            impl_ptypes.len().saturating_sub(1)
        } else {
            impl_ptypes.len()
        };
        let remaining_desc = &desc_ptypes[desc_idx.min(desc_ptypes.len())..];

        for (i, &pty) in remaining_desc.iter().enumerate() {
            let pname = if varargs_element.is_some() && i >= last {
                format!("xva${i}")
            } else {
                format!("x${i}")
            };
            let param_ty = if varargs_element.is_some() && i >= last {
                varargs_element.unwrap_or(pty)
            } else {
                pty
            };
            let (vsym, vdecl) = make_param(ctx, &pname, param_ty);
            params.push(vdecl);
            let ident = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(param_ty),
                kind: TreeKind::Ident {
                    name: ctx.syms[vsym].name,
                    sym: Some(vsym),
                },
            });
            args.push(ident);
        }

        let body_expr = if mode == RefMode::Invoke {
            let qualifier = if let Some(rsym) = receiver_var {
                let rty = ctx.syms[rsym].ty;
                ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(rty),
                    kind: TreeKind::Ident {
                        name: ctx.syms[rsym].name,
                        sym: Some(rsym),
                    },
                })
            } else {
                expr
            };
            let ref_ty = referent_type
                .or_else(|| sym.map(|s| ctx.syms[s].ty))
                .unwrap_or(ctx.symtab.no_type);
            let ret_ty = types::return_type(ctx, ref_ty);
            let sel = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ref_ty),
                kind: TreeKind::Select {
                    selected: qualifier,
                    name: sym.map_or(name, |s| ctx.syms[s].name),
                    sym,
                },
            });
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ret_ty),
                kind: TreeKind::Apply {
                    typeargs: Vec::new(),
                    meth: sel,
                    args,
                    varargs_element,
                    poly_kind: PolyKind::Standalone,
                },
            })
        } else if kind == Some(ReferenceKind::ArrayCtor) {
            let arr_ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
            let elem_ty = types::elemtype(ctx, arr_ty).unwrap_or(ctx.symtab.object_type);
            let elem_tree = make_type_tree(ctx, pos, elem_ty);
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(arr_ty),
                kind: TreeKind::NewArray {
                    elemtype: Some(elem_tree),
                    dims: args,
                    annotations: Vec::new(),
                    dim_annotations: Vec::new(),
                    elems: None,
                },
            })
        } else {
            let class_ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
            let clazz = make_type_tree(ctx, pos, class_ty);
            let ctor_ty = sym.map(|s| sym_erasure(ctx, s));
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(class_ty),
                kind: TreeKind::NewClass {
                    encl: None,
                    typeargs: Vec::new(),
                    clazz,
                    args,
                    def: None,
                    constructor: sym,
                    varargs_element,
                    constructor_type: ctor_ty,
                    poly_kind: PolyKind::Standalone,
                },
            })
        };

        let lam = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(tree_ty),
            kind: TreeKind::Lambda {
                params,
                body: body_expr,
                param_kind: LambdaParamKind::Explicit,
                can_complete_normally: true,
                targets: targets.to_vec(),
                poly_kind: PolyKind::Standalone,
            },
        });

        if let (Some(rsym), Some(rinit)) = (receiver_var, receiver_init) {
            let rty = ctx.syms[rsym].ty;
            let rmods = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Modifiers {
                    flags: flags::SYNTHETIC,
                    annotations: Vec::new(),
                },
            ));
            let rtype_tree = make_type_tree(ctx, pos, rty);
            let rdecl = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(rty),
                kind: TreeKind::VarDecl {
                    mods: rmods,
                    name: ctx.syms[rsym].name,
                    nameexpr: None,
                    vartype: Some(rtype_tree),
                    init: Some(rinit),
                    sym: Some(rsym),
                },
            });
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(tree_ty),
                kind: TreeKind::LetExpr {
                    defs: vec![rdecl],
                    expr: lam,
                },
            })
        } else {
            lam
        }
    }
}
