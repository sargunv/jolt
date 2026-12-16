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
//! Rust port of OpenJDK javac 25.0.3 `comp/Attr.java` and `comp/MatchBindingsComputer.java`.
//!
//! Performs full type checking, symbol attribution, constant evaluation, local variable type
//! inference (`var`), pattern-matching flow scoping (`MatchBindingsComputer`), poly-expression
//! target typing (lambdas, method references, diamond instantiations, generic calls, conditionals,
//! switch expressions), and jump-target resolution (`break`, `continue`, `yield`).
//!
//! Strictly performs attribution only (zero bytecode emission or local slot allocation).

#![expect(
    dead_code,
    reason = "complete 1:1 javac Attr.java and MatchBindingsComputer.java implementation"
)]

use crate::code::{
    BoundKind, ClassTypeData, Completer, ConstValue, Kind, KindSelector, Lint, MethodSymData,
    SymData, SymId, SymKind, SymbolMetadata, TypeData, TypeId, TypeKind, TypeMetadata, TypeTag,
    VarSymData, flags, types,
};
use crate::comp::deferred_attr::{self, ArgumentAttr};
use crate::comp::env::EnvId;
use crate::comp::{annotate, check, const_fold, enter, infer, member_enter, operators, resolve};
use crate::context::CompilerContext;
use crate::tree::{
    BinaryOp, CaseKind, LambdaParamKind, PolyKind, RefMode, TreeId, TreeKind, UnaryOp, tree_info,
};
use crate::util::{NameId, Pos};

// ============================================================================
// MatchBindingsComputer (`comp/MatchBindingsComputer.java`)
// ============================================================================

/// Pattern variable bindings introduced when a boolean expression evaluates to `true` or `false`
/// (`MatchBindingsComputer.MatchBindings`).
#[derive(Debug, Clone, Default)]
pub(crate) struct MatchBindings {
    pub(crate) bindings_when_true: Vec<SymId>,
    pub(crate) bindings_when_false: Vec<SymId>,
    pub(crate) null_pattern: bool,
}

impl MatchBindings {
    pub(crate) fn empty() -> Self {
        Self::default()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.bindings_when_true.is_empty() && self.bindings_when_false.is_empty()
    }

    pub(crate) fn when_true(bindings: Vec<SymId>) -> Self {
        Self {
            bindings_when_true: bindings,
            bindings_when_false: Vec::new(),
            null_pattern: false,
        }
    }

    pub(crate) fn null_case() -> Self {
        Self {
            bindings_when_true: Vec::new(),
            bindings_when_false: Vec::new(),
            null_pattern: true,
        }
    }
}

/// Flow-scoping combinators matching OpenJDK `comp/MatchBindingsComputer.java` 1:1.
struct MatchBindingsComputer;

impl MatchBindingsComputer {
    fn conditional(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        cond: &MatchBindings,
        true_b: &MatchBindings,
        false_b: &MatchBindings,
    ) -> MatchBindings {
        if cond.is_empty() && true_b.is_empty() && false_b.is_empty() {
            return MatchBindings::empty();
        }
        let x_t_z_t = Self::intersection(
            ctx,
            pos,
            &cond.bindings_when_true,
            &false_b.bindings_when_true,
        );
        let x_f_y_t = Self::intersection(
            ctx,
            pos,
            &cond.bindings_when_false,
            &true_b.bindings_when_true,
        );
        let y_t_z_t = Self::intersection(
            ctx,
            pos,
            &true_b.bindings_when_true,
            &false_b.bindings_when_true,
        );
        let x_t_z_f = Self::intersection(
            ctx,
            pos,
            &cond.bindings_when_true,
            &false_b.bindings_when_false,
        );
        let x_f_y_f = Self::intersection(
            ctx,
            pos,
            &cond.bindings_when_false,
            &true_b.bindings_when_false,
        );
        let y_f_z_f = Self::intersection(
            ctx,
            pos,
            &true_b.bindings_when_false,
            &false_b.bindings_when_false,
        );

        let bindings_when_true = Self::union3(ctx, pos, &y_t_z_t, &x_t_z_t, &x_f_y_t);
        let bindings_when_false = Self::union3(ctx, pos, &y_f_z_f, &x_t_z_f, &x_f_y_f);
        MatchBindings {
            bindings_when_true,
            bindings_when_false,
            null_pattern: false,
        }
    }

    fn unary(op: UnaryOp, bindings: MatchBindings) -> MatchBindings {
        if bindings.is_empty() || op != UnaryOp::Not {
            return bindings;
        }
        MatchBindings {
            bindings_when_true: bindings.bindings_when_false,
            bindings_when_false: bindings.bindings_when_true,
            null_pattern: false,
        }
    }

    fn binary(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        op: BinaryOp,
        lhs: &MatchBindings,
        rhs: &MatchBindings,
    ) -> MatchBindings {
        match op {
            BinaryOp::And => Self::and_operation(ctx, pos, lhs, rhs),
            BinaryOp::Or => {
                let bindings_when_true =
                    Self::intersection(ctx, pos, &lhs.bindings_when_true, &rhs.bindings_when_true);
                let bindings_when_false =
                    Self::union2(ctx, pos, &lhs.bindings_when_false, &rhs.bindings_when_false);
                MatchBindings {
                    bindings_when_true,
                    bindings_when_false,
                    null_pattern: false,
                }
            }
            _ => MatchBindings::empty(),
        }
    }

    fn and_operation(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        lhs: &MatchBindings,
        rhs: &MatchBindings,
    ) -> MatchBindings {
        let bindings_when_true =
            Self::union2(ctx, pos, &lhs.bindings_when_true, &rhs.bindings_when_true);
        let bindings_when_false =
            Self::intersection(ctx, pos, &lhs.bindings_when_false, &rhs.bindings_when_false);
        MatchBindings {
            bindings_when_true,
            bindings_when_false,
            null_pattern: false,
        }
    }

    fn case_guard(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        pat_b: &MatchBindings,
        guard_b: &MatchBindings,
    ) -> MatchBindings {
        Self::and_operation(ctx, pos, pat_b, guard_b)
    }

    fn switch_case(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        prev: Option<MatchBindings>,
        cur: MatchBindings,
    ) -> MatchBindings {
        let Some(prev) = prev else {
            return cur;
        };
        if prev.null_pattern {
            return cur;
        }
        if cur.null_pattern {
            return prev;
        }
        MatchBindings {
            bindings_when_true: Self::intersection(
                ctx,
                pos,
                &prev.bindings_when_true,
                &cur.bindings_when_true,
            ),
            bindings_when_false: Self::intersection(
                ctx,
                pos,
                &prev.bindings_when_false,
                &cur.bindings_when_false,
            ),
            null_pattern: false,
        }
    }

    fn intersection(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        lhs: &[SymId],
        rhs: &[SymId],
    ) -> Vec<SymId> {
        let mut out = Vec::new();
        for &v1 in lhs {
            for &v2 in rhs {
                if ctx.syms[v1].name == ctx.syms[v2].name
                    && (ctx.syms[v1].flags & flags::CLASH) == 0
                    && (ctx.syms[v2].flags & flags::CLASH) == 0
                {
                    ctx.log.error(
                        pos,
                        "compiler.err.match.binding.exists",
                        vec![ctx.names.as_str(ctx.syms[v2].name).to_owned()],
                        format!(
                            "pattern variable {} is already defined in scope",
                            ctx.names.as_str(ctx.syms[v2].name)
                        ),
                    );
                    ctx.syms[v2].flags |= flags::CLASH;
                    out.push(v2);
                }
            }
        }
        out
    }

    fn union2(ctx: &mut CompilerContext<'_>, pos: Pos, lhs: &[SymId], rhs: &[SymId]) -> Vec<SymId> {
        let mut list = lhs.to_vec();
        Self::union_into(ctx, pos, &mut list, rhs);
        list
    }

    fn union3(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        a: &[SymId],
        b: &[SymId],
        c: &[SymId],
    ) -> Vec<SymId> {
        let mut list = a.to_vec();
        Self::union_into(ctx, pos, &mut list, b);
        Self::union_into(ctx, pos, &mut list, c);
        list
    }

    fn union_into(ctx: &mut CompilerContext<'_>, pos: Pos, list: &mut Vec<SymId>, rhs: &[SymId]) {
        for &v in rhs {
            for &ov in list.iter() {
                if ctx.syms[ov].name == ctx.syms[v].name
                    && (ctx.syms[ov].flags & flags::CLASH) == 0
                    && (ctx.syms[v].flags & flags::CLASH) == 0
                {
                    ctx.log.error(
                        pos,
                        "compiler.err.match.binding.exists",
                        vec![ctx.names.as_str(ctx.syms[v].name).to_owned()],
                        format!(
                            "pattern variable {} is already defined in scope",
                            ctx.names.as_str(ctx.syms[v].name)
                        ),
                    );
                    ctx.syms[v].flags |= flags::CLASH;
                }
            }
            list.push(v);
        }
    }
}

/// Enter pattern bindings into a child scope of `env`, returning the new `EnvId`.
///
/// Always creates a fresh child scope even when `bindings` is empty so flow-scoped
/// pattern bindings inside an `if`/`else`/`while` branch cannot leak out to the
/// enclosing block (`JLS §6.3.2`).
fn enter_bindings_env(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    tree: TreeId,
    bindings: &[SymId],
) -> EnvId {
    let mut info = ctx.envs[env].info.clone();
    info.scope = ctx.scopes.dup(info.scope);
    for &b in bindings {
        let name = ctx.syms[b].name;
        if name != ctx.names.empty && name != ctx.names.underscore {
            ctx.scopes.enter(info.scope, name, b);
        }
    }
    ctx.envs.dup(env, tree, info)
}

/// Enter pattern bindings directly into `env`'s current scope (for post-if / post-loop flow scoping).
fn enter_bindings_into_current_scope(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    bindings: &[SymId],
) {
    let scope = ctx.envs[env].info.scope;
    for &b in bindings {
        let name = ctx.syms[b].name;
        if name != ctx.names.empty && name != ctx.names.underscore {
            ctx.scopes.enter_if_absent(scope, name, b);
        }
    }
}

// ============================================================================
// Jump-Target & Yield/Lambda Return Tracking State
// ============================================================================

#[derive(Debug, Clone)]
struct TargetEntry {
    tree: TreeId,
    label: Option<NameId>,
    is_loop: bool,
    is_switch: bool,
}

#[derive(Debug, Clone)]
struct SwitchExprFrame {
    tree: TreeId,
    pt: Option<TypeId>,
    invocation_strict: Option<bool>,
    yielded_types: Vec<TypeId>,
}

#[derive(Debug, Clone)]
struct LambdaReturnFrame {
    expected_ret: TypeId,
    returned_types: Vec<TypeId>,
}

/// Transient per-attribution-tree control-flow stack (break/continue/yield targets, lambda returns,
/// and last expression's `MatchBindings`).
#[derive(Debug, Default)]
struct AttrState {
    targets: Vec<TargetEntry>,
    switch_exprs: Vec<SwitchExprFrame>,
    lambda_returns: Vec<LambdaReturnFrame>,
    last_bindings: MatchBindings,
    /// Unwrapped LHS tree of a simple `=` assignment currently being attributed
    /// (exempt from JLS §8.3.3 forward-ref errors and allowed for JEP 492 early field writes).
    assign_lhs_tree: Option<TreeId>,
}

impl AttrState {
    fn push_loop(&mut self, tree: TreeId, label: Option<NameId>) {
        self.targets.push(TargetEntry {
            tree,
            label,
            is_loop: true,
            is_switch: false,
        });
    }

    fn push_switch(&mut self, tree: TreeId, label: Option<NameId>) {
        self.targets.push(TargetEntry {
            tree,
            label,
            is_loop: false,
            is_switch: true,
        });
    }

    fn push_label(&mut self, tree: TreeId, label: NameId) {
        self.targets.push(TargetEntry {
            tree,
            label: Some(label),
            is_loop: false,
            is_switch: false,
        });
    }

    fn pop_target(&mut self) {
        self.targets.pop();
    }

    fn find_break_target(&self, label: Option<NameId>) -> Option<TreeId> {
        match label {
            Some(lbl) => self
                .targets
                .iter()
                .rev()
                .find(|t| t.label == Some(lbl))
                .map(|t| t.tree),
            None => self
                .targets
                .iter()
                .rev()
                .find(|t| t.is_loop || t.is_switch)
                .map(|t| t.tree),
        }
    }

    fn find_continue_target(&self, label: Option<NameId>) -> Option<TreeId> {
        match label {
            Some(lbl) => self
                .targets
                .iter()
                .rev()
                .find(|t| t.label == Some(lbl) && t.is_loop)
                .map(|t| t.tree),
            None => self
                .targets
                .iter()
                .rev()
                .find(|t| t.is_loop)
                .map(|t| t.tree),
        }
    }
}

// ============================================================================
// Public Cross-Module Contract Entry Points (7 Pinned Signatures)
// ============================================================================

/// Attribute a top-level `Todo` environment (`Attr.attrib`).
pub(crate) fn attrib(ctx: &mut CompilerContext<'_>, env: EnvId) {
    let tree = ctx.envs[env].tree;
    let pos = ctx.trees[tree].pos;
    match ctx.trees[tree].kind.clone() {
        TreeKind::ClassDecl { sym, .. } => {
            if let Some(csym) = sym {
                attrib_class(ctx, pos, csym);
            } else {
                let mut state = AttrState::default();
                attrib_class_body(ctx, env, tree, &mut state);
            }
        }
        TreeKind::CompilationUnit { defs, .. } => {
            for def in defs {
                match ctx.trees[def].kind {
                    TreeKind::ClassDecl {
                        sym: Some(csym), ..
                    } => {
                        attrib_class(ctx, ctx.trees[def].pos, csym);
                    }
                    TreeKind::ModuleDecl { .. } => {
                        // Module declarations are checked by Modules; nothing to attribute here
                    }
                    _ => {}
                }
            }
        }
        TreeKind::ModuleDecl { .. } => {}
        _ => {
            let mut state = AttrState::default();
            attrib_tree(ctx, tree, env, ctx.symtab.no_type, &mut state);
        }
    }
}

/// Attribute a type tree in `env` (`Attr.attribType`).
pub(crate) fn attrib_type(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> TypeId {
    let ty = attrib_type_inner(ctx, tree, env, false);
    ctx.trees[tree].ty = Some(ty);
    ty
}

/// Attribute type parameter declarations and attach their bounds (`Attr.attribTypeVariables`).
pub(crate) fn attrib_type_variables(
    ctx: &mut CompilerContext<'_>,
    typarams: &[TreeId],
    env: EnvId,
    check_bounds: bool,
) {
    for &tp in typarams {
        let (pos, name, bound_trees) = match ctx.trees[tp].kind.clone() {
            TreeKind::TypeParameter { name, bounds, .. } => (ctx.trees[tp].pos, name, bounds),
            _ => continue,
        };

        // Look up the TypeVar symbol entered by Enter/MemberEnter, or allocate one if missing
        let tv_ty = if let Some(ty) = ctx.trees[tp].ty {
            ty
        } else if let Some(sym) = ctx.scopes.find_first(ctx.envs[env].info.scope, name) {
            ctx.syms[sym].ty
        } else {
            let owner = resolve::encl_class_sym(ctx, env).unwrap_or(ctx.symtab.no_symbol);
            let tsym = ctx.syms.alloc(SymData {
                kind: Kind::Typ,
                flags: 0,
                name,
                owner: Some(owner),
                ty: ctx.symtab.no_type,
                erasure_field: None,
                completer: Completer::None,
                metadata: SymbolMetadata::default(),
                detail: SymKind::TypeVariable,
            });
            let tv = ctx.types.alloc(TypeData {
                tag: TypeTag::TypeVar,
                tsym: Some(tsym),
                metadata: TypeMetadata::default(),
                kind: TypeKind::TypeVar {
                    bound: Some(ctx.symtab.object_type),
                    lower: ctx.symtab.bot_type,
                },
            });
            ctx.syms[tsym].ty = tv;
            ctx.scopes.enter(ctx.envs[env].info.scope, name, tsym);
            tv
        };

        let mut bounds = Vec::with_capacity(bound_trees.len());
        for (i, &bt) in bound_trees.iter().enumerate() {
            let bty = attrib_type(ctx, bt, env);
            if check_bounds
                && i > 0
                && ctx.types[bty].tag == TypeTag::Class
                && !types::is_interface(ctx, bty)
            {
                ctx.log.error(
                    ctx.trees[bt].pos,
                    "compiler.err.intf.expected.here",
                    Vec::new(),
                    "interface expected here".to_owned(),
                );
            }
            if check_bounds {
                let _ = check::check_non_cyclic(ctx, pos, bty);
            }
            bounds.push(bty);
        }

        if bounds.is_empty() {
            bounds.push(ctx.symtab.object_type);
        }
        types::set_bounds(ctx, tv_ty, bounds);
        ctx.trees[tp].ty = Some(tv_ty);
    }
}

/// Attribute an expression without a target type (`Attr.attribExpr(tree, env)`).
pub(crate) fn attrib_expr(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> TypeId {
    let mut state = AttrState::default();
    let pt = ctx.symtab.no_type;
    attrib_expr_inner(ctx, tree, env, pt, &mut state)
}

/// Attribute an expression with expected target type `pt` (`Attr.attribExpr(tree, env, pt)`).
pub(crate) fn attrib_expr_with_pt(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    pt: TypeId,
) -> TypeId {
    let mut state = AttrState::default();
    attrib_expr_inner(ctx, tree, env, pt, &mut state)
}

/// Attribute a statement in `env` (`Attr.attribStat`).
pub(crate) fn attrib_stat(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> TypeId {
    let mut state = AttrState::default();
    attrib_stat_inner(ctx, tree, env, &mut state)
}

/// Attribute a class symbol: superclasses first, `check::check_class`, then body
/// (`Attr.attribClass`).
pub(crate) fn attrib_class(ctx: &mut CompilerContext<'_>, pos: Pos, csym: SymId) {
    if ctx.attributed_classes.contains(&csym) {
        return;
    }
    ctx.complete(csym);
    if !matches!(ctx.syms[csym].detail, SymKind::Class(_)) {
        return;
    }
    let Some(&cenv) = ctx.type_envs.get(&csym) else {
        // Binary class or not from source
        ctx.attributed_classes.insert(csym);
        return;
    };

    // Guard against recursive attribution cycles
    ctx.attributed_classes.insert(csym);
    ctx.syms[csym].flags &= !flags::UNATTRIBUTED;

    let src_idx = match ctx.trees[ctx.envs[cenv].toplevel].kind {
        TreeKind::CompilationUnit { source_index, .. } => Some(source_index),
        _ => None,
    };
    let prev_source = ctx.log.use_source(src_idx);

    // Synthetic `module-info` and `package-info` class symbols carry only module directives /
    // declaration annotations (already attributed by `Modules` and `Annotate`); skip class
    // hierarchy / member attribution.
    if (ctx.syms[csym].flags & flags::MODULE) != 0
        || (ctx.syms[csym].name == ctx.names.package_info
            && (ctx.syms[csym].flags & flags::SYNTHETIC) != 0)
    {
        ctx.log.use_source(prev_source);
        return;
    }

    // 1. Attribute superclass & superinterfaces first (matching javac `Attr.attribClass`)
    let ctype = ctx.syms[csym].ty;
    let st = types::supertype(ctx, ctype);
    if st != ctx.symtab.no_type
        && let Some(st_sym) = ctx.types[st].tsym
        && ctx.type_envs.contains_key(&st_sym)
    {
        attrib_class(ctx, pos, st_sym);
    }
    for intf in types::interfaces(ctx, ctype) {
        if let Some(isym) = ctx.types[intf].tsym
            && ctx.type_envs.contains_key(&isym)
        {
            attrib_class(ctx, pos, isym);
        }
    }

    // 2. Class-level checks (abstract method implementation, override validity, etc.)
    let check_start = ctx.log.diagnostics.messages.len();
    check::check_class(ctx, pos, csym);
    let body_start = ctx.log.diagnostics.messages.len();

    // 3. Attribute class body (fields, initializers, methods, constructors, nested classes)
    let cdef = ctx.envs[cenv].tree;
    let mut state = AttrState::default();
    attrib_class_body(ctx, cenv, cdef, &mut state);
    let body_end = ctx.log.diagnostics.messages.len();

    // Match javac `Attr.visitMethodDef` order: if `check::check_class` flushed a method-level
    // `strictfp` warning for a later method before `attrib_class_body` emitted an error/warning
    // on an earlier line in the same file, move that `strictfp` warning after those earlier
    // body diagnostics (while leaving declaration-only order like `Tags.java` untouched).
    if body_end > body_start
        && body_start > check_start
        && let Some(cpath) =
            src_idx.and_then(|idx| ctx.log.sources.get(idx).map(|sf| sf.path.clone()))
    {
        let class_line =
            src_idx.and_then(|idx| ctx.log.sources.get(idx).map(|sf| sf.lines.line_number(pos)));
        let mut to_move = Vec::new();
        let mut i = check_start;
        let mut cur_body_start = body_start;
        while i < cur_body_start {
            let needs_move = {
                let d = &ctx.log.diagnostics.messages[i];
                d.key.as_deref() == Some("compiler.warn.strictfp")
                    && d.path == cpath
                    && Some(d.line) != class_line
                    && ctx.log.diagnostics.messages[cur_body_start..body_end - to_move.len()]
                        .iter()
                        .any(|bd| bd.path == cpath && bd.line > 0 && bd.line < d.line)
            };
            if needs_move {
                to_move.push(ctx.log.diagnostics.messages.remove(i));
                cur_body_start -= 1;
            } else {
                i += 1;
            }
        }
        for d in to_move {
            let insert_at = ctx.log.diagnostics.messages[cur_body_start..]
                .iter()
                .position(|bd| bd.path == cpath && bd.line > d.line)
                .map_or(ctx.log.diagnostics.messages.len(), |rel| {
                    cur_body_start + rel
                });
            ctx.log.diagnostics.messages.insert(insert_at, d);
        }
    }

    ctx.log.use_source(prev_source);
}

// ============================================================================
// Class Body & Member Attribution
// ============================================================================

fn attrib_class_body(
    ctx: &mut CompilerContext<'_>,
    cenv: EnvId,
    cdef: TreeId,
    state: &mut AttrState,
) {
    let (typarams, extending, implementing, defs, csym) = match ctx.trees[cdef].kind.clone() {
        TreeKind::ClassDecl {
            typarams,
            extending,
            implementing,
            defs,
            sym,
            ..
        } => (typarams, extending, implementing, defs, sym),
        _ => return,
    };

    if let Some(sym) = csym {
        ctx.trees[cdef].ty = Some(ctx.syms[sym].ty);
    }

    // Validate class header type trees (`Check.validate` during `Attr.attribClassBody`)
    if let Some(ext) = extending {
        validate_type_tree(ctx, ext);
    }
    for &intf in &implementing {
        validate_type_tree(ctx, intf);
    }

    // Ensure class type variables are attributed
    if !typarams.is_empty() {
        attrib_type_variables(ctx, &typarams, cenv, true);
        for &tp in &typarams {
            if let TreeKind::TypeParameter { ref bounds, .. } = ctx.trees[tp].kind {
                for b in bounds.clone() {
                    validate_type_tree(ctx, b);
                }
            }
        }
    }

    // Attribute fields & initializers, methods & constructors, and nested classes
    for &def in &defs {
        match ctx.trees[def].kind.clone() {
            TreeKind::VarDecl {
                mods,
                vartype,
                init,
                sym,
                ..
            } => {
                attrib_field_decl(ctx, cenv, def, mods, vartype, init, sym, state);
            }
            TreeKind::Block { flags: bflags, .. } => {
                let mut info = ctx.envs[cenv].info.clone();
                if (bflags & flags::STATIC) != 0 {
                    info.static_level += 1;
                }
                let class_owner = ctx.scopes[info.scope].owner;
                let init_block_ty = ctx.types.alloc_method(
                    Vec::new(),
                    ctx.symtab.void_type,
                    Vec::new(),
                    ctx.symtab.method_class,
                );
                let fake_owner = ctx.syms.alloc(SymData {
                    kind: Kind::Mth,
                    flags: bflags | flags::BLOCK | (ctx.syms[class_owner].flags & flags::STRICTFP),
                    name: ctx.names.empty,
                    owner: Some(class_owner),
                    ty: init_block_ty,
                    erasure_field: None,
                    completer: Completer::None,
                    metadata: SymbolMetadata::default(),
                    detail: SymKind::Method(MethodSymData::default()),
                });
                info.scope = ctx.scopes.create_writeable(fake_owner, Some(info.scope));
                let benv = ctx.envs.dup(cenv, def, info);
                attrib_stat_inner(ctx, def, benv, state);
            }
            TreeKind::MethodDecl { .. } => {
                attrib_method_decl(ctx, cenv, def, state);
            }
            TreeKind::ClassDecl {
                sym: Some(nested), ..
            } => {
                attrib_class(ctx, ctx.trees[def].pos, nested);
            }
            TreeKind::ClassDecl { sym: None, .. } => {
                if let Some(ty) = enter::class_enter(ctx, def, Some(cenv))
                    && let Some(nested) = ctx.types[ty].tsym
                {
                    ctx.complete(nested);
                    attrib_class(ctx, ctx.trees[def].pos, nested);
                }
            }
            _ => {}
        }
    }

    // Check for recursive constructor delegation cycles (`Check.checkCyclicConstructors`).
    check_cyclic_constructors(ctx, &defs);
}

/// Detect cyclic `this(...)` constructor delegations (`Check.checkCyclicConstructors`, JLS §8.8.7).
fn check_cyclic_constructors(ctx: &mut CompilerContext<'_>, defs: &[TreeId]) {
    let mut call_map: hashbrown::HashMap<SymId, SymId> = hashbrown::HashMap::new();
    let mut ctors_in_order: Vec<SymId> = Vec::new();
    let mut first_ref_pos: hashbrown::HashMap<SymId, Pos> = hashbrown::HashMap::new();
    let mut ctor_pos: hashbrown::HashMap<SymId, Pos> = hashbrown::HashMap::new();
    let mut acyclic: hashbrown::HashSet<SymId> = hashbrown::HashSet::new();

    for &def in defs {
        let (mname, body_opt, msym_opt) = match ctx.trees[def].kind {
            TreeKind::MethodDecl {
                name, body, sym, ..
            } => (name, body, sym),
            _ => continue,
        };
        if mname != ctx.names.init {
            continue;
        }
        let Some(msym) = msym_opt else {
            continue;
        };
        ctor_pos.insert(msym, ctx.trees[def].pos);
        let mut delegated_to: Option<(SymId, Pos)> = None;
        if let Some(body) = body_opt
            && let TreeKind::Block { ref stats, .. } = ctx.trees[body].kind
        {
            for &stat in stats {
                if let TreeKind::Exec { expr } = ctx.trees[stat].kind
                    && let TreeKind::Apply { meth, ref args, .. } = ctx.trees[expr].kind
                    && let TreeKind::Ident {
                        name: call_name,
                        sym: Some(target_sym),
                    } = ctx.trees[meth].kind
                    && call_name == ctx.names._this
                    && ctx.syms[target_sym].kind == Kind::Mth
                {
                    let has_err_arg = args
                        .iter()
                        .any(|&a| ctx.trees[a].ty.is_some_and(|t| types::is_erroneous(ctx, t)));
                    if !has_err_arg {
                        delegated_to = Some((target_sym, ctx.trees[meth].pos));
                    }
                    break;
                }
            }
        }
        if let Some((target, tpos)) = delegated_to {
            first_ref_pos.entry(target).or_insert(tpos);
            if call_map.insert(msym, target).is_none() {
                ctors_in_order.push(msym);
            }
        } else {
            acyclic.insert(msym);
        }
    }

    let mut locked: hashbrown::HashSet<SymId> = hashbrown::HashSet::new();
    for caller in ctors_in_order {
        check_cyclic_ctor_dfs(
            ctx,
            caller,
            &mut call_map,
            &mut locked,
            &mut acyclic,
            &first_ref_pos,
            &ctor_pos,
        );
    }
}

fn check_cyclic_ctor_dfs(
    ctx: &mut CompilerContext<'_>,
    ctor: SymId,
    call_map: &mut hashbrown::HashMap<SymId, SymId>,
    locked: &mut hashbrown::HashSet<SymId>,
    acyclic: &mut hashbrown::HashSet<SymId>,
    first_ref_pos: &hashbrown::HashMap<SymId, Pos>,
    ctor_pos: &hashbrown::HashMap<SymId, Pos>,
) {
    if acyclic.contains(&ctor) {
        return;
    }
    if locked.contains(&ctor) {
        let err_pos = first_ref_pos
            .get(&ctor)
            .or_else(|| ctor_pos.get(&ctor))
            .copied()
            .unwrap_or(0);
        ctx.log.error(
            err_pos,
            "compiler.err.recursive.ctor.invocation",
            Vec::new(),
            "recursive constructor invocation".to_owned(),
        );
    } else {
        locked.insert(ctor);
        if let Some(next) = call_map.remove(&ctor) {
            check_cyclic_ctor_dfs(
                ctx,
                next,
                call_map,
                locked,
                acyclic,
                first_ref_pos,
                ctor_pos,
            );
        }
        locked.remove(&ctor);
    }
    acyclic.insert(ctor);
}

/// Evaluate a `VarSymbol`'s compile-time constant value on demand (`VarSymbol.getConstValue` /
/// `Attr.attribLazyConstantValue`).
///
/// If the field has a pending lazy constant initializer registered during `MemberEnter`, evaluates
/// it once in its saved `init_env` (with the owning source file active in `ctx.log`), stores the
/// resulting `ConstValue` on `VarSymData`, and returns it.
pub(crate) fn evaluate_const_value(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
) -> Option<ConstValue> {
    if ctx.syms[sym].kind != Kind::Var {
        return None;
    }
    if let Some(lazy) = ctx.syms.take_lazy_const(sym) {
        if let SymKind::Var(ref mut vd) = ctx.syms[sym].detail {
            vd.is_const_evaluating = true;
        }
        let toplevel = ctx.envs[lazy.init_env].toplevel;
        let src_idx = match ctx.trees[toplevel].kind {
            TreeKind::CompilationUnit { source_index, .. } => Some(source_index),
            _ => None,
        };
        let prev_src = ctx.log.use_source(src_idx);

        let init_tree = match ctx.trees[lazy.decl_tree].kind {
            TreeKind::VarDecl { init, .. } => init,
            _ => None,
        };
        if let Some(init_tree) = init_tree {
            let field_ty = ctx.syms[sym].ty;
            let mut state = AttrState::default();
            let init_ty = attrib_expr_inner(ctx, init_tree, lazy.init_env, field_ty, &mut state);
            let checked_ty = check_assignable(
                ctx,
                ctx.trees[init_tree].pos,
                init_ty,
                field_ty,
                lazy.init_env,
            );
            if is_constant_type(ctx, field_ty) {
                let coerced = const_fold::coerce(ctx, checked_ty, field_ty);
                if let Some(cv) = ctx.types[coerced].metadata.const_value.clone()
                    && let SymKind::Var(ref mut vd) = ctx.syms[sym].detail
                {
                    vd.const_value = Some(cv);
                }
            }
        }

        ctx.log.use_source(prev_src);
        if let SymKind::Var(ref mut vd) = ctx.syms[sym].detail {
            vd.is_const_evaluating = false;
        }
    }
    match &ctx.syms[sym].detail {
        SymKind::Var(vd) => vd.const_value.clone(),
        _ => None,
    }
}

#[expect(clippy::too_many_arguments, reason = "field declaration attribution")]
fn attrib_field_decl(
    ctx: &mut CompilerContext<'_>,
    cenv: EnvId,
    def: TreeId,
    mods: TreeId,
    vartype: Option<TreeId>,
    init: Option<TreeId>,
    sym: Option<SymId>,
    state: &mut AttrState,
) {
    let field_ty = if let Some(vsym) = sym {
        let t = ctx.syms[vsym].ty;
        if t == ctx.symtab.no_type {
            vartype.map_or(ctx.symtab.err_type, |vt| attrib_type(ctx, vt, cenv))
        } else {
            t
        }
    } else {
        vartype.map_or(ctx.symtab.err_type, |vt| attrib_type(ctx, vt, cenv))
    };

    if let Some(vt) = vartype {
        validate_type_tree(ctx, vt);
    }

    ctx.trees[def].ty = Some(field_ty);

    // Ensure lazy compile-time constant initializer is evaluated (`Attr.visitVarDef`).
    if let Some(vsym) = sym
        && ctx.syms.is_lazy_const(vsym)
    {
        evaluate_const_value(ctx, vsym);
        return;
    }

    if let Some(init_tree) = init {
        let f_flags = sym.map_or_else(|| tree_info::flags(&ctx.trees, mods), |s| ctx.syms[s].flags);
        let mut info = ctx.envs[cenv].info.clone();
        if (f_flags & flags::STATIC) != 0 {
            info.static_level += 1;
        }
        info.encl_var = sym;
        let ienv = ctx.envs.dup(cenv, def, info);

        let init_ty = attrib_expr_inner(ctx, init_tree, ienv, field_ty, state);
        let checked_ty = check_assignable(ctx, ctx.trees[init_tree].pos, init_ty, field_ty, ienv);

        // Evaluate compile-time constant on `final` constant variables (JLS §4.12.4)
        if let Some(vsym) = sym
            && (f_flags & flags::FINAL) != 0
            && is_constant_type(ctx, field_ty)
        {
            let coerced = const_fold::coerce(ctx, checked_ty, field_ty);
            if let Some(cv) = ctx.types[coerced].metadata.const_value.clone()
                && let SymKind::Var(ref mut vd) = ctx.syms[vsym].detail
            {
                vd.const_value = Some(cv);
            }
        }
    }
}

fn attrib_method_decl(
    ctx: &mut CompilerContext<'_>,
    cenv: EnvId,
    def: TreeId,
    state: &mut AttrState,
) {
    let (name, restype, typarams, params, thrown, body, sym) = match ctx.trees[def].kind.clone() {
        TreeKind::MethodDecl {
            name,
            restype,
            typarams,
            params,
            thrown,
            body,
            sym,
            ..
        } => (name, restype, typarams, params, thrown, body, sym),
        _ => return,
    };

    // Build method environment (`member_enter::method_env` already sets `static_level`
    // and `encl_method`).
    let base_menv = member_enter::method_env(ctx, def, cenv);
    let mut info = ctx.envs[base_menv].info.clone();
    info.scope = ctx.scopes.dup(info.scope);

    // Enter method type parameters into scope before attributing bounds/signature/body
    let menv = ctx.envs.dup(base_menv, def, info);
    ctx.envs[menv].encl_method = Some(def);

    if !typarams.is_empty() {
        let mscope = ctx.envs[menv].info.scope;
        for &tp in &typarams {
            if let Some(ty) = ctx.trees[tp].ty
                && let Some(tsym) = ctx.types[ty].tsym
            {
                let tname = ctx.syms[tsym].name;
                ctx.scopes.enter_if_absent(mscope, tname, tsym);
            }
        }
        attrib_type_variables(ctx, &typarams, menv, true);
    }

    // Determine return type
    let ret_ty = if name == ctx.names.init {
        ctx.symtab.void_type
    } else if let Some(msym) = sym {
        let rt = types::return_type(ctx, ctx.syms[msym].ty);
        if rt != ctx.symtab.no_type {
            rt
        } else {
            restype.map_or(ctx.symtab.void_type, |rt_tree| {
                attrib_type(ctx, rt_tree, menv)
            })
        }
    } else {
        restype.map_or(ctx.symtab.void_type, |rt_tree| {
            attrib_type(ctx, rt_tree, menv)
        })
    };
    if let Some(rt_tree) = restype {
        validate_type_tree(ctx, rt_tree);
    }
    for &p in &params {
        if let TreeKind::VarDecl {
            vartype: Some(vt), ..
        } = ctx.trees[p].kind
        {
            validate_type_tree(ctx, vt);
        }
    }
    for &th in &thrown {
        validate_type_tree(ctx, th);
    }
    ctx.envs[menv].info.return_result = Some(ret_ty);

    // Ensure parameter symbols are entered into `menv`'s scope
    let method_param_syms: Vec<SymId> = sym
        .and_then(|msym| match &ctx.syms[msym].detail {
            SymKind::Method(m) => Some(m.params.clone()),
            _ => None,
        })
        .unwrap_or_default();

    for (idx, &param_tree) in params.iter().enumerate() {
        let (pname, ptype_tree, existing_sym) = match ctx.trees[param_tree].kind {
            TreeKind::VarDecl {
                name, vartype, sym, ..
            } => (name, vartype, sym),
            _ => continue,
        };
        let psym = existing_sym.or_else(|| method_param_syms.get(idx).copied());
        let psym = if let Some(ps) = psym {
            let pty = ctx.syms[ps].ty;
            ctx.trees[param_tree].ty = Some(pty);
            if let TreeKind::VarDecl { ref mut sym, .. } = ctx.trees[param_tree].kind {
                *sym = Some(ps);
            }
            ps
        } else {
            let pty = ptype_tree.map_or(ctx.symtab.err_type, |vt| attrib_type(ctx, vt, menv));
            let pflags = tree_info::flags(&ctx.trees, param_tree) | flags::PARAMETER;
            let owner = sym.unwrap_or_else(|| {
                resolve::encl_class_sym(ctx, menv).unwrap_or(ctx.symtab.no_symbol)
            });
            let ps = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: pflags,
                name: pname,
                owner: Some(owner),
                ty: pty,
                erasure_field: None,
                completer: Completer::None,
                metadata: SymbolMetadata::default(),
                detail: SymKind::Var(VarSymData {
                    pos: ctx.trees[param_tree].pos,
                    is_param: true,
                    ..Default::default()
                }),
            });
            ctx.trees[param_tree].ty = Some(pty);
            if let TreeKind::VarDecl { ref mut sym, .. } = ctx.trees[param_tree].kind {
                *sym = Some(ps);
            }
            ps
        };
        if pname != ctx.names.empty && pname != ctx.names.underscore {
            ctx.scopes
                .enter_if_absent(ctx.envs[menv].info.scope, pname, psym);
        }
    }

    // Ensure thrown exception types are attributed
    for th in thrown {
        if ctx.trees[th].ty.is_none() {
            attrib_type(ctx, th, menv);
        }
    }

    if let Some(msym) = sym {
        ctx.trees[def].ty = Some(ctx.syms[msym].ty);
    }

    // Attribute method/constructor body
    if let Some(body_tree) = body {
        let is_ctor = name == ctx.names.init;
        if is_ctor {
            attrib_ctor_body(ctx, body_tree, menv, state);
        } else {
            attrib_stat_inner(ctx, body_tree, menv, state);
        }
    }
}

/// Attribute a constructor body, setting `is_ctor_prologue` for statements before an explicit
/// `this(...)` / `super(...)` call (JEP 492 Flexible Constructor Bodies / JLS §8.8.7.1).
fn attrib_ctor_body(
    ctx: &mut CompilerContext<'_>,
    body_tree: TreeId,
    menv: EnvId,
    state: &mut AttrState,
) {
    let mut stats = match ctx.trees[body_tree].kind.clone() {
        TreeKind::Block { stats, .. } => stats,
        _ => {
            attrib_stat_inner(ctx, body_tree, menv, state);
            return;
        }
    };

    let mut ctor_call_idx = stats
        .iter()
        .position(|&s| tree_info::is_constructor_call(&ctx.trees, s, &ctx.names));

    // Prepend implicit `super();` if missing (JLS §8.8.7, `Attr.visitMethodDef`),
    // except for `java.lang.Object` and `enum` classes (whose `Enum(String, int)` super call
    // is synthesized during `Lower`).
    if ctor_call_idx.is_none()
        && let Some(csym) = resolve::encl_class_sym(ctx, menv)
        && Some(csym) != ctx.types[ctx.symtab.object_type].tsym
        && !ctx.syms[csym].is_enum()
    {
        let ctor_pos = ctx.envs[menv]
            .encl_method
            .map_or(ctx.trees[body_tree].pos, |m| ctx.trees[m].pos);
        ctx.make.at(ctor_pos);
        let super_id = ctx.make.ident(&mut ctx.trees, ctx.names._super);
        let super_call = ctx
            .make
            .apply(&mut ctx.trees, Vec::new(), super_id, Vec::new());
        let super_exec = ctx.make.exec(&mut ctx.trees, super_call);
        stats.insert(0, super_exec);
        if let TreeKind::Block {
            stats: ref mut bstats,
            ..
        } = ctx.trees[body_tree].kind
        {
            bstats.insert(0, super_exec);
        }
        ctor_call_idx = Some(0);
    }

    let mut info = ctx.envs[menv].info.clone();
    info.scope = ctx.scopes.dup(info.scope);
    let benv = ctx.envs.dup(menv, body_tree, info);

    for (i, &stat) in stats.iter().enumerate() {
        let in_prologue = ctor_call_idx.is_some_and(|idx| i < idx);
        let is_call = ctor_call_idx == Some(i);
        ctx.envs[benv].info.is_ctor_prologue = in_prologue;
        ctx.envs[benv].info.is_self_call = is_call;
        attrib_stat_inner(ctx, stat, benv, state);
        ctx.envs[benv].info.is_self_call = false;
        ctx.envs[benv].info.is_ctor_prologue = false;
    }

    ctx.trees[body_tree].ty = Some(ctx.symtab.no_type);
}

// ============================================================================
// Type Attribution (`attrib_type_inner`)
// ============================================================================

/// Attribute a type tree. When `inside_type_apply` is `true`, returns the un-erased generic
/// `ClassType` for `Ident`/`Select` so `TypeApply` can substitute actual type arguments; when
/// `false`, bare references to generic classes produce their raw type (`types::erasure`).
fn attrib_type_inner(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    inside_type_apply: bool,
) -> TypeId {
    let pos = ctx.trees[tree].pos;
    let ty = match &ctx.trees[tree].kind {
        TreeKind::TypeIdent { typetag } => ctx
            .symtab
            .primitive_type(*typetag)
            .unwrap_or(ctx.symtab.err_type),

        TreeKind::Ident { name, .. } => {
            let name = *name;
            let sym = resolve::resolve_ident(ctx, pos, env, name, KindSelector::TYP);
            if let TreeKind::Ident { sym: ref mut s, .. } = ctx.trees[tree].kind {
                *s = Some(sym);
            }
            if ctx.syms[sym].kind == Kind::Err || ctx.syms[sym].kind.is_resolution_error() {
                ctx.symtab.err_type
            } else {
                let site = resolve::encl_class_sym(ctx, env)
                    .map_or(ctx.symtab.no_type, |c| ctx.syms[c].ty);
                resolve_class_type_for_site(ctx, sym, site, inside_type_apply)
            }
        }

        TreeKind::Select { selected, name, .. } => {
            let (selected, name) = (*selected, *name);
            // Selected can be a package (`java.util`) or a type (`Map` or `Outer<T>`)
            let sel_ty = attrib_type_or_package(ctx, selected, env);
            let sym = if ctx.types[sel_ty].tag == TypeTag::Package {
                if let Some(pck) = ctx.types[sel_ty].tsym {
                    let found =
                        resolve::find_ident_in_package(ctx, env, pck, name, KindSelector::TYP);
                    if ctx.syms[found].kind == Kind::Typ {
                        found
                    } else {
                        resolve::access_base(ctx, found, pos, sel_ty, name, true, &[], &[])
                    }
                } else {
                    ctx.symtab.err_symbol
                }
            } else if ctx.types[sel_ty].tag == TypeTag::Error {
                ctx.symtab.err_symbol
            } else {
                let found = resolve::find_ident_in_type(ctx, env, sel_ty, name, KindSelector::TYP);
                if ctx.syms[found].kind == Kind::Typ {
                    found
                } else {
                    resolve::access_base(ctx, found, pos, sel_ty, name, true, &[], &[])
                }
            };

            if let TreeKind::Select { sym: ref mut s, .. } = ctx.trees[tree].kind {
                *s = Some(sym);
            }

            let sel_explicitly_param = matches!(
                ctx.trees[tree_info::skip_parens(&ctx.trees, selected)].kind,
                TreeKind::TypeApply { .. }
            );
            let sel_is_raw_generic = ctx.types[sel_ty].tag == TypeTag::Class
                && !sel_explicitly_param
                && (types::is_raw(ctx, sel_ty)
                    || ctx.types[sel_ty]
                        .tsym
                        .is_some_and(|s| !types::type_args(ctx, ctx.syms[s].ty).is_empty()));

            if ctx.syms[sym].kind != Kind::Typ {
                ctx.symtab.err_type
            } else if sel_is_raw_generic
                && !ctx.syms[sym].is_static()
                && inside_type_apply
                && !types::type_args(ctx, ctx.syms[sym].ty).is_empty()
            {
                // Preserve raw enclosing type so `validate_type_tree` reports
                // `improperly.formed.type.inner.raw.param` at `<` during `Attr` (matching javac).
                let raw_outer = types::erasure(ctx, sel_ty);
                let decl = ctx.syms[sym].ty;
                let targs = types::type_args(ctx, decl);
                ctx.types.alloc_class(raw_outer, targs, sym)
            } else if ctx.types[sel_ty].tag == TypeTag::Class
                && !ctx.syms[sym].is_static()
                && sel_explicitly_param
                && types::is_parameterized(ctx, sel_ty)
            {
                // Member type of a parameterized outer class: propagate `outer_field`
                let decl = ctx.syms[sym].ty;
                let targs = types::type_args(ctx, decl);
                let base_ty = ctx.types.alloc_class(sel_ty, targs, sym);
                maybe_raw_class_type(ctx, base_ty, inside_type_apply)
            } else {
                resolve_class_type_for_site(ctx, sym, sel_ty, inside_type_apply)
            }
        }

        TreeKind::TypeApply { clazz, arguments } => {
            let clazz = *clazz;
            let arguments = arguments.clone();
            let base = attrib_type_inner(ctx, clazz, env, true);
            if ctx.types[base].tag == TypeTag::Error {
                ctx.symtab.err_type
            } else if arguments.is_empty() {
                // Diamond `<>` — actual arguments will be inferred by `NewClass` via `find_diamond`
                base
            } else {
                let mut actual_args = Vec::with_capacity(arguments.len());
                for arg in arguments {
                    actual_args.push(attrib_type(ctx, arg, env));
                }
                let Some(tsym) = ctx.types[base].tsym else {
                    return ctx.symtab.err_type;
                };
                ctx.complete(tsym);
                let decl = ctx.syms[tsym].ty;
                let formals = types::type_args(ctx, decl);
                if formals.len() != actual_args.len() {
                    ctx.log.error(
                        pos,
                        "compiler.err.wrong.number.type.args",
                        vec![formals.len().to_string(), actual_args.len().to_string()],
                        format!(
                            "wrong number of type arguments; required {}, found {}",
                            formals.len(),
                            actual_args.len()
                        ),
                    );
                    ctx.symtab.err_type
                } else {
                    // Attach formal TypeVar reference to each Wildcard argument for capture conversion
                    for (&formal, &actual) in formals.iter().zip(actual_args.iter()) {
                        if let TypeKind::Wildcard { ref mut bound, .. } = ctx.types[actual].kind {
                            *bound = Some(formal);
                        }
                    }
                    let outer = types::enclosing_type(ctx, base);
                    let parameterized = ctx.types.alloc_class(outer, actual_args, tsym);
                    check::check_class_type(ctx, pos, parameterized)
                }
            }
        }

        TreeKind::TypeArray { elemtype } => {
            let elemtype = *elemtype;
            let elem = attrib_type(ctx, elemtype, env);
            types::make_array_type(ctx, elem)
        }

        TreeKind::Wildcard { kind, inner } => {
            let (kind, inner) = (*kind, *inner);
            let bound_ty = match (kind, inner) {
                (BoundKind::Unbound, _) => ctx.symtab.object_type,
                (_, Some(inner_tree)) => attrib_type(ctx, inner_tree, env),
                (_, None) => ctx.symtab.object_type,
            };
            ctx.types
                .alloc_wildcard(bound_ty, kind, ctx.symtab.bound_class, None)
        }

        TreeKind::TypeUnion { alternatives } => {
            let alternatives = alternatives.clone();
            let mut alts = Vec::with_capacity(alternatives.len());
            for alt in alternatives {
                let ctype = attrib_type(ctx, alt, env);
                if !types::is_erroneous(ctx, ctype) {
                    for &prev in &alts {
                        if types::is_erroneous(ctx, prev) {
                            continue;
                        }
                        let sub = types::is_subtype(ctx, ctype, prev);
                        let sup = types::is_subtype(ctx, prev, ctype);
                        if sub || sup {
                            let (a, b) = if sub { (ctype, prev) } else { (prev, ctype) };
                            let a_str = resolve::format_type_name(ctx, a);
                            let b_str = resolve::format_type_name(ctx, b);
                            ctx.log.error(
                                ctx.trees[alt].pos,
                                "compiler.err.multicatch.types.must.be.disjoint",
                                vec![a_str.clone(), b_str.clone()],
                                format!(
                                    "Alternatives in a multi-catch statement cannot be related by subclassing: Alternative {a_str} is a subclass of alternative {b_str}"
                                ),
                            );
                        }
                    }
                }
                alts.push(ctype);
            }
            let lub_ty = if alts.is_empty() {
                ctx.symtab.throwable_type
            } else {
                types::lub(ctx, &alts)
            };
            let tsym = ctx.types[lub_ty].tsym.unwrap_or(ctx.symtab.err_symbol);
            ctx.types.alloc(TypeData {
                tag: TypeTag::Class,
                tsym: Some(tsym),
                metadata: TypeMetadata::default(),
                kind: TypeKind::Class(ClassTypeData {
                    outer_field: ctx.symtab.no_type,
                    typarams_field: Vec::new(),
                    allparams_field: None,
                    supertype_field: None,
                    interfaces_field: None,
                    all_interfaces_field: None,
                    is_erased: false,
                    is_intersection: false,
                    is_union: true,
                    alternatives: alts,
                }),
            })
        }

        TreeKind::TypeIntersection { bounds } => {
            let bounds = bounds.clone();
            let mut btypes = Vec::with_capacity(bounds.len());
            let mut seen_syms = Vec::new();
            for (i, b) in bounds.iter().copied().enumerate() {
                let bty = attrib_type(ctx, b, env);
                if ctx.types[bty].tag != TypeTag::Error
                    && let Some(bsym) = ctx.types[bty].tsym
                {
                    ctx.complete(bsym);
                    if i > 0 && !ctx.syms[bsym].is_interface() {
                        ctx.log.error(
                            ctx.trees[b].pos,
                            "compiler.err.intf.expected.here",
                            Vec::new(),
                            "interface expected here".to_owned(),
                        );
                    } else if seen_syms.contains(&bsym) {
                        ctx.log.error(
                            ctx.trees[b].pos,
                            "compiler.err.repeated.interface",
                            Vec::new(),
                            "repeated interface".to_owned(),
                        );
                    } else {
                        seen_syms.push(bsym);
                    }
                }
                btypes.push(bty);
            }
            let inter = types::make_intersection_type(ctx, btypes);
            if !ctx.envs[env].info.is_speculative {
                check_intersection_conflicts(ctx, pos, inter);
            }
            inter
        }

        TreeKind::AnnotatedType {
            underlying_type, ..
        } => {
            let underlying_type = *underlying_type;
            attrib_type_inner(ctx, underlying_type, env, inside_type_apply)
        }

        TreeKind::Erroneous { .. } => ctx.symtab.err_type,

        _ => ctx.symtab.err_type,
    };

    ctx.trees[tree].ty = Some(ty);
    ty
}

/// Check an explicit intersection type (`(X & Y)`) for conflicting unrelated default methods
/// (JLS §4.9 / OpenJDK `Check.checkIntersection`).
fn check_intersection_conflicts(ctx: &mut CompilerContext<'_>, pos: Pos, inter: TypeId) {
    if !types::is_intersection(ctx, inter) {
        return;
    }
    let members = types::members_closure_symbols(ctx, inter, false);
    let mut defaults: Vec<(SymId, TypeId)> = Vec::new();
    for sym in members {
        if ctx.syms[sym].kind != Kind::Mth {
            continue;
        }
        let sf = types::flags_complete(ctx, sym);
        if (sf & flags::DEFAULT) == 0 || (sf & (flags::PRIVATE | flags::STATIC)) != 0 {
            continue;
        }
        let mt = types::member_type(ctx, inter, sym);
        defaults.push((sym, mt));
    }
    for i in 0..defaults.len() {
        let (m1, mt1) = defaults[i];
        let Some(o1) = ctx.syms[m1].owner else {
            continue;
        };
        for &(m2, mt2) in &defaults[i + 1..] {
            if ctx.syms[m1].name != ctx.syms[m2].name {
                continue;
            }
            let Some(o2) = ctx.syms[m2].owner else {
                continue;
            };
            if o1 == o2 || types::is_subclass(ctx, o1, o2) || types::is_subclass(ctx, o2, o1) {
                continue;
            }
            if types::override_equivalent(ctx, mt1, mt2) {
                let o1_s = resolve::format_qualified_sym_name(ctx, o1);
                let o2_s = resolve::format_qualified_sym_name(ctx, o2);
                let mname = ctx.names.as_str(ctx.syms[m1].name).to_owned();
                ctx.log.error(
                    pos,
                    "compiler.err.types.incompatible",
                    vec![o1_s.clone(), o2_s.clone()],
                    format!(
                        "types {o1_s} and {o2_s} are incompatible; unrelated defaults for {mname}"
                    ),
                );
                return;
            }
        }
    }
}

/// Convert a generic class declaration type `C<T>` to raw `C` when referenced without `<...>`.
/// Compute the class type of `sym` as seen from `site` (`Attr.checkIdInternal` case `TYP`),
/// erasing bare generic references and normalizing inner-class enclosing types via `as_enclosing_super`.
fn resolve_class_type_for_site(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    site: TypeId,
    inside_type_apply: bool,
) -> TypeId {
    ctx.complete(sym);
    let mut owntype = ctx.syms[sym].ty;
    if ctx.types[owntype].tag != TypeTag::Class {
        return owntype;
    }
    let own_outer = types::enclosing_type(ctx, owntype);
    if !inside_type_apply && !types::type_args(ctx, owntype).is_empty() {
        owntype = types::erasure(ctx, owntype);
    } else if ctx.types[own_outer].tag == TypeTag::Class && site != own_outer {
        let mut norm_outer = if ctx.types[site].tag == TypeTag::Class {
            ctx.types[own_outer]
                .tsym
                .and_then(|osym| types::as_enclosing_super(ctx, site, osym))
        } else {
            None
        };
        if norm_outer.is_none() {
            norm_outer = Some(types::erasure(ctx, own_outer));
        }
        if let Some(no) = norm_outer
            && no != own_outer
        {
            let targs = types::type_args(ctx, owntype);
            owntype = ctx.types.alloc_class(no, targs, sym);
        }
    }
    owntype
}

fn maybe_raw_class_type(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    inside_type_apply: bool,
) -> TypeId {
    if inside_type_apply || ctx.types[ty].tag != TypeTag::Class {
        return ty;
    }
    if let Some(tsym) = ctx.types[ty].tsym {
        ctx.complete(tsym);
        let decl = ctx.syms[tsym].ty;
        if !types::type_args(ctx, decl).is_empty() && ty == decl {
            return types::erasure(ctx, decl);
        }
    }
    ty
}

/// Attribute a qualifier in a type `Select` (`a.b.C`), allowing intermediate package names.
fn attrib_type_or_package(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> TypeId {
    let pos = ctx.trees[tree].pos;
    let ty = match &ctx.trees[tree].kind {
        TreeKind::Ident { name, .. } => {
            let name = *name;
            let sym = resolve::resolve_ident(ctx, pos, env, name, KindSelector::TYP_PCK);
            if let TreeKind::Ident { sym: ref mut s, .. } = ctx.trees[tree].kind {
                *s = Some(sym);
            }
            if ctx.syms[sym].kind == Kind::Pck {
                ctx.syms[sym].ty
            } else if ctx.syms[sym].kind == Kind::Typ {
                let site = resolve::encl_class_sym(ctx, env)
                    .map_or(ctx.symtab.no_type, |c| ctx.syms[c].ty);
                resolve_class_type_for_site(ctx, sym, site, false)
            } else {
                ctx.symtab.err_type
            }
        }
        TreeKind::Select { selected, name, .. } => {
            let (selected, name) = (*selected, *name);
            let sel_ty = attrib_type_or_package(ctx, selected, env);
            let sym = if ctx.types[sel_ty].tag == TypeTag::Package {
                if let Some(pck) = ctx.types[sel_ty].tsym {
                    let found =
                        resolve::find_ident_in_package(ctx, env, pck, name, KindSelector::TYP_PCK);
                    if matches!(ctx.syms[found].kind, Kind::Pck | Kind::Typ) {
                        found
                    } else {
                        resolve::access_base(ctx, found, pos, sel_ty, name, true, &[], &[])
                    }
                } else {
                    ctx.symtab.err_symbol
                }
            } else if ctx.types[sel_ty].tag == TypeTag::Error {
                ctx.symtab.err_symbol
            } else {
                let found = resolve::find_ident_in_type(ctx, env, sel_ty, name, KindSelector::TYP);
                if ctx.syms[found].kind == Kind::Typ {
                    found
                } else {
                    resolve::access_base(ctx, found, pos, sel_ty, name, true, &[], &[])
                }
            };
            if let TreeKind::Select { sym: ref mut s, .. } = ctx.trees[tree].kind {
                *s = Some(sym);
            }
            if ctx.syms[sym].kind == Kind::Pck {
                ctx.syms[sym].ty
            } else if ctx.syms[sym].kind == Kind::Typ {
                resolve_class_type_for_site(ctx, sym, sel_ty, false)
            } else {
                ctx.symtab.err_type
            }
        }
        _ => attrib_type_inner(ctx, tree, env, false),
    };
    ctx.trees[tree].ty = Some(ty);
    ty
}

// ============================================================================
// Statement Attribution (`attrib_stat_inner`, `attrib_stats`)
// ============================================================================

fn attrib_stats(
    ctx: &mut CompilerContext<'_>,
    stats: &[TreeId],
    env: EnvId,
    state: &mut AttrState,
) {
    for &stat in stats {
        attrib_stat_inner(ctx, stat, env, state);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "complete 1:1 javac Attr.java statement visitor"
)]
fn attrib_stat_inner(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;
    match &ctx.trees[tree].kind {
        TreeKind::Skip => {}

        TreeKind::Block { stats, .. } => {
            let stats = stats.clone();
            let mut info = ctx.envs[env].info.clone();
            info.scope = ctx.scopes.dup(info.scope);
            let benv = ctx.envs.dup(env, tree, info);
            attrib_stats(ctx, &stats, benv, state);
        }

        TreeKind::VarDecl {
            mods,
            name,
            vartype,
            init,
            sym,
            ..
        } => {
            let (mods, name, vartype, init, sym) = (*mods, *name, *vartype, *init, *sym);
            attrib_local_var_decl(ctx, tree, env, mods, name, vartype, init, sym, state);
        }

        TreeKind::ClassDecl { .. } => {
            // Local class declaration: Enter -> fixup outer type -> complete -> attribClass
            if let Some(ty) = enter::class_enter(ctx, tree, Some(env))
                && let Some(csym) = ctx.types[ty].tsym
            {
                if let Some(&local_cenv) = ctx.type_envs.get(&csym) {
                    ctx.envs[local_cenv].info.is_ctor_prologue = false;
                    ctx.envs[local_cenv].info.is_self_call = false;
                }
                fixup_local_or_anon_outer_type(ctx, csym, env);
                ctx.complete(csym);
                attrib_class(ctx, pos, csym);
                if ctx.envs[env].info.is_speculative {
                    let flat = types::flat_name(ctx, csym);
                    ctx.compiled.remove(&flat);
                    if let Some(owner) = ctx.syms[csym].owner {
                        let encl = check::encl_class(ctx, owner).unwrap_or(owner);
                        let key = (encl, ctx.syms[csym].name);
                        if let Some(cnt) = ctx.local_class_counts.get_mut(&key)
                            && *cnt > 1
                        {
                            *cnt -= 1;
                        }
                    }
                }
            }
        }

        TreeKind::If { .. } => {
            attrib_if(ctx, tree, env, state);
        }

        TreeKind::WhileLoop { cond, body } => {
            let (cond, body) = (*cond, *body);
            let bool_t = ctx.symtab.boolean_type;
            let cond_ty = attrib_expr_inner(ctx, cond, env, bool_t, state);
            check_assignable(ctx, ctx.trees[cond].pos, cond_ty, bool_t, env);
            let cond_bindings = std::mem::take(&mut state.last_bindings);

            state.push_loop(tree, None);
            let body_env = enter_bindings_env(ctx, env, body, &cond_bindings.bindings_when_true);
            attrib_stat_inner(ctx, body, body_env, state);
            state.pop_target();

            if !contains_unlabeled_break(ctx, body) {
                enter_bindings_into_current_scope(ctx, env, &cond_bindings.bindings_when_false);
            }
        }

        TreeKind::DoWhileLoop { body, cond } => {
            let (body, cond) = (*body, *cond);
            state.push_loop(tree, None);
            let body_env = enter_bindings_env(ctx, env, body, &[]);
            attrib_stat_inner(ctx, body, body_env, state);
            state.pop_target();

            let bool_t = ctx.symtab.boolean_type;
            let cond_ty = attrib_expr_inner(ctx, cond, env, bool_t, state);
            check_assignable(ctx, ctx.trees[cond].pos, cond_ty, bool_t, env);
            let cond_bindings = std::mem::take(&mut state.last_bindings);
            if !contains_unlabeled_break(ctx, body) {
                enter_bindings_into_current_scope(ctx, env, &cond_bindings.bindings_when_false);
            }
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
            let mut info = ctx.envs[env].info.clone();
            info.scope = ctx.scopes.dup(info.scope);
            let fenv = ctx.envs.dup(env, tree, info);

            attrib_stats(ctx, &init, fenv, state);

            let cond_bindings = if let Some(c) = cond {
                let bool_t = ctx.symtab.boolean_type;
                let cty = attrib_expr_inner(ctx, c, fenv, bool_t, state);
                check_assignable(ctx, ctx.trees[c].pos, cty, bool_t, fenv);
                std::mem::take(&mut state.last_bindings)
            } else {
                MatchBindings::empty()
            };

            let body_env = enter_bindings_env(ctx, fenv, body, &cond_bindings.bindings_when_true);
            state.push_loop(tree, None);
            attrib_stats(ctx, &step, body_env, state);
            attrib_stat_inner(ctx, body, body_env, state);
            state.pop_target();

            if !contains_unlabeled_break(ctx, body) {
                enter_bindings_into_current_scope(ctx, env, &cond_bindings.bindings_when_false);
            }
        }

        TreeKind::EnhancedForLoop { var, expr, body } => {
            let (var, expr, body) = (*var, *expr, *body);
            let expr_ty = attrib_expr_inner(ctx, expr, env, ctx.symtab.no_type, state);
            let elem_ty = enhanced_for_elem_type(ctx, ctx.trees[expr].pos, expr_ty);

            let mut info = ctx.envs[env].info.clone();
            info.scope = ctx.scopes.dup(info.scope);
            let fenv = ctx.envs.dup(env, tree, info);

            // Attribute loop variable (supports `var x : expr`)
            if let TreeKind::VarDecl {
                mods,
                name,
                vartype,
                sym,
                ..
            } = ctx.trees[var].kind
            {
                let vty = if let Some(vt) = vartype {
                    let explicit_ty = attrib_type(ctx, vt, fenv);
                    check_body_type_tree(ctx, vt, fenv);
                    check_assignable(ctx, ctx.trees[expr].pos, elem_ty, explicit_ty, fenv);
                    explicit_ty
                } else {
                    // `var` in enhanced-for: upward projection of element type
                    let caps = types::captures(ctx, elem_ty);
                    if caps.is_empty() {
                        elem_ty
                    } else {
                        types::upward_projection(ctx, elem_ty, &caps)
                    }
                };
                enter_local_var_sym(ctx, var, fenv, mods, name, vty, sym, None);
            }

            state.push_loop(tree, None);
            attrib_stat_inner(ctx, body, fenv, state);
            state.pop_target();
        }

        TreeKind::LabeledStatement { label, body } => {
            let (label, body) = (*label, *body);
            // JLS §14.7 / `Attr.visitLabelled`: reject duplicate label in an enclosing statement.
            if state.targets.iter().any(|t| t.label == Some(label)) {
                let lname = ctx.names.as_str(label).to_owned();
                ctx.log.error(
                    pos,
                    "compiler.err.label.already.in.use",
                    vec![lname.clone()],
                    format!("label {lname} already in use"),
                );
            }
            let body_is_loop = matches!(
                ctx.trees[body].kind,
                TreeKind::WhileLoop { .. }
                    | TreeKind::DoWhileLoop { .. }
                    | TreeKind::ForLoop { .. }
                    | TreeKind::EnhancedForLoop { .. }
            );
            let body_is_switch = matches!(ctx.trees[body].kind, TreeKind::Switch { .. });

            // Push target with label attached to the inner loop/switch (or labeled statement itself)
            if body_is_loop {
                state.push_loop(body, Some(label));
            } else if body_is_switch {
                state.push_switch(body, Some(label));
            } else {
                state.push_label(tree, label);
            }
            // JLS §6.3.2.7: pattern bindings introduced in a labeled statement `L: S` are
            // only in scope after `L: S` if `S` contains no `break L;` targeting `L`.
            let body_env = if contains_break_to_label(ctx, body, label) {
                let mut info = ctx.envs[env].info.clone();
                info.scope = ctx.scopes.dup(info.scope);
                ctx.envs.dup(env, body, info)
            } else {
                env
            };
            attrib_stat_inner(ctx, body, body_env, state);
            state.pop_target();
        }

        TreeKind::Switch {
            selector, cases, ..
        } => {
            let selector = *selector;
            let cases = cases.clone();
            let sel_ty = attrib_expr_inner(ctx, selector, env, ctx.symtab.no_type, state);
            state.push_switch(tree, None);
            let (pattern_switch, has_total) = attrib_switch_cases(ctx, &cases, sel_ty, env, state);
            state.pop_target();
            if let TreeKind::Switch {
                pattern_switch: ref mut ps,
                has_total_pattern: ref mut ht,
                ..
            } = ctx.trees[tree].kind
            {
                *ps = pattern_switch;
                *ht = has_total;
            }
        }

        TreeKind::Synchronized { lock, body } => {
            let (lock, body) = (*lock, *body);
            let lock_ty = attrib_expr_inner(ctx, lock, env, ctx.symtab.object_type, state);
            if !types::is_reference(ctx, lock_ty) && ctx.types[lock_ty].tag != TypeTag::Error {
                ctx.log.error(
                    ctx.trees[lock].pos,
                    "compiler.err.prob.found.req",
                    vec!["reference".to_owned()],
                    "synchronized expression must have reference type".to_owned(),
                );
            }
            attrib_stat_inner(ctx, body, env, state);
        }

        TreeKind::Try {
            resources,
            body,
            catchers,
            finalizer,
            ..
        } => {
            let resources = resources.clone();
            let body = *body;
            let catchers = catchers.clone();
            let finalizer = *finalizer;
            let mut info = ctx.envs[env].info.clone();
            info.scope = ctx.scopes.dup(info.scope);
            let tenv = ctx.envs.dup(env, tree, info);

            let auto_closeable = ctx.symtab.auto_closeable_type;
            for res in resources {
                if matches!(ctx.trees[res].kind, TreeKind::VarDecl { .. }) {
                    attrib_stat_inner(ctx, res, tenv, state);
                    if let Some(rty) = ctx.trees[res].ty {
                        check_assignable(ctx, ctx.trees[res].pos, rty, auto_closeable, tenv);
                    }
                } else {
                    let rty = attrib_expr_inner(ctx, res, tenv, auto_closeable, state);
                    check_assignable(ctx, ctx.trees[res].pos, rty, auto_closeable, tenv);
                }
            }

            attrib_stat_inner(ctx, body, tenv, state);

            let throwable = ctx.symtab.throwable_type;
            for catcher in catchers {
                if let TreeKind::Catch { param, body: cbody } = ctx.trees[catcher].kind {
                    let mut cinfo = ctx.envs[env].info.clone();
                    cinfo.scope = ctx.scopes.dup(cinfo.scope);
                    let cenv = ctx.envs.dup(env, catcher, cinfo);

                    attrib_stat_inner(ctx, param, cenv, state);
                    if let Some(pty) = ctx.trees[param].ty {
                        let check_catch_ty =
                            |ctx: &mut CompilerContext<'_>, ty: TypeId, pos: Pos| {
                                if ctx.types[ty].tag == TypeTag::TypeVar {
                                    let found_s = check::type_display_name(ctx, ty);
                                    ctx.log.error(
                                        pos,
                                        "compiler.err.type.found.req",
                                        vec![found_s.clone(), "kindname.class".to_owned()],
                                        format!(
                                            "unexpected type: required class, found type parameter {found_s}"
                                        ),
                                    );
                                } else {
                                    check_assignable(ctx, pos, ty, throwable, cenv);
                                }
                            };
                        if types::is_union(ctx, pty) {
                            if let TypeKind::Class(c) = &ctx.types[pty].kind {
                                let alts = c.alternatives.clone();
                                for alt in alts {
                                    check_catch_ty(ctx, alt, ctx.trees[param].pos);
                                }
                            }
                        } else {
                            check_catch_ty(ctx, pty, ctx.trees[param].pos);
                        }
                    }
                    attrib_stat_inner(ctx, cbody, cenv, state);
                }
            }

            if let Some(fin) = finalizer {
                attrib_stat_inner(ctx, fin, env, state);
            }
        }

        TreeKind::Return { expr } => {
            let expr = *expr;
            let expected = state
                .lambda_returns
                .last()
                .map(|f| f.expected_ret)
                .or(ctx.envs[env].info.return_result)
                .unwrap_or(ctx.symtab.void_type);

            if let Some(val_tree) = expr {
                let pt = if ctx.types[expected].tag == TypeTag::Void {
                    ctx.symtab.no_type
                } else {
                    expected
                };
                let val_ty = attrib_expr_inner(ctx, val_tree, env, pt, state);
                if let Some(frame) = state.lambda_returns.last_mut() {
                    frame.returned_types.push(val_ty);
                }
                if ctx.types[expected].tag == TypeTag::Void {
                    ctx.log.error(
                        pos,
                        "compiler.err.cant.ret.val.from.meth.decl.void",
                        Vec::new(),
                        "incompatible types: unexpected return value".to_owned(),
                    );
                } else if ctx.types[expected].tag != TypeTag::None {
                    let checked = if !state.lambda_returns.is_empty() {
                        check_lambda_return_assignable(
                            ctx,
                            ctx.trees[val_tree].pos,
                            val_ty,
                            expected,
                            env,
                        )
                    } else {
                        check_assignable(ctx, ctx.trees[val_tree].pos, val_ty, expected, env)
                    };
                    if !state.lambda_returns.is_empty() {
                        if ctx.types[checked].tag == TypeTag::Error
                            && ctx.types[val_ty].tag != TypeTag::Error
                        {
                            if let Some(frame) = state.lambda_returns.last_mut()
                                && let Some(last) = frame.returned_types.last_mut()
                            {
                                *last = ctx.symtab.err_type;
                            }
                        } else if let Some(narrowed) =
                            narrow_const_for_target(ctx, checked, expected)
                        {
                            ctx.trees[val_tree].ty = Some(narrowed);
                            if let Some(frame) = state.lambda_returns.last_mut()
                                && let Some(last) = frame.returned_types.last_mut()
                            {
                                *last = narrowed;
                            }
                        }
                    }
                }
            } else if ctx.types[expected].tag != TypeTag::Void
                && ctx.types[expected].tag != TypeTag::None
                && ctx.types[expected].tag != TypeTag::Error
            {
                ctx.log.error(
                    pos,
                    "compiler.err.missing.ret.val",
                    Vec::new(),
                    "incompatible types: missing return value".to_owned(),
                );
            }
        }

        TreeKind::Yield { value, .. } => {
            let value = *value;
            let (target_tree, pt) = match state.switch_exprs.last() {
                Some(f) => (Some(f.tree), f.pt.unwrap_or(ctx.symtab.no_type)),
                None => (None, ctx.symtab.no_type),
            };
            let val_ty = attrib_expr_inner(ctx, value, env, pt, state);
            if let Some(frame) = state.switch_exprs.last_mut() {
                frame.yielded_types.push(val_ty);
                if let Some(expected) = frame.pt {
                    let inv_strict = frame.invocation_strict;
                    if let Some(strict) = inv_strict {
                        check_invocation_convertible(
                            ctx,
                            ctx.trees[value].pos,
                            val_ty,
                            expected,
                            strict,
                        );
                    } else if !state.lambda_returns.is_empty() {
                        check_lambda_nested_return_assignable(
                            ctx,
                            ctx.trees[value].pos,
                            val_ty,
                            expected,
                            "compiler.misc.incompatible.type.in.switch.expression",
                            env,
                        );
                    } else {
                        check_assignable(ctx, ctx.trees[value].pos, val_ty, expected, env);
                    }
                }
            } else {
                ctx.log.error(
                    pos,
                    "compiler.err.yield.outside.switch.expression",
                    Vec::new(),
                    "yield outside of switch expression".to_owned(),
                );
            }
            if let TreeKind::Yield { ref mut target, .. } = ctx.trees[tree].kind {
                *target = target_tree;
            }
        }

        TreeKind::Break { label, .. } => {
            let label = *label;
            let found = state.find_break_target(label);
            if found.is_none() {
                ctx.log.error(
                    pos,
                    "compiler.err.break.outside.switch.loop",
                    Vec::new(),
                    "break outside switch or loop".to_owned(),
                );
            }
            if let TreeKind::Break { ref mut target, .. } = ctx.trees[tree].kind {
                *target = found;
            }
        }

        TreeKind::Continue { label, .. } => {
            let label = *label;
            let found = state.find_continue_target(label);
            if found.is_none() {
                ctx.log.error(
                    pos,
                    "compiler.err.cont.outside.loop",
                    Vec::new(),
                    "continue outside of loop".to_owned(),
                );
            }
            if let TreeKind::Continue { ref mut target, .. } = ctx.trees[tree].kind {
                *target = found;
            }
        }

        TreeKind::Throw { expr } => {
            let expr = *expr;
            // JLS §14.18: `throw` is neither an assignment nor an invocation context, so `expr`
            // is attributed as a standalone expression (`pt = no_type`) before checking `Throwable`.
            let throwable = ctx.symtab.throwable_type;
            let ty = attrib_expr_inner(ctx, expr, env, ctx.symtab.no_type, state);
            check_assignable(ctx, ctx.trees[expr].pos, ty, throwable, env);
        }

        TreeKind::Assert { cond, detail } => {
            let (cond, detail) = (*cond, *detail);
            let bool_t = ctx.symtab.boolean_type;
            let cty = attrib_expr_inner(ctx, cond, env, bool_t, state);
            check_assignable(ctx, ctx.trees[cond].pos, cty, bool_t, env);
            if let Some(d) = detail {
                let dty = attrib_expr_inner(ctx, d, env, ctx.symtab.no_type, state);
                if ctx.types[dty].tag == TypeTag::Void {
                    ctx.log.error(
                        ctx.trees[d].pos,
                        "compiler.err.void.not.allowed.here",
                        Vec::new(),
                        "'void' type not allowed here".to_owned(),
                    );
                }
            }
        }

        TreeKind::Exec { expr } => {
            let expr = *expr;
            attrib_expr_inner(ctx, expr, env, ctx.symtab.no_type, state);
        }

        _ => {
            attrib_expr_inner(ctx, tree, env, ctx.symtab.no_type, state);
        }
    }

    let no_ty = ctx.symtab.no_type;
    if ctx.trees[tree].ty.is_none() {
        ctx.trees[tree].ty = Some(no_ty);
    }
    no_ty
}

#[expect(
    clippy::too_many_arguments,
    reason = "local variable declaration attribution"
)]
fn attrib_local_var_decl(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    mods: TreeId,
    name: NameId,
    vartype: Option<TreeId>,
    init: Option<TreeId>,
    existing_sym: Option<SymId>,
    state: &mut AttrState,
) {
    let pos = ctx.trees[tree].pos;
    let vflags = tree_info::flags(&ctx.trees, mods);

    if let Some(vt) = vartype {
        let explicit_ty = attrib_type(ctx, vt, env);
        let vsym = enter_local_var_sym(ctx, tree, env, mods, name, explicit_ty, existing_sym, None);
        let mut init_info = ctx.envs[env].info.clone();
        init_info.encl_var = Some(vsym);
        let init_env = ctx.envs.dup(env, tree, init_info);
        check_body_type_tree(ctx, vt, init_env);
        if let Some(init_tree) = init {
            let init_ty = attrib_expr_inner(ctx, init_tree, init_env, explicit_ty, state);
            let checked = check_assignable(
                ctx,
                ctx.trees[init_tree].pos,
                init_ty,
                explicit_ty,
                init_env,
            );
            if (vflags & flags::FINAL) != 0 && is_constant_type(ctx, explicit_ty) {
                let coerced = const_fold::coerce(ctx, checked, explicit_ty);
                if let Some(cv) = ctx.types[coerced].metadata.const_value.clone()
                    && let SymKind::Var(ref mut vd) = ctx.syms[vsym].detail
                {
                    vd.const_value = Some(cv);
                }
            }
        }
    } else if let Some(init_tree) = init {
        // Local variable type inference (`var x = init;`, JLS §14.4.1):
        // Enter `vsym` with `no_type` before attributing `init` so self-references (`var x = x;`)
        // resolve to `vsym` and diagnose `cant.infer.local.var.type` instead of an enclosing field.
        let vsym = enter_local_var_sym(
            ctx,
            tree,
            env,
            mods,
            name,
            ctx.symtab.no_type,
            existing_sym,
            None,
        );
        let mut init_info = ctx.envs[env].info.clone();
        init_info.encl_var = Some(vsym);
        let init_env = ctx.envs.dup(env, tree, init_info);
        let init_ty = attrib_expr_inner(ctx, init_tree, init_env, ctx.symtab.no_type, state);
        let inferred = if ctx.syms[vsym].ty == ctx.symtab.err_type {
            // Self-reference already diagnosed during initializer attribution.
            ctx.symtab.err_type
        } else if matches!(
            ctx.types[init_ty].tag,
            TypeTag::Bot | TypeTag::Void | TypeTag::None
        ) {
            ctx.log.error(
                pos,
                "compiler.err.cant.infer.local.var.type",
                vec![ctx.names.as_str(name).to_owned()],
                format!(
                    "cannot infer type for local variable {}",
                    ctx.names.as_str(name)
                ),
            );
            ctx.symtab.err_type
        } else {
            // Upward projection to eliminate non-denotable captured wildcards (JLS §4.10.5)
            let caps = types::captures(ctx, init_ty);
            let projected = if caps.is_empty() {
                init_ty
            } else {
                types::upward_projection(ctx, init_ty, &caps)
            };
            // Strip constant value from the variable's declared type (keep `ConstValue` on `VarSymData` if final)
            strip_const(ctx, projected)
        };
        ctx.syms[vsym].ty = inferred;
        ctx.trees[tree].ty = Some(inferred);
        if (vflags & flags::FINAL) != 0 && is_constant_type(ctx, inferred) {
            let coerced = const_fold::coerce(ctx, init_ty, inferred);
            if let Some(cv) = ctx.types[coerced].metadata.const_value.clone()
                && let SymKind::Var(ref mut vd) = ctx.syms[vsym].detail
            {
                vd.const_value = Some(cv);
            }
        }
    } else {
        ctx.log.error(
            pos,
            "compiler.err.cant.infer.local.var.type",
            vec![ctx.names.as_str(name).to_owned()],
            "cannot use 'var' on variable without initializer".to_owned(),
        );
        enter_local_var_sym(
            ctx,
            tree,
            env,
            mods,
            name,
            ctx.symtab.err_type,
            existing_sym,
            None,
        );
    }
}

fn local_var_owner(ctx: &CompilerContext<'_>, env: EnvId) -> SymId {
    let scope_owner = ctx.scopes[ctx.envs[env].info.scope].owner;
    if ctx.syms[scope_owner].kind == Kind::Mth {
        return scope_owner;
    }
    ctx.envs[env]
        .encl_method
        .and_then(|m| tree_info::symbol_for(&ctx.trees, m))
        .or_else(|| resolve::encl_class_sym(ctx, env))
        .unwrap_or(ctx.symtab.no_symbol)
}

#[expect(
    clippy::too_many_arguments,
    reason = "creates and enters local VarSymbol"
)]
fn enter_local_var_sym(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    mods: TreeId,
    name: NameId,
    vty: TypeId,
    existing_sym: Option<SymId>,
    const_val: Option<ConstValue>,
) -> SymId {
    let pos = ctx.trees[tree].pos;
    let has_init = matches!(
        ctx.trees[tree].kind,
        TreeKind::VarDecl { init: Some(_), .. }
    );
    let vflags = tree_info::flags(&ctx.trees, mods) | if has_init { flags::HASINIT } else { 0 };
    let vsym = if let Some(s) = existing_sym {
        ctx.syms[s].ty = vty;
        if has_init {
            ctx.syms[s].flags |= flags::HASINIT;
        }
        if let SymKind::Var(ref mut vd) = ctx.syms[s].detail {
            vd.const_value = const_val;
        }
        s
    } else {
        let owner = local_var_owner(ctx, env);
        ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: vflags,
            name,
            owner: Some(owner),
            ty: vty,
            erasure_field: None,
            completer: Completer::None,
            metadata: SymbolMetadata::default(),
            detail: SymKind::Var(VarSymData {
                pos,
                const_value: const_val,
                ..Default::default()
            }),
        })
    };

    if let TreeKind::VarDecl { ref mut sym, .. } = ctx.trees[tree].kind {
        *sym = Some(vsym);
    }
    ctx.trees[tree].ty = Some(vty);

    if !ctx.envs[env].info.is_speculative
        && let TreeKind::Modifiers {
            ref annotations, ..
        } = ctx.trees[mods].kind
        && !annotations.is_empty()
    {
        let anns = annotations.clone();
        annotate::enter_annotations(ctx, &anns, env, vsym);
    }

    if name != ctx.names.empty && name != ctx.names.underscore {
        let scope = ctx.envs[env].info.scope;
        // JLS §6.4: check uniqueness across enclosing block/method/lambda scopes
        // (stops automatically at enclosing class boundary whose scope has `parent: None`).
        let mut duplicate = false;
        for other in ctx.scopes.get_symbols_by_name(scope, name) {
            if other != vsym
                && ctx.syms[other].kind == Kind::Var
                && (ctx.syms[other].flags & flags::CLASH) == 0
            {
                duplicate = true;
                break;
            }
        }
        if duplicate {
            let nstr = ctx.names.as_str(name).to_owned();
            let owner = ctx.syms[vsym].owner.unwrap_or(ctx.symtab.no_symbol);
            let owner_kind = resolve::kind_name_key(ctx, owner).to_owned();
            let owner_sig = if ctx.syms[owner].kind == Kind::Mth
                && (ctx.syms[owner].flags & flags::BLOCK) == 0
            {
                resolve::format_method_sig(ctx, owner)
            } else {
                resolve::format_qualified_sym_name(ctx, owner)
            };
            ctx.log.error(
                pos,
                "compiler.err.already.defined",
                vec![
                    "kindname.variable".to_owned(),
                    nstr.clone(),
                    owner_kind,
                    owner_sig,
                ],
                format!("variable {nstr} is already defined"),
            );
            ctx.syms[vsym].flags |= flags::CLASH;
        } else {
            ctx.scopes.enter(scope, name, vsym);
        }
    }
    vsym
}

fn enhanced_for_elem_type(ctx: &mut CompilerContext<'_>, pos: Pos, expr_ty: TypeId) -> TypeId {
    if ctx.types[expr_ty].tag == TypeTag::Error {
        return ctx.symtab.err_type;
    }
    if let Some(elem) = types::elemtype(ctx, expr_ty) {
        return elem;
    }
    let iter_sym = ctx.types[ctx.symtab.iterable_type].tsym;
    if let Some(isym) = iter_sym
        && let Some(as_iter) = types::as_super(ctx, expr_ty, isym)
    {
        let args = types::type_args(ctx, as_iter);
        if let Some(&arg0) = args.first() {
            return types::wild_upper_bound(ctx, arg0);
        }
        return ctx.symtab.object_type;
    }
    ctx.log.error(
        pos,
        "compiler.err.foreach.not.applicable.to.type",
        Vec::new(),
        "for-each not applicable to expression type".to_owned(),
    );
    ctx.symtab.err_type
}

fn attrib_switch_cases(
    ctx: &mut CompilerContext<'_>,
    cases: &[TreeId],
    sel_ty: TypeId,
    env: EnvId,
    state: &mut AttrState,
) -> (bool, bool) {
    let mut pattern_switch = false;
    let mut has_total = false;
    let sel_is_enum = ctx.types[sel_ty]
        .tsym
        .is_some_and(|s| ctx.syms[s].is_enum());

    // Switch statement shares a block scope across `case:` statement groups, whereas arrow rules
    // get isolated child scopes.
    let mut switch_info = ctx.envs[env].info.clone();
    switch_info.scope = ctx.scopes.dup(switch_info.scope);
    let switch_env = ctx.envs.dup(env, env_tree(ctx, env), switch_info);

    for &case_id in cases {
        let (case_kind, labels, guard, stats) = match ctx.trees[case_id].kind.clone() {
            TreeKind::Case {
                case_kind,
                labels,
                guard,
                stats,
                ..
            } => (case_kind, labels, guard, stats),
            _ => continue,
        };

        let mut case_bindings: Option<MatchBindings> = None;

        for label_id in labels {
            match ctx.trees[label_id].kind.clone() {
                TreeKind::DefaultCaseLabel => {
                    ctx.trees[label_id].ty = Some(ctx.symtab.no_type);
                }
                TreeKind::ConstantCaseLabel { expr } => {
                    // Enum constant shorthand in switch labels (`case RED:` without `Color.RED`)
                    let lbl_ty = if sel_is_enum
                        && let TreeKind::Ident { name, .. } = ctx.trees[expr].kind
                        && let Some(enum_sym) = ctx.types[sel_ty].tsym
                    {
                        let f = resolve::find_field(ctx, env, sel_ty, name, enum_sym);
                        if ctx.syms[f].kind == Kind::Var {
                            if let TreeKind::Ident { ref mut sym, .. } = ctx.trees[expr].kind {
                                *sym = Some(f);
                            }
                            let t = ctx.syms[f].ty;
                            ctx.trees[expr].ty = Some(t);
                            t
                        } else {
                            attrib_expr_inner(ctx, expr, env, sel_ty, state)
                        }
                    } else {
                        attrib_expr_inner(ctx, expr, env, sel_ty, state)
                    };
                    if ctx.types[lbl_ty].tag == TypeTag::Bot {
                        pattern_switch = true;
                        case_bindings = Some(MatchBindingsComputer::switch_case(
                            ctx,
                            ctx.trees[label_id].pos,
                            case_bindings,
                            MatchBindings::null_case(),
                        ));
                    } else if ctx.types[sel_ty].tag != TypeTag::Error
                        && ctx.types[lbl_ty].tag != TypeTag::Error
                    {
                        check_assignable(ctx, ctx.trees[expr].pos, lbl_ty, sel_ty, env);
                    }
                    ctx.trees[label_id].ty = Some(lbl_ty);
                }
                TreeKind::PatternCaseLabel { pat } => {
                    pattern_switch = true;
                    let (pat_ty, pb) = attrib_pattern(ctx, pat, sel_ty, env);
                    if guard.is_none() && types::is_subtype(ctx, sel_ty, pat_ty) {
                        has_total = true;
                    }
                    ctx.trees[label_id].ty = Some(pat_ty);
                    case_bindings = Some(MatchBindingsComputer::switch_case(
                        ctx,
                        ctx.trees[label_id].pos,
                        case_bindings,
                        pb,
                    ));
                }
                _ => {}
            }
        }

        let pat_bindings = case_bindings.unwrap_or_else(MatchBindings::empty);
        let guard_env =
            enter_bindings_env(ctx, switch_env, case_id, &pat_bindings.bindings_when_true);

        let body_bindings = if let Some(g) = guard {
            let bool_t = ctx.symtab.boolean_type;
            let gty = attrib_expr_inner(ctx, g, guard_env, bool_t, state);
            check_assignable(ctx, ctx.trees[g].pos, gty, bool_t, guard_env);
            let gb = std::mem::take(&mut state.last_bindings);
            MatchBindingsComputer::case_guard(ctx, ctx.trees[case_id].pos, &pat_bindings, &gb)
        } else {
            pat_bindings
        };

        let base_body_env = if case_kind == CaseKind::Rule {
            let mut rinfo = ctx.envs[switch_env].info.clone();
            rinfo.scope = ctx.scopes.dup(rinfo.scope);
            ctx.envs.dup(switch_env, case_id, rinfo)
        } else {
            switch_env
        };
        let body_env =
            if case_kind == CaseKind::Statement && body_bindings.bindings_when_true.is_empty() {
                switch_env
            } else {
                enter_bindings_env(
                    ctx,
                    base_body_env,
                    case_id,
                    &body_bindings.bindings_when_true,
                )
            };

        attrib_stats(ctx, &stats, body_env, state);
        ctx.trees[case_id].ty = Some(ctx.symtab.no_type);
    }

    (pattern_switch, has_total)
}

fn env_tree(ctx: &CompilerContext<'_>, env: EnvId) -> TreeId {
    ctx.envs[env].tree
}

// ============================================================================
// Pattern Attribution (`BindingPattern`, `RecordPattern`, `AnyPattern`)
// ============================================================================

/// Attribute a pattern tree against target/tested type `expr_ty`, returning `(pattern_type, MatchBindings)`.
fn attrib_pattern(
    ctx: &mut CompilerContext<'_>,
    pat: TreeId,
    expr_ty: TypeId,
    env: EnvId,
) -> (TypeId, MatchBindings) {
    let pos = ctx.trees[pat].pos;
    match ctx.trees[pat].kind.clone() {
        TreeKind::AnyPattern => {
            ctx.trees[pat].ty = Some(expr_ty);
            (expr_ty, MatchBindings::empty())
        }
        TreeKind::BindingPattern { var } => {
            let (mods, name, vartype, sym) = match ctx.trees[var].kind.clone() {
                TreeKind::VarDecl {
                    mods,
                    name,
                    vartype,
                    sym,
                    ..
                } => (mods, name, vartype, sym),
                _ => return (ctx.symtab.err_type, MatchBindings::empty()),
            };
            let vty = if let Some(vt) = vartype {
                attrib_type(ctx, vt, env)
            } else {
                // `var` inside nested record pattern
                let caps = types::captures(ctx, expr_ty);
                if caps.is_empty() {
                    expr_ty
                } else {
                    types::upward_projection(ctx, expr_ty, &caps)
                }
            };
            let owner = local_var_owner(ctx, env);
            let vflags = tree_info::flags(&ctx.trees, mods) | flags::MATCH_BINDING;
            let bsym = if let Some(s) = sym {
                ctx.syms[s].ty = vty;
                ctx.syms[s].flags |= flags::MATCH_BINDING;
                s
            } else {
                ctx.syms.alloc(SymData {
                    kind: Kind::Var,
                    flags: vflags,
                    name,
                    owner: Some(owner),
                    ty: vty,
                    erasure_field: None,
                    completer: Completer::None,
                    metadata: SymbolMetadata::default(),
                    detail: SymKind::Var(VarSymData {
                        pos: ctx.trees[var].pos,
                        is_binding: true,
                        ..Default::default()
                    }),
                })
            };
            if let TreeKind::VarDecl { ref mut sym, .. } = ctx.trees[var].kind {
                *sym = Some(bsym);
            }
            ctx.trees[var].ty = Some(vty);
            ctx.trees[pat].ty = Some(vty);

            // JLS §6.3.1 / §6.4: pattern variable cannot redeclare a local variable, parameter,
            // lambda parameter, or pattern variable already in scope.
            if !ctx.envs[env].info.is_speculative
                && name != ctx.names.empty
                && name != ctx.names.underscore
            {
                let cur_scope = ctx.envs[env].info.scope;
                let dup_other = ctx
                    .scopes
                    .get_symbols_by_name(cur_scope, name)
                    .into_iter()
                    .find(|&other| {
                        other != bsym
                            && ctx.syms[other].kind == Kind::Var
                            && (ctx.syms[other].flags & flags::CLASH) == 0
                    });
                if let Some(other) = dup_other {
                    let nstr = ctx.names.as_str(name).to_owned();
                    let other_owner = ctx.syms[other].owner.unwrap_or(owner);
                    let owner_kind = resolve::kind_name_key(ctx, other_owner).to_owned();
                    let owner_sig = if ctx.syms[other_owner].kind == Kind::Mth
                        && (ctx.syms[other_owner].flags & flags::BLOCK) == 0
                    {
                        resolve::format_method_sig(ctx, other_owner)
                    } else {
                        resolve::format_qualified_sym_name(ctx, other_owner)
                    };
                    ctx.log.error(
                        ctx.trees[var].pos,
                        "compiler.err.already.defined",
                        vec![
                            "kindname.variable".to_owned(),
                            nstr.clone(),
                            owner_kind,
                            owner_sig,
                        ],
                        format!("variable {nstr} is already defined"),
                    );
                    ctx.syms[bsym].flags |= flags::CLASH;
                }
            }

            let bindings = if name != ctx.names.empty && name != ctx.names.underscore {
                MatchBindings::when_true(vec![bsym])
            } else {
                MatchBindings::empty()
            };
            (vty, bindings)
        }
        TreeKind::RecordPattern {
            deconstructor,
            nested,
            ..
        } => {
            let mut rec_ty = attrib_type(ctx, deconstructor, env);
            let Some(rsym) = ctx.types[rec_ty].tsym else {
                ctx.trees[pat].ty = Some(ctx.symtab.err_type);
                return (ctx.symtab.err_type, MatchBindings::empty());
            };
            ctx.complete(rsym);

            // Infer type arguments for raw record pattern from `expr_ty` (JLS §18.5.5)
            if types::is_raw(ctx, rec_ty) {
                if let Some(as_rec) = types::as_super(ctx, expr_ty, rsym)
                    && types::is_parameterized(ctx, as_rec)
                {
                    rec_ty = as_rec;
                } else if let Some(inferred) = infer_record_pattern_type(ctx, rsym, expr_ty) {
                    rec_ty = inferred;
                }
            }

            let components = match &ctx.syms[rsym].detail {
                SymKind::Class(c) => c.record_components.clone(),
                _ => Vec::new(),
            };
            if components.len() != nested.len() && !components.is_empty() {
                ctx.log.error(
                    pos,
                    "compiler.err.incorrect.number.of.nested.patterns",
                    vec![components.len().to_string(), nested.len().to_string()],
                    format!(
                        "incorrect number of nested patterns: required {}, found {}",
                        components.len(),
                        nested.len()
                    ),
                );
            }

            let captured_rec_ty = types::capture(ctx, rec_ty);
            let mut full_comp_types = Vec::with_capacity(components.len());
            let mut all_bindings = MatchBindings::empty();

            for (i, &nested_pat) in nested.iter().enumerate() {
                let comp_ty = if let Some(&comp_sym) = components.get(i) {
                    let ct = types::member_type(ctx, captured_rec_ty, comp_sym);
                    full_comp_types.push(ct);
                    ct
                } else {
                    ctx.symtab.object_type
                };
                let (nt, nb) = attrib_pattern(ctx, nested_pat, comp_ty, env);
                if ctx.types[comp_ty].tag != TypeTag::Error
                    && ctx.types[nt].tag != TypeTag::Error
                    && nt != ctx.symtab.no_type
                {
                    let is_valid =
                        if types::is_primitive(ctx, comp_ty) || types::is_primitive(ctx, nt) {
                            types::is_same_type(ctx, comp_ty, nt)
                        } else {
                            let cap_comp = if ctx.types[comp_ty].tag == TypeTag::Class {
                                types::capture(ctx, comp_ty)
                            } else {
                                comp_ty
                            };
                            let mut warn = false;
                            let ok = types::is_castable(ctx, cap_comp, nt, &mut warn);
                            if ok && warn {
                                let comp_s = check::type_display_name(ctx, comp_ty);
                                let nt_s = check::type_display_name(ctx, nt);
                                ctx.log.error(
                                    ctx.trees[nested_pat].pos,
                                    "compiler.err.instanceof.reifiable.not.safe",
                                    vec![comp_s.clone(), nt_s.clone()],
                                    format!("{comp_s} cannot be safely cast to {nt_s}"),
                                );
                            }
                            ok
                        };
                    if !is_valid {
                        let frag = resolve::format_inconvertible_fragment(ctx, comp_ty, nt);
                        ctx.log.error(
                            ctx.trees[nested_pat].pos,
                            "compiler.err.prob.found.req",
                            vec![frag.clone()],
                            format!("incompatible types: {frag}"),
                        );
                    }
                }
                all_bindings = MatchBindingsComputer::and_operation(ctx, pos, &all_bindings, &nb);
            }

            if let TreeKind::RecordPattern {
                record: ref mut r,
                full_component_types: ref mut fct,
                ..
            } = ctx.trees[pat].kind
            {
                *r = Some(rsym);
                *fct = full_comp_types;
            }
            ctx.trees[pat].ty = Some(rec_ty);
            (rec_ty, all_bindings)
        }
        _ => {
            // Regular type test in `x instanceof Type`
            let t = attrib_type(ctx, pat, env);
            (t, MatchBindings::empty())
        }
    }
}

/// JLS §18.5.5 record pattern type inference: infer type arguments for a raw record pattern
/// `R(...)` from target/scrutinee type `expr_ty` by inferring synthetic `<P1..Pn> R<P1..Pn> ()`
/// against `capture(expr_ty)` (matching javac `Infer.instantiatePatternType`).
fn infer_record_pattern_type(
    ctx: &mut CompilerContext<'_>,
    rsym: SymId,
    expr_ty: TypeId,
) -> Option<TypeId> {
    let decl_ty = ctx.syms[rsym].ty;
    let rec_tvars = types::all_params(ctx, decl_ty);
    if rec_tvars.is_empty() || types::is_erroneous(ctx, expr_ty) {
        return None;
    }
    let cap_expr = if ctx.types[expr_ty].tag == TypeTag::Class {
        types::capture(ctx, expr_ty)
    } else if ctx.types[expr_ty].tag == TypeTag::TypeVar {
        types::upper_bound(ctx, expr_ty)
    } else {
        expr_ty
    };
    let fresh_tvars: Vec<TypeId> = rec_tvars
        .iter()
        .map(|&tv| {
            let name = ctx.types[tv]
                .tsym
                .map_or(ctx.names.empty, |s| ctx.syms[s].name);
            let tsym = ctx.syms.alloc(SymData {
                kind: Kind::Typ,
                flags: 0,
                name,
                owner: Some(rsym),
                ty: ctx.symtab.no_type,
                erasure_field: None,
                completer: Completer::None,
                metadata: SymbolMetadata::default(),
                detail: SymKind::TypeVariable,
            });
            let ftv = ctx.types.alloc(TypeData {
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
    for (&old_tv, &new_tv) in rec_tvars.iter().zip(fresh_tvars.iter()) {
        let ub = types::upper_bound(ctx, old_tv);
        let new_ub = types::subst(ctx, ub, &rec_tvars, &fresh_tvars);
        if let TypeKind::TypeVar { ref mut bound, .. } = ctx.types[new_tv].kind {
            *bound = Some(new_ub);
        }
    }
    let fresh_decl_ty = types::subst(ctx, decl_ty, &rec_tvars, &fresh_tvars);
    let synth_base = ctx.types.alloc_method(
        Vec::new(),
        fresh_decl_ty,
        Vec::new(),
        ctx.symtab.method_class,
    );
    let synth_forall = ctx.types.alloc_forall(fresh_tvars, synth_base);
    let (inst_mt, _) = infer::instantiate_method(
        ctx,
        synth_forall,
        &[],
        &[],
        Some(cap_expr),
        false,
        false,
        None,
        None,
    )
    .ok()?;
    let inferred = types::return_type(ctx, inst_mt);
    if types::is_erroneous(ctx, inferred) {
        None
    } else {
        Some(inferred)
    }
}

// ============================================================================
// Expression Attribution (`attrib_expr_inner`)
// ============================================================================

fn attrib_tree(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    pt: TypeId,
    state: &mut AttrState,
) -> TypeId {
    attrib_expr_inner(ctx, tree, env, pt, state)
}

#[expect(
    clippy::too_many_lines,
    reason = "complete 1:1 javac Attr.java expression visitor"
)]
fn attrib_expr_inner(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    pt: TypeId,
    state: &mut AttrState,
) -> TypeId {
    if ctx.log.has_unsupported() {
        return ctx.symtab.err_type;
    }
    state.last_bindings = MatchBindings::empty();

    let ty = match &ctx.trees[tree].kind {
        TreeKind::Literal { typetag, value } => {
            let typetag = *typetag;
            let value = value.clone();
            attrib_literal(ctx, typetag, value)
        }
        TreeKind::Ident { name, .. } => {
            let name = *name;
            attrib_ident(ctx, tree, env, name, KindSelector::VAL, state)
        }
        TreeKind::Select { selected, name, .. } => {
            let (selected, name) = (*selected, *name);
            attrib_select(ctx, tree, env, selected, name, false, state)
        }
        TreeKind::Apply {
            typeargs,
            meth,
            args,
            ..
        } => {
            let (typeargs, meth, args) = (typeargs.clone(), *meth, args.clone());
            attrib_apply(ctx, tree, env, typeargs, meth, args, pt, state)
        }
        TreeKind::NewClass {
            encl,
            typeargs,
            clazz,
            args,
            def,
            ..
        } => {
            let (encl, typeargs, clazz, args, def) =
                (*encl, typeargs.clone(), *clazz, args.clone(), *def);
            attrib_new_class(ctx, tree, env, encl, typeargs, clazz, args, def, pt, state)
        }
        TreeKind::NewArray {
            elemtype,
            dims,
            elems,
            ..
        } => {
            let (elemtype, dims, elems) = (*elemtype, dims.clone(), elems.clone());
            attrib_new_array(ctx, tree, env, elemtype, dims, elems, pt, state)
        }
        TreeKind::Indexed { indexed, index } => {
            let (indexed, index) = (*indexed, *index);
            attrib_indexed(ctx, tree, env, indexed, index, state)
        }
        TreeKind::Parens { expr } => {
            let expr = *expr;
            attrib_expr_inner(ctx, expr, env, pt, state)
        }
        TreeKind::Assign { lhs, rhs } => {
            let (lhs, rhs) = (*lhs, *rhs);
            attrib_assign(ctx, env, lhs, rhs, state)
        }
        TreeKind::AssignOp { op, lhs, rhs, .. } => {
            let (op, lhs, rhs) = (*op, *lhs, *rhs);
            attrib_assign_op(ctx, tree, env, op, lhs, rhs, state)
        }
        TreeKind::Unary { op, arg, .. } => {
            let (op, arg) = (*op, *arg);
            attrib_unary(ctx, tree, env, op, arg, state)
        }
        TreeKind::Binary { .. } => attrib_binary(ctx, tree, env, state),
        TreeKind::Conditional {
            cond,
            truepart,
            falsepart,
            ..
        } => {
            let (cond, truepart, falsepart) = (*cond, *truepart, *falsepart);
            attrib_conditional(ctx, tree, env, cond, truepart, falsepart, pt, state)
        }
        TreeKind::SwitchExpression {
            selector, cases, ..
        } => {
            let (selector, cases) = (*selector, cases.clone());
            attrib_switch_expression(ctx, tree, env, selector, cases, pt, state)
        }
        TreeKind::TypeCast { clazz, expr } => {
            let (clazz, expr) = (*clazz, *expr);
            attrib_type_cast(ctx, tree, env, clazz, expr, state)
        }
        TreeKind::InstanceOf { expr, pattern } => {
            let (expr, pattern) = (*expr, *pattern);
            attrib_instanceof(ctx, tree, env, expr, pattern, state)
        }
        TreeKind::Lambda {
            params,
            body,
            param_kind,
            ..
        } => {
            let (params, body, param_kind) = (params.clone(), *body, *param_kind);
            attrib_lambda(ctx, tree, env, params, body, param_kind, pt, state)
        }
        TreeKind::MemberReference {
            mode,
            name,
            expr,
            typeargs,
            ..
        } => {
            let (mode, name, expr, typeargs) = (*mode, *name, *expr, typeargs.clone());
            attrib_member_reference(ctx, tree, env, mode, name, expr, typeargs, pt, state)
        }
        TreeKind::LetExpr { defs, expr } => {
            let (defs, expr) = (defs.clone(), *expr);
            attrib_let_expr(ctx, tree, env, defs, expr, pt, state)
        }
        TreeKind::Erroneous { .. } => ctx.symtab.err_type,
        _ => attrib_type_inner(ctx, tree, env, false),
    };

    ctx.trees[tree].ty = Some(ty);
    ty
}

fn attrib_literal(
    ctx: &mut CompilerContext<'_>,
    typetag: TypeTag,
    value: Option<ConstValue>,
) -> TypeId {
    if typetag == TypeTag::Bot {
        ctx.symtab.bot_type
    } else {
        let base = if typetag == TypeTag::Class {
            ctx.symtab.string_type
        } else {
            ctx.symtab
                .primitive_type(typetag)
                .unwrap_or(ctx.symtab.err_type)
        };
        if let Some(cv) = value {
            ctx.types.alloc_const(base, cv)
        } else {
            base
        }
    }
}

fn attrib_if(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId, state: &mut AttrState) {
    let mut frames: Vec<(EnvId, MatchBindings, bool)> = Vec::new();
    let mut cur = tree;
    let mut cur_env = env;
    let mut tail_completes = true;

    loop {
        let TreeKind::If {
            cond,
            thenpart,
            elsepart,
        } = ctx.trees[cur].kind
        else {
            unreachable!();
        };
        let bool_t = ctx.symtab.boolean_type;
        let cond_ty = attrib_expr_inner(ctx, cond, cur_env, bool_t, state);
        check_assignable(ctx, ctx.trees[cond].pos, cond_ty, bool_t, cur_env);
        let cond_bindings = std::mem::take(&mut state.last_bindings);

        let then_env =
            enter_bindings_env(ctx, cur_env, thenpart, &cond_bindings.bindings_when_true);
        attrib_stat_inner(ctx, thenpart, then_env, state);
        let then_completes = stat_can_complete_normally(ctx, thenpart);

        match elsepart {
            Some(ep) => {
                let else_env =
                    enter_bindings_env(ctx, cur_env, ep, &cond_bindings.bindings_when_false);
                frames.push((cur_env, cond_bindings, then_completes));
                if matches!(ctx.trees[ep].kind, TreeKind::If { .. }) {
                    cur = ep;
                    cur_env = else_env;
                } else {
                    attrib_stat_inner(ctx, ep, else_env, state);
                    tail_completes = stat_can_complete_normally(ctx, ep);
                    break;
                }
            }
            None => {
                if !then_completes {
                    enter_bindings_into_current_scope(
                        ctx,
                        cur_env,
                        &cond_bindings.bindings_when_false,
                    );
                }
                break;
            }
        }
    }

    let mut else_completes = tail_completes;
    for (if_env, cond_bindings, then_completes) in frames.into_iter().rev() {
        if !then_completes && else_completes {
            enter_bindings_into_current_scope(ctx, if_env, &cond_bindings.bindings_when_false);
        } else if then_completes && !else_completes {
            enter_bindings_into_current_scope(ctx, if_env, &cond_bindings.bindings_when_true);
        }
        else_completes = then_completes || else_completes;
    }
}

fn attrib_indexed(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    indexed: TreeId,
    index: TreeId,
    state: &mut AttrState,
) -> TypeId {
    if is_chainable_receiver(ctx, indexed) {
        return attrib_receiver_chain(ctx, tree, env, ctx.symtab.no_type, false, state);
    }
    let arr_ty = attrib_expr_inner(ctx, indexed, env, ctx.symtab.no_type, state);
    finish_indexed(ctx, tree, env, arr_ty, index, state)
}

fn finish_indexed(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    arr_ty: TypeId,
    index: TreeId,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;
    let int_t = ctx.symtab.int_type;
    let idx_ty = attrib_expr_inner(ctx, index, env, int_t, state);
    check_assignable(ctx, ctx.trees[index].pos, idx_ty, int_t, env);
    if ctx.types[arr_ty].tag == TypeTag::Error {
        ctx.symtab.err_type
    } else if let Some(elem) = types::elemtype(ctx, arr_ty) {
        elem
    } else {
        ctx.log.error(
            pos,
            "compiler.err.array.req.but.found",
            Vec::new(),
            "array required".to_owned(),
        );
        ctx.symtab.err_type
    }
}

fn attrib_assign(
    ctx: &mut CompilerContext<'_>,
    env: EnvId,
    lhs: TreeId,
    rhs: TreeId,
    state: &mut AttrState,
) -> TypeId {
    let lhs_inner = tree_info::skip_parens(&ctx.trees, lhs);
    let prev_lhs = state.assign_lhs_tree.replace(lhs_inner);
    let (is_early_field_write, is_qualified_non_this) = if (ctx.envs[env].info.is_ctor_prologue
        || ctx.envs[env].info.is_self_call)
        && state.lambda_returns.is_empty()
    {
        match ctx.trees[lhs_inner].kind {
            TreeKind::Ident { name, .. } if name != ctx.names._this && name != ctx.names._super => {
                (true, false)
            }
            TreeKind::Select { selected, .. } => {
                let sel_inner = tree_info::skip_parens(&ctx.trees, selected);
                match ctx.trees[sel_inner].kind {
                    TreeKind::Ident { name, .. } if name == ctx.names._this => (true, false),
                    TreeKind::Ident { name, .. } if name == ctx.names._super => (true, true),
                    TreeKind::Select {
                        selected: qual_cls,
                        name,
                        ..
                    } if name == ctx.names._this => {
                        let qual_ty = attrib_type(ctx, qual_cls, env);
                        let cur_cls = resolve::encl_class_sym(ctx, env);
                        if ctx.types[qual_ty].tsym == cur_cls {
                            (true, false)
                        } else {
                            (false, false)
                        }
                    }
                    TreeKind::Select { name, .. } if name == ctx.names._super => (true, true),
                    _ => (false, false),
                }
            }
            _ => (false, false),
        }
    } else {
        (false, false)
    };
    let lhs_env = if is_early_field_write {
        let mut info = ctx.envs[env].info.clone();
        info.is_ctor_prologue = false;
        info.is_self_call = false;
        ctx.envs.dup(env, lhs, info)
    } else {
        env
    };
    let lhs_ty = attrib_expr_inner(ctx, lhs, lhs_env, ctx.symtab.no_type, state);
    state.assign_lhs_tree = prev_lhs;
    let mut reported_assign_err = false;
    if is_early_field_write
        && let Some(vsym) = tree_info::symbol_for(&ctx.trees, lhs_inner)
        && ctx.syms[vsym].kind == Kind::Var
        && !ctx.syms[vsym].is_static()
        && ctx.syms[vsym]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Typ)
    {
        let cur_cls = resolve::encl_class_sym(ctx, env);
        let vname = ctx.names.as_str(ctx.syms[vsym].name).to_owned();
        if is_qualified_non_this || ctx.syms[vsym].owner != cur_cls {
            ctx.log.error(
                ctx.trees[lhs].pos,
                "compiler.err.cant.ref.before.ctor.called",
                vec![vname.clone()],
                format!("cannot reference {vname} before supertype constructor has been called"),
            );
            reported_assign_err = true;
        } else if (ctx.syms[vsym].flags & flags::HASINIT) != 0 {
            if (ctx.syms[vsym].flags & flags::FINAL) != 0 {
                ctx.log.error(
                    ctx.trees[lhs].pos,
                    "compiler.err.cant.assign.val.to.var",
                    vec!["final".to_owned(), vname.clone()],
                    format!("cannot assign a value to final variable {vname}"),
                );
            } else {
                ctx.log.error(
                    ctx.trees[lhs].pos,
                    "compiler.err.cant.assign.initialized.before.ctor.called",
                    vec![vname.clone()],
                    format!(
                        "cannot assign initialized field {vname} before supertype constructor has been called"
                    ),
                );
            }
            reported_assign_err = true;
        }
    }
    if !reported_assign_err {
        check_var_assignable(ctx, ctx.trees[lhs].pos, lhs_inner, env);
    }
    let rhs_ty = attrib_expr_inner(ctx, rhs, env, lhs_ty, state);
    check_assignable(ctx, ctx.trees[rhs].pos, rhs_ty, lhs_ty, env);
    strip_const(ctx, lhs_ty)
}

fn attrib_assign_op(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    op: crate::tree::AssignOp,
    lhs: TreeId,
    rhs: TreeId,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;
    let lhs_inner = tree_info::skip_parens(&ctx.trees, lhs);
    let lhs_ty = attrib_expr_inner(ctx, lhs, env, ctx.symtab.no_type, state);
    check_var_assignable(ctx, ctx.trees[lhs].pos, lhs_inner, env);
    let rhs_ty = attrib_expr_inner(ctx, rhs, env, ctx.symtab.no_type, state);
    let op_sym = operators::resolve_binary(ctx, pos, op.no_assign_op(), lhs_ty, rhs_ty);
    if let TreeKind::AssignOp {
        ref mut operator, ..
    } = ctx.trees[tree].kind
    {
        *operator = Some(op_sym);
    }
    if op_sym != ctx.symtab.err_symbol
        && ctx.syms[op_sym].kind != Kind::Err
        && !types::is_erroneous(ctx, lhs_ty)
        && !types::is_erroneous(ctx, rhs_ty)
    {
        let op_ret = types::return_type(ctx, ctx.syms[op_sym].ty);
        if !types::is_erroneous(ctx, op_ret) && ctx.types[op_ret].tag != TypeTag::None {
            let mut warn = false;
            if !types::is_castable(ctx, op_ret, lhs_ty, &mut warn) {
                let frag = resolve::format_inconvertible_fragment(ctx, op_ret, lhs_ty);
                ctx.log.error(
                    ctx.trees[rhs].pos,
                    "compiler.err.prob.found.req",
                    vec![frag],
                    "incompatible types in compound assignment".to_owned(),
                );
            }
        }
    }
    strip_const(ctx, lhs_ty)
}

fn attrib_unary(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    op: UnaryOp,
    arg: TreeId,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;
    let arg_ty = attrib_expr_inner(ctx, arg, env, ctx.symtab.no_type, state);
    if matches!(
        op,
        UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec
    ) {
        let arg_inner = tree_info::skip_parens(&ctx.trees, arg);
        check_var_assignable(ctx, ctx.trees[arg].pos, arg_inner, env);
    }
    let arg_bindings = std::mem::take(&mut state.last_bindings);

    let op_sym = operators::resolve_unary(ctx, pos, op, arg_ty);
    if let TreeKind::Unary {
        ref mut operator, ..
    } = ctx.trees[tree].kind
    {
        *operator = Some(op_sym);
    }

    state.last_bindings = MatchBindingsComputer::unary(op, arg_bindings);

    let res_ty = types::return_type(ctx, ctx.syms[op_sym].ty);
    if matches!(
        op,
        UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec
    ) {
        strip_const(ctx, arg_ty)
    } else if let SymKind::Operator { opcode } = ctx.syms[op_sym].detail {
        if ctx.types[arg_ty].metadata.const_value.is_some()
            && let Some(ctype) = const_fold::fold1(ctx, opcode, arg_ty)
        {
            const_fold::coerce(ctx, ctype, res_ty)
        } else {
            res_ty
        }
    } else {
        res_ty
    }
}

fn attrib_binary(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    state: &mut AttrState,
) -> TypeId {
    let mut chain: Vec<(TreeId, BinaryOp, TreeId)> = Vec::new();
    let mut cur = tree;
    let base = loop {
        if let TreeKind::Binary { op, lhs, rhs, .. } = ctx.trees[cur].kind {
            chain.push((cur, op, rhs));
            cur = lhs;
        } else {
            break cur;
        }
    };

    let mut lhs_ty = attrib_expr_inner(ctx, base, env, ctx.symtab.no_type, state);
    let mut lhs_bindings = std::mem::take(&mut state.last_bindings);

    for (bin_tree, op, rhs) in chain.into_iter().rev() {
        let pos = ctx.trees[bin_tree].pos;
        let rhs_env = match op {
            BinaryOp::And => enter_bindings_env(ctx, env, rhs, &lhs_bindings.bindings_when_true),
            BinaryOp::Or => enter_bindings_env(ctx, env, rhs, &lhs_bindings.bindings_when_false),
            _ => env,
        };

        let rhs_ty = attrib_expr_inner(ctx, rhs, rhs_env, ctx.symtab.no_type, state);
        let rhs_bindings = std::mem::take(&mut state.last_bindings);

        let op_sym = operators::resolve_binary(ctx, pos, op, lhs_ty, rhs_ty);
        if let TreeKind::Binary {
            ref mut operator, ..
        } = ctx.trees[bin_tree].kind
        {
            *operator = Some(op_sym);
        }

        lhs_bindings = MatchBindingsComputer::binary(ctx, pos, op, &lhs_bindings, &rhs_bindings);

        let res_ty = types::return_type(ctx, ctx.syms[op_sym].ty);
        lhs_ty = if let SymKind::Operator { opcode } = ctx.syms[op_sym].detail {
            if ctx.types[lhs_ty].metadata.const_value.is_some()
                && ctx.types[rhs_ty].metadata.const_value.is_some()
                && let Some(ctype) = const_fold::fold2(ctx, opcode, lhs_ty, rhs_ty)
            {
                const_fold::coerce(ctx, ctype, res_ty)
            } else {
                res_ty
            }
        } else {
            res_ty
        };
        ctx.trees[bin_tree].ty = Some(lhs_ty);
    }

    state.last_bindings = lhs_bindings;
    lhs_ty
}

fn attrib_type_cast(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    clazz: TreeId,
    expr: TreeId,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;
    let target_ty = attrib_type(ctx, clazz, env);
    check_body_type_tree(ctx, clazz, env);
    let expr_inner = tree_info::skip_parens(&ctx.trees, expr);
    let expr_pt = if matches!(
        ctx.trees[expr_inner].kind,
        TreeKind::Lambda { .. } | TreeKind::MemberReference { .. }
    ) {
        target_ty
    } else {
        ctx.symtab.no_type
    };
    let expr_ty = attrib_expr_inner(ctx, expr, env, expr_pt, state);
    if ctx.types[target_ty].tag != TypeTag::Error && ctx.types[expr_ty].tag != TypeTag::Error {
        let cap_expr = if ctx.types[expr_ty].tag == TypeTag::Class {
            types::capture(ctx, expr_ty)
        } else {
            expr_ty
        };
        let mut warn = false;
        if !types::is_castable(ctx, cap_expr, target_ty, &mut warn) {
            let frag = resolve::format_inconvertible_fragment(ctx, cap_expr, target_ty);
            ctx.log.error(
                ctx.trees[expr].pos,
                "compiler.err.prob.found.req",
                vec![frag],
                "inconvertible types in cast".to_owned(),
            );
        } else if warn && !ctx.envs[env].info.is_speculative {
            let (_, lint) = current_site_and_lint(ctx, env);
            let found_str = check::type_display_name(ctx, expr_ty);
            let req_str = check::type_display_name(ctx, target_ty);
            check::warn_unchecked(
                ctx,
                pos,
                lint,
                "compiler.warn.unchecked.cast.to.type",
                vec![found_str.clone(), req_str.clone()],
                format!("unchecked cast: {found_str} cannot be cast to {req_str}"),
            );
        }
    }
    if is_constant_type(ctx, target_ty) && ctx.types[expr_ty].metadata.const_value.is_some() {
        const_fold::coerce(ctx, expr_ty, target_ty)
    } else {
        target_ty
    }
}

fn attrib_instanceof(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    expr: TreeId,
    pattern: TreeId,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;
    let expr_ty = attrib_expr_inner(ctx, expr, env, ctx.symtab.no_type, state);
    // Capture `expr_ty` once before attributing the pattern so JLS §18.5.5 record pattern type
    // inference and the `is_castable` safety check share the same capture variables.
    let cap_expr = if ctx.types[expr_ty].tag == TypeTag::Class {
        types::capture(ctx, expr_ty)
    } else {
        expr_ty
    };
    let (pat_ty, bindings) = attrib_pattern(ctx, pattern, cap_expr, env);
    check_body_type_tree(ctx, pattern, env);
    if ctx.types[expr_ty].tag != TypeTag::Error && ctx.types[pat_ty].tag != TypeTag::Error {
        let mut warn = false;
        if !types::is_castable(ctx, cap_expr, pat_ty, &mut warn) {
            let frag = resolve::format_inconvertible_fragment(ctx, cap_expr, pat_ty);
            ctx.log.error(
                pos,
                "compiler.err.prob.found.req",
                vec![frag],
                "incompatible types in instanceof".to_owned(),
            );
        } else if warn {
            let found_str = check::type_display_name(ctx, expr_ty);
            let req_str = check::type_display_name(ctx, pat_ty);
            ctx.log.error(
                ctx.trees[pattern].pos,
                "compiler.err.instanceof.reifiable.not.safe",
                vec![found_str.clone(), req_str.clone()],
                format!("{found_str} cannot be safely cast to {req_str}"),
            );
        }
    }
    state.last_bindings = bindings;
    ctx.symtab.boolean_type
}

fn attrib_let_expr(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    defs: Vec<TreeId>,
    expr: TreeId,
    pt: TypeId,
    state: &mut AttrState,
) -> TypeId {
    let mut info = ctx.envs[env].info.clone();
    info.scope = ctx.scopes.dup(info.scope);
    let lenv = ctx.envs.dup(env, tree, info);
    attrib_stats(ctx, &defs, lenv, state);
    attrib_expr_inner(ctx, expr, lenv, pt, state)
}

// ============================================================================
// Ident & Select Attribution
// ============================================================================

fn attrib_ident(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    name: NameId,
    kind: KindSelector,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;

    // `this`
    if name == ctx.names._this {
        let Some(csym) = resolve::encl_class_sym(ctx, env) else {
            return ctx.symtab.err_type;
        };
        let resolved = resolve::resolve_self(ctx, pos, env, csym, name);
        if let TreeKind::Ident { ref mut sym, .. } = ctx.trees[tree].kind {
            *sym = Some(resolved);
        }
        return if ctx.syms[resolved].kind == Kind::Err {
            ctx.symtab.err_type
        } else {
            ctx.syms[csym].ty
        };
    }

    // `super`
    if name == ctx.names._super {
        let Some(csym) = resolve::encl_class_sym(ctx, env) else {
            return ctx.symtab.err_type;
        };
        let resolved = resolve::resolve_self(ctx, pos, env, csym, name);
        let st = types::supertype(ctx, ctx.syms[csym].ty);
        if let TreeKind::Ident { ref mut sym, .. } = ctx.trees[tree].kind {
            *sym = ctx.types[st].tsym.or(Some(resolved));
        }
        return if ctx.syms[resolved].kind == Kind::Err || st == ctx.symtab.no_type {
            ctx.symtab.err_type
        } else {
            st
        };
    }

    let sym = resolve::resolve_ident(ctx, pos, env, name, kind);
    if let TreeKind::Ident { sym: ref mut s, .. } = ctx.trees[tree].kind {
        *s = Some(sym);
    }
    check_id_warnings(ctx, pos, env, sym);
    if ctx.syms[sym].kind == Kind::Var {
        // Self-reference to implicitly typed `var` local (`Attr.checkIdInternal`).
        if ctx.envs[env].info.encl_var == Some(sym)
            && ctx.types[ctx.syms[sym].ty].tag == TypeTag::None
        {
            let vpos = match &ctx.syms[sym].detail {
                SymKind::Var(vd) => vd.pos,
                _ => pos,
            };
            let nstr = ctx.names.as_str(name).to_owned();
            ctx.log.error(
                vpos,
                "compiler.err.cant.infer.local.var.type",
                vec![nstr.clone(), "(compiler.misc.local.self.ref)".to_owned()],
                format!(
                    "cannot infer type for local variable {nstr} (cannot use 'var' on self-referencing variable)"
                ),
            );
            ctx.syms[sym].ty = ctx.symtab.err_type;
            return ctx.symtab.err_type;
        }

        // Illegal forward / self field reference in field or class initializer (JLS §8.3.3,
        // `Attr.checkInit`).
        if ctx.envs[env].encl_method.is_none()
            && state.lambda_returns.is_empty()
            && state.assign_lhs_tree != Some(tree)
            && let Some(owner) = ctx.syms[sym].owner
            && ctx.syms[owner].kind == Kind::Typ
            && Some(owner) == resolve::encl_class_sym(ctx, env)
            && ctx.syms[sym].is_static() == resolve::is_static_env(ctx, env)
        {
            let encl_var = ctx.envs[env].info.encl_var;
            let vpos = match &ctx.syms[sym].detail {
                SymKind::Var(vd) => vd.pos,
                _ => 0,
            };
            if encl_var == Some(sym) {
                ctx.log.error(
                    pos,
                    "compiler.err.illegal.self.ref",
                    Vec::new(),
                    "self-reference in initializer".to_owned(),
                );
            } else if vpos > pos {
                ctx.log.error(
                    pos,
                    "compiler.err.illegal.forward.ref",
                    Vec::new(),
                    "illegal forward reference".to_owned(),
                );
            }
        }
    }
    // For an unqualified non-static field, substitute type parameters using the enclosing class
    // (or enclosing subclass) that inherits `sym` (matches javac `Attr.visitIdent`: `site = env1.enclClass.sym.type`).
    let field_site = if ctx.syms[sym].kind == Kind::Var
        && !ctx.syms[sym].is_static()
        && let Some(owner) = ctx.syms[sym].owner
        && ctx.syms[owner].kind == Kind::Typ
    {
        let mut found_site = None;
        let mut cur_env = Some(env);
        while let Some(e) = cur_env {
            if ctx.envs[e].outer.is_none() {
                break;
            }
            if let Some(csym) = resolve::encl_class_sym(ctx, e)
                && types::is_subclass(ctx, csym, owner)
            {
                found_site = Some(ctx.syms[csym].ty);
                break;
            }
            cur_env = ctx.envs[e].outer;
        }
        found_site
    } else {
        None
    };
    sym_expr_type(ctx, sym, field_site, true)
}

/// Attribute a qualifier expression (`selected` in `selected.name`, `selected.m()`, or `expr::m`)
/// where identifiers and intermediate selects may legally name types or packages (`VAL_TYP_PCK`).
fn attrib_qualifier_expr(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    kind: KindSelector,
    state: &mut AttrState,
) -> TypeId {
    let ty = match &ctx.trees[tree].kind {
        TreeKind::Ident { name, .. } => {
            let name = *name;
            attrib_ident(ctx, tree, env, name, kind, state)
        }
        TreeKind::Select { selected, name, .. } => {
            let (selected, name) = (*selected, *name);
            attrib_select(ctx, tree, env, selected, name, true, state)
        }
        _ => return attrib_expr_inner(ctx, tree, env, ctx.symtab.no_type, state),
    };
    ctx.trees[tree].ty = Some(ty);
    ty
}

/// Return true if `tree` is a chainable postfix/receiver expression (`Select`, `Indexed`, or
/// qualified `Apply` whose receiver is not a special keyword like `class`/`this`/`super`).
fn is_chainable_receiver(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    match ctx.trees[tree].kind {
        TreeKind::Select { name, .. } => {
            name != ctx.names._class && name != ctx.names._this && name != ctx.names._super
        }
        TreeKind::Indexed { .. } => true,
        TreeKind::Apply { meth, .. } => matches!(
            ctx.trees[meth].kind,
            TreeKind::Select { name, .. } if name != ctx.names._super
        ),
        _ => false,
    }
}

/// Iteratively attribute a left-recursive postfix/receiver chain (`Select`, `Indexed`, qualified
/// `Apply`) in O(1) call stack.
fn attrib_receiver_chain(
    ctx: &mut CompilerContext<'_>,
    root: TreeId,
    env: EnvId,
    outer_pt: TypeId,
    outer_allow_pck: bool,
    state: &mut AttrState,
) -> TypeId {
    enum Step {
        Select {
            tree: TreeId,
            selected: TreeId,
            name: NameId,
            allow_pck: bool,
        },
        Indexed {
            tree: TreeId,
            index: TreeId,
        },
        QualifiedApply {
            tree: TreeId,
            meth: TreeId,
            selected: TreeId,
            name: NameId,
            pt: TypeId,
        },
    }

    let mut steps: Vec<Step> = Vec::new();
    let mut cur = root;
    let mut is_outer = true;
    let mut parent_is_qualifier = false;

    let base = loop {
        match ctx.trees[cur].kind {
            TreeKind::Select { selected, name, .. }
                if name != ctx.names._class
                    && name != ctx.names._this
                    && name != ctx.names._super =>
            {
                let allow_pck = if is_outer { outer_allow_pck } else { true };
                steps.push(Step::Select {
                    tree: cur,
                    selected,
                    name,
                    allow_pck,
                });
                is_outer = false;
                parent_is_qualifier = true;
                cur = selected;
            }
            TreeKind::Indexed { indexed, index } => {
                steps.push(Step::Indexed { tree: cur, index });
                is_outer = false;
                parent_is_qualifier = false;
                cur = indexed;
            }
            TreeKind::Apply { meth, .. }
                if matches!(
                    ctx.trees[meth].kind,
                    TreeKind::Select { name, .. } if name != ctx.names._super
                ) =>
            {
                let TreeKind::Select { selected, name, .. } = ctx.trees[meth].kind else {
                    unreachable!();
                };
                let pt = if is_outer {
                    outer_pt
                } else {
                    ctx.symtab.no_type
                };
                steps.push(Step::QualifiedApply {
                    tree: cur,
                    meth,
                    selected,
                    name,
                    pt,
                });
                is_outer = false;
                parent_is_qualifier = true;
                cur = selected;
            }
            _ => break cur,
        }
    };

    let mut cur_ty = if parent_is_qualifier {
        attrib_qualifier_expr(ctx, base, env, KindSelector::VAL_TYP_PCK, state)
    } else {
        attrib_expr_inner(ctx, base, env, ctx.symtab.no_type, state)
    };

    for step in steps.into_iter().rev() {
        cur_ty = match step {
            Step::Select {
                tree,
                selected,
                name,
                allow_pck,
            } => {
                let ty = finish_select(ctx, tree, env, selected, cur_ty, name, allow_pck);
                ctx.trees[tree].ty = Some(ty);
                ty
            }
            Step::Indexed { tree, index } => {
                let ty = finish_indexed(ctx, tree, env, cur_ty, index, state);
                ctx.trees[tree].ty = Some(ty);
                ty
            }
            Step::QualifiedApply {
                tree,
                meth,
                selected,
                name,
                pt,
            } => {
                let (typeargs, args) = match &ctx.trees[tree].kind {
                    TreeKind::Apply { typeargs, args, .. } => (typeargs.clone(), args.clone()),
                    _ => unreachable!(),
                };
                let ty = finish_qualified_apply(
                    ctx, tree, env, typeargs, meth, selected, name, cur_ty, args, pt,
                );
                ctx.trees[tree].ty = Some(ty);
                ty
            }
        };
    }

    cur_ty
}

fn attrib_select(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    selected: TreeId,
    name: NameId,
    allow_pck: bool,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;

    // 1. Class literal `T.class` / `int.class` / `void.class` / `String[].class`
    if name == ctx.names._class {
        let target_ty = attrib_type(ctx, selected, env);
        check_body_type_tree(ctx, selected, env);
        let boxed = if ctx.types[target_ty].tag == TypeTag::Void {
            ctx.symtab.boxed_void_type
        } else if types::is_primitive(ctx, target_ty) {
            types::boxed_type_or_type(ctx, target_ty)
        } else {
            types::erasure(ctx, target_ty)
        };
        let class_sym = ctx.types[ctx.symtab.class_type]
            .tsym
            .unwrap_or(ctx.symtab.no_symbol);
        if let TreeKind::Select { ref mut sym, .. } = ctx.trees[tree].kind {
            *sym = Some(class_sym);
        }
        return ctx
            .types
            .alloc_class(ctx.symtab.no_type, vec![boxed], class_sym);
    }

    // 2. Qualified `Outer.this`
    if name == ctx.names._this {
        let outer_ty = attrib_type(ctx, selected, env);
        check_body_type_tree(ctx, selected, env);
        let Some(csym) = ctx.types[outer_ty].tsym else {
            return ctx.symtab.err_type;
        };
        let is_recv_param_expr = matches!(
            ctx.trees[ctx.envs[env].tree].kind,
            TreeKind::VarDecl { nameexpr: Some(ne), .. } if ne == tree
        ) || matches!(
            ctx.trees[ctx.envs[env].tree].kind,
            TreeKind::MethodDecl { recvparam: Some(rp), .. }
                if matches!(ctx.trees[rp].kind, TreeKind::VarDecl { nameexpr: Some(ne), .. } if ne == tree)
        );
        if is_recv_param_expr {
            if let TreeKind::Select { ref mut sym, .. } = ctx.trees[tree].kind {
                *sym = Some(csym);
            }
            return ctx.syms[csym].ty;
        }
        let resolved = resolve::resolve_self(ctx, pos, env, csym, name);
        if let TreeKind::Select { ref mut sym, .. } = ctx.trees[tree].kind {
            *sym = Some(resolved);
        }
        return if ctx.syms[resolved].kind == Kind::Err {
            ctx.symtab.err_type
        } else {
            ctx.syms[csym].ty
        };
    }

    // 3. Qualified `Outer.super` or `Interface.super`
    if name == ctx.names._super {
        let outer_ty = attrib_type(ctx, selected, env);
        check_body_type_tree(ctx, selected, env);
        let Some(csym) = ctx.types[outer_ty].tsym else {
            return ctx.symtab.err_type;
        };
        if ctx.syms[csym].is_interface() {
            // `Interface.super`: default method dispatch on superinterface
            if let TreeKind::Select { ref mut sym, .. } = ctx.trees[tree].kind {
                *sym = Some(csym);
            }
            return outer_ty;
        }
        let resolved = resolve::resolve_self(ctx, pos, env, csym, name);
        let st = types::supertype(ctx, ctx.syms[csym].ty);
        if let TreeKind::Select { ref mut sym, .. } = ctx.trees[tree].kind {
            *sym = ctx.types[st].tsym.or(Some(resolved));
        }
        return if ctx.syms[resolved].kind == Kind::Err || st == ctx.symtab.no_type {
            ctx.symtab.err_type
        } else {
            st
        };
    }

    if is_chainable_receiver(ctx, selected) {
        return attrib_receiver_chain(ctx, tree, env, ctx.symtab.no_type, allow_pck, state);
    }

    // 4. General `selected.name` (package.Class, Type.field, Type.Inner, expr.field, arr.length)
    let sel_ty = attrib_qualifier_expr(ctx, selected, env, KindSelector::VAL_TYP_PCK, state);
    finish_select(ctx, tree, env, selected, sel_ty, name, allow_pck)
}

fn finish_select(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    selected: TreeId,
    sel_ty: TypeId,
    name: NameId,
    allow_pck: bool,
) -> TypeId {
    let pos = ctx.trees[tree].pos;
    if ctx.types[sel_ty].tag == TypeTag::Error {
        return ctx.symtab.err_type;
    }

    // JLS §15.11.2 / `Attr.visitSelect`: `Interface.super` is only valid as a method-call
    // qualifier (`Interface.super.m()`), never for field access (`Interface.super.x`).
    let sel_inner = tree_info::skip_parens(&ctx.trees, selected);
    if let TreeKind::Select {
        name: sup_name,
        sym: Some(isym),
        ..
    } = ctx.trees[sel_inner].kind
        && sup_name == ctx.names._super
        && ctx.syms[isym].is_interface()
    {
        let iname = ctx.names.as_str(ctx.syms[isym].name).to_owned();
        ctx.log.error(
            ctx.trees[selected].pos,
            "compiler.err.not.encl.class",
            vec![iname.clone()],
            format!("not an enclosing class: {iname}"),
        );
        return ctx.symtab.err_type;
    }

    // Package select: `java.lang` or `java.lang.System`
    if ctx.types[sel_ty].tag == TypeTag::Package {
        let Some(pck) = ctx.types[sel_ty].tsym else {
            return ctx.symtab.err_type;
        };
        let pck_selector = if allow_pck {
            KindSelector::TYP_PCK
        } else {
            KindSelector::TYP
        };
        let found = resolve::find_ident_in_package(ctx, env, pck, name, pck_selector);
        let sym = if matches!(ctx.syms[found].kind, Kind::Pck | Kind::Typ) {
            found
        } else {
            resolve::access_base(ctx, found, pos, sel_ty, name, true, &[], &[])
        };
        if let TreeKind::Select { sym: ref mut s, .. } = ctx.trees[tree].kind {
            *s = Some(sym);
        }
        check_id_warnings(ctx, pos, env, sym);
        return sym_expr_type(ctx, sym, None, true);
    }

    let sel_is_type = is_type_expr(ctx, selected);
    let site = if sel_is_type {
        sel_ty
    } else {
        types::capture(ctx, sel_ty)
    };

    let selector = if sel_is_type {
        KindSelector::VAL_TYP
    } else {
        KindSelector::VAL
    };
    let is_super_select = matches!(
        ctx.trees[sel_inner].kind,
        TreeKind::Ident { name: n, .. } | TreeKind::Select { name: n, .. }
        if n == ctx.names._super
    );
    let sel_env = if is_super_select {
        let mut info = ctx.envs[env].info.clone();
        info.select_super = true;
        ctx.envs.dup(env, tree, info)
    } else {
        env
    };
    let found = resolve::find_ident_in_type(ctx, sel_env, site, name, selector);
    let sym = if matches!(ctx.syms[found].kind, Kind::Var | Kind::Typ) {
        if sel_is_type && ctx.syms[found].kind == Kind::Var && !ctx.syms[found].is_static() {
            let nstr = ctx.names.as_str(name).to_owned();
            ctx.log.error(
                pos,
                "compiler.err.non-static.cant.be.ref",
                vec!["kindname.variable".to_owned(), nstr.clone()],
                format!("non-static variable {nstr} cannot be referenced from a static context"),
            );
            ctx.symtab.err_symbol
        } else {
            found
        }
    } else {
        resolve::access_base(ctx, found, pos, site, name, true, &[], &[])
    };

    if let TreeKind::Select { sym: ref mut s, .. } = ctx.trees[tree].kind {
        *s = Some(sym);
    }
    check_id_warnings(ctx, pos, env, sym);
    let static_ref = is_static_reference(ctx, tree);
    sym_expr_type(ctx, sym, Some(site), static_ref)
}

/// Return true if `tree` is a JLS §15.28 static constant reference (`Attr.isStaticReference`):
/// either an unqualified identifier or `TypeName.CONST` (not `expr.CONST` or `this.CONST`/`super.CONST`).
fn is_static_reference(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    if let TreeKind::Select { selected, .. } = ctx.trees[tree].kind {
        let Some(lsym) = tree_info::symbol_for(&ctx.trees, selected) else {
            return false;
        };
        if ctx.syms[lsym].kind != Kind::Typ {
            return false;
        }
        if matches!(
            ctx.trees[selected].kind,
            TreeKind::Ident { name, .. } | TreeKind::Select { name, .. }
            if name == ctx.names._this || name == ctx.names._super
        ) {
            return false;
        }
    }
    true
}

/// Compute the expression type of a resolved symbol (attaching `ConstValue` for constant `final` vars
/// when `attach_const` is true, and computing `types::member_type` on `site`).
fn sym_expr_type(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    site: Option<TypeId>,
    attach_const: bool,
) -> TypeId {
    if ctx.syms[sym].kind == Kind::Err || ctx.syms[sym].kind.is_resolution_error() {
        return ctx.symtab.err_type;
    }
    let mut ty = match site {
        Some(s) if ctx.syms[sym].kind == Kind::Var => types::member_type(ctx, s, sym),
        _ => ctx.syms[sym].ty,
    };
    if ctx.syms[sym].kind == Kind::Var
        && let Some(cv) = evaluate_const_value(ctx, sym)
        && attach_const
    {
        ty = ctx.types.alloc_const(ty, cv);
    }
    ty
}

/// Return true if `tree` resolved to a `Kind::Typ` symbol (type name rather than value expression).
fn is_type_expr(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    match ctx.trees[inner].kind {
        TreeKind::Ident { sym: Some(s), .. } | TreeKind::Select { sym: Some(s), .. } => {
            ctx.syms[s].kind == Kind::Typ
                && !matches!(
                    ctx.trees[inner].kind,
                    TreeKind::Ident { name, .. } | TreeKind::Select { name, .. }
                    if name == ctx.names._this
                        || name == ctx.names._super
                        || name == ctx.names._class
                )
        }
        TreeKind::TypeApply { .. }
        | TreeKind::TypeArray { .. }
        | TreeKind::TypeIdent { .. }
        | TreeKind::AnnotatedType { .. } => true,
        _ => false,
    }
}

// ============================================================================
// Method & Constructor Invocation Attribution (`attrib_apply`, `attrib_new_class`)
// ============================================================================

#[expect(clippy::too_many_arguments, reason = "method invocation attribution")]
fn attrib_apply(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    typeargs: Vec<TreeId>,
    meth: TreeId,
    args: Vec<TreeId>,
    pt: TypeId,
    state: &mut AttrState,
) -> TypeId {
    if let TreeKind::Select { selected, name, .. } = ctx.trees[meth].kind
        && name != ctx.names._super
        && is_chainable_receiver(ctx, selected)
    {
        return attrib_receiver_chain(ctx, tree, env, pt, false, state);
    }

    let pos = ctx.trees[tree].pos;

    // 1. Attribute explicit type arguments
    let mut typearg_types = Vec::with_capacity(typeargs.len());
    for ta in &typeargs {
        typearg_types.push(attrib_type(ctx, *ta, env));
        check_body_type_tree(ctx, *ta, env);
    }

    // 2. Attribute arguments via `ArgumentAttr` (standalone cached once, poly wrapped in Deferred)
    // and apply JLS §15.12.2.1 capture conversion to non-deferred arguments.
    let mut arg_attr = ArgumentAttr::new();
    let arg_types: Vec<TypeId> = arg_attr
        .attrib_args(ctx, &args, env)
        .into_iter()
        .map(|at| {
            let at = strip_const(ctx, at);
            if ctx.types[at].tag == TypeTag::Class {
                types::capture(ctx, at)
            } else {
                at
            }
        })
        .collect();

    let target_pt = if pt != ctx.symtab.no_type
        && pt != ctx.symtab.unknown_type
        && ctx.types[pt].tag != TypeTag::None
        && ctx.types[pt].tag != TypeTag::Void
    {
        Some(pt)
    } else {
        None
    };

    // 3. Dispatch on `meth` form:
    //    (a) `this(...)` / `super(...)` constructor invocation
    //    (b) `encl.super(...)` qualified superclass constructor invocation
    //    (c) `recv.m(...)` qualified method call
    //    (d) `m(...)` unqualified method call
    match &ctx.trees[meth].kind {
        TreeKind::Ident { name, .. } if *name == ctx.names._this || *name == ctx.names._super => {
            let name = *name;
            let Some(csym) = resolve::encl_class_sym(ctx, env) else {
                return ctx.symtab.err_type;
            };
            let site = if name == ctx.names._this {
                ctx.syms[csym].ty
            } else if types::is_erroneous(ctx, ctx.syms[csym].ty) {
                ctx.symtab.err_type
            } else {
                types::supertype(ctx, ctx.syms[csym].ty)
            };
            // If calling `java.lang.Enum`'s constructor from an enum constructor, prefix
            // the implicit `(String, int)` parameters (`Attr.visitApply` line 2615).
            let mut ctor_arg_types = arg_types;
            if ctx.types[site].tsym.is_some()
                && ctx.types[site].tsym == ctx.types[ctx.symtab.enum_type].tsym
            {
                ctor_arg_types.insert(0, ctx.symtab.int_type);
                ctor_arg_types.insert(0, ctx.symtab.string_type);
            }
            let ctor_pos = if let Some(&first_ta) = typeargs.first() {
                ctx.trees[first_ta].pos.saturating_sub(1)
            } else {
                pos
            };
            let ctor_env = if name == ctx.names._super {
                let mut info = ctx.envs[env].info.clone();
                info.select_super = true;
                ctx.envs.dup(env, tree, info)
            } else {
                env
            };
            let res = resolve::resolve_constructor_full(
                ctx,
                ctor_pos,
                ctor_env,
                site,
                &ctor_arg_types,
                &typearg_types,
                None,
            );
            if let TreeKind::Ident { ref mut sym, .. } = ctx.trees[meth].kind {
                *sym = Some(res.sym);
            }
            ctx.trees[meth].ty = Some(res.mtype);
            if let TreeKind::Apply {
                ref mut varargs_element,
                ..
            } = ctx.trees[tree].kind
            {
                *varargs_element = res.varargs_element;
            }
            check_id_warnings(ctx, pos, env, res.sym);
            check_call_warnings(ctx, pos, env, site, &res, &args, &ctor_arg_types);
            ctx.symtab.void_type
        }

        TreeKind::Select { selected, name, .. } if *name == ctx.names._super => {
            let selected = *selected;
            // Qualified superclass constructor invocation `encl.super(...)`
            let encl_ty = attrib_expr_inner(ctx, selected, env, ctx.symtab.no_type, state);
            let Some(csym) = resolve::encl_class_sym(ctx, env) else {
                return ctx.symtab.err_type;
            };
            let site = types::supertype(ctx, ctx.syms[csym].ty);
            let super_outer = types::enclosing_type(ctx, site);
            if ctx.types[site].tag == TypeTag::Class && ctx.types[super_outer].tag != TypeTag::Class
            {
                let site_str = check::type_display_name(ctx, site);
                ctx.log.error(
                    pos,
                    "compiler.err.illegal.qual.not.icls",
                    vec![site_str.clone()],
                    format!("{site_str} is not an inner class"),
                );
            } else if ctx.types[super_outer].tag == TypeTag::Class
                && ctx.types[encl_ty].tag != TypeTag::Error
            {
                check_assignable(ctx, ctx.trees[selected].pos, encl_ty, super_outer, env);
            }
            let mut sinfo = ctx.envs[env].info.clone();
            sinfo.select_super = true;
            let super_env = ctx.envs.dup(env, tree, sinfo);
            let res = resolve::resolve_constructor_full(
                ctx,
                pos,
                super_env,
                site,
                &arg_types,
                &typearg_types,
                None,
            );
            if let TreeKind::Select { ref mut sym, .. } = ctx.trees[meth].kind {
                *sym = Some(res.sym);
            }
            ctx.trees[meth].ty = Some(res.mtype);
            if let TreeKind::Apply {
                ref mut varargs_element,
                ..
            } = ctx.trees[tree].kind
            {
                *varargs_element = res.varargs_element;
            }
            check_id_warnings(ctx, pos, env, res.sym);
            check_call_warnings(ctx, pos, env, site, &res, &args, &arg_types);
            ctx.symtab.void_type
        }

        TreeKind::Select { selected, name, .. } => {
            let (selected, name) = (*selected, *name);
            let sel_ty =
                attrib_qualifier_expr(ctx, selected, env, KindSelector::VAL_TYP_PCK, state);
            if ctx.types[sel_ty].tag == TypeTag::Error {
                return ctx.symtab.err_type;
            }
            let sel_is_type = is_type_expr(ctx, selected);
            let is_super_select = matches!(
                ctx.trees[tree_info::skip_parens(&ctx.trees, selected)].kind,
                TreeKind::Ident { name: n, .. } | TreeKind::Select { name: n, .. }
                if n == ctx.names._super
            );
            let site = if sel_is_type {
                sel_ty
            } else {
                types::capture(ctx, sel_ty)
            };

            let mut info = ctx.envs[env].info.clone();
            if is_super_select {
                info.select_super = true;
            }
            let call_env = ctx.envs.dup(env, tree, info);
            let meth_pos = ctx.trees[meth].pos;

            let res = resolve::resolve_qualified_method(
                ctx,
                meth_pos,
                call_env,
                site,
                name,
                &arg_types,
                &typearg_types,
                target_pt,
            );

            check_qualified_method_call(
                ctx,
                meth_pos,
                env,
                selected,
                site,
                sel_is_type,
                is_super_select,
                res.sym,
            );

            if let TreeKind::Select { ref mut sym, .. } = ctx.trees[meth].kind {
                *sym = Some(res.sym);
            }
            ctx.trees[meth].ty = Some(res.mtype);
            check_id_warnings(ctx, meth_pos, env, res.sym);
            check_call_warnings(ctx, meth_pos, env, site, &res, &args, &arg_types);

            let is_poly = target_pt.is_some() && typeargs.is_empty() && !res.inf_ctx.is_empty();
            if let TreeKind::Apply {
                ref mut varargs_element,
                ref mut poly_kind,
                ..
            } = ctx.trees[tree].kind
            {
                *varargs_element = res.varargs_element;
                *poly_kind = if is_poly {
                    PolyKind::Poly
                } else {
                    PolyKind::Standalone
                };
            }

            compute_apply_return_type(ctx, res.sym, res.mtype, site, name, &arg_types)
        }

        TreeKind::Ident { name, .. } => {
            let name = *name;
            let call_env = ctx.envs.dup(env, tree, ctx.envs[env].info.clone());
            let meth_pos = ctx.trees[meth].pos;
            let res = resolve::resolve_unqualified_method(
                ctx,
                meth_pos,
                call_env,
                name,
                &arg_types,
                &typearg_types,
                target_pt,
            );

            if let TreeKind::Ident { ref mut sym, .. } = ctx.trees[meth].kind {
                *sym = Some(res.sym);
            }
            ctx.trees[meth].ty = Some(res.mtype);
            check_id_warnings(ctx, meth_pos, env, res.sym);
            check_call_warnings(ctx, meth_pos, env, res.site, &res, &args, &arg_types);

            let is_poly = target_pt.is_some() && typeargs.is_empty() && !res.inf_ctx.is_empty();
            if let TreeKind::Apply {
                ref mut varargs_element,
                ref mut poly_kind,
                ..
            } = ctx.trees[tree].kind
            {
                *varargs_element = res.varargs_element;
                *poly_kind = if is_poly {
                    PolyKind::Poly
                } else {
                    PolyKind::Standalone
                };
            }

            compute_apply_return_type(ctx, res.sym, res.mtype, res.site, name, &arg_types)
        }

        _ => ctx.symtab.err_type,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "qualified method invocation completion for receiver chain"
)]
fn finish_qualified_apply(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    typeargs: Vec<TreeId>,
    meth: TreeId,
    selected: TreeId,
    name: NameId,
    sel_ty: TypeId,
    args: Vec<TreeId>,
    pt: TypeId,
) -> TypeId {
    let mut typearg_types = Vec::with_capacity(typeargs.len());
    for ta in &typeargs {
        typearg_types.push(attrib_type(ctx, *ta, env));
        check_body_type_tree(ctx, *ta, env);
    }

    let mut arg_attr = ArgumentAttr::new();
    let arg_types: Vec<TypeId> = arg_attr
        .attrib_args(ctx, &args, env)
        .into_iter()
        .map(|at| {
            let at = strip_const(ctx, at);
            if ctx.types[at].tag == TypeTag::Class {
                types::capture(ctx, at)
            } else {
                at
            }
        })
        .collect();

    if ctx.types[sel_ty].tag == TypeTag::Error {
        return ctx.symtab.err_type;
    }

    let target_pt = if pt != ctx.symtab.no_type
        && pt != ctx.symtab.unknown_type
        && ctx.types[pt].tag != TypeTag::None
        && ctx.types[pt].tag != TypeTag::Void
    {
        Some(pt)
    } else {
        None
    };

    let sel_is_type = is_type_expr(ctx, selected);
    let is_super_select = matches!(
        ctx.trees[tree_info::skip_parens(&ctx.trees, selected)].kind,
        TreeKind::Ident { name: n, .. } | TreeKind::Select { name: n, .. }
        if n == ctx.names._super
    );
    let site = if sel_is_type {
        sel_ty
    } else {
        types::capture(ctx, sel_ty)
    };

    let mut info = ctx.envs[env].info.clone();
    if is_super_select {
        info.select_super = true;
    }
    let call_env = ctx.envs.dup(env, tree, info);
    let meth_pos = ctx.trees[meth].pos;

    let res = resolve::resolve_qualified_method(
        ctx,
        meth_pos,
        call_env,
        site,
        name,
        &arg_types,
        &typearg_types,
        target_pt,
    );

    check_qualified_method_call(
        ctx,
        meth_pos,
        env,
        selected,
        site,
        sel_is_type,
        is_super_select,
        res.sym,
    );

    if let TreeKind::Select { ref mut sym, .. } = ctx.trees[meth].kind {
        *sym = Some(res.sym);
    }
    ctx.trees[meth].ty = Some(res.mtype);
    check_id_warnings(ctx, meth_pos, env, res.sym);
    check_call_warnings(ctx, meth_pos, env, site, &res, &args, &arg_types);

    let is_poly = target_pt.is_some() && typeargs.is_empty() && !res.inf_ctx.is_empty();
    if let TreeKind::Apply {
        ref mut varargs_element,
        ref mut poly_kind,
        ..
    } = ctx.trees[tree].kind
    {
        *varargs_element = res.varargs_element;
        *poly_kind = if is_poly {
            PolyKind::Poly
        } else {
            PolyKind::Standalone
        };
    }

    compute_apply_return_type(ctx, res.sym, res.mtype, site, name, &arg_types)
}

/// Post-resolution checks for qualified method invocations (`Attr.visitApply` / JLS §15.12.1):
/// non-static from static context, static interface method invocation, direct abstract super calls,
/// and redundant/overridden default superinterface calls (`I.super.m()`).
#[expect(
    clippy::too_many_arguments,
    reason = "shared qualified call checks across attrib_apply and finish_qualified_apply"
)]
fn check_qualified_method_call(
    ctx: &mut CompilerContext<'_>,
    meth_pos: Pos,
    env: EnvId,
    selected: TreeId,
    site: TypeId,
    sel_is_type: bool,
    is_super_select: bool,
    res_sym: SymId,
) {
    if ctx.syms[res_sym].kind != Kind::Mth {
        return;
    }
    if sel_is_type && !ctx.syms[res_sym].is_static() {
        let msig = resolve::format_method_sig_with_tvars(ctx, res_sym, true);
        ctx.log.error(
            meth_pos,
            "compiler.err.non-static.cant.be.ref",
            vec!["kindname.method".to_owned(), msig.clone()],
            format!("non-static method {msig} cannot be referenced from a static context"),
        );
    }
    if ctx.syms[res_sym].is_static()
        && let Some(owner) = ctx.syms[res_sym].owner
        && ctx.syms[owner].is_interface()
        && (!sel_is_type || is_super_select || ctx.types[site].tsym != Some(owner))
    {
        let owner_s = resolve::format_qualified_sym_name(ctx, owner);
        ctx.log.error(
            meth_pos,
            "compiler.err.illegal.static.intf.meth.call",
            vec![owner_s.clone()],
            format!(
                "illegal static interface method call: the receiver expression should be replaced with the type qualifier '{owner_s}'"
            ),
        );
        return;
    }
    if is_super_select
        && (ctx.syms[res_sym].flags & flags::ABSTRACT) != 0
        && (ctx.syms[res_sym].flags & flags::DEFAULT) == 0
    {
        let msig = resolve::format_method_sig_with_tvars(ctx, res_sym, false);
        let owner_s = ctx.syms[res_sym]
            .owner
            .map_or_else(String::new, |o| resolve::format_qualified_sym_name(ctx, o));
        ctx.log.error(
            meth_pos,
            "compiler.err.abstract.cant.be.accessed.directly",
            vec!["kindname.method".to_owned(), msig.clone(), owner_s.clone()],
            format!("abstract method {msig} in {owner_s} cannot be accessed directly"),
        );
        return;
    }
    if is_super_select
        && let TreeKind::Select {
            name: sname,
            sym: Some(isym),
            ..
        } = ctx.trees[tree_info::skip_parens(&ctx.trees, selected)].kind
        && sname == ctx.names._super
        && ctx.syms[isym].is_interface()
    {
        let intf_erased = types::erasure(ctx, ctx.syms[isym].ty);
        // Find innermost enclosing class that implements/extends `isym`.
        let mut cur_env = Some(env);
        let mut target_cls = None;
        while let Some(e) = cur_env {
            if let Some(ec) = resolve::encl_class_sym(ctx, e) {
                let ec_erased = types::erasure(ctx, ctx.syms[ec].ty);
                if ec != isym && types::is_subtype(ctx, ec_erased, intf_erased) {
                    target_cls = Some(ec);
                    break;
                }
            }
            cur_env = ctx.envs[e].outer;
        }
        let Some(cur_cls) = target_cls else {
            return;
        };
        let cur_ty = ctx.syms[cur_cls].ty;
        let mut direct_supers = types::interfaces(ctx, cur_ty);
        let st = types::supertype(ctx, cur_ty);
        if st != ctx.symtab.no_type && ctx.types[st].tag == TypeTag::Class {
            direct_supers.push(st);
        }

        // 1. Redundant or indirect superinterface (`I.super.m()` where another direct supertype `B <: I`).
        for &other in &direct_supers {
            let Some(osym) = ctx.types[other].tsym else {
                continue;
            };
            if osym == isym {
                continue;
            }
            let other_erased = types::erasure(ctx, other);
            if types::is_subtype(ctx, other_erased, intf_erased) {
                let isym_s = resolve::format_qualified_sym_name(ctx, isym);
                let osym_s = resolve::format_qualified_sym_name(ctx, osym);
                ctx.log.error(
                    meth_pos,
                    "compiler.err.illegal.default.super.call",
                    vec![
                        isym_s.clone(),
                        format!("(compiler.misc.redundant.supertype: {isym_s}, {osym_s})"),
                    ],
                    format!(
                        "bad type qualifier {isym_s} in default super call: redundant interface {isym_s} is extended by {osym_s}"
                    ),
                );
                return;
            }
        }

        // 2. Overridden default method (`B.super.m()` where another direct supertype `C` overrides `res_sym`).
        let mname = ctx.syms[res_sym].name;
        for &other in &direct_supers {
            let Some(osym) = ctx.types[other].tsym else {
                continue;
            };
            if osym == isym {
                continue;
            }
            for sup in types::closure(ctx, other) {
                let Some(ssym) = ctx.types[sup].tsym else {
                    continue;
                };
                ctx.complete(ssym);
                let mscope = match &ctx.syms[ssym].detail {
                    SymKind::Class(c) => c.members_field,
                    _ => None,
                };
                let Some(mscope) = mscope else {
                    continue;
                };
                for cand in ctx.scopes.get_symbols_by_name(mscope, mname) {
                    if cand != res_sym
                        && ctx.syms[cand].kind == Kind::Mth
                        && (ctx.syms[cand].flags & (flags::PRIVATE | flags::STATIC)) == 0
                        && types::overrides(ctx, cand, res_sym, cur_cls)
                    {
                        let isym_s = resolve::format_qualified_sym_name(ctx, isym);
                        let osym_s = resolve::format_qualified_sym_name(ctx, osym);
                        let msig = resolve::format_method_sig_with_tvars(ctx, res_sym, false);
                        ctx.log.error(
                            meth_pos,
                            "compiler.err.illegal.default.super.call",
                            vec![
                                isym_s.clone(),
                                format!("(compiler.misc.overridden.default: {msig}, {osym_s})"),
                            ],
                            format!(
                                "bad type qualifier {isym_s} in default super call: method {msig} is overridden in {osym_s}"
                            ),
                        );
                        return;
                    }
                }
            }
        }
    }
}

/// Compute the final expression type of a method call (JLS §15.12.2.6 + `Object.getClass()` rule).
fn compute_apply_return_type(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    mtype: TypeId,
    site: TypeId,
    name: NameId,
    argtypes: &[TypeId],
) -> TypeId {
    if ctx.syms[sym].kind != Kind::Mth || ctx.types[mtype].tag == TypeTag::Error {
        return ctx.symtab.err_type;
    }

    // JLS §15.12.2.6 / §4.3.2: `x.getClass()` has return type `Class<? extends |X|>`
    if name == ctx.names.get_class && argtypes.is_empty() && site != ctx.symtab.no_type {
        let erased_site = types::erasure(ctx, site);
        let class_sym = ctx.types[ctx.symtab.class_type]
            .tsym
            .unwrap_or(ctx.symtab.no_symbol);
        let wc = ctx.types.alloc_wildcard(
            erased_site,
            BoundKind::Extends,
            ctx.symtab.bound_class,
            None,
        );
        return ctx
            .types
            .alloc_class(ctx.symtab.no_type, vec![wc], class_sym);
    }

    // Array `clone()` returns the exact array type (JLS §10.7)
    if name == ctx.names.clone && argtypes.is_empty() && ctx.types[site].tag == TypeTag::Array {
        return site;
    }

    let ret = types::return_type(ctx, mtype);
    if ret == ctx.symtab.no_type {
        ctx.symtab.err_type
    } else {
        types::capture(ctx, ret)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "object creation expression attribution"
)]
fn attrib_new_class(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    encl: Option<TreeId>,
    typeargs: Vec<TreeId>,
    clazz: TreeId,
    args: Vec<TreeId>,
    def: Option<TreeId>,
    pt: TypeId,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;

    // 1. Attribute optional enclosing instance expression (`encl.new Inner(...)`)
    let encl_ty = encl.map(|e| attrib_expr_inner(ctx, e, env, ctx.symtab.no_type, state));

    // 2. Attribute explicit constructor type arguments
    let mut typearg_types = Vec::with_capacity(typeargs.len());
    for ta in &typeargs {
        typearg_types.push(attrib_type(ctx, *ta, env));
        check_body_type_tree(ctx, *ta, env);
    }

    let is_diamond = deferred_attr::is_diamond(ctx, clazz);

    let is_enum_const_init = match ctx.trees[ctx.envs[env].tree].kind {
        TreeKind::VarDecl { mods, init, .. } => {
            (tree_info::flags(&ctx.trees, mods) & flags::ENUM) != 0 && init == Some(tree)
        }
        _ => false,
    };

    // 3. Attribute class type (handling qualified `encl.new Inner` member lookup,
    //    and `Attr.attribIdentAsEnumType` for enum constant initializers).
    let mut clazz_ty = if is_enum_const_init
        && let TreeKind::ClassDecl {
            sym: Some(csym), ..
        } = ctx.trees[ctx.envs[env].encl_class].kind
    {
        let cty = ctx.syms[csym].ty;
        ctx.trees[clazz].ty = Some(cty);
        if let TreeKind::Ident { ref mut sym, .. } = ctx.trees[clazz].kind {
            *sym = Some(csym);
        }
        cty
    } else if let Some(ety) = encl_ty {
        attrib_qualified_inner_type(ctx, clazz, ety, env, is_diamond)
    } else {
        attrib_type_inner(ctx, clazz, env, is_diamond)
    };
    check_body_type_tree(ctx, clazz, env);

    if ctx.types[clazz_ty].tag == TypeTag::Error {
        return ctx.symtab.err_type;
    }

    if ctx.types[clazz_ty].tag == TypeTag::TypeVar {
        let found_s = check::type_display_name(ctx, clazz_ty);
        ctx.log.error(
            ctx.trees[clazz].pos,
            "compiler.err.type.found.req",
            vec![found_s.clone(), "kindname.class".to_owned()],
            format!("unexpected type: required class, found type parameter {found_s}"),
        );
        return ctx.symtab.err_type;
    }

    // JLS §8.9 / `Attr.visitNewClass`: enum types may not be explicitly instantiated.
    if let Some(csym) = ctx.types[clazz_ty].tsym
        && (ctx.syms[csym].flags & flags::ENUM) != 0
        && !is_enum_const_init
    {
        ctx.log.error(
            pos,
            "compiler.err.enum.cant.be.instantiated",
            Vec::new(),
            "enum classes may not be instantiated".to_owned(),
        );
    } else if def.is_none()
        && !is_enum_const_init
        && let Some(csym) = ctx.types[clazz_ty].tsym
        && (ctx.syms[csym].flags & (flags::ABSTRACT | flags::INTERFACE)) != 0
    {
        let cname = resolve::format_sym_name(ctx, csym);
        ctx.log.error(
            pos,
            "compiler.err.abstract.cant.be.instantiated",
            vec![cname.clone()],
            format!("{cname} is abstract; cannot be instantiated"),
        );
    }

    // Check implicit enclosing instance for unqualified `new Inner(...)` (`Attr.checkNewInnerClass`).
    if encl.is_none() {
        let outer_ty = types::enclosing_type(ctx, clazz_ty);
        if ctx.types[outer_ty].tag == TypeTag::Class
            && let Some(outer_sym) = ctx.types[outer_ty].tsym
        {
            resolve::check_enclosing_instance(ctx, pos, env, outer_sym);
        }
    }

    // 4. Attribute arguments via `ArgumentAttr` with JLS §15.12.2.1 capture conversion
    // (before entering `def`, matching javac `Attr.visitNewClass` so anonymous classes nested
    // inside constructor arguments receive lower `$N` numbers than the outer anonymous class).
    let mut arg_attr = ArgumentAttr::new();
    let arg_types: Vec<TypeId> = arg_attr
        .attrib_args(ctx, &args, env)
        .into_iter()
        .map(|at| {
            let at = strip_const(ctx, at);
            if ctx.types[at].tag == TypeTag::Class {
                types::capture(ctx, at)
            } else {
                at
            }
        })
        .collect();

    let target_pt = if pt != ctx.symtab.no_type
        && pt != ctx.symtab.unknown_type
        && ctx.types[pt].tag != TypeTag::None
        && ctx.types[pt].tag != TypeTag::Void
    {
        Some(pt)
    } else {
        None
    };

    // Match OpenJDK 25 `Attr.visitNewClass` lines 2821 / 2905 / 2918:
    // non-poly args were already attributed (and any non-diamond inner anonymous classes inside
    // them already received lower `$N` numbers during `attrib_args`), whereas deferred poly args
    // (like `new Box<>(42) {}` inside `new Box<Box<Integer>>(new Box<>(42) {}) {}`) are checked
    // inside `visitAnonymousClassDefinition` AFTER the outer anonymous class is entered.
    let pre_entered_anon: Option<(TypeId, SymId)> = if let Some(anon_def) = def
        && !ctx.envs[env].info.is_speculative
    {
        if let TreeKind::ClassDecl {
            sym: Some(existing),
            ..
        } = ctx.trees[anon_def].kind
        {
            Some((ctx.syms[existing].ty, existing))
        } else {
            let nc_info = ctx.envs[env].info.clone();
            let nc_env = ctx.envs.dup(env, tree, nc_info);
            enter::class_enter(ctx, anon_def, Some(nc_env))
                .and_then(|ty| ctx.types[ty].tsym.map(|s| (ty, s)))
        }
    } else {
        None
    };

    // 5. Resolve constructor (with diamond inference if `<>`).
    // Per JLS §6.6.2.2 / `Attr.visitNewClass`, an anonymous subclass (`def.is_some()`) invokes its
    // superclass constructor with `select_super = true` so `protected` superclass constructors are accessible.
    let rs_env = if def.is_some() {
        let mut rs_info = ctx.envs[env].info.clone();
        rs_info.select_super = true;
        ctx.envs.dup(env, tree, rs_info)
    } else {
        env
    };
    let is_anon_intf = def.is_some()
        && ctx.types[clazz_ty]
            .tsym
            .is_some_and(|s| ctx.syms[s].is_interface());
    let res = if is_anon_intf {
        // Anonymous class implementing an interface calls `Object()` constructor; if diamond `<>`
        // (e.g. `new Supplier<>() { ... }` or `new BeanObjectProvider<>() { ... }` assigned to
        // superinterface `ObjectProvider<T>`), infer interface type arguments from target `pt`.
        if is_diamond
            && let Some(tpt) = target_pt
            && let Some(intf_sym) = ctx.types[clazz_ty].tsym
        {
            if let Some(sup) = types::as_super(ctx, tpt, intf_sym)
                && !types::is_raw(ctx, sup)
            {
                clazz_ty = sup;
                ctx.trees[clazz].ty = Some(clazz_ty);
            } else {
                ctx.complete(intf_sym);
                let decl_ty = ctx.syms[intf_sym].ty;
                let intf_tvars = types::type_args(ctx, decl_ty);
                if !intf_tvars.is_empty() {
                    let fresh_tvars: Vec<TypeId> = intf_tvars
                        .iter()
                        .map(|&tv| {
                            let name = ctx.types[tv]
                                .tsym
                                .map_or(ctx.names.empty, |s| ctx.syms[s].name);
                            let tsym = ctx.syms.alloc(SymData {
                                kind: Kind::Typ,
                                flags: 0,
                                name,
                                owner: Some(intf_sym),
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
                    for (&old_tv, &new_tv) in intf_tvars.iter().zip(fresh_tvars.iter()) {
                        let ub = types::upper_bound(ctx, old_tv);
                        let new_ub = types::subst(ctx, ub, &intf_tvars, &fresh_tvars);
                        if let TypeKind::TypeVar { ref mut bound, .. } = ctx.types[new_tv].kind {
                            *bound = Some(new_ub);
                        }
                    }
                    let fresh_decl_ty = types::subst(ctx, decl_ty, &intf_tvars, &fresh_tvars);
                    let synth_base = ctx.types.alloc_method(
                        Vec::new(),
                        fresh_decl_ty,
                        Vec::new(),
                        ctx.symtab.method_class,
                    );
                    let synth_forall = ctx.types.alloc_forall(fresh_tvars, synth_base);
                    if let Ok((inst_mt, _)) = infer::instantiate_method(
                        ctx,
                        synth_forall,
                        &[],
                        &[],
                        Some(tpt),
                        false,
                        false,
                        None,
                        None,
                    ) {
                        let inferred = types::return_type(ctx, inst_mt);
                        if !types::is_erroneous(ctx, inferred) {
                            clazz_ty = inferred;
                            ctx.trees[clazz].ty = Some(clazz_ty);
                        }
                    }
                }
            }
        }
        resolve::resolve_constructor_full(
            ctx,
            pos,
            rs_env,
            ctx.symtab.object_type,
            &arg_types,
            &typearg_types,
            None,
        )
    } else if is_diamond {
        let (inferred_ty, res) = resolve::find_diamond(
            ctx,
            pos,
            rs_env,
            clazz_ty,
            &arg_types,
            &typearg_types,
            target_pt,
        );
        clazz_ty = inferred_ty;
        ctx.trees[clazz].ty = Some(clazz_ty);
        res
    } else {
        resolve::resolve_constructor_full(
            ctx,
            pos,
            rs_env,
            clazz_ty,
            &arg_types,
            &typearg_types,
            None,
        )
    };

    // Record resolved constructor BEFORE entering anonymous class body so
    // `type_enter::build_default_constructor` can inspect `NewClass.constructor` / `constructor_type`.
    check_id_warnings(ctx, pos, env, res.sym);
    check_call_warnings(ctx, pos, env, clazz_ty, &res, &args, &arg_types);
    if let TreeKind::NewClass {
        ref mut constructor,
        ref mut constructor_type,
        ref mut varargs_element,
        ref mut poly_kind,
        ..
    } = ctx.trees[tree].kind
    {
        *constructor = Some(res.sym);
        *constructor_type = Some(res.mtype);
        *varargs_element = res.varargs_element;
        *poly_kind = if is_diamond && target_pt.is_some() {
            PolyKind::Poly
        } else {
            PolyKind::Standalone
        };
    }

    // 6. Anonymous class body (`new Foo(...) { ... }`): Enter -> complete -> attribClass.
    // Never enter an anonymous class during speculative attribution (avoids permanently
    // consuming anonymous class numbers like `$2` -> `$3`, matching javac `Attr.visitNewClass`).

    if let Some(anon_def) = def
        && !ctx.envs[env].info.is_speculative
    {
        // Attach superclass/superinterface AST to anonymous class decl if not already set
        let super_is_intf = ctx.types[clazz_ty]
            .tsym
            .is_some_and(|s| ctx.syms[s].is_interface());
        if let TreeKind::ClassDecl {
            ref mut extending,
            ref mut implementing,
            ..
        } = ctx.trees[anon_def].kind
        {
            if super_is_intf {
                if implementing.is_empty() {
                    implementing.push(clazz);
                }
            } else if extending.is_none() {
                *extending = Some(clazz);
            }
        }
        if !ctx.envs[env].info.is_speculative {
            // JLS §15.9.3: enclosing instance type of an anonymous class must be denotable
            if let Some(ety) = encl_ty {
                let cap_encl = if ctx.types[ety].tag == TypeTag::Class {
                    types::capture(ctx, ety)
                } else {
                    ety
                };
                if type_is_non_denotable(ctx, cap_encl) {
                    let ety_str = check::type_display_name(ctx, cap_encl);
                    ctx.log.error(
                        ctx.trees[clazz].pos,
                        "compiler.err.enclosing.class.type.non.denotable",
                        vec![ety_str.clone()],
                        format!("enclosing class type {ety_str} is non-denotable"),
                    );
                }
            }
            if is_diamond {
                check_accessible_type(ctx, ctx.trees[clazz].pos, env, clazz_ty);
                if type_is_non_denotable(ctx, clazz_ty) {
                    let cty_str = check::type_display_name(ctx, clazz_ty);
                    ctx.log.error(
                        ctx.trees[clazz].pos,
                        "compiler.err.cant.apply.diamond.1",
                        vec![cty_str.clone()],
                        format!(
                            "cannot infer type arguments for {cty_str}: non-denotable inferred type"
                        ),
                    );
                }
            }
        }
        let entered_anon = pre_entered_anon.or_else(|| {
            let nc_info = ctx.envs[env].info.clone();
            let nc_env = ctx.envs.dup(env, tree, nc_info);
            enter::class_enter(ctx, anon_def, Some(nc_env))
                .and_then(|ty| ctx.types[ty].tsym.map(|s| (ty, s)))
        });
        if let Some((anon_ty, anon_sym)) = entered_anon {
            if let Some(&anon_cenv) = ctx.type_envs.get(&anon_sym) {
                ctx.envs[anon_cenv].info.is_ctor_prologue = false;
                ctx.envs[anon_cenv].info.is_self_call = false;
            }
            fixup_local_or_anon_outer_type(ctx, anon_sym, env);
            ctx.complete(anon_sym);
            attrib_class(ctx, pos, anon_sym);
            if is_diamond && !ctx.envs[env].info.is_speculative {
                check_anonymous_diamond_methods(ctx, anon_def, anon_sym);
            }
            anon_ty
        } else {
            clazz_ty
        }
    } else {
        clazz_ty
    }
}

/// Check whether `ty` contains a non-denotable type (captured wildcard, intersection type, or
/// anonymous class) per JLS §15.9.3 (`Types.isDenotable` / `Attr.visitNewClass`).
fn type_is_non_denotable(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    type_is_non_denotable_rec(ctx, ty, 0)
}

fn type_is_non_denotable_rec(ctx: &CompilerContext<'_>, ty: TypeId, depth: usize) -> bool {
    if depth >= 32 {
        return false;
    }
    if types::is_compound(ctx, ty) {
        return true;
    }
    match &ctx.types[ty].kind {
        TypeKind::Captured { .. } => true,
        TypeKind::Class(c) => {
            if c.outer_field != ctx.symtab.no_type
                && ctx.types[c.outer_field].tag == TypeTag::Class
                && type_is_non_denotable_rec(ctx, c.outer_field, depth + 1)
            {
                return true;
            }
            c.typarams_field
                .iter()
                .any(|&ta| type_is_non_denotable_rec(ctx, ta, depth + 1))
        }
        TypeKind::Array { elemtype } => type_is_non_denotable_rec(ctx, *elemtype, depth + 1),
        TypeKind::Wildcard { ty: wty, .. } => type_is_non_denotable_rec(ctx, *wty, depth + 1),
        _ => false,
    }
}

/// JLS §15.9.5.1: In an anonymous class with diamond `<>`, every non-private instance method
/// declared in the body must override a method of a supertype.
fn check_anonymous_diamond_methods(
    ctx: &mut CompilerContext<'_>,
    anon_def: TreeId,
    anon_sym: SymId,
) {
    let defs = match &ctx.trees[anon_def].kind {
        TreeKind::ClassDecl { defs, .. } => defs.clone(),
        _ => return,
    };
    let anon_ty = ctx.syms[anon_sym].ty;
    let supers = types::closure(ctx, anon_ty);
    for def in defs {
        let TreeKind::MethodDecl {
            name,
            sym: Some(msym),
            ..
        } = ctx.trees[def].kind
        else {
            continue;
        };
        if name == ctx.names.init
            || (ctx.syms[msym].flags & (flags::PRIVATE | flags::STATIC | flags::SYNTHETIC)) != 0
        {
            continue;
        }
        let mut overrides_any = false;
        for &sup in &supers {
            let Some(sup_sym) = ctx.types[sup].tsym else {
                continue;
            };
            if sup_sym == anon_sym {
                continue;
            }
            ctx.complete(sup_sym);
            let mscope = match &ctx.syms[sup_sym].detail {
                SymKind::Class(c) => c.members_field,
                _ => None,
            };
            let Some(mscope) = mscope else {
                continue;
            };
            for super_m in ctx.scopes.get_symbols_by_name(mscope, name) {
                if ctx.syms[super_m].kind == Kind::Mth
                    && (ctx.syms[super_m].flags & (flags::PRIVATE | flags::STATIC)) == 0
                    && types::overrides(ctx, msym, super_m, anon_sym)
                {
                    overrides_any = true;
                    break;
                }
            }
            if overrides_any {
                break;
            }
        }
        if !overrides_any {
            let msig = resolve::format_method_sig_with_tvars(ctx, msym, false);
            ctx.log.error(
                ctx.trees[def].pos,
                "compiler.err.anonymous.diamond.method.does.not.override.superclass",
                vec![msig.clone()],
                format!("method {msig} does not override or implement a method from a supertype"),
            );
        }
    }
}

/// Adjust a local or anonymous class's `outer_field` and `NOOUTERTHIS` flag for static contexts
/// and early construction contexts (`is_self_call` / `is_ctor_prologue`, JEP 513 / OpenJDK
/// `Enter.visitClassDef`).
fn fixup_local_or_anon_outer_type(ctx: &mut CompilerContext<'_>, csym: SymId, env: EnvId) {
    if (ctx.syms[csym].flags & (flags::STATIC | flags::INTERFACE | flags::ENUM | flags::RECORD))
        != 0
    {
        return;
    }
    let mut cur_env = Some(env);
    let mut static_only = false;
    let mut early_classes: Vec<SymId> = Vec::new();
    let mut chosen_outer: Option<SymId> = None;

    while let Some(e) = cur_env {
        if ctx.envs[e].outer.is_none() {
            break;
        }
        if resolve::is_static_env(ctx, e) {
            static_only = true;
        }
        let ec = match ctx.trees[ctx.envs[e].encl_class].kind {
            TreeKind::ClassDecl { sym: Some(s), .. } => Some(s),
            _ => None,
        };
        if let Some(ec_sym) = ec {
            if (ctx.envs[e].info.is_self_call || ctx.envs[e].info.is_ctor_prologue)
                && !early_classes.contains(&ec_sym)
            {
                early_classes.push(ec_sym);
            }
            if !early_classes.contains(&ec_sym) {
                if !static_only {
                    chosen_outer = Some(ec_sym);
                }
                break;
            }
            if ctx.syms[ec_sym].is_static()
                || (ctx.syms[ec_sym].flags & flags::NOOUTERTHIS) != 0
                || ctx.syms[ec_sym].is_interface()
            {
                static_only = true;
            }
        }
        cur_env = ctx.envs[e].outer;
    }

    let cty = ctx.syms[csym].ty;
    if let Some(outer_sym) = chosen_outer {
        let outer_ty = ctx.syms[outer_sym].ty;
        if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
            ct.outer_field = outer_ty;
        }
    } else {
        ctx.syms[csym].flags |= flags::NOOUTERTHIS;
        let no_ty = ctx.symtab.no_type;
        if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
            ct.outer_field = no_ty;
        }
    }
}

/// Attribute `clazz` in a qualified inner-class instantiation `encl.new Inner<T>(...)`.
fn attrib_qualified_inner_type(
    ctx: &mut CompilerContext<'_>,
    clazz: TreeId,
    encl_ty: TypeId,
    env: EnvId,
    is_diamond: bool,
) -> TypeId {
    let pos = ctx.trees[clazz].pos;
    match ctx.trees[clazz].kind.clone() {
        TreeKind::Ident { name, .. } => {
            let found = resolve::find_ident_in_type(ctx, env, encl_ty, name, KindSelector::TYP);
            let sym = if ctx.syms[found].kind == Kind::Typ {
                found
            } else {
                resolve::access_base(ctx, found, pos, encl_ty, name, true, &[], &[])
            };
            if let TreeKind::Ident { sym: ref mut s, .. } = ctx.trees[clazz].kind {
                *s = Some(sym);
            }
            if ctx.syms[sym].kind != Kind::Typ {
                ctx.symtab.err_type
            } else {
                let decl = ctx.syms[sym].ty;
                let decl_encl = types::enclosing_type(ctx, decl);
                let norm_encl = ctx.types[decl_encl]
                    .tsym
                    .and_then(|osym| types::as_enclosing_super(ctx, encl_ty, osym))
                    .unwrap_or(encl_ty);
                let targs = if is_diamond {
                    types::type_args(ctx, decl)
                } else {
                    Vec::new()
                };
                let ty = ctx.types.alloc_class(norm_encl, targs, sym);
                ctx.trees[clazz].ty = Some(ty);
                ty
            }
        }
        TreeKind::TypeApply {
            clazz: inner_clazz,
            arguments,
        } => {
            let base = attrib_qualified_inner_type(ctx, inner_clazz, encl_ty, env, true);
            if arguments.is_empty() || ctx.types[base].tag == TypeTag::Error {
                ctx.trees[clazz].ty = Some(base);
                return base;
            }
            let mut targs = Vec::with_capacity(arguments.len());
            for a in arguments {
                targs.push(attrib_type(ctx, a, env));
            }
            if let Some(tsym) = ctx.types[base].tsym {
                let norm_encl = types::enclosing_type(ctx, base);
                let ty = ctx.types.alloc_class(norm_encl, targs, tsym);
                ctx.trees[clazz].ty = Some(ty);
                ty
            } else {
                ctx.symtab.err_type
            }
        }
        TreeKind::AnnotatedType {
            underlying_type, ..
        } => {
            let ty = attrib_qualified_inner_type(ctx, underlying_type, encl_ty, env, is_diamond);
            ctx.trees[clazz].ty = Some(ty);
            ty
        }
        _ => attrib_type_inner(ctx, clazz, env, is_diamond),
    }
}

fn tree_contains_diamond_type(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    match &ctx.trees[tree].kind {
        TreeKind::TypeApply { clazz, arguments } => {
            arguments.is_empty() || tree_contains_diamond_type(ctx, *clazz)
        }
        TreeKind::TypeArray { elemtype } => tree_contains_diamond_type(ctx, *elemtype),
        TreeKind::AnnotatedType {
            underlying_type, ..
        } => tree_contains_diamond_type(ctx, *underlying_type),
        TreeKind::Select { selected, .. } => tree_contains_diamond_type(ctx, *selected),
        _ => false,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "array creation and initializer attribution"
)]
fn attrib_new_array(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    elemtype: Option<TreeId>,
    dims: Vec<TreeId>,
    elems: Option<Vec<TreeId>>,
    pt: TypeId,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;
    let int_t = ctx.symtab.int_type;
    for d in &dims {
        let dty = attrib_expr_inner(ctx, *d, env, int_t, state);
        check_assignable(ctx, ctx.trees[*d].pos, dty, int_t, env);
    }

    let (arr_ty, elem_pt) = if let Some(et_tree) = elemtype {
        let has_diamond = tree_contains_diamond_type(ctx, et_tree);
        let base = attrib_type(ctx, et_tree, env);
        check_body_type_tree(ctx, et_tree, env);
        if has_diamond {
            ctx.log.error(
                ctx.trees[et_tree].pos,
                "compiler.err.cannot.create.array.with.diamond",
                Vec::new(),
                "cannot create array with '<>'".to_owned(),
            );
        } else if ctx.types[base].tag != TypeTag::Error && !types::is_reifiable(ctx, base) {
            ctx.log.error(
                ctx.trees[et_tree].pos,
                "compiler.err.generic.array.creation",
                Vec::new(),
                "generic array creation".to_owned(),
            );
        }
        let ndims = if !dims.is_empty() { dims.len() } else { 1 };
        let mut t = base;
        for _ in 0..ndims {
            t = types::make_array_type(ctx, t);
        }
        let ep = types::elemtype(ctx, t).unwrap_or(base);
        (t, ep)
    } else {
        // Bare array initializer `{ e1, e2, ... }`: element type comes from target `pt`
        if let Some(ep) = types::elemtype(ctx, pt) {
            (pt, ep)
        } else {
            ctx.log.error(
                pos,
                "compiler.err.illegal.initializer.for.type",
                Vec::new(),
                "illegal initializer for non-array type".to_owned(),
            );
            (ctx.symtab.err_type, ctx.symtab.err_type)
        }
    };

    if let Some(elem_trees) = elems {
        for el in elem_trees {
            let ety = attrib_expr_inner(ctx, el, env, elem_pt, state);
            check_assignable(ctx, ctx.trees[el].pos, ety, elem_pt, env);
        }
    }

    arr_ty
}

// ============================================================================
// Conditional & Switch Expression Attribution (Standalone & Poly)
// ============================================================================

#[expect(
    clippy::too_many_arguments,
    reason = "JLS 15.25 conditional expression attribution"
)]
fn attrib_conditional(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    cond: TreeId,
    truepart: TreeId,
    falsepart: TreeId,
    pt: TypeId,
    state: &mut AttrState,
) -> TypeId {
    let bool_t = ctx.symtab.boolean_type;
    let cond_ty = attrib_expr_inner(ctx, cond, env, bool_t, state);
    check_assignable(ctx, ctx.trees[cond].pos, cond_ty, bool_t, env);
    let cond_bindings = std::mem::take(&mut state.last_bindings);

    let true_env = enter_bindings_env(ctx, env, truepart, &cond_bindings.bindings_when_true);
    let false_env = enter_bindings_env(ctx, env, falsepart, &cond_bindings.bindings_when_false);

    // Poly conditional (JLS §15.25.3): reference conditional in assignment/invocation context.
    // Use `is_poly_branch` so standalone non-generic calls like `Integer.valueOf(1)` do NOT force
    // `branches_poly = true` before `cond_type` checks `isBooleanOrNumeric`!
    let is_poly_branch = |ctx: &mut CompilerContext<'_>, branch: TreeId, benv: EnvId| -> bool {
        let inner = tree_info::skip_parens(&ctx.trees, branch);
        match ctx.trees[inner].kind.clone() {
            TreeKind::Apply { typeargs, .. } => {
                typeargs.is_empty() && deferred_attr::is_poly_apply_speculative(ctx, branch, benv)
            }
            _ => deferred_attr::is_poly_expression(ctx, branch),
        }
    };
    let has_ref_pt =
        pt != ctx.symtab.no_type && pt != ctx.symtab.unknown_type && types::is_reference(ctx, pt);
    let branches_poly =
        is_poly_branch(ctx, truepart, true_env) || is_poly_branch(ctx, falsepart, false_env);

    if has_ref_pt && branches_poly {
        let t_ty = attrib_expr_inner(ctx, truepart, true_env, pt, state);
        let t_bindings = std::mem::take(&mut state.last_bindings);
        let f_ty = attrib_expr_inner(ctx, falsepart, false_env, pt, state);
        let f_bindings = std::mem::take(&mut state.last_bindings);

        if !state.lambda_returns.is_empty() {
            check_lambda_nested_return_assignable(
                ctx,
                ctx.trees[truepart].pos,
                t_ty,
                pt,
                "compiler.misc.incompatible.type.in.conditional",
                env,
            );
            check_lambda_nested_return_assignable(
                ctx,
                ctx.trees[falsepart].pos,
                f_ty,
                pt,
                "compiler.misc.incompatible.type.in.conditional",
                env,
            );
        } else {
            check_assignable(ctx, ctx.trees[truepart].pos, t_ty, pt, env);
            check_assignable(ctx, ctx.trees[falsepart].pos, f_ty, pt, env);
        }

        state.last_bindings = MatchBindingsComputer::conditional(
            ctx,
            ctx.trees[tree].pos,
            &cond_bindings,
            &t_bindings,
            &f_bindings,
        );
        if let TreeKind::Conditional {
            ref mut poly_kind, ..
        } = ctx.trees[tree].kind
        {
            *poly_kind = PolyKind::Poly;
        }
        return pt;
    }

    let branch_pt = if has_ref_pt { pt } else { ctx.symtab.no_type };
    let t_ty = attrib_expr_inner(ctx, truepart, true_env, branch_pt, state);
    let t_bindings = std::mem::take(&mut state.last_bindings);
    let f_ty = attrib_expr_inner(ctx, falsepart, false_env, branch_pt, state);
    let f_bindings = std::mem::take(&mut state.last_bindings);

    state.last_bindings = MatchBindingsComputer::conditional(
        ctx,
        ctx.trees[tree].pos,
        &cond_bindings,
        &t_bindings,
        &f_bindings,
    );

    let res_ty = cond_type(ctx, t_ty, f_ty, pt, tree, branches_poly);

    // If `cond_type` classified this reference conditional as `PolyKind::Poly` (even when
    // its branches were standalone expressions like `flag ? src : any`), check both branches
    // against `pt` using `conditionalContext` (matching javac `Attr.visitConditional`).
    if matches!(
        ctx.trees[tree].kind,
        TreeKind::Conditional {
            poly_kind: PolyKind::Poly,
            ..
        }
    ) {
        if !state.lambda_returns.is_empty() {
            check_lambda_nested_return_assignable(
                ctx,
                ctx.trees[truepart].pos,
                t_ty,
                pt,
                "compiler.misc.incompatible.type.in.conditional",
                env,
            );
            check_lambda_nested_return_assignable(
                ctx,
                ctx.trees[falsepart].pos,
                f_ty,
                pt,
                "compiler.misc.incompatible.type.in.conditional",
                env,
            );
        } else {
            check_assignable(ctx, ctx.trees[truepart].pos, t_ty, pt, env);
            check_assignable(ctx, ctx.trees[falsepart].pos, f_ty, pt, env);
        }
    }

    // Constant folding for conditional expressions (JLS §15.28)
    if let Some(ConstValue::Int(cv)) = ctx.types[cond_ty].metadata.const_value
        && ctx.types[t_ty].metadata.const_value.is_some()
        && ctx.types[f_ty].metadata.const_value.is_some()
    {
        let chosen = if cv != 0 { t_ty } else { f_ty };
        return const_fold::coerce(ctx, chosen, res_ty);
    }

    res_ty
}

/// JLS §15.25 conditional expression type calculation (`Attr.condType`).
fn cond_type(
    ctx: &mut CompilerContext<'_>,
    t1: TypeId,
    t2: TypeId,
    pt: TypeId,
    tree: TreeId,
    branches_poly: bool,
) -> TypeId {
    if ctx.types[t1].tag == TypeTag::Error || ctx.types[t2].tag == TypeTag::Error {
        return ctx.symtab.err_type;
    }
    let tag1 = ctx.types[t1].tag;
    let tag2 = ctx.types[t2].tag;

    // 1. Same primitive type
    if tag1 == tag2 && tag1.is_primitive() {
        return ctx.symtab.primitive_type(tag1).unwrap_or(t1);
    }
    // 2. Boolean conditional (primitive + boxed Boolean; `Boolean : Boolean` is a reference
    //    conditional per JLS §15.25.1 / `Attr.condType`, NOT unboxed `boolean`).
    //    Per JLS §15.25, if either operand is a poly expression (`branches_poly`), the conditional
    //    is ALWAYS a reference conditional expression, never boolean or numeric.
    if !branches_poly {
        let u1 = types::unboxed_type_or_type(ctx, t1);
        let u2 = types::unboxed_type_or_type(ctx, t2);
        if (tag1.is_primitive() || tag2.is_primitive())
            && ctx.types[u1].tag == TypeTag::Boolean
            && ctx.types[u2].tag == TypeTag::Boolean
        {
            return ctx.symtab.boolean_type;
        }
        // 3. Numeric conditional (JLS §15.25.2; same boxed numeric type like `Integer : Integer`
        //    stays a reference conditional per JLS §15.25.1)
        if (tag1.is_primitive() || tag2.is_primitive() || !types::is_same_type(ctx, t1, t2))
            && ctx.types[u1].tag.is_numeric()
            && ctx.types[u2].tag.is_numeric()
        {
            let ut1 = ctx.types[u1].tag;
            let ut2 = ctx.types[u2].tag;
            if (ut1 == TypeTag::Byte && ut2 == TypeTag::Short)
                || (ut1 == TypeTag::Short && ut2 == TypeTag::Byte)
            {
                return ctx.symtab.short_type;
            }
            if ut1 == TypeTag::Int
                && matches!(ut2, TypeTag::Byte | TypeTag::Short | TypeTag::Char)
                && let Some(ConstValue::Int(v)) = ctx.types[t1].metadata.const_value
                && ut2.check_range(v)
            {
                return ctx.symtab.primitive_type(ut2).unwrap_or(u2);
            }
            if ut2 == TypeTag::Int
                && matches!(ut1, TypeTag::Byte | TypeTag::Short | TypeTag::Char)
                && let Some(ConstValue::Int(v)) = ctx.types[t2].metadata.const_value
                && ut1.check_range(v)
            {
                return ctx.symtab.primitive_type(ut1).unwrap_or(u1);
            }
            return operators::binary_promotion(ctx, u1, u2);
        }
    }
    // 4. Reference conditional (JLS §15.25.3): standalone if both branches are boolean/numeric
    // (primitive, boxed primitive, or null literal), matching javac `Attr.isBooleanOrNumeric`.
    let standalone_branch = |ctx: &mut CompilerContext<'_>, t: TypeId| -> bool {
        let tag = ctx.types[t].tag;
        if tag == TypeTag::Bot {
            return true;
        }
        if tag == TypeTag::TypeVar || types::is_erroneous(ctx, t) {
            return false;
        }
        let u = types::unboxed_type_or_type(ctx, t);
        ctx.types[u].tag.is_primitive()
    };
    let both_standalone = standalone_branch(ctx, t1) && standalone_branch(ctx, t2);
    if pt != ctx.symtab.no_type
        && pt != ctx.symtab.unknown_type
        && types::is_reference(ctx, pt)
        && !both_standalone
    {
        if let TreeKind::Conditional {
            ref mut poly_kind, ..
        } = ctx.trees[tree].kind
        {
            *poly_kind = PolyKind::Poly;
        }
        return pt;
    }
    let b1 = types::boxed_type_or_type(ctx, t1);
    let b2 = types::boxed_type_or_type(ctx, t2);
    if ctx.types[b1].tag == TypeTag::Bot {
        return b2;
    }
    if ctx.types[b2].tag == TypeTag::Bot {
        return b1;
    }
    if types::is_same_type(ctx, b1, b2) {
        return b1;
    }
    types::lub(ctx, &[b1, b2])
}

fn attrib_switch_expression(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    selector: TreeId,
    cases: Vec<TreeId>,
    pt: TypeId,
    state: &mut AttrState,
) -> TypeId {
    let sel_ty = attrib_expr_inner(ctx, selector, env, ctx.symtab.no_type, state);
    let has_pt = pt != ctx.symtab.no_type
        && pt != ctx.symtab.unknown_type
        && ctx.types[pt].tag != TypeTag::None
        && ctx.types[pt].tag != TypeTag::Void;

    let invocation_strict = ctx.envs[env].info.invocation_strict;
    let body_env = if invocation_strict.is_some() {
        let mut info = ctx.envs[env].info.clone();
        info.invocation_strict = None;
        ctx.envs.dup(env, tree, info)
    } else {
        env
    };

    state.switch_exprs.push(SwitchExprFrame {
        tree,
        pt: has_pt.then_some(pt),
        invocation_strict,
        yielded_types: Vec::new(),
    });

    let (pattern_switch, has_total) = attrib_switch_cases(ctx, &cases, sel_ty, body_env, state);
    let frame = state.switch_exprs.pop().unwrap();

    if let TreeKind::SwitchExpression {
        pattern_switch: ref mut ps,
        has_total_pattern: ref mut ht,
        poly_kind: ref mut pk,
        ..
    } = ctx.trees[tree].kind
    {
        *ps = pattern_switch;
        *ht = has_total;
        *pk = if has_pt {
            PolyKind::Poly
        } else {
            PolyKind::Standalone
        };
    }

    if has_pt {
        return pt;
    }

    // Standalone switch expression type (JLS §15.28.1)
    if frame.yielded_types.is_empty() {
        return ctx.symtab.err_type;
    }
    if frame.yielded_types.len() == 1 {
        return strip_const(ctx, frame.yielded_types[0]);
    }
    // Check if all yielded types are boolean or numeric
    let all_bool = frame.yielded_types.iter().all(|&t| {
        let u = types::unboxed_type_or_type(ctx, t);
        ctx.types[u].tag == TypeTag::Boolean
    });
    if all_bool {
        return ctx.symtab.boolean_type;
    }
    let all_numeric = frame.yielded_types.iter().all(|&t| {
        let u = types::unboxed_type_or_type(ctx, t);
        ctx.types[u].tag.is_numeric()
    });
    if all_numeric {
        let mut acc = frame.yielded_types[0];
        for &t in &frame.yielded_types[1..] {
            acc = cond_type(ctx, acc, t, ctx.symtab.no_type, tree, false);
        }
        return acc;
    }
    let boxed: Vec<TypeId> = frame
        .yielded_types
        .iter()
        .copied()
        .filter(|&t| ctx.types[t].tag != TypeTag::Bot)
        .map(|t| types::boxed_type_or_type(ctx, t))
        .collect();
    if boxed.is_empty() {
        ctx.symtab.bot_type
    } else if boxed.len() == 1 {
        boxed[0]
    } else {
        types::lub(ctx, &boxed)
    }
}

// ============================================================================
// Lambda & Member Reference Attribution (`attrib_lambda`, `attrib_member_reference`)
// ============================================================================

/// Check that all class/interface types referenced in `ty` (including type arguments and
/// intersection components) are accessible from `env` (`Attr.checkAccessibleType` / JLS §6.6.1).
fn check_accessible_type(ctx: &mut CompilerContext<'_>, pos: Pos, env: EnvId, ty: TypeId) {
    check_accessible_type_rec(ctx, pos, env, ty, 0);
}

fn check_accessible_type_rec(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    ty: TypeId,
    depth: usize,
) -> bool {
    if depth >= 32 || types::is_erroneous(ctx, ty) {
        return true;
    }
    if types::is_compound(ctx, ty) {
        for comp in types::direct_supertypes(ctx, ty) {
            if !check_accessible_type_rec(ctx, pos, env, comp, depth + 1) {
                return false;
            }
        }
        return true;
    }
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            let outer_field = c.outer_field;
            let typarams = c.typarams_field.clone();
            if let Some(tsym) = ctx.types[ty].tsym
                && (ctx.syms[tsym].flags & flags::COMPOUND) == 0
                && !resolve::is_accessible(ctx, env, ctx.symtab.no_type, tsym)
            {
                resolve::report_inaccessible_type(ctx, pos, tsym);
                return false;
            }
            if outer_field != ctx.symtab.no_type
                && ctx.types[outer_field].tag == TypeTag::Class
                && !check_accessible_type_rec(ctx, pos, env, outer_field, depth + 1)
            {
                return false;
            }
            for ta in typarams {
                if !check_accessible_type_rec(ctx, pos, env, ta, depth + 1) {
                    return false;
                }
            }
            true
        }
        TypeKind::Array { elemtype } => {
            let elemtype = *elemtype;
            check_accessible_type_rec(ctx, pos, env, elemtype, depth + 1)
        }
        TypeKind::Wildcard { ty: wty, .. } => {
            let wty = *wty;
            check_accessible_type_rec(ctx, pos, env, wty, depth + 1)
        }
        _ => true,
    }
}

#[inline(never)]
fn report_functional_intf_inst_err(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    e: infer::InferenceException,
) {
    if e.message.starts_with("(compiler.misc.") {
        ctx.log.error(
            pos,
            "compiler.err.prob.found.req",
            vec![e.message.clone()],
            format!("incompatible types: {}", e.message),
        );
    } else {
        ctx.log.error(pos, e.key, Vec::new(), e.message);
    }
}

#[inline(never)]
fn report_functional_intf_desc_err(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    err: &types::FunctionalIntfError,
) {
    let frag = resolve::format_functional_intf_error(ctx, err);
    ctx.log.error(
        pos,
        "compiler.err.prob.found.req",
        vec![frag.clone()],
        format!("incompatible types: {frag}"),
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "JLS 15.27 lambda expression attribution"
)]
fn attrib_lambda(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    params: Vec<TreeId>,
    body: TreeId,
    param_kind: LambdaParamKind,
    pt: TypeId,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;

    if pt == ctx.symtab.no_type
        || pt == ctx.symtab.unknown_type
        || ctx.types[pt].tag == TypeTag::None
    {
        ctx.log.error(
            pos,
            "compiler.err.cant.infer.functional.intf.type",
            Vec::new(),
            "lambda expression requires an explicit target type".to_owned(),
        );
        return ctx.symtab.err_type;
    }

    // If explicit parameter types are present, attribute them first so wildcard grounding (JLS §18.5.3) can use them
    let explicit_param_types = if param_kind == LambdaParamKind::Explicit {
        let mut pts = Vec::with_capacity(params.len());
        for &p in &params {
            if let TreeKind::VarDecl {
                vartype: Some(vt), ..
            } = ctx.trees[p].kind
            {
                pts.push(attrib_type(ctx, vt, env));
                check_body_type_tree(ctx, vt, env);
            } else {
                pts.push(ctx.symtab.err_type);
            }
        }
        Some(pts)
    } else {
        None
    };

    // Ground the target functional interface type
    let grounded_fi =
        match infer::instantiate_functional_interface(ctx, pt, explicit_param_types.as_deref()) {
            Ok(g) => g,
            Err(e) => {
                report_functional_intf_inst_err(ctx, pos, e);
                return ctx.symtab.err_type;
            }
        };

    if !ctx.envs[env].info.is_speculative {
        check_accessible_type(ctx, pos, env, grounded_fi);
    }

    // Check that the grounded functional interface type arguments strictly conform to declared
    // bounds (JLS §9.9 / `Types.FunctionDescriptor.getType` -> `Check.checkValidGenericType`).
    if !ctx.envs[env].info.is_speculative
        && !check_valid_functional_interface_type(ctx, grounded_fi)
    {
        let fi_str = check::type_display_name(ctx, grounded_fi);
        ctx.log.error(
            pos,
            "compiler.err.prob.found.req",
            vec![format!(
                "(compiler.misc.no.suitable.functional.intf.inst: {fi_str})"
            )],
            format!(
                "incompatible types: cannot infer functional interface descriptor for {fi_str}"
            ),
        );
        return ctx.symtab.err_type;
    }

    if !ctx.envs[env].info.is_speculative {
        check_functional_interface_override_throws_unchecked(ctx, pos, env, grounded_fi);
    }

    let desc_ty = match types::find_descriptor_type_result(ctx, grounded_fi) {
        Ok(d) => d,
        Err(err) => {
            report_functional_intf_desc_err(ctx, pos, &err);
            return ctx.symtab.err_type;
        }
    };

    // Generic functional interface descriptors cannot be implemented by lambdas (JLS §15.27.3)
    if matches!(ctx.types[desc_ty].kind, TypeKind::ForAll { .. }) {
        ctx.log.error(
            pos,
            "compiler.err.illegal.generic.lambda",
            Vec::new(),
            "target method is generic".to_owned(),
        );
        return ctx.symtab.err_type;
    }

    let desc_params = types::param_types(ctx, desc_ty);
    let desc_ret = types::return_type(ctx, desc_ty);

    if desc_params.len() != params.len() {
        let frag = "(compiler.misc.incompatible.arg.types.in.lambda)".to_owned();
        ctx.log
            .error(pos, "compiler.err.prob.found.req", vec![frag.clone()], frag);
        return ctx.symtab.err_type;
    }

    // Create lambda scope and enter parameter symbols
    let mut linfo = ctx.envs[env].info.clone();
    linfo.scope = ctx.scopes.dup(linfo.scope);
    linfo.return_result = Some(desc_ret);
    linfo.encl_var = None;
    if param_kind == LambdaParamKind::Implicit && !params.is_empty() {
        let mut has_undet = false;
        for &dp in &desc_params {
            let mut u = Vec::new();
            types::collect_undet_vars(ctx, dp, &mut u);
            if !u.is_empty() {
                has_undet = true;
                break;
            }
        }
        if linfo.is_speculative || has_undet {
            linfo.speculative_implicit_lambda_depth += 1;
        }
    }
    let lenv = ctx.envs.dup(env, tree, linfo);

    for (i, &param_tree) in params.iter().enumerate() {
        let (mods, pname, sym) = match ctx.trees[param_tree].kind {
            TreeKind::VarDecl {
                mods, name, sym, ..
            } => (mods, name, sym),
            _ => continue,
        };
        let pty = if let Some(ref expl) = explicit_param_types {
            let et = expl[i];
            if ctx.types[et].tag != TypeTag::Error
                && ctx.types[desc_params[i]].tag != TypeTag::Error
                && !types::is_same_type(ctx, et, desc_params[i])
            {
                let frag = "(compiler.misc.incompatible.arg.types.in.lambda)".to_owned();
                ctx.log.error(
                    ctx.trees[param_tree].pos,
                    "compiler.err.prob.found.req",
                    vec![frag.clone()],
                    frag,
                );
            }
            et
        } else {
            desc_params[i]
        };
        let pflags = tree_info::flags(&ctx.trees, mods) | flags::PARAMETER;
        let owner = local_var_owner(ctx, env);
        let psym = if let Some(s) = sym {
            ctx.syms[s].ty = pty;
            s
        } else {
            ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: pflags,
                name: pname,
                owner: Some(owner),
                ty: pty,
                erasure_field: None,
                completer: Completer::None,
                metadata: SymbolMetadata::default(),
                detail: SymKind::Var(VarSymData {
                    pos: ctx.trees[param_tree].pos,
                    is_param: true,
                    ..Default::default()
                }),
            })
        };
        if let TreeKind::VarDecl { ref mut sym, .. } = ctx.trees[param_tree].kind {
            *sym = Some(psym);
        }
        ctx.trees[param_tree].ty = Some(pty);
        if pname != ctx.names.empty && pname != ctx.names.underscore {
            let lscope = ctx.envs[lenv].info.scope;
            let mut duplicate = false;
            for other in ctx.scopes.get_symbols_by_name(lscope, pname) {
                if other != psym
                    && ctx.syms[other].kind == Kind::Var
                    && (ctx.syms[other].flags & flags::CLASH) == 0
                {
                    duplicate = true;
                    break;
                }
            }
            if duplicate {
                let nstr = ctx.names.as_str(pname).to_owned();
                let owner_kind = resolve::kind_name_key(ctx, owner).to_owned();
                let owner_sig = if ctx.syms[owner].kind == Kind::Mth
                    && (ctx.syms[owner].flags & flags::BLOCK) == 0
                {
                    resolve::format_method_sig(ctx, owner)
                } else {
                    resolve::format_qualified_sym_name(ctx, owner)
                };
                ctx.log.error(
                    ctx.trees[param_tree].pos,
                    "compiler.err.already.defined",
                    vec![
                        "kindname.variable".to_owned(),
                        nstr.clone(),
                        owner_kind,
                        owner_sig,
                    ],
                    format!("variable {nstr} is already defined"),
                );
                ctx.syms[psym].flags |= flags::CLASH;
            } else {
                ctx.scopes.enter(lscope, pname, psym);
            }
        }
    }

    // Attribute lambda body (expression or block)
    let is_block = matches!(ctx.trees[body].kind, TreeKind::Block { .. });
    state.lambda_returns.push(LambdaReturnFrame {
        expected_ret: desc_ret,
        returned_types: Vec::new(),
    });

    let can_complete = if is_block {
        attrib_stat_inner(ctx, body, lenv, state);
        let completes = stat_can_complete_normally(ctx, body);
        if completes
            && ctx.types[desc_ret].tag != TypeTag::Void
            && ctx.types[desc_ret].tag != TypeTag::Error
        {
            let req_s = resolve::format_type_name(ctx, desc_ret);
            ctx.log.error(
                ctx.trees[body].pos,
                "compiler.err.prob.found.req",
                vec![format!(
                    "(compiler.misc.incompatible.ret.type.in.lambda: (compiler.misc.missing.ret.val: {req_s}))"
                )],
                format!("missing return value in lambda returning {req_s}"),
            );
            if let Some(frame) = state.lambda_returns.last_mut() {
                frame.returned_types.push(ctx.symtab.err_type);
            }
        }
        completes
    } else {
        let body_pt = if ctx.types[desc_ret].tag == TypeTag::Void
            || ctx.types[desc_ret].tag == TypeTag::TypeVar
        {
            ctx.symtab.no_type
        } else {
            desc_ret
        };
        let body_ty = attrib_expr_inner(ctx, body, lenv, body_pt, state);
        if let Some(frame) = state.lambda_returns.last_mut() {
            frame.returned_types.push(body_ty);
        }
        if ctx.types[desc_ret].tag == TypeTag::Void {
            // Void-compatible expression body must be a statement expression (JLS §15.27.2)
            if !is_statement_expression(ctx, body) && ctx.types[body_ty].tag != TypeTag::Error {
                ctx.log.error(
                    ctx.trees[body].pos,
                    "compiler.err.bad.stmt.expr.in.lambda",
                    Vec::new(),
                    "bad return type in lambda expression: not a statement expression".to_owned(),
                );
            }
        } else if ctx.types[desc_ret].tag != TypeTag::TypeVar
            && ctx.types[desc_ret].tag != TypeTag::UndetVar
        {
            let checked =
                check_lambda_return_assignable(ctx, ctx.trees[body].pos, body_ty, desc_ret, lenv);
            if ctx.types[checked].tag == TypeTag::Error && ctx.types[body_ty].tag != TypeTag::Error
            {
                if let Some(frame) = state.lambda_returns.last_mut()
                    && let Some(last) = frame.returned_types.last_mut()
                {
                    *last = ctx.symtab.err_type;
                }
            } else if let Some(narrowed) = narrow_const_for_target(ctx, checked, desc_ret) {
                ctx.trees[body].ty = Some(narrowed);
                if let Some(frame) = state.lambda_returns.last_mut()
                    && let Some(last) = frame.returned_types.last_mut()
                {
                    *last = narrowed;
                }
            }
        }
        true
    };

    let ret_frame = state.lambda_returns.pop().unwrap();
    let lambda_ret_had_error = ret_frame
        .returned_types
        .iter()
        .any(|&t| ctx.types[t].tag == TypeTag::Error);

    // If `grounded_fi` has an unsolved return type variable (during deferred inference), construct
    // a refined functional interface type carrying the inferred return type so `DeferredAttrContext`
    // can harvest the return bound!
    let final_fi = refine_fi_return(ctx, grounded_fi, desc_ty, &ret_frame.returned_types);

    if let TreeKind::Lambda {
        ref mut targets,
        ref mut poly_kind,
        ref mut can_complete_normally,
        ..
    } = ctx.trees[tree].kind
    {
        *targets = vec![final_fi];
        *poly_kind = PolyKind::Poly;
        *can_complete_normally = can_complete;
    }

    if !ctx.envs[env].info.is_speculative {
        check_functional_interface_well_formed(ctx, pos, env, final_fi, desc_ty);
    }

    if lambda_ret_had_error {
        ctx.symtab.err_type
    } else {
        final_fi
    }
}

/// Verify that a functional interface target's merged descriptor satisfies all inherited abstract
/// methods' `throws` clauses (`Attr.checkFunctionalInterface` / `Check.checkImplementations`).
fn check_functional_interface_well_formed(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    target: TypeId,
    desc_ty: TypeId,
) {
    let Some(target_tsym) = ctx.types[target].tsym else {
        return;
    };
    let Some(desc_sym) = types::find_descriptor_symbol(ctx, target_tsym) else {
        return;
    };
    let desc_thrown = types::thrown_types(ctx, desc_ty);
    if desc_thrown.is_empty() {
        return;
    }

    let desc_name = ctx.syms[desc_sym].name;
    let closure = types::closure(ctx, target);
    for sup_ty in closure {
        let Some(sup_sym) = ctx.types[sup_ty].tsym else {
            continue;
        };
        ctx.complete(sup_sym);
        let Some(scope) = (match &ctx.syms[sup_sym].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        }) else {
            continue;
        };
        let methods: Vec<SymId> = ctx
            .scopes
            .get_symbols_by_name(scope, desc_name)
            .into_iter()
            .filter(|&s| {
                ctx.syms[s].kind == Kind::Mth
                    && (ctx.syms[s].flags & flags::ABSTRACT) != 0
                    && (ctx.syms[s].flags & flags::PRIVATE) == 0
            })
            .collect();
        for other in methods {
            let ot = types::member_type(ctx, target, other);
            if !types::is_subsignature(ctx, desc_ty, ot) {
                continue;
            }
            let ot_thrown = types::thrown_types(ctx, ot);
            let ot_thrown_erased: Vec<TypeId> =
                ot_thrown.iter().map(|&t| types::erasure(ctx, t)).collect();
            let unhandled_erased: Vec<TypeId> = desc_thrown
                .iter()
                .copied()
                .filter(|&ex| {
                    !is_unchecked_exception(ctx, ex)
                        && !ot_thrown_erased
                            .iter()
                            .any(|&oe| types::is_subtype(ctx, ex, oe))
                })
                .collect();
            if let Some(&bad_ex) = unhandled_erased.first() {
                let encl = resolve::encl_class_sym(ctx, env).unwrap_or(ctx.symtab.no_symbol);
                let mut outermost = encl;
                while let Some(o) = ctx.syms[outermost].owner {
                    if matches!(ctx.syms[o].detail, SymKind::Class(_)) {
                        outermost = o;
                    } else {
                        break;
                    }
                }
                let outer_name = resolve::format_qualified_sym_name(ctx, outermost);
                let desc_sig = resolve::format_method_sig(ctx, desc_sym);
                let other_sig = resolve::format_method_sig(ctx, other);
                let other_owner = ctx.syms[other]
                    .owner
                    .map_or_else(String::new, |o| resolve::format_qualified_sym_name(ctx, o));
                let cant_impl = format!(
                    "(compiler.misc.cant.implement: {desc_sig}, compiler.misc.anonymous.class: {outer_name}$, {other_sig}, {other_owner})"
                );
                let ex_str = resolve::format_type_name(ctx, bad_ex);
                ctx.log.error(
                    pos,
                    "compiler.err.override.meth.doesnt.throw",
                    vec![cant_impl, ex_str.clone()],
                    format!("overridden method does not throw {ex_str}"),
                );
                return;
            }
        }
    }
}

fn is_unchecked_exception(ctx: &mut CompilerContext<'_>, ex: TypeId) -> bool {
    ctx.types[ex].tag == TypeTag::Error
        || types::is_subtype(ctx, ex, ctx.symtab.runtime_exception_type)
        || types::is_subtype(ctx, ex, ctx.symtab.error_type)
}

/// If `grounded_fi`'s descriptor return type was an uninstantiated type variable `R` (e.g.
/// `Function<String, R>` during deferred inference), substitute `R` with the LUB of the lambda's
/// actual returned expression types so the caller's `InferenceContext` gets `R :> ActualRet`!
fn refine_fi_return(
    ctx: &mut CompilerContext<'_>,
    grounded_fi: TypeId,
    desc_ty: TypeId,
    returned_types: &[TypeId],
) -> TypeId {
    if returned_types.is_empty() {
        return grounded_fi;
    }
    let desc_ret = types::return_type(ctx, desc_ty);
    if !matches!(
        ctx.types[desc_ret].tag,
        TypeTag::TypeVar | TypeTag::UndetVar
    ) {
        return grounded_fi;
    }
    let valid_rets: Vec<TypeId> = returned_types
        .iter()
        .copied()
        .filter(|&t| ctx.types[t].tag != TypeTag::Error && ctx.types[t].tag != TypeTag::Bot)
        .map(|t| types::boxed_type_or_type(ctx, t))
        .collect();
    if valid_rets.is_empty() {
        return grounded_fi;
    }
    let actual_ret = if valid_rets.len() == 1 {
        valid_rets[0]
    } else {
        types::lub(ctx, &valid_rets)
    };
    // Do not replace a rigid TypeVar `V` with a more specific subtype like `capture#1 of ? extends V`
    // when `actual_ret` is already assignable to `V` (preserves invariant functional interface type).
    if ctx.types[desc_ret].tag == TypeTag::TypeVar
        && types::is_assignable(ctx, actual_ret, desc_ret, &mut false)
    {
        return grounded_fi;
    }
    types::subst(ctx, grounded_fi, &[desc_ret], &[actual_ret])
}

#[expect(
    clippy::too_many_arguments,
    reason = "JLS 15.13 member reference attribution"
)]
fn attrib_member_reference(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    mode: RefMode,
    name: NameId,
    expr: TreeId,
    typeargs: Option<Vec<TreeId>>,
    pt: TypeId,
    state: &mut AttrState,
) -> TypeId {
    let pos = ctx.trees[tree].pos;

    if pt == ctx.symtab.no_type
        || pt == ctx.symtab.unknown_type
        || ctx.types[pt].tag == TypeTag::None
    {
        ctx.log.error(
            pos,
            "compiler.err.cant.infer.functional.intf.type",
            Vec::new(),
            "method reference requires an explicit target type".to_owned(),
        );
        return ctx.symtab.err_type;
    }

    let grounded_fi = match infer::instantiate_functional_interface(ctx, pt, None) {
        Ok(g) => g,
        Err(e) => {
            report_functional_intf_inst_err(ctx, pos, e);
            return ctx.symtab.err_type;
        }
    };
    if !ctx.envs[env].info.is_speculative {
        check_accessible_type(ctx, pos, env, grounded_fi);
    }

    let desc_ty = match types::find_descriptor_type_result(ctx, grounded_fi) {
        Ok(d) => d,
        Err(err) => {
            report_functional_intf_desc_err(ctx, pos, &err);
            return ctx.symtab.err_type;
        }
    };

    // Attribute explicit type arguments on `expr::<T>m`
    let mut typearg_types = Vec::new();
    if let Some(tas) = typeargs {
        for ta in tas {
            typearg_types.push(attrib_type(ctx, ta, env));
            check_body_type_tree(ctx, ta, env);
        }
    }

    // Attribute receiver: for `RefMode::New`, receiver is always a type (or array type).
    // For `RefMode::Invoke`, receiver may be a type, `super`/`T.super`, or an arbitrary expression.
    let (recv_ty, recv_is_type, recv_is_super) = if mode == RefMode::New {
        let rty = attrib_type(ctx, expr, env);
        check_body_type_tree(ctx, expr, env);
        if ctx.types[rty].tag == TypeTag::Array && !types::is_reifiable(ctx, rty) {
            ctx.log.error(
                ctx.trees[expr].pos,
                "compiler.err.generic.array.creation",
                Vec::new(),
                "generic array creation".to_owned(),
            );
        }
        (rty, true, false)
    } else {
        let is_sup = matches!(
            ctx.trees[tree_info::skip_parens(&ctx.trees, expr)].kind,
            TreeKind::Ident { name: n, .. } | TreeKind::Select { name: n, .. }
            if n == ctx.names._super
        );
        let rty = attrib_qualifier_expr(ctx, expr, env, KindSelector::VAL_TYP_PCK, state);
        let is_ty = !is_sup && is_type_expr(ctx, expr);
        (rty, is_ty, is_sup)
    };

    if ctx.types[recv_ty].tag == TypeTag::Error {
        return ctx.symtab.err_type;
    }

    let res = resolve::resolve_method_reference(
        ctx,
        pos,
        env,
        mode,
        recv_is_type,
        recv_is_super,
        recv_ty,
        name,
        &typearg_types,
        desc_ty,
    );

    if let TreeKind::MemberReference {
        ref mut sym,
        ref mut varargs_element,
        ref mut kind,
        ref mut overload_kind,
        ref mut referent_type,
        ref mut targets,
        ref mut poly_kind,
        ..
    } = ctx.trees[tree].kind
    {
        *sym = Some(res.sym);
        *varargs_element = res.varargs_element;
        *kind = Some(res.ref_kind);
        *overload_kind = Some(res.overload_kind);
        *referent_type = Some(res.mtype);
        *targets = vec![grounded_fi];
        *poly_kind = PolyKind::Poly;
    }

    // Check return type and thrown exception compatibility of resolved method reference
    // (JLS §15.13.2, `Attr.checkReferenceCompatible`).
    let resolved_ok = ctx.syms[res.sym].kind == Kind::Mth
        || res.ref_kind == crate::tree::ReferenceKind::ArrayCtor;
    if resolved_ok {
        let is_spec = ctx.envs[env].info.is_speculative;
        if !is_spec {
            if recv_is_super
                && (ctx.syms[res.sym].flags & flags::ABSTRACT) != 0
                && (ctx.syms[res.sym].flags & flags::DEFAULT) == 0
            {
                let msig = resolve::format_method_sig_with_tvars(ctx, res.sym, false);
                let owner_s = ctx.syms[res.sym]
                    .owner
                    .map_or_else(String::new, |o| resolve::format_qualified_sym_name(ctx, o));
                ctx.log.error(
                    pos,
                    "compiler.err.abstract.cant.be.accessed.directly",
                    vec!["kindname.method".to_owned(), msig.clone(), owner_s.clone()],
                    format!("abstract method {msig} in {owner_s} cannot be accessed directly"),
                );
            }
            check_id_warnings(ctx, pos, env, res.sym);
            check_functional_interface_override_throws_unchecked(ctx, pos, env, grounded_fi);
        }
        let desc_ret = types::return_type(ctx, desc_ty);
        if ctx.types[desc_ret].tag != TypeTag::Void && ctx.types[desc_ret].tag != TypeTag::Error {
            let raw_ret = types::return_type(ctx, res.mtype);
            let mref_ret = if mode == RefMode::New && ctx.types[raw_ret].tag == TypeTag::Void {
                recv_ty
            } else if mode == RefMode::Invoke
                && name == ctx.names.get_class
                && types::param_types(ctx, res.mtype).is_empty()
            {
                // JLS §15.13.2 / §4.3.2: `X::getClass` / `x::getClass` returns `Class<? extends |X|>`
                let erased_site = types::erasure(ctx, recv_ty);
                let class_sym = ctx.types[ctx.symtab.class_type]
                    .tsym
                    .unwrap_or(ctx.symtab.no_symbol);
                let wc = ctx.types.alloc_wildcard(
                    erased_site,
                    BoundKind::Extends,
                    ctx.symtab.bound_class,
                    None,
                );
                ctx.types
                    .alloc_class(ctx.symtab.no_type, vec![wc], class_sym)
            } else {
                raw_ret
            };
            let mut warn = false;
            let skip_spec_tvar = is_spec
                && ctx.types[mref_ret].tag != TypeTag::Void
                && matches!(
                    ctx.types[desc_ret].tag,
                    TypeTag::TypeVar | TypeTag::UndetVar
                );
            let ret_ok = if ctx.types[mref_ret].tag == TypeTag::Error || skip_spec_tvar {
                true
            } else if ctx.types[mref_ret].tag == TypeTag::Void {
                false
            } else {
                types::is_assignable(ctx, mref_ret, desc_ret, &mut warn)
            };
            // Diamond constructor references (`ArrayList::new`, `LinkedHashMap::new`) infer
            // parameterized type arguments rather than performing an unchecked raw conversion.
            let is_diamond_ctor_ref = mode == RefMode::New && types::is_raw(ctx, recv_ty);
            if !is_spec && ret_ok && warn && !is_diamond_ctor_ref {
                let (_, lint) = current_site_and_lint(ctx, env);
                let found_s = check::type_display_name(ctx, mref_ret);
                let req_s = check::type_display_name(ctx, desc_ret);
                check::warn_unchecked(
                    ctx,
                    pos,
                    lint,
                    "compiler.warn.prob.found.req",
                    vec![format!(
                        "(compiler.misc.unchecked.assign: {found_s}, {req_s})"
                    )],
                    format!("unchecked conversion: found {found_s}, required {req_s}"),
                );
            }
            if !ret_ok {
                let found_s = resolve::format_type_name(ctx, mref_ret);
                let req_s = resolve::format_type_name(ctx, desc_ret);
                ctx.log.error(
                    pos,
                    "compiler.err.prob.found.req",
                    vec![format!(
                        "(compiler.misc.incompatible.ret.type.in.mref: (compiler.misc.inconvertible.types: {found_s}, {req_s}))"
                    )],
                    format!("incompatible return type in method reference: {found_s} cannot be converted to {req_s}"),
                );
            }
        }

        if !is_spec {
            // Check thrown exception types (`Attr.checkExConstraints`)
            let ref_thrown = types::thrown_types(ctx, res.mtype);
            let desc_thrown = types::thrown_types(ctx, desc_ty);
            let has_incompatible_thrown = ref_thrown.iter().any(|&ex| {
                let ex_ub = if ctx.types[ex].tag == TypeTag::Wildcard {
                    types::upper_bound(ctx, ex)
                } else {
                    ex
                };
                !is_unchecked_exception(ctx, ex_ub)
                    && !desc_thrown.iter().any(|&dt| {
                        let dt_ub = if ctx.types[dt].tag == TypeTag::Wildcard {
                            types::upper_bound(ctx, dt)
                        } else {
                            dt
                        };
                        types::is_subtype(ctx, ex_ub, dt_ub)
                    })
            });
            if has_incompatible_thrown {
                let thrown_list = ref_thrown
                    .iter()
                    .map(|&t| resolve::format_type_name(ctx, t))
                    .collect::<Vec<_>>()
                    .join(",");
                ctx.log.error(
                    pos,
                    "compiler.err.incompatible.thrown.types.in.mref",
                    vec![thrown_list.clone()],
                    format!("incompatible thrown types {thrown_list} in functional expression"),
                );
            }

            check_functional_interface_well_formed(ctx, pos, env, grounded_fi, desc_ty);
        }
    }

    grounded_fi
}

// ============================================================================
// Helper Utilities
// ============================================================================

/// If `found` is an integral constant that narrows to `req` (`byte`, `char`, `short`, or their
/// boxed wrappers) under JLS §5.2 assignment conversion, return the narrowed primitive type with
/// its `ConstValue` preserved so downstream convertibility checks recognize compatibility.
fn narrow_const_for_target(
    ctx: &mut CompilerContext<'_>,
    found: TypeId,
    req: TypeId,
) -> Option<TypeId> {
    if !ctx.types[found].tag.is_sub_range_of(TypeTag::Int) {
        return None;
    }
    let Some(ConstValue::Int(v)) = ctx.types[found].metadata.const_value else {
        return None;
    };
    let target_tag = match ctx.types[req].tag {
        TypeTag::Byte | TypeTag::Char | TypeTag::Short => ctx.types[req].tag,
        TypeTag::Class => {
            let unboxed = types::unboxed_type(ctx, req);
            match ctx.types[unboxed].tag {
                TypeTag::Byte | TypeTag::Char | TypeTag::Short => ctx.types[unboxed].tag,
                _ => return None,
            }
        }
        _ => return None,
    };
    if ctx.types[found].tag == target_tag || !target_tag.check_range(v) {
        return None;
    }
    let base = ctx.symtab.primitive_type(target_tag)?;
    Some(ctx.types.alloc_const(base, ConstValue::Int(v)))
}

/// Check that a grounded functional interface type's type arguments strictly conform to declared
/// bounds (`Check.checkValidGenericType` / `Types.FunctionDescriptor.getType`).
fn check_valid_functional_interface_type(ctx: &mut CompilerContext<'_>, fi: TypeId) -> bool {
    if types::is_compound(ctx, fi) {
        let components = types::direct_supertypes(ctx, fi);
        return components
            .into_iter()
            .all(|c| check_valid_functional_interface_type(ctx, c));
    }
    if ctx.types[fi].tag != TypeTag::Class {
        return true;
    }
    let Some(tsym) = ctx.types[fi].tsym else {
        return true;
    };
    ctx.complete(tsym);
    let decl_ty = ctx.syms[tsym].ty;
    let formals = types::type_args(ctx, decl_ty);
    let actuals = types::type_args(ctx, fi);
    if formals.is_empty() || actuals.is_empty() || formals.len() != actuals.len() {
        return true;
    }
    let all_formals = types::all_params(ctx, decl_ty);
    let all_actuals = types::all_params(ctx, fi);
    if all_formals.len() != all_actuals.len() {
        return true;
    }
    for (&actual, &formal) in actuals.iter().zip(formals.iter()) {
        if types::is_erroneous(ctx, actual) || contains_undet_var(ctx, actual) {
            continue;
        }
        let raw_bound = types::upper_bound(ctx, formal);
        let bound = types::subst(ctx, raw_bound, &all_formals, &all_actuals);
        if types::is_erroneous(ctx, bound) || contains_undet_var(ctx, bound) {
            continue;
        }
        if ctx.types[actual].tag == TypeTag::Wildcard {
            continue;
        }
        if !types::is_subtype(ctx, actual, bound) {
            return false;
        }
    }
    true
}

fn contains_undet_var(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    match &ctx.types[ty].kind {
        TypeKind::UndetVar(_) => true,
        TypeKind::Class(c) => c.typarams_field.iter().any(|&a| contains_undet_var(ctx, a)),
        TypeKind::Array { elemtype } => contains_undet_var(ctx, *elemtype),
        TypeKind::Wildcard { ty: inner, .. } => contains_undet_var(ctx, *inner),
        _ => false,
    }
}

/// Compute the innermost enclosing declaration symbol and its effective `Lint` mask.
fn current_site_and_lint(ctx: &CompilerContext<'_>, env: EnvId) -> (SymId, Lint) {
    let site_sym = ctx.envs[env]
        .info
        .encl_var
        .or_else(|| {
            ctx.envs[env]
                .encl_method
                .and_then(|m| tree_info::symbol_for(&ctx.trees, m))
        })
        .or_else(|| resolve::encl_class_sym(ctx, env))
        .unwrap_or(ctx.symtab.no_symbol);
    let lint = if site_sym != ctx.symtab.no_symbol {
        check::effective_lint(ctx, site_sym)
    } else {
        Lint::default()
    };
    (site_sym, lint)
}

/// Emit deprecation, deprecation-for-removal, and `sun.proprietary` warnings for a resolved
/// symbol referenced inside a body or field initializer (`Attr.checkId` / `Check.checkDeprecated`
/// + `Check.checkSunAPI`).
fn check_id_warnings(ctx: &mut CompilerContext<'_>, pos: Pos, env: EnvId, sym: SymId) {
    if ctx.envs[env].info.is_speculative
        || sym == ctx.symtab.no_symbol
        || sym == ctx.symtab.err_symbol
    {
        return;
    }
    let sflags = ctx.syms[sym].flags;
    if (sflags & (flags::DEPRECATED | flags::DEPRECATED_REMOVAL | flags::PROPRIETARY)) == 0 {
        return;
    }
    if matches!(ctx.syms[sym].kind, Kind::Err | Kind::Nil | Kind::Pck) {
        return;
    }
    let (site_sym, lint) = current_site_and_lint(ctx, env);
    check::check_deprecated(ctx, pos, site_sym, sym, lint);
    check::check_sun_api(ctx, pos, sym);
}

/// Walk a type tree attributed inside a method body or initializer, checking every referenced type
/// symbol for deprecation and proprietary Sun API warnings.
/// Validate parameterized/raw inner/static type formation during `Attr` (`Check.Validator`),
/// matching javac so errors on later classes do not suppress earlier classes in `BY_TODO` mode.
fn validate_type_tree(ctx: &mut CompilerContext<'_>, tree: TreeId) {
    let pos = ctx.trees[tree].pos;
    match &ctx.trees[tree].kind {
        TreeKind::TypeApply { clazz, arguments } => {
            let clazz = *clazz;
            let arguments = arguments.clone();
            for a in arguments {
                validate_type_tree(ctx, a);
            }
            if let Some(ty) = ctx.trees[tree].ty
                && ctx.types[ty].tag == TypeTag::Class
            {
                let outer = types::enclosing_type(ctx, ty);
                // JLS §4.5: selecting a parameterized inner class from a type variable
                // (`X.Entry<Integer>` where `X extends Parent<String>`) erases the owner to raw
                // `Parent` without being a raw-type qualification error.
                let qual_is_tvar = matches!(
                    ctx.trees[clazz].kind,
                    TreeKind::Select { selected, .. }
                        if ctx.trees[selected]
                            .ty
                            .is_some_and(|st| ctx.types[st].tag == TypeTag::TypeVar)
                );
                if !qual_is_tvar
                    && ctx.types[outer].tag == TypeTag::Class
                    && types::is_raw(ctx, outer)
                {
                    ctx.log.error(
                        pos,
                        "compiler.err.improperly.formed.type.inner.raw.param",
                        Vec::new(),
                        "improperly formed type, type arguments given on a raw type".to_owned(),
                    );
                }
            }
            if matches!(ctx.trees[clazz].kind, TreeKind::Select { .. }) {
                validate_select_internal(ctx, clazz);
            }
        }
        TreeKind::Select { selected, .. } => {
            let selected = *selected;
            if let Some(ty) = ctx.trees[tree].ty
                && ctx.types[ty].tag == TypeTag::Class
            {
                validate_select_internal(ctx, tree);
                let sel_explicitly_param = matches!(
                    ctx.trees[tree_info::skip_parens(&ctx.trees, selected)].kind,
                    TreeKind::TypeApply { .. }
                );
                if sel_explicitly_param
                    && let Some(sel_ty) = ctx.trees[selected].ty
                    && types::is_parameterized(ctx, sel_ty)
                    && let Some(tsym) = ctx.types[ty].tsym
                    && !ctx.syms[tsym].is_static()
                    && !types::type_args(ctx, ctx.syms[tsym].ty).is_empty()
                {
                    ctx.log.error(
                        pos,
                        "compiler.err.improperly.formed.type.param.missing",
                        Vec::new(),
                        "improperly formed type, some type parameters are missing".to_owned(),
                    );
                }
            }
        }
        TreeKind::TypeArray { elemtype } => {
            let elemtype = *elemtype;
            validate_type_tree(ctx, elemtype);
        }
        TreeKind::Wildcard { inner: Some(i), .. } => {
            let i = *i;
            validate_type_tree(ctx, i);
        }
        TreeKind::AnnotatedType {
            underlying_type, ..
        } => {
            let underlying_type = *underlying_type;
            validate_type_tree(ctx, underlying_type);
        }
        TreeKind::TypeIntersection { bounds } => {
            let bounds = bounds.clone();
            for b in bounds {
                validate_type_tree(ctx, b);
            }
        }
        TreeKind::TypeUnion { alternatives } => {
            let alternatives = alternatives.clone();
            for a in alternatives {
                validate_type_tree(ctx, a);
            }
        }
        _ => {}
    }
}

fn validate_select_internal(ctx: &mut CompilerContext<'_>, select_tree: TreeId) {
    let TreeKind::Select { selected, .. } = ctx.trees[select_tree].kind else {
        return;
    };
    let sel_explicitly_param = matches!(
        ctx.trees[tree_info::skip_parens(&ctx.trees, selected)].kind,
        TreeKind::TypeApply { .. }
    );
    if sel_explicitly_param
        && let Some(ty) = ctx.trees[select_tree].ty
        && let Some(tsym) = ctx.types[ty].tsym
        && ctx.syms[tsym].is_static()
        && let Some(sel_ty) = ctx.trees[selected].ty
        && types::is_parameterized(ctx, sel_ty)
    {
        ctx.log.error(
            ctx.trees[select_tree].pos,
            "compiler.err.cant.select.static.class.from.param.type",
            Vec::new(),
            "cannot select a static class from a parameterized type".to_owned(),
        );
    } else {
        validate_type_tree(ctx, selected);
    }
}

fn check_body_type_tree(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) {
    if !ctx.envs[env].info.is_speculative {
        validate_type_tree(ctx, tree);
    }
    check_body_type_tree_inner(ctx, tree, env);
}

fn check_body_type_tree_inner(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) {
    if ctx.envs[env].info.is_speculative {
        return;
    }
    let pos = ctx.trees[tree].pos;
    match &ctx.trees[tree].kind {
        TreeKind::Ident { sym: Some(s), .. } => {
            let s = *s;
            if ctx.syms[s].kind == Kind::Typ {
                check_id_warnings(ctx, pos, env, s);
            }
        }
        TreeKind::Ident { sym: None, .. } => {
            if let Some(ty) = ctx.trees[tree].ty
                && let Some(tsym) = ctx.types[ty].tsym
                && ctx.syms[tsym].kind == Kind::Typ
            {
                check_id_warnings(ctx, pos, env, tsym);
            }
        }
        TreeKind::Select {
            selected,
            sym: Some(s),
            ..
        } => {
            let (selected, s) = (*selected, *s);
            check_body_type_tree_inner(ctx, selected, env);
            if ctx.syms[s].kind == Kind::Typ {
                check_id_warnings(ctx, pos, env, s);
            }
        }
        TreeKind::Select { selected, .. } => {
            let selected = *selected;
            check_body_type_tree_inner(ctx, selected, env);
            if let Some(ty) = ctx.trees[tree].ty
                && let Some(tsym) = ctx.types[ty].tsym
                && ctx.syms[tsym].kind == Kind::Typ
            {
                check_id_warnings(ctx, pos, env, tsym);
            }
        }
        TreeKind::TypeApply { clazz, arguments } => {
            let clazz = *clazz;
            let arguments = arguments.clone();
            check_body_type_tree_inner(ctx, clazz, env);
            for a in arguments {
                check_body_type_tree_inner(ctx, a, env);
            }
        }
        TreeKind::TypeArray { elemtype } => {
            let elemtype = *elemtype;
            check_body_type_tree_inner(ctx, elemtype, env);
        }
        TreeKind::Wildcard { inner: Some(i), .. } => {
            let i = *i;
            check_body_type_tree_inner(ctx, i, env);
        }
        TreeKind::TypeUnion { alternatives } => {
            let alternatives = alternatives.clone();
            for a in alternatives {
                check_body_type_tree_inner(ctx, a, env);
            }
        }
        TreeKind::TypeIntersection { bounds } => {
            let bounds = bounds.clone();
            for b in bounds {
                check_body_type_tree_inner(ctx, b, env);
            }
        }
        TreeKind::AnnotatedType {
            underlying_type, ..
        } => {
            let underlying_type = *underlying_type;
            check_body_type_tree_inner(ctx, underlying_type, env);
        }
        TreeKind::BindingPattern { var } => {
            let var = *var;
            if let TreeKind::VarDecl {
                vartype: Some(vt), ..
            } = ctx.trees[var].kind
            {
                check_body_type_tree(ctx, vt, env);
            }
        }
        TreeKind::RecordPattern {
            deconstructor,
            nested,
            ..
        } => {
            let deconstructor = *deconstructor;
            let nested = nested.clone();
            check_body_type_tree(ctx, deconstructor, env);
            for n in nested {
                check_body_type_tree(ctx, n, env);
            }
        }
        _ => {}
    }
}

/// Emit call-site warnings (`inexact.non-varargs.call`, unchecked invocation, unchecked call to
/// member of raw type) after resolving a method or constructor invocation (`Check.checkMethod`).
fn check_call_warnings(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    site: TypeId,
    res: &resolve::MethodResolutionResult,
    args: &[TreeId],
    arg_types: &[TypeId],
) {
    if ctx.envs[env].info.is_speculative || ctx.syms[res.sym].kind != Kind::Mth {
        return;
    }
    let msym = res.sym;
    let mflags = ctx.syms[msym].flags;
    let formals = types::param_types(ctx, res.mtype);

    // 1. Inexact non-varargs call of varargs method (`Check.checkMethod`, lines 1032-1040).
    if (mflags & flags::VARARGS) != 0
        && !res.phase.is_varargs_required()
        && res.varargs_element.is_none()
        && !args.is_empty()
        && args.len() == formals.len()
        && let (Some(&last_arg_tree), Some(&last_formal), Some(&last_arg_ty)) =
            (args.last(), formals.last(), arg_types.last())
    {
        let last_ty = ctx.trees[last_arg_tree].ty.unwrap_or(last_arg_ty);
        if ctx.types[last_ty].tag != TypeTag::Error && ctx.types[last_ty].tag != TypeTag::Deferred {
            check::check_inexact_non_varargs_call(
                ctx,
                ctx.trees[last_arg_tree].pos,
                last_formal,
                last_ty,
            );
        }
    }

    // 2. Unchecked invocation (`inf_ctx.unchecked`) or unchecked call to member of raw type.
    let (_, lint) = current_site_and_lint(ctx, env);
    let raw_member_unchecked = !ctx.syms[msym].is_static()
        && !ctx.syms[msym].is_constructor(ctx.names.init)
        && types::is_raw(ctx, site)
        && {
            let orig_params = types::param_types(ctx, ctx.syms[msym].ty);
            let erased_params: Vec<TypeId> = orig_params
                .iter()
                .map(|&p| types::erasure(ctx, p))
                .collect();
            !types::is_same_types(ctx, &orig_params, &erased_params)
        };
    if raw_member_unchecked {
        let mname = check::method_display_name(ctx, msym);
        let site_name = check::type_display_name(ctx, site);
        check::warn_unchecked(
            ctx,
            pos,
            lint,
            "compiler.warn.unchecked.call.mbr.of.raw.type",
            vec![mname.clone(), site_name.clone()],
            format!("unchecked call to {mname} as a member of the raw type {site_name}"),
        );
    } else if res.inf_ctx.unchecked
        && (type_contains_raw(ctx, res.mtype)
            || arg_types.iter().any(|&a| type_contains_raw(ctx, a))
            || type_contains_raw(ctx, site))
    {
        let mname = check::method_display_name(ctx, msym);
        check::warn_unchecked(
            ctx,
            pos,
            lint,
            "compiler.warn.unchecked.meth.invocation.applied",
            vec![mname.clone()],
            format!("unchecked method invocation: {mname}"),
        );
    }
}

fn type_contains_raw(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    match &ctx.types[ty].kind {
        TypeKind::Class(c) => {
            types::is_raw(ctx, ty)
                || c.typarams_field.iter().any(|&a| type_contains_raw(ctx, a))
                || (ctx.types[c.outer_field].tag == TypeTag::Class
                    && type_contains_raw(ctx, c.outer_field))
        }
        TypeKind::Array { elemtype } => type_contains_raw(ctx, *elemtype),
        TypeKind::Wildcard { ty: inner, .. } => type_contains_raw(ctx, *inner),
        TypeKind::Method(mt) => {
            mt.argtypes.iter().any(|&a| type_contains_raw(ctx, a))
                || type_contains_raw(ctx, mt.restype)
        }
        TypeKind::ForAll { qtype, .. } => type_contains_raw(ctx, *qtype),
        _ => false,
    }
}

/// Check whether a functional interface merges multiple abstract methods with unchecked `throws`
/// override compatibility (e.g. `Wide.get() throws Throwable` + `Narrow<E>.get() throws E`,
/// matching `Attr.setFunctionalInfo` -> `Check.checkImplementations` -> `checkOverrideThrows`).
fn check_functional_interface_override_throws_unchecked(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    env: EnvId,
    fi: TypeId,
) {
    if ctx.envs[env].info.is_speculative || types::is_erroneous(ctx, fi) {
        return;
    }
    let Some(fi_tsym) = ctx.types[fi].tsym else {
        return;
    };
    let Some(desc_sym) = types::find_descriptor_symbol(ctx, fi_tsym) else {
        return;
    };
    let dname = ctx.syms[desc_sym].name;
    let dparams_len = types::param_types(ctx, ctx.syms[desc_sym].ty).len();

    let mut abstract_methods: Vec<Vec<TypeId>> = Vec::new();
    for sup in types::closure(ctx, fi) {
        let Some(ssym) = ctx.types[sup].tsym else {
            continue;
        };
        ctx.complete(ssym);
        let scope = match &ctx.syms[ssym].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        };
        let Some(mscope) = scope else { continue };
        for s in ctx.scopes.get_symbols_by_name(mscope, dname) {
            if ctx.syms[s].kind == Kind::Mth
                && (ctx.syms[s].flags & flags::ABSTRACT) != 0
                && !matches!(ctx.types[ctx.syms[s].ty].kind, TypeKind::ForAll { .. })
                && types::param_types(ctx, ctx.syms[s].ty).len() == dparams_len
            {
                let mt = types::member_type(ctx, fi, s);
                abstract_methods.push(types::thrown_types(ctx, mt));
            }
        }
    }
    if abstract_methods.len() < 2 {
        return;
    }
    for (i, th1) in abstract_methods.iter().enumerate() {
        for (j, th2) in abstract_methods.iter().enumerate() {
            if i == j {
                continue;
            }
            for &t1 in th1 {
                if types::is_subtype(ctx, t1, ctx.symtab.runtime_exception_type)
                    || types::is_subtype(ctx, t1, ctx.symtab.error_type)
                {
                    continue;
                }
                let strictly_covered = th2.iter().any(|&t2| types::is_subtype(ctx, t1, t2));
                if !strictly_covered {
                    let erased_tvar_covered = th2.iter().any(|&t2| {
                        if ctx.types[t2].tag != TypeTag::TypeVar {
                            return false;
                        }
                        let er = types::erasure(ctx, t2);
                        types::is_subtype(ctx, t1, er)
                    });
                    if erased_tvar_covered {
                        let (_, lint) = current_site_and_lint(ctx, env);
                        let t1_s = check::type_display_name(ctx, t1);
                        check::warn_unchecked(
                            ctx,
                            pos,
                            lint,
                            "compiler.warn.override.unchecked.thrown",
                            vec![t1_s.clone()],
                            format!("unchecked thrown exception {t1_s} in functional interface"),
                        );
                        return;
                    }
                }
            }
        }
    }
}

/// Check assignability of a conditional or switch-expression branch inside a lambda return,
/// wrapping mismatches in `(compiler.misc.incompatible.ret.type.in.lambda: (<outer_key>: ...))`.
fn check_lambda_nested_return_assignable(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    found: TypeId,
    req: TypeId,
    outer_key: &str,
    env: EnvId,
) -> TypeId {
    if found == req
        || req == ctx.symtab.no_type
        || req == ctx.symtab.unknown_type
        || ctx.types[found].tag == TypeTag::Error
        || ctx.types[req].tag == TypeTag::Error
        || ctx.types[req].tag == TypeTag::None
    {
        return found;
    }
    let mut warn = false;
    if !types::is_assignable(ctx, found, req, &mut warn) {
        let inner = resolve::format_inconvertible_fragment(ctx, found, req);
        let frag =
            format!("(compiler.misc.incompatible.ret.type.in.lambda: ({outer_key}: {inner}))");
        ctx.log
            .error(pos, "compiler.err.prob.found.req", vec![frag.clone()], frag);
        return ctx.symtab.err_type;
    }
    if warn && !ctx.envs[env].info.is_speculative {
        let (_, lint) = current_site_and_lint(ctx, env);
        let found_str = check::type_display_name(ctx, found);
        let req_str = check::type_display_name(ctx, req);
        check::warn_unchecked(
            ctx,
            pos,
            lint,
            "compiler.warn.prob.found.req",
            vec![format!(
                "(compiler.misc.unchecked.assign: {found_str}, {req_str})"
            )],
            format!("unchecked conversion: found {found_str}, required {req_str}"),
        );
    }
    found
}

/// Check assignability of a lambda expression/return value to its functional descriptor return
/// type, formatting mismatches with `(compiler.misc.incompatible.ret.type.in.lambda: ...)` so
/// both direct and deferred call-site diagnostics match javac 1:1.
fn check_lambda_return_assignable(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    found: TypeId,
    req: TypeId,
    env: EnvId,
) -> TypeId {
    if found == req
        || req == ctx.symtab.no_type
        || req == ctx.symtab.unknown_type
        || ctx.types[found].tag == TypeTag::Error
        || ctx.types[req].tag == TypeTag::Error
        || ctx.types[req].tag == TypeTag::None
    {
        return found;
    }
    let mut warn = false;
    if !types::is_assignable(ctx, found, req, &mut warn) {
        let inner = if ctx.types[found].tag == TypeTag::Void && ctx.types[req].tag != TypeTag::Void
        {
            "(compiler.misc.unexpected.ret.val)".to_owned()
        } else {
            resolve::format_inconvertible_fragment(ctx, found, req)
        };
        let frag = format!("(compiler.misc.incompatible.ret.type.in.lambda: {inner})");
        ctx.log
            .error(pos, "compiler.err.prob.found.req", vec![frag.clone()], frag);
        return ctx.symtab.err_type;
    }
    if warn && !ctx.envs[env].info.is_speculative {
        let (_, lint) = current_site_and_lint(ctx, env);
        let found_str = check::type_display_name(ctx, found);
        let req_str = check::type_display_name(ctx, req);
        check::warn_unchecked(
            ctx,
            pos,
            lint,
            "compiler.warn.prob.found.req",
            vec![format!(
                "(compiler.misc.unchecked.assign: {found_str}, {req_str})"
            )],
            format!("unchecked conversion: found {found_str}, required {req_str}"),
        );
    }
    found
}

/// Check that an assignment/increment LHS is a variable and is assignable (`Attr.checkAssignable`).
fn check_var_assignable(ctx: &mut CompilerContext<'_>, pos: Pos, lhs_inner: TreeId, env: EnvId) {
    // Array element access (`a[i]`) is always a mutable variable.
    if matches!(ctx.trees[lhs_inner].kind, TreeKind::Indexed { .. }) {
        return;
    }

    let is_var_tree = match ctx.trees[lhs_inner].kind {
        TreeKind::Ident { name, sym: Some(s) } => {
            name != ctx.names._this && name != ctx.names._super && ctx.syms[s].kind == Kind::Var
        }
        TreeKind::Select {
            name, sym: Some(s), ..
        } => {
            name != ctx.names._this
                && name != ctx.names._super
                && name != ctx.names._class
                && ctx.syms[s].kind == Kind::Var
        }
        _ => false,
    };

    if !is_var_tree {
        // Avoid cascading errors if the LHS already failed attribution.
        if ctx.trees[lhs_inner]
            .ty
            .is_some_and(|t| types::is_erroneous(ctx, t))
        {
            return;
        }
        ctx.log.error(
            pos,
            "compiler.err.unexpected.type",
            vec!["kindname.variable".to_owned(), "kindname.value".to_owned()],
            "unexpected type: required variable, found value".to_owned(),
        );
        return;
    }

    let Some(vsym) = tree_info::symbol_for(&ctx.trees, lhs_inner) else {
        return;
    };
    let vflags = ctx.syms[vsym].flags;
    let is_record_comp_in_compact_ctor = match &ctx.syms[vsym].detail {
        SymKind::Var(vd) if vd.is_record_component => ctx.envs[env]
            .encl_method
            .and_then(|mtree| match ctx.trees[mtree].kind {
                TreeKind::MethodDecl {
                    sym: Some(msym), ..
                } => Some(msym),
                _ => None,
            })
            .is_some_and(|msym| (ctx.syms[msym].flags & flags::COMPACT_RECORD_CONSTRUCTOR) != 0),
        _ => false,
    };
    let is_qualified_final_field_assign = (vflags & flags::FINAL) != 0
        && ctx.syms[vsym]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Typ)
        && match ctx.trees[lhs_inner].kind {
            TreeKind::Select { selected, .. } => {
                let sel_inner = tree_info::skip_parens(&ctx.trees, selected);
                !matches!(
                    ctx.trees[sel_inner].kind,
                    TreeKind::Ident { name, .. } if name == ctx.names._this
                )
            }
            _ => false,
        };
    if (vflags & (flags::FINAL | flags::HASINIT)) == (flags::FINAL | flags::HASINIT)
        || is_record_comp_in_compact_ctor
        || is_qualified_final_field_assign
    {
        let vname = ctx.names.as_str(ctx.syms[vsym].name).to_owned();
        let mod_str = if (vflags & flags::STATIC) != 0 {
            "static final"
        } else {
            "final"
        };
        ctx.log.error(
            pos,
            "compiler.err.cant.assign.val.to.var",
            vec![mod_str.to_owned(), vname.clone()],
            format!("cannot assign a value to {mod_str} variable {vname}"),
        );
    }
}

/// Check assignability of `found` to `req` (`Attr.check`), emitting a diagnostic on mismatch.
/// Check invocation-context compatibility for a poly switch expression yield value (JLS §5.3 / §15.28.1):
/// unlike assignment context (`check_assignable`), invocation context forbids constant `int` narrowing
/// to `byte`/`short`/`char`, and strict phase (`strict == true`) also forbids boxing/unboxing.
fn check_invocation_convertible(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    found: TypeId,
    req: TypeId,
    strict: bool,
) -> TypeId {
    if found == req
        || req == ctx.symtab.no_type
        || req == ctx.symtab.unknown_type
        || ctx.types[found].tag == TypeTag::Error
        || ctx.types[req].tag == TypeTag::Error
        || ctx.types[req].tag == TypeTag::None
    {
        return found;
    }
    let mut warn = false;
    let ok = if strict {
        types::is_subtype_unchecked(ctx, found, req, &mut warn)
    } else {
        types::is_convertible(ctx, found, req, &mut warn)
    };
    if !ok {
        if ctx.types[found].tag == TypeTag::Void && ctx.types[req].tag != TypeTag::Void {
            ctx.log.error(
                pos,
                "compiler.err.void.not.allowed.here",
                Vec::new(),
                "'void' type not allowed here".to_owned(),
            );
        } else {
            let frag = resolve::format_inconvertible_fragment(ctx, found, req);
            ctx.log.error(
                pos,
                "compiler.err.prob.found.req",
                vec![frag],
                "incompatible types".to_owned(),
            );
        }
    }
    found
}

fn check_assignable(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    found: TypeId,
    req: TypeId,
    env: EnvId,
) -> TypeId {
    if found == req
        || req == ctx.symtab.no_type
        || req == ctx.symtab.unknown_type
        || ctx.types[found].tag == TypeTag::Error
        || ctx.types[req].tag == TypeTag::Error
        || ctx.types[req].tag == TypeTag::None
    {
        return found;
    }
    let mut warn = false;
    if !types::is_assignable(ctx, found, req, &mut warn) {
        if ctx.types[found].tag == TypeTag::Void && ctx.types[req].tag != TypeTag::Void {
            ctx.log.error(
                pos,
                "compiler.err.void.not.allowed.here",
                Vec::new(),
                "'void' type not allowed here".to_owned(),
            );
        } else {
            let cap_found = if ctx.types[found].tag == TypeTag::Class {
                types::capture(ctx, found)
            } else {
                found
            };
            let frag = resolve::format_inconvertible_fragment(ctx, cap_found, req);
            ctx.log.error(
                pos,
                "compiler.err.prob.found.req",
                vec![frag],
                "incompatible types".to_owned(),
            );
        }
        return ctx.symtab.err_type;
    }
    if warn && !ctx.envs[env].info.is_speculative {
        let (_, lint) = current_site_and_lint(ctx, env);
        let found_str = check::type_display_name(ctx, found);
        let req_str = check::type_display_name(ctx, req);
        check::warn_unchecked(
            ctx,
            pos,
            lint,
            "compiler.warn.prob.found.req",
            vec![format!(
                "(compiler.misc.unchecked.assign: {found_str}, {req_str})"
            )],
            format!("unchecked conversion: found {found_str}, required {req_str}"),
        );
    }
    found
}

/// Return true if `ty` can hold a JLS §4.12.4 compile-time constant (primitive or `java.lang.String`).
fn is_constant_type(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    if types::is_primitive(ctx, ty) {
        return true;
    }
    let str_sym = ctx.types[ctx.symtab.string_type].tsym;
    str_sym.is_some() && ctx.types[ty].tsym == str_sym
}

/// Return a type equal to `ty` without any attached `ConstValue`.
fn strip_const(ctx: &mut CompilerContext<'_>, ty: TypeId) -> TypeId {
    if ctx.types[ty].metadata.const_value.is_none() {
        return ty;
    }
    if types::is_primitive(ctx, ty) {
        return ctx.symtab.primitive_type(ctx.types[ty].tag).unwrap_or(ty);
    }
    let mut cloned = ctx.types[ty].clone();
    cloned.metadata.const_value = None;
    ctx.types.alloc(cloned)
}

/// Conservative check for whether statement `tree` can complete normally (used for JLS §6.3.2
/// pattern variable flow scoping after `if` / `while` / `for` and lambda `can_complete_normally`).
fn stat_can_complete_normally(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    match &ctx.trees[tree].kind {
        TreeKind::Return { .. }
        | TreeKind::Throw { .. }
        | TreeKind::Break { .. }
        | TreeKind::Continue { .. }
        | TreeKind::Yield { .. } => false,
        TreeKind::Block { stats, .. } => {
            for &s in stats {
                if !stat_can_complete_normally(ctx, s) {
                    return false;
                }
            }
            true
        }
        TreeKind::Synchronized { body, .. } => stat_can_complete_normally(ctx, *body),
        TreeKind::LabeledStatement { label, body } => {
            stat_can_complete_normally(ctx, *body) || contains_labeled_break(ctx, *body, *label)
        }
        TreeKind::Try {
            body,
            catchers,
            finalizer,
            ..
        } => {
            if let Some(fin) = finalizer
                && !stat_can_complete_normally(ctx, *fin)
            {
                return false;
            }
            if stat_can_complete_normally(ctx, *body) {
                return true;
            }
            catchers.iter().any(|&c| {
                matches!(ctx.trees[c].kind, TreeKind::Catch { body: cb, .. } if stat_can_complete_normally(ctx, cb))
            })
        }
        TreeKind::WhileLoop { cond, body } => {
            let cond_true = ctx.trees[*cond].ty.is_some_and(|t| {
                matches!(ctx.types[t].metadata.const_value, Some(ConstValue::Int(1)))
            });
            if cond_true && !contains_unlabeled_break(ctx, *body) {
                return false;
            }
            true
        }
        TreeKind::DoWhileLoop { body, cond } => {
            let cond_true = ctx.trees[*cond].ty.is_some_and(|t| {
                matches!(ctx.types[t].metadata.const_value, Some(ConstValue::Int(1)))
            });
            if cond_true && !contains_unlabeled_break(ctx, *body) {
                return false;
            }
            stat_can_complete_normally(ctx, *body) || contains_unlabeled_break(ctx, *body)
        }
        TreeKind::ForLoop { cond, body, .. } => {
            let cond_true = cond.is_none_or(|c| {
                ctx.trees[c].ty.is_some_and(|t| {
                    matches!(ctx.types[t].metadata.const_value, Some(ConstValue::Int(1)))
                })
            });
            if cond_true && !contains_unlabeled_break(ctx, *body) {
                return false;
            }
            true
        }
        TreeKind::Switch { cases, .. } => {
            let has_default = cases.iter().any(|&c| {
                matches!(&ctx.trees[c].kind, TreeKind::Case { labels, .. } if labels.iter().any(|&l| matches!(ctx.trees[l].kind, TreeKind::DefaultCaseLabel)))
            });
            if !has_default || cases.is_empty() {
                return true;
            }
            let any_break = cases.iter().any(|&c| {
                matches!(&ctx.trees[c].kind, TreeKind::Case { stats, .. } if stats.iter().any(|&s| contains_unlabeled_break(ctx, s)))
            });
            if any_break {
                return true;
            }
            let last_case = *cases.last().unwrap();
            if let TreeKind::Case { stats, .. } = &ctx.trees[last_case].kind {
                for &s in stats {
                    if !stat_can_complete_normally(ctx, s) {
                        return false;
                    }
                }
            }
            true
        }
        TreeKind::If { .. } => {
            let mut cur = tree;
            loop {
                match ctx.trees[cur].kind {
                    TreeKind::If {
                        thenpart,
                        elsepart: Some(ep),
                        ..
                    } => {
                        if stat_can_complete_normally(ctx, thenpart) {
                            return true;
                        }
                        cur = ep;
                    }
                    TreeKind::If { elsepart: None, .. } => return true,
                    _ => return stat_can_complete_normally(ctx, cur),
                }
            }
        }
        _ => true,
    }
}

fn contains_labeled_break(ctx: &CompilerContext<'_>, root: TreeId, target: NameId) -> bool {
    let mut stack = vec![root];
    while let Some(tree) = stack.pop() {
        match &ctx.trees[tree].kind {
            TreeKind::Break { label: Some(l), .. } if *l == target => return true,
            TreeKind::Block { stats, .. } => stack.extend(stats.iter().copied()),
            TreeKind::If {
                thenpart, elsepart, ..
            } => {
                stack.push(*thenpart);
                if let Some(e) = elsepart {
                    stack.push(*e);
                }
            }
            TreeKind::Try {
                body,
                catchers,
                finalizer,
                ..
            } => {
                stack.push(*body);
                for &c in catchers {
                    if let TreeKind::Catch { body: cb, .. } = ctx.trees[c].kind {
                        stack.push(cb);
                    }
                }
                if let Some(f) = finalizer {
                    stack.push(*f);
                }
            }
            TreeKind::Synchronized { body, .. }
            | TreeKind::LabeledStatement { body, .. }
            | TreeKind::WhileLoop { body, .. }
            | TreeKind::DoWhileLoop { body, .. }
            | TreeKind::ForLoop { body, .. }
            | TreeKind::EnhancedForLoop { body, .. } => stack.push(*body),
            TreeKind::Switch { cases, .. } => {
                for &c in cases {
                    if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
                        stack.extend(stats.iter().copied());
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// Conservative check for whether `tree` contains an unlabeled `break` targeting the enclosing loop.
fn contains_unlabeled_break(ctx: &CompilerContext<'_>, root: TreeId) -> bool {
    let mut stack = vec![root];
    while let Some(tree) = stack.pop() {
        match &ctx.trees[tree].kind {
            TreeKind::Break { label: None, .. } => return true,
            TreeKind::Block { stats, .. } => stack.extend(stats.iter().copied()),
            TreeKind::If {
                thenpart, elsepart, ..
            } => {
                stack.push(*thenpart);
                if let Some(e) = elsepart {
                    stack.push(*e);
                }
            }
            TreeKind::Try {
                body,
                catchers,
                finalizer,
                ..
            } => {
                stack.push(*body);
                stack.extend(catchers.iter().copied());
                if let Some(f) = finalizer {
                    stack.push(*f);
                }
            }
            TreeKind::Catch { body, .. } | TreeKind::Synchronized { body, .. } => {
                stack.push(*body);
            }
            // Nested loops/switches capture their own unlabeled breaks
            TreeKind::WhileLoop { .. }
            | TreeKind::DoWhileLoop { .. }
            | TreeKind::ForLoop { .. }
            | TreeKind::EnhancedForLoop { .. }
            | TreeKind::Switch { .. } => {}
            _ => {}
        }
    }
    false
}

fn contains_break_to_label(ctx: &CompilerContext<'_>, root: TreeId, target: NameId) -> bool {
    let mut stack = vec![root];
    while let Some(tree) = stack.pop() {
        match &ctx.trees[tree].kind {
            TreeKind::Break { label: Some(l), .. } if *l == target => return true,
            TreeKind::Block { stats, .. } => stack.extend(stats.iter().copied()),
            TreeKind::If {
                thenpart, elsepart, ..
            } => {
                stack.push(*thenpart);
                if let Some(e) = elsepart {
                    stack.push(*e);
                }
            }
            TreeKind::WhileLoop { body, .. }
            | TreeKind::DoWhileLoop { body, .. }
            | TreeKind::ForLoop { body, .. }
            | TreeKind::EnhancedForLoop { body, .. }
            | TreeKind::LabeledStatement { body, .. }
            | TreeKind::Catch { body, .. }
            | TreeKind::Synchronized { body, .. } => stack.push(*body),
            TreeKind::Switch { cases, .. } => {
                for &c in cases {
                    if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
                        stack.extend(stats.iter().copied());
                    }
                }
            }
            TreeKind::Try {
                body,
                catchers,
                finalizer,
                ..
            } => {
                stack.push(*body);
                stack.extend(catchers.iter().copied());
                if let Some(f) = finalizer {
                    stack.push(*f);
                }
            }
            _ => {}
        }
    }
    false
}

/// JLS §14.8 statement expression check (valid as expression body of a `void`-returning lambda).
fn is_statement_expression(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    matches!(
        ctx.trees[inner].kind,
        TreeKind::Assign { .. }
            | TreeKind::AssignOp { .. }
            | TreeKind::Apply { .. }
            | TreeKind::NewClass { .. }
            | TreeKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec,
                ..
            }
    )
}
