/*
 * Copyright (c) 2017, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
//! Rust port of OpenJDK javac 25.0.3 `comp/TransPatterns.java`.
//!
//! Desugars Java 21–25 pattern matching constructs into lower-level `JCTree`
//! nodes ready for `LambdaToMethod`, `Lower`, and `Gen`:
//! - `instanceof` type patterns and record patterns -> `LetExpr` with synthetic
//!   binding `VarDecl`s (hoisted per `flags::MATCH_BINDING_TO_OUTER`), `instanceof`
//!   checks, casts, and record component accessor calls wrapped in `MatchException`
//!   `try`/`catch` handlers.
//! - Pattern switches (`Switch` / `SwitchExpression` with `pattern_switch == true`)
//!   -> `SwitchBootstraps.typeSwitch` / `SwitchBootstraps.enumSwitch` `invokedynamic`
//!   dispatch loops with selector/index locals, guard restarts (`Continue` targeting
//!   the switch), shared nested record-pattern switches, and `EnumDesc` /
//!   `ConstantBootstraps.primitiveClass` dynamic constants.

use hashbrown::{HashMap, HashSet};

use crate::code::{
    BootstrapStaticArg, Completer, ConstValue, DynamicMeta, Kind, MethodSymData, SymData, SymId,
    SymKind, TypeId, TypeKind, TypeTag, VarSymData, flags, types,
};
use crate::comp::env::EnvId;
use crate::comp::operators;
use crate::context::CompilerContext;
use crate::jvm::class_file::REF_INVOKESTATIC;
use crate::tree::{
    BinaryOp, CaseKind, PolyKind, TreeId, TreeKind, TreeNode, UnaryOp, tree_info,
};
use crate::util::{NameId, Pos};

/// Entry point called by `JavaCompiler.desugar` (`TransPatterns.translateTopLevelClass`).
pub(crate) fn translate_toplevel_class(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    _env: EnvId,
) -> TreeId {
    let mut tp = TransPatterns::new();
    tp.translate(ctx, tree)
}

// ============================================================================
// Binding hoisting scopes (`TransPatterns.BindingContext`)
// ============================================================================

#[derive(Debug)]
struct BindingScope {
    /// True for declaration fences (`Block`, `MethodDecl`, `ClassDecl`, `Lambda`, `Switch`)
    /// that stop `BasicBindingContext` upward delegation.
    is_fence: bool,
    /// True for `Block` declaration fences that can accept hoisted `MATCH_BINDING_TO_OUTER` /
    /// later-referenced vars via statement prepending (`tryPrepend`).
    can_hoist_stmt: bool,
    /// Map from original binding symbol -> hoisted local `VarSymbol`.
    vars: HashMap<SymId, SymId>,
    /// Newly declared binding `VarDecl`s in this scope (or hoisted into this block).
    decls: Vec<TreeId>,
    /// For `Block` fence: hoisted decls to prepend before the current statement.
    hoisted_for_stmt: Vec<TreeId>,
    /// For `Block` fence: `MATCH_BINDING` symbols referenced in statements after the current one.
    used_later: HashSet<SymId>,
}

impl BindingScope {
    fn basic() -> Self {
        Self {
            is_fence: false,
            can_hoist_stmt: false,
            vars: HashMap::new(),
            decls: Vec::new(),
            hoisted_for_stmt: Vec::new(),
            used_later: HashSet::new(),
        }
    }

    fn fence() -> Self {
        Self {
            is_fence: true,
            can_hoist_stmt: false,
            vars: HashMap::new(),
            decls: Vec::new(),
            hoisted_for_stmt: Vec::new(),
            used_later: HashSet::new(),
        }
    }

    fn block_fence() -> Self {
        Self {
            is_fence: true,
            can_hoist_stmt: true,
            vars: HashMap::new(),
            decls: Vec::new(),
            hoisted_for_stmt: Vec::new(),
            used_later: HashSet::new(),
        }
    }
}

/// Unrolled record pattern: primary binding pattern + optional nested guard expression.
struct UnrolledRecordPattern {
    primary_pattern: TreeId,
    guard: Option<TreeId>,
}

struct TransPatterns {
    current_class: Option<SymId>,
    current_method: Option<SymId>,
    current_value: Option<SymId>,
    var_index: u32,
    scopes: Vec<BindingScope>,
    /// Synthetic guards attached to `PatternCaseLabel` trees during record-pattern unrolling.
    synthetic_guards: HashMap<TreeId, TreeId>,
    /// Whether an `InstanceOf` pattern test allows `null` (for unconditional nested record components).
    allow_null_tests: HashMap<TreeId, bool>,
}

impl TransPatterns {
    fn new() -> Self {
        Self {
            current_class: None,
            current_method: None,
            current_value: None,
            var_index: 0,
            scopes: vec![BindingScope::block_fence()],
            synthetic_guards: HashMap::new(),
            allow_null_tests: HashMap::new(),
        }
    }

    fn fresh_name(&mut self, ctx: &mut CompilerContext<'_>, prefix: &str) -> NameId {
        let idx = self.var_index;
        self.var_index += 1;
        ctx.names.from_str(&format!("{prefix}${idx}"))
    }

    fn owner_sym(&self, ctx: &CompilerContext<'_>) -> SymId {
        self.current_method
            .or(self.current_class)
            .unwrap_or(ctx.symtab.no_symbol)
    }

    fn make_local_var(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        name: NameId,
        ty: TypeId,
        extra_flags: u64,
    ) -> SymId {
        let owner = self.owner_sym(ctx);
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

    fn make_var_decl(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        vsym: SymId,
        init: Option<TreeId>,
    ) -> TreeId {
        let vflags = ctx.syms[vsym].flags;
        let vty = ctx.syms[vsym].ty;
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

    fn make_ident(ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) -> TreeId {
        let ty = ctx.syms[sym].ty;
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

    fn make_bool_lit(ctx: &mut CompilerContext<'_>, pos: Pos, val: bool) -> TreeId {
        let bty = ctx
            .types
            .alloc_const(ctx.symtab.boolean_type, ConstValue::Int(i32::from(val)));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(bty),
            kind: TreeKind::Literal {
                typetag: TypeTag::Boolean,
                value: Some(ConstValue::Int(i32::from(val))),
            },
        })
    }

    fn make_int_lit(ctx: &mut CompilerContext<'_>, pos: Pos, val: i32) -> TreeId {
        let ity = ctx
            .types
            .alloc_const(ctx.symtab.int_type, ConstValue::Int(val));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ity),
            kind: TreeKind::Literal {
                typetag: TypeTag::Int,
                value: Some(ConstValue::Int(val)),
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

    fn make_binary(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        op: BinaryOp,
        lhs: TreeId,
        rhs: TreeId,
    ) -> TreeId {
        let lty = ctx.trees[lhs].ty.unwrap_or(ctx.symtab.boolean_type);
        let rty = ctx.trees[rhs].ty.unwrap_or(ctx.symtab.boolean_type);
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

    fn make_unary(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        op: UnaryOp,
        arg: TreeId,
    ) -> TreeId {
        let aty = ctx.trees[arg].ty.unwrap_or(ctx.symtab.boolean_type);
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

    fn make_cast(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        expr: TreeId,
        target: TypeId,
    ) -> TreeId {
        let expr_ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
        if types::is_same_type(ctx, expr_ty, target)
            || (!types::is_primitive(ctx, expr_ty)
                && !types::is_primitive(ctx, target)
                && ctx.types[expr_ty].tag != TypeTag::Bot
                && types::is_subtype(ctx, expr_ty, target))
        {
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

    fn make_type_test(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        expr: TreeId,
        target_ty: TypeId,
    ) -> TreeId {
        let pat_tree = Self::make_type_tree(ctx, pos, target_ty);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ctx.symtab.boolean_type),
            kind: TreeKind::InstanceOf {
                expr,
                pattern: pat_tree,
            },
        })
    }

    fn primary_pattern_type(ctx: &mut CompilerContext<'_>, pat: TreeId) -> TypeId {
        match ctx.trees[pat].kind {
            TreeKind::BindingPattern { var } => {
                if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[var].kind {
                    types::erasure(ctx, ctx.syms[s].ty)
                } else {
                    ctx.trees[pat]
                        .ty
                        .map(|t| types::erasure(ctx, t))
                        .unwrap_or(ctx.symtab.object_type)
                }
            }
            TreeKind::RecordPattern { record: Some(r), .. } => types::erasure(ctx, ctx.syms[r].ty),
            _ => ctx.trees[pat]
                .ty
                .map(|t| types::erasure(ctx, t))
                .unwrap_or(ctx.symtab.object_type),
        }
    }

    fn is_null_case_label(ctx: &CompilerContext<'_>, label: TreeId) -> bool {
        if let TreeKind::ConstantCaseLabel { expr } = ctx.trees[label].kind {
            matches!(
                ctx.trees[expr].kind,
                TreeKind::Literal {
                    typetag: TypeTag::Bot,
                    ..
                }
            )
        } else {
            false
        }
    }

    /// Collect all `MATCH_BINDING` `Ident` symbols referenced within `tree`.
    fn collect_match_binding_refs(
        ctx: &CompilerContext<'_>,
        tree: TreeId,
        out: &mut HashSet<SymId>,
    ) {
        match &ctx.trees[tree].kind {
            TreeKind::Ident { sym: Some(s), .. } => {
                if (ctx.syms[*s].flags & flags::MATCH_BINDING) != 0 {
                    out.insert(*s);
                }
            }
            TreeKind::Block { stats, .. } => {
                for &s in stats {
                    Self::collect_match_binding_refs(ctx, s, out);
                }
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                Self::collect_match_binding_refs(ctx, *cond, out);
                Self::collect_match_binding_refs(ctx, *thenpart, out);
                if let Some(el) = elsepart {
                    Self::collect_match_binding_refs(ctx, *el, out);
                }
            }
            TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
                Self::collect_match_binding_refs(ctx, *cond, out);
                Self::collect_match_binding_refs(ctx, *body, out);
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                for &s in init {
                    Self::collect_match_binding_refs(ctx, s, out);
                }
                if let Some(c) = cond {
                    Self::collect_match_binding_refs(ctx, *c, out);
                }
                for &s in step {
                    Self::collect_match_binding_refs(ctx, s, out);
                }
                Self::collect_match_binding_refs(ctx, *body, out);
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                Self::collect_match_binding_refs(ctx, *var, out);
                Self::collect_match_binding_refs(ctx, *expr, out);
                Self::collect_match_binding_refs(ctx, *body, out);
            }
            TreeKind::LabeledStatement { body, .. } => {
                Self::collect_match_binding_refs(ctx, *body, out);
            }
            TreeKind::Synchronized { lock, body } => {
                Self::collect_match_binding_refs(ctx, *lock, out);
                Self::collect_match_binding_refs(ctx, *body, out);
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                for &r in resources {
                    Self::collect_match_binding_refs(ctx, r, out);
                }
                Self::collect_match_binding_refs(ctx, *body, out);
                for &c in catchers {
                    Self::collect_match_binding_refs(ctx, c, out);
                }
                if let Some(f) = finalizer {
                    Self::collect_match_binding_refs(ctx, *f, out);
                }
            }
            TreeKind::Catch { body, .. } => {
                Self::collect_match_binding_refs(ctx, *body, out);
            }
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                Self::collect_match_binding_refs(ctx, *selector, out);
                for &c in cases {
                    Self::collect_match_binding_refs(ctx, c, out);
                }
            }
            TreeKind::Case {
                labels,
                guard,
                stats,
                ..
            } => {
                for &l in labels {
                    Self::collect_match_binding_refs(ctx, l, out);
                }
                if let Some(g) = guard {
                    Self::collect_match_binding_refs(ctx, *g, out);
                }
                for &s in stats {
                    Self::collect_match_binding_refs(ctx, s, out);
                }
            }
            TreeKind::ConstantCaseLabel { expr } => {
                Self::collect_match_binding_refs(ctx, *expr, out);
            }
            TreeKind::VarDecl { init, .. } => {
                if let Some(e) = init {
                    Self::collect_match_binding_refs(ctx, *e, out);
                }
            }
            TreeKind::Exec { expr }
            | TreeKind::Throw { expr }
            | TreeKind::Yield { value: expr, .. }
            | TreeKind::Parens { expr }
            | TreeKind::Unary { arg: expr, .. }
            | TreeKind::TypeCast { expr, .. }
            | TreeKind::Select { selected: expr, .. }
            | TreeKind::MemberReference { expr, .. }
            | TreeKind::InstanceOf { expr, .. } => {
                Self::collect_match_binding_refs(ctx, *expr, out);
            }
            TreeKind::Return { expr } => {
                if let Some(e) = expr {
                    Self::collect_match_binding_refs(ctx, *e, out);
                }
            }
            TreeKind::Assert { cond, detail } => {
                Self::collect_match_binding_refs(ctx, *cond, out);
                if let Some(d) = detail {
                    Self::collect_match_binding_refs(ctx, *d, out);
                }
            }
            TreeKind::Binary { lhs, rhs, .. }
            | TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Indexed {
                indexed: lhs,
                index: rhs,
            } => {
                Self::collect_match_binding_refs(ctx, *lhs, out);
                Self::collect_match_binding_refs(ctx, *rhs, out);
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                Self::collect_match_binding_refs(ctx, *cond, out);
                Self::collect_match_binding_refs(ctx, *truepart, out);
                Self::collect_match_binding_refs(ctx, *falsepart, out);
            }
            TreeKind::Apply { meth, args, .. } => {
                Self::collect_match_binding_refs(ctx, *meth, out);
                for &a in args {
                    Self::collect_match_binding_refs(ctx, a, out);
                }
            }
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                if let Some(e) = encl {
                    Self::collect_match_binding_refs(ctx, *e, out);
                }
                for &a in args {
                    Self::collect_match_binding_refs(ctx, a, out);
                }
                if let Some(d) = def {
                    Self::collect_match_binding_refs(ctx, *d, out);
                }
            }
            TreeKind::NewArray { dims, elems, .. } => {
                for &d in dims {
                    Self::collect_match_binding_refs(ctx, d, out);
                }
                if let Some(es) = elems {
                    for &e in es {
                        Self::collect_match_binding_refs(ctx, e, out);
                    }
                }
            }
            TreeKind::Lambda { body, .. } => {
                Self::collect_match_binding_refs(ctx, *body, out);
            }
            TreeKind::LetExpr { defs, expr } => {
                for &d in defs {
                    Self::collect_match_binding_refs(ctx, d, out);
                }
                Self::collect_match_binding_refs(ctx, *expr, out);
            }
            TreeKind::ClassDecl { defs, .. } => {
                for &d in defs {
                    Self::collect_match_binding_refs(ctx, d, out);
                }
            }
            TreeKind::MethodDecl { body, .. } => {
                if let Some(b) = body {
                    Self::collect_match_binding_refs(ctx, *b, out);
                }
            }
            _ => {}
        }
    }

    /// Declare a binding variable in the outermost active `BasicBindingContext` directly inside
    /// the nearest enclosing declaration fence (matching `TransPatterns.BasicBindingContext.bindingDeclared`),
    /// or hoist to an enclosing `Block` fence if preserved (`MATCH_BINDING_TO_OUTER` or referenced
    /// in later statements of that block).
    fn declare_binding(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        orig_sym: SymId,
    ) -> Option<SymId> {
        // Unnamed pattern variable `_` needs no local slot.
        if ctx.syms[orig_sym].name == ctx.names.underscore
            || ctx.syms[orig_sym].name == ctx.names.empty
        {
            return None;
        }
        if let Some(existing) = self.lookup_binding(orig_sym) {
            return Some(existing);
        }
        let bty = types::erasure(ctx, ctx.syms[orig_sym].ty);
        let bname = ctx.syms[orig_sym].name;
        let orig_flags = ctx.syms[orig_sym].flags;

        let local_sym = self.make_local_var(
            ctx,
            pos,
            bname,
            bty,
            orig_flags & !(flags::MATCH_BINDING | flags::MATCH_BINDING_TO_OUTER | flags::FINAL),
        );
        let decl = Self::make_var_decl(ctx, pos, local_sym, None);

        // Check if preserved into an enclosing `Block` fence (either via `MATCH_BINDING_TO_OUTER`
        // or referenced by statements after the current statement in an enclosing block).
        let outermost_used_fence = self
            .scopes
            .iter()
            .enumerate()
            .find(|(_, sc)| sc.can_hoist_stmt && sc.used_later.contains(&orig_sym))
            .map(|(idx, _)| idx);

        if let Some(fence_idx) = outermost_used_fence {
            let scope = &mut self.scopes[fence_idx];
            scope.vars.insert(orig_sym, local_sym);
            scope.hoisted_for_stmt.push(decl);
            return Some(local_sym);
        }

        if (orig_flags & flags::MATCH_BINDING_TO_OUTER) != 0 {
            for scope in self.scopes.iter_mut().rev() {
                if scope.can_hoist_stmt {
                    scope.vars.insert(orig_sym, local_sym);
                    scope.hoisted_for_stmt.push(decl);
                    return Some(local_sym);
                }
            }
        }

        // Delegate up through nested `BasicBindingContext`s to the outermost `Basic` scope
        // directly inside the nearest enclosing declaration fence (`BasicBindingContext.bindingDeclared`).
        let mut target_idx: Option<usize> = None;
        for idx in (0..self.scopes.len()).rev() {
            if self.scopes[idx].is_fence {
                break;
            }
            target_idx = Some(idx);
        }
        if let Some(idx) = target_idx {
            let scope = &mut self.scopes[idx];
            scope.vars.insert(orig_sym, local_sym);
            scope.decls.push(decl);
        } else if let Some(scope) = self.scopes.last_mut() {
            scope.vars.insert(orig_sym, local_sym);
            if scope.can_hoist_stmt {
                scope.hoisted_for_stmt.push(decl);
            } else {
                scope.decls.push(decl);
            }
        }
        Some(local_sym)
    }

    fn lookup_binding(&self, orig_sym: SymId) -> Option<SymId> {
        for scope in self.scopes.iter().rev() {
            if let Some(&v) = scope.vars.get(&orig_sym) {
                return Some(v);
            }
        }
        None
    }

    fn decorate_expression(&mut self, ctx: &mut CompilerContext<'_>, expr: TreeId) -> TreeId {
        let Some(scope) = self.scopes.last_mut() else {
            return expr;
        };
        if scope.decls.is_empty() {
            return expr;
        }
        let defs = std::mem::take(&mut scope.decls);
        let pos = ctx.trees[expr].pos;
        let ty = ctx.trees[expr].ty;
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty,
            kind: TreeKind::LetExpr { defs, expr },
        })
    }

    fn decorate_statement(&mut self, ctx: &mut CompilerContext<'_>, stat: TreeId) -> TreeId {
        let Some(scope) = self.scopes.last_mut() else {
            return stat;
        };
        if scope.decls.is_empty() {
            return stat;
        }
        let mut stats = std::mem::take(&mut scope.decls);
        stats.push(stat);
        let pos = ctx.trees[stat].pos;
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats,
                endpos: pos,
            },
        })
    }

    // ========================================================================
    // Record pattern unrolling + MatchException wrapper
    // ========================================================================

    /// Wrap a record component accessor call in `try { tmp = rec.acc(); } catch (Throwable t) { throw new MatchException(t.toString(), t); }`.
    fn wrap_accessor_with_match_exception(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        call_expr: TreeId,
        comp_ty: TypeId,
    ) -> TreeId {
        let tmp_name = self.fresh_name(ctx, "rc");
        let tmp_sym = self.make_local_var(ctx, pos, tmp_name, comp_ty, 0);
        let tmp_decl = Self::make_var_decl(ctx, pos, tmp_sym, None);

        let assign_lhs = Self::make_ident(ctx, pos, tmp_sym);
        let assign_expr = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(comp_ty),
            kind: TreeKind::Assign {
                lhs: assign_lhs,
                rhs: call_expr,
            },
        });
        let assign_stmt = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Exec { expr: assign_expr },
        ));
        let try_body = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![assign_stmt],
                endpos: pos,
            },
        });

        // `catch (Throwable $ex) { throw new MatchException($ex.toString(), $ex); }`
        let ex_name = self.fresh_name(ctx, "catch");
        let thr_ty = ctx.symtab.throwable_type;
        let ex_sym = self.make_local_var(ctx, pos, ex_name, thr_ty, 0);
        let ex_param = Self::make_var_decl(ctx, pos, ex_sym, None);

        let to_string_sym = Self::lookup_method_by_sig(
            ctx,
            thr_ty,
            ctx.names.to_string,
            &[],
            ctx.symtab.string_type,
        );
        let ex_ident_1 = Self::make_ident(ctx, pos, ex_sym);
        let to_str_select = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ctx.syms[to_string_sym].ty),
            kind: TreeKind::Select {
                selected: ex_ident_1,
                name: ctx.names.to_string,
                sym: Some(to_string_sym),
            },
        });
        let to_str_call = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ctx.symtab.string_type),
            kind: TreeKind::Apply {
                typeargs: Vec::new(),
                meth: to_str_select,
                args: Vec::new(),
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        });

        let ex_ident_2 = Self::make_ident(ctx, pos, ex_sym);
        let match_exc_ty = ctx.symtab.match_exception_type;
        let match_exc_ctor = Self::lookup_ctor_by_sig(
            ctx,
            match_exc_ty,
            &[ctx.symtab.string_type, thr_ty],
        );
        let match_exc_clazz = Self::make_type_tree(ctx, pos, match_exc_ty);
        let new_match_exc = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(match_exc_ty),
            kind: TreeKind::NewClass {
                encl: None,
                typeargs: Vec::new(),
                clazz: match_exc_clazz,
                args: vec![to_str_call, ex_ident_2],
                def: None,
                constructor: Some(match_exc_ctor),
                varargs_element: None,
                constructor_type: Some(ctx.syms[match_exc_ctor].ty),
                poly_kind: PolyKind::Standalone,
            },
        });
        let throw_stmt = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Throw {
                expr: new_match_exc,
            },
        ));
        let catch_body = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![throw_stmt],
                endpos: pos,
            },
        });
        let catch_tree = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Catch {
                param: ex_param,
                body: catch_body,
            },
        ));
        let try_tree = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Try {
                resources: Vec::new(),
                body: try_body,
                catchers: vec![catch_tree],
                finalizer: None,
                finally_can_complete_normally: false,
            },
        ));
        let res_ident = Self::make_ident(ctx, pos, tmp_sym);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(comp_ty),
            kind: TreeKind::LetExpr {
                defs: vec![tmp_decl, try_tree],
                expr: res_ident,
            },
        })
    }

    fn unroll_record_pattern(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        rec_pat: TreeId,
    ) -> UnrolledRecordPattern {
        let pos = ctx.trees[rec_pat].pos;
        let (nested, record_sym, full_comp_types) = match ctx.trees[rec_pat].kind.clone() {
            TreeKind::RecordPattern {
                nested,
                record,
                full_component_types,
                ..
            } => (nested, record, full_component_types),
            _ => {
                return UnrolledRecordPattern {
                    primary_pattern: rec_pat,
                    guard: None,
                };
            }
        };

        let Some(rec_sym) = record_sym else {
            return UnrolledRecordPattern {
                primary_pattern: rec_pat,
                guard: None,
            };
        };
        ctx.complete(rec_sym);

        let rec_ty = types::erasure(ctx, ctx.syms[rec_sym].ty);
        let temp_name = self.fresh_name(ctx, "b");
        let temp_sym = self.make_local_var(ctx, pos, temp_name, rec_ty, flags::MATCH_BINDING);
        let temp_decl = Self::make_var_decl(ctx, pos, temp_sym, None);

        let components = match &ctx.syms[rec_sym].detail {
            SymKind::Class(c) => c.record_components.clone(),
            _ => Vec::new(),
        };

        let mut first_level: Option<TreeId> = None;
        let mut second_level: Option<TreeId> = None;

        for (idx, (&rc_sym, &nested_pat)) in components.iter().zip(nested.iter()).enumerate() {
            let comp_ty = full_comp_types
                .get(idx)
                .map(|&t| types::erasure(ctx, t))
                .unwrap_or_else(|| types::erasure(ctx, ctx.syms[rc_sym].ty));

            let (nested_binding, allow_null) = match ctx.trees[nested_pat].kind {
                TreeKind::RecordPattern { .. } => {
                    let sub = self.unroll_record_pattern(ctx, nested_pat);
                    if let Some(g) = sub.guard {
                        second_level = Some(match second_level {
                            None => g,
                            Some(prev) => Self::make_binary(ctx, pos, BinaryOp::And, prev, g),
                        });
                    }
                    (sub.primary_pattern, false)
                }
                TreeKind::AnyPattern => (nested_pat, true),
                TreeKind::BindingPattern { .. } => {
                    let bty = Self::primary_pattern_type(ctx, nested_pat);
                    let boxed_bty = types::boxed_type_or_type(ctx, bty);
                    let allow = types::is_subtype(ctx, comp_ty, boxed_bty);
                    (nested_pat, allow)
                }
                _ => (nested_pat, false),
            };

            // Find component accessor method symbol.
            let accessor_sym = match &ctx.syms[rc_sym].detail {
                SymKind::Var(v) => v.accessor,
                _ => None,
            }
            .unwrap_or_else(|| {
                Self::lookup_method_by_sig(ctx, rec_ty, ctx.syms[rc_sym].name, &[], comp_ty)
            });
            let acc_ret_ty = types::erasure(ctx, types::return_type(ctx, ctx.syms[accessor_sym].ty));
            let acc_mty = types::erasure(ctx, ctx.syms[accessor_sym].ty);
            let rec_ident = Self::make_ident(ctx, pos, temp_sym);
            let acc_sel = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(acc_mty),
                kind: TreeKind::Select {
                    selected: rec_ident,
                    name: ctx.syms[accessor_sym].name,
                    sym: Some(accessor_sym),
                },
            });
            let acc_call = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(acc_ret_ty),
                kind: TreeKind::Apply {
                    typeargs: Vec::new(),
                    meth: acc_sel,
                    args: Vec::new(),
                    varargs_element: None,
                    poly_kind: PolyKind::Standalone,
                },
            });
            let safe_val = self.wrap_accessor_with_match_exception(ctx, pos, acc_call, acc_ret_ty);
            let cast_val = Self::make_cast(ctx, pos, safe_val, comp_ty);

            let check = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ctx.symtab.boolean_type),
                kind: TreeKind::InstanceOf {
                    expr: cast_val,
                    pattern: nested_binding,
                },
            });
            self.allow_null_tests.insert(check, allow_null);

            first_level = Some(match first_level {
                None => check,
                Some(prev) => Self::make_binary(ctx, pos, BinaryOp::And, prev, check),
            });
        }

        let guard = match (first_level, second_level) {
            (Some(f), Some(s)) => Some(Self::make_binary(ctx, pos, BinaryOp::And, f, s)),
            (Some(f), None) => Some(f),
            (None, Some(s)) => Some(s),
            (None, None) => None,
        };

        let primary = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(rec_ty),
            kind: TreeKind::BindingPattern { var: temp_decl },
        });
        UnrolledRecordPattern {
            primary_pattern: primary,
            guard,
        }
    }

    // ========================================================================
    // Bootstrap method & ConstantDynamic builders (`SwitchBootstraps`, `ConstantBootstraps`)
    // ========================================================================

    fn lookup_method_by_sig(
        ctx: &mut CompilerContext<'_>,
        owner_ty: TypeId,
        name: NameId,
        param_tys: &[TypeId],
        ret_ty: TypeId,
    ) -> SymId {
        if let Some(csym) = ctx.types[owner_ty].tsym {
            ctx.complete(csym);
            let members = types::members_closure_symbols(ctx, owner_ty, false);
            for msym in members {
                if ctx.syms[msym].kind != Kind::Mth || ctx.syms[msym].name != name {
                    continue;
                }
                let p = types::param_types(ctx, ctx.syms[msym].ty);
                if p.len() == param_tys.len() {
                    return msym;
                }
            }
            // Synthesize binary method ref if classfile wasn't loaded/matched.
            let mtype = ctx.types.alloc_method(
                param_tys.to_vec(),
                ret_ty,
                Vec::new(),
                ctx.symtab.method_class,
            );
            return ctx.syms.alloc(SymData {
                kind: Kind::Mth,
                flags: flags::PUBLIC,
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

    fn lookup_static_method_by_sig(
        ctx: &mut CompilerContext<'_>,
        owner_ty: TypeId,
        name: NameId,
        param_tys: &[TypeId],
        ret_ty: TypeId,
    ) -> SymId {
        if let Some(csym) = ctx.types[owner_ty].tsym {
            ctx.complete(csym);
            if let SymKind::Class(ref cdata) = ctx.syms[csym].detail
                && let Some(sc) = cdata.members_field
            {
                for msym in ctx.scopes.get_symbols_by_name(sc, name) {
                    if ctx.syms[msym].kind == Kind::Mth && ctx.syms[msym].is_static() {
                        let p = types::param_types(ctx, ctx.syms[msym].ty);
                        if p.len() == param_tys.len() {
                            return msym;
                        }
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
                flags: flags::PUBLIC | flags::STATIC,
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

    fn lookup_ctor_by_sig(
        ctx: &mut CompilerContext<'_>,
        owner_ty: TypeId,
        param_tys: &[TypeId],
    ) -> SymId {
        if let Some(csym) = ctx.types[owner_ty].tsym {
            ctx.complete(csym);
            if let SymKind::Class(ref cdata) = ctx.syms[csym].detail
                && let Some(sc) = cdata.members_field
            {
                for msym in ctx.scopes.get_symbols_by_name(sc, ctx.names.init) {
                    if ctx.syms[msym].kind == Kind::Mth {
                        let p = types::param_types(ctx, ctx.syms[msym].ty);
                        if p.len() == param_tys.len() {
                            return msym;
                        }
                    }
                }
            }
            let mtype = ctx.types.alloc_method(
                param_tys.to_vec(),
                ctx.symtab.void_type,
                Vec::new(),
                ctx.symtab.method_class,
            );
            return ctx.syms.alloc(SymData {
                kind: Kind::Mth,
                flags: flags::PUBLIC,
                name: ctx.names.init,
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

    /// Build `ConstantBootstraps.primitiveClass` `DynamicVarSymbol` (`TransPatterns.makePrimitive`).
    fn make_primitive_condy(ctx: &mut CompilerContext<'_>, prim_ty: TypeId) -> BootstrapStaticArg {
        let bsm_name = ctx.names.from_str("primitiveClass");
        let bsm = Self::lookup_static_method_by_sig(
            ctx,
            ctx.symtab.constant_bootstraps_type,
            bsm_name,
            &[
                ctx.symtab.method_handles_lookup_type,
                ctx.symtab.string_type,
                ctx.symtab.class_type,
            ],
            ctx.symtab.class_type,
        );
        let desc = types::jvm_descriptor(ctx, prim_ty);
        let dyn_name = ctx.names.from_str(&desc);
        let dyn_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::SYNTHETIC | flags::STATIC,
            name: dyn_name,
            owner: Some(ctx.symtab.no_symbol),
            ty: ctx.symtab.class_type,
            erasure_field: Some(ctx.symtab.class_type),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                dynamic: Some(DynamicMeta {
                    bsm,
                    bsm_kind: REF_INVOKESTATIC,
                    static_args: Vec::new(),
                }),
                ..Default::default()
            }),
        });
        BootstrapStaticArg::Dynamic(dyn_sym)
    }

    /// Build `ConstantBootstraps.getStaticFinal` `DynamicVarSymbol` for `Boolean.TRUE`/`FALSE`.
    fn make_boolean_condy(ctx: &mut CompilerContext<'_>, val: i32) -> BootstrapStaticArg {
        let bsm_name = ctx.names.from_str("getStaticFinal");
        let bsm = Self::lookup_static_method_by_sig(
            ctx,
            ctx.symtab.constant_bootstraps_type,
            bsm_name,
            &[
                ctx.symtab.method_handles_lookup_type,
                ctx.symtab.string_type,
                ctx.symtab.class_type,
            ],
            ctx.symtab.object_type,
        );
        let dyn_name = ctx.names.from_str(if val == 0 { "FALSE" } else { "TRUE" });
        let dyn_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::SYNTHETIC | flags::STATIC,
            name: dyn_name,
            owner: Some(ctx.symtab.no_symbol),
            ty: ctx.symtab.boxed_boolean_type,
            erasure_field: Some(ctx.symtab.boxed_boolean_type),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                dynamic: Some(DynamicMeta {
                    bsm,
                    bsm_kind: REF_INVOKESTATIC,
                    static_args: Vec::new(),
                }),
                ..Default::default()
            }),
        });
        BootstrapStaticArg::Dynamic(dyn_sym)
    }

    /// Build `Enum.EnumDesc` `DynamicVarSymbol` via `ConstantBootstraps.invoke` (`TransPatterns.createEnumDesc`).
    fn make_enum_desc_condy(
        ctx: &mut CompilerContext<'_>,
        enum_class: SymId,
        const_name: NameId,
    ) -> BootstrapStaticArg {
        let class_desc_of = Self::lookup_static_method_by_sig(
            ctx,
            ctx.symtab.class_desc_type,
            ctx.names.of,
            &[ctx.symtab.string_type],
            ctx.symtab.class_desc_type,
        );
        let enum_desc_of = Self::lookup_static_method_by_sig(
            ctx,
            ctx.symtab.enum_desc_type,
            ctx.names.of,
            &[ctx.symtab.class_desc_type, ctx.symtab.string_type],
            ctx.symtab.enum_desc_type,
        );
        let obj_arr = types::make_array_type(ctx, ctx.symtab.object_type);
        let invoke_bsm = Self::lookup_static_method_by_sig(
            ctx,
            ctx.symtab.constant_bootstraps_type,
            ctx.names.invoke,
            &[
                ctx.symtab.method_handles_lookup_type,
                ctx.symtab.string_type,
                ctx.symtab.class_type,
                ctx.symtab.method_handle_type,
                obj_arr,
            ],
            ctx.symtab.object_type,
        );

        let enum_flat = ctx.names.as_str(types::flat_name(ctx, enum_class)).to_owned();
        let class_desc_dyn = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::SYNTHETIC | flags::STATIC,
            name: ctx.names.invoke,
            owner: Some(ctx.symtab.no_symbol),
            ty: ctx.symtab.class_desc_type,
            erasure_field: Some(ctx.symtab.class_desc_type),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                dynamic: Some(DynamicMeta {
                    bsm: invoke_bsm,
                    bsm_kind: REF_INVOKESTATIC,
                    static_args: vec![
                        BootstrapStaticArg::MethodHandle {
                            kind: REF_INVOKESTATIC,
                            sym: class_desc_of,
                        },
                        BootstrapStaticArg::Const(ConstValue::String(enum_flat)),
                    ],
                }),
                ..Default::default()
            }),
        });

        let const_str = ctx.names.as_str(const_name).to_owned();
        let enum_desc_dyn = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::SYNTHETIC | flags::STATIC,
            name: ctx.names.invoke,
            owner: Some(ctx.symtab.no_symbol),
            ty: ctx.symtab.enum_desc_type,
            erasure_field: Some(ctx.symtab.enum_desc_type),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                dynamic: Some(DynamicMeta {
                    bsm: invoke_bsm,
                    bsm_kind: REF_INVOKESTATIC,
                    static_args: vec![
                        BootstrapStaticArg::MethodHandle {
                            kind: REF_INVOKESTATIC,
                            sym: enum_desc_of,
                        },
                        BootstrapStaticArg::Dynamic(class_desc_dyn),
                        BootstrapStaticArg::Const(ConstValue::String(const_str)),
                    ],
                }),
                ..Default::default()
            }),
        });
        BootstrapStaticArg::Dynamic(enum_desc_dyn)
    }

    fn label_to_bsm_arg(
        ctx: &mut CompilerContext<'_>,
        label: TreeId,
        sel_ty: TypeId,
    ) -> Option<BootstrapStaticArg> {
        match ctx.trees[label].kind {
            TreeKind::PatternCaseLabel { pat } => {
                let pty = Self::primary_pattern_type(ctx, pat);
                if types::is_reference(ctx, pty) {
                    if types::is_subtype(ctx, sel_ty, pty) && !types::is_primitive(ctx, sel_ty) {
                        Some(BootstrapStaticArg::Class(sel_ty))
                    } else {
                        Some(BootstrapStaticArg::Class(pty))
                    }
                } else {
                    Some(Self::make_primitive_condy(ctx, pty))
                }
            }
            TreeKind::ConstantCaseLabel { expr } if !Self::is_null_case_label(ctx, label) => {
                if let Some(sym) = tree_info::symbol(&ctx.trees, expr)
                    && ctx.syms[sym].is_enum()
                    && ctx.syms[sym].kind == Kind::Var
                {
                    let sel_is_enum = ctx.types[sel_ty]
                        .tsym
                        .is_some_and(|s| ctx.syms[s].is_enum());
                    if sel_is_enum {
                        let s = ctx.names.as_str(ctx.syms[sym].name).to_owned();
                        return Some(BootstrapStaticArg::Const(ConstValue::String(s)));
                    } else if let Some(owner) = ctx.syms[sym].owner {
                        return Some(Self::make_enum_desc_condy(ctx, owner, ctx.syms[sym].name));
                    }
                }
                let ety = ctx.trees[expr].ty?;
                let cv = ctx.types[ety].metadata.const_value.clone().or_else(|| {
                    match &ctx.trees[expr].kind {
                        TreeKind::Literal { value, .. } => value.clone(),
                        _ => None,
                    }
                })?;
                match ctx.types[ety].tag {
                    TypeTag::Boolean => Some(Self::make_boolean_condy(ctx, cv.as_int().unwrap_or(0))),
                    _ => Some(BootstrapStaticArg::Const(cv)),
                }
            }
            _ => None,
        }
    }

    // ========================================================================
    // Pattern Switch translation (`TransPatterns.handleSwitch`)
    // ========================================================================

    fn handle_switch(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        selector: TreeId,
        cases: Vec<TreeId>,
        has_total_pattern: bool,
        pattern_switch: bool,
        is_expr: bool,
    ) -> TreeId {
        if !pattern_switch {
            let new_sel = self.translate(ctx, selector);
            let new_cases: Vec<TreeId> = cases.into_iter().map(|c| self.translate(ctx, c)).collect();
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
                    *s = new_sel;
                    *cs = new_cases;
                }
                _ => {}
            }
            return tree;
        }

        let pos = ctx.trees[tree].pos;
        let orig_sel_ty = ctx.trees[selector].ty.unwrap_or(ctx.symtab.object_type);
        let sel_ty = if ctx.types[orig_sel_ty].tag == TypeTag::Bot {
            ctx.symtab.object_type
        } else {
            types::erasure(ctx, orig_sel_ty)
        };

        // Step 1: Unroll all record patterns in case labels into binding patterns + synthetic guards,
        // and append `break` to `CaseKind::Rule` cases in statement switches.
        let mut unrolled_cases = Vec::with_capacity(cases.len());
        let num_cases = cases.len();
        for (idx, case_tree) in cases.into_iter().enumerate() {
            let (case_kind, labels, guard, mut stats, completes_normally) =
                match ctx.trees[case_tree].kind.clone() {
                    TreeKind::Case {
                        case_kind,
                        labels,
                        guard,
                        stats,
                        completes_normally,
                    } => (case_kind, labels, guard, stats, completes_normally),
                    _ => {
                        unrolled_cases.push(case_tree);
                        continue;
                    }
                };
            let mut new_labels = Vec::with_capacity(labels.len());
            for lbl in labels {
                if let TreeKind::PatternCaseLabel { pat } = ctx.trees[lbl].kind
                    && matches!(ctx.trees[pat].kind, TreeKind::RecordPattern { .. })
                {
                    let unrolled = self.unroll_record_pattern(ctx, pat);
                    let new_lbl = ctx.trees.alloc(TreeNode::new(
                        ctx.trees[lbl].pos,
                        TreeKind::PatternCaseLabel {
                            pat: unrolled.primary_pattern,
                        },
                    ));
                    if let Some(g) = unrolled.guard {
                        self.synthetic_guards.insert(new_lbl, g);
                    }
                    new_labels.push(new_lbl);
                } else {
                    new_labels.push(lbl);
                }
            }
            if !is_expr && (case_kind == CaseKind::Rule || (idx + 1 == num_cases && completes_normally)) {
                let bpos = stats
                    .last()
                    .map_or(ctx.trees[case_tree].pos, |&s| ctx.trees[s].pos);
                let brk = ctx.trees.alloc(TreeNode::new(
                    bpos,
                    TreeKind::Break {
                        label: None,
                        target: Some(tree),
                    },
                ));
                stats.push(brk);
            }
            if let TreeKind::Case {
                labels: ref mut ls,
                guard: ref mut g,
                stats: ref mut ss,
                ..
            } = ctx.trees[case_tree].kind
            {
                *ls = new_labels;
                *g = guard;
                *ss = stats;
            }
            unrolled_cases.push(case_tree);
        }

        // Step 2: Create selector temp + restart index locals.
        let mut prelude_stats: Vec<TreeId> = Vec::new();
        let has_null_case = unrolled_cases.iter().any(|&c| {
            if let TreeKind::Case { ref labels, .. } = ctx.trees[c].kind {
                labels.iter().any(|&l| Self::is_null_case_label(ctx, l))
            } else {
                false
            }
        });
        let translated_sel = self.translate(ctx, selector);
        let sel_init = if !has_null_case && !types::is_primitive(ctx, sel_ty) {
            Self::make_unary(ctx, pos, UnaryOp::NullChk, translated_sel)
        } else {
            translated_sel
        };
        let sel_name = self.fresh_name(ctx, "selector");
        let sel_var = self.make_local_var(ctx, pos, sel_name, sel_ty, 0);
        prelude_stats.push(Self::make_var_decl(ctx, pos, sel_var, Some(sel_init)));

        let idx_name = self.fresh_name(ctx, "index");
        let idx_var = self.make_local_var(ctx, pos, idx_name, ctx.symtab.int_type, 0);
        let zero = Self::make_int_lit(ctx, pos, 0);
        prelude_stats.push(Self::make_var_decl(ctx, pos, idx_var, Some(zero)));

        // Step 3: Collect bootstrap static arguments and construct `DynamicMethodSymbol`.
        // Matches `TransPatterns.handleSwitch`: every non-default label (including unconditional
        // pattern labels) contributes its bootstrap static argument.
        let mut static_args: Vec<BootstrapStaticArg> = Vec::new();
        let last_case_id = unrolled_cases.last().copied();
        for &c in &unrolled_cases {
            if let TreeKind::Case { ref labels, .. } = ctx.trees[c].kind {
                let labels_clone = labels.clone();
                for lbl in labels_clone {
                    if matches!(ctx.trees[lbl].kind, TreeKind::DefaultCaseLabel) {
                        continue;
                    }
                    if let Some(arg) = Self::label_to_bsm_arg(ctx, lbl, sel_ty) {
                        static_args.push(arg);
                    }
                }
            }
        }

        let enum_selector = ctx.types[sel_ty]
            .tsym
            .is_some_and(|s| ctx.syms[s].is_enum());
        let bsm_name = if enum_selector {
            ctx.names.enum_switch
        } else {
            ctx.names.type_switch
        };
        let obj_arr = types::make_array_type(ctx, ctx.symtab.object_type);
        let bsm_sym = Self::lookup_static_method_by_sig(
            ctx,
            ctx.symtab.switch_bootstraps_type,
            bsm_name,
            &[
                ctx.symtab.method_handles_lookup_type,
                ctx.symtab.string_type,
                ctx.symtab.method_type_type,
                obj_arr,
            ],
            ctx.symtab.call_site_type,
        );
        let indy_type = ctx.types.alloc_method(
            vec![sel_ty, ctx.symtab.int_type],
            ctx.symtab.int_type,
            Vec::new(),
            ctx.symtab.method_class,
        );
        let dyn_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC | flags::STATIC | flags::SYNTHETIC,
            name: bsm_name,
            owner: Some(ctx.symtab.no_symbol),
            ty: indy_type,
            erasure_field: Some(indy_type),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData {
                dynamic: Some(DynamicMeta {
                    bsm: bsm_sym,
                    bsm_kind: REF_INVOKESTATIC,
                    static_args,
                }),
                ..Default::default()
            }),
        });

        let sb_owner_tree = Self::make_type_tree(ctx, pos, ctx.symtab.switch_bootstraps_type);
        let indy_select = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(indy_type),
            kind: TreeKind::Select {
                selected: sb_owner_tree,
                name: bsm_name,
                sym: Some(dyn_sym),
            },
        });
        let sel_ident = Self::make_ident(ctx, pos, sel_var);
        let idx_ident = Self::make_ident(ctx, pos, idx_var);
        let indy_call = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ctx.symtab.int_type),
            kind: TreeKind::Apply {
                typeargs: Vec::new(),
                meth: indy_select,
                args: vec![sel_ident, idx_ident],
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        });

        // Step 4: Translate each case arm: emit binding assignments + guard/nested-pattern restart checks,
        // and replace labels with integer indices (splitting multi-label cases so `Gen` gets 1 label per Case!).
        self.scopes.push(BindingScope::fence());
        let mut case_index: i32 = 0;
        let mut has_default = false;
        let mut final_cases: Vec<TreeId> = Vec::new();

        for case_tree in unrolled_cases {
            let cpos = ctx.trees[case_tree].pos;
            let (case_kind, labels, guard, stats, completes_normally) =
                match ctx.trees[case_tree].kind.clone() {
                    TreeKind::Case {
                        case_kind,
                        labels,
                        guard,
                        stats,
                        completes_normally,
                    } => (case_kind, labels, guard, stats, completes_normally),
                    _ => {
                        final_cases.push(case_tree);
                        continue;
                    }
                };

            let pattern_labels: Vec<TreeId> = labels
                .iter()
                .copied()
                .filter(|&l| matches!(ctx.trees[l].kind, TreeKind::PatternCaseLabel { .. }))
                .collect();

            let mut new_stats: Vec<TreeId> = Vec::new();
            if !pattern_labels.is_empty() || guard.is_some() {
                self.scopes.push(BindingScope::basic());
                let prev_val = self.current_value;
                self.current_value = Some(sel_var);

                let mut test_expr: Option<TreeId> = None;
                let multi_diff = pattern_labels.len() > 1;
                for &plbl in &pattern_labels {
                    if let TreeKind::PatternCaseLabel { pat } = ctx.trees[plbl].kind {
                        let mut ptest = self.translate(ctx, pat);
                        if multi_diff {
                            let pty = Self::primary_pattern_type(ctx, pat);
                            let s_id = Self::make_ident(ctx, cpos, sel_var);
                            let tt = Self::make_type_test(ctx, cpos, s_id, pty);
                            ptest = Self::make_binary(ctx, cpos, BinaryOp::And, tt, ptest);
                        }
                        if let Some(sguard) = self.synthetic_guards.remove(&plbl) {
                            let tg = self.translate(ctx, sguard);
                            ptest = Self::make_binary(ctx, cpos, BinaryOp::And, ptest, tg);
                        }
                        test_expr = Some(match test_expr {
                            None => ptest,
                            Some(prev) => Self::make_binary(ctx, cpos, BinaryOp::Or, prev, ptest),
                        });
                    }
                }
                if let Some(g) = guard {
                    let tg = self.translate(ctx, g);
                    test_expr = Some(match test_expr {
                        None => tg,
                        Some(prev) => Self::make_binary(ctx, cpos, BinaryOp::And, prev, tg),
                    });
                }

                let translated_body: Vec<TreeId> =
                    stats.into_iter().map(|s| self.translate(ctx, s)).collect();

                let scope_decls = self
                    .scopes
                    .pop()
                    .map(|s| s.decls)
                    .unwrap_or_default();
                self.current_value = prev_val;

                new_stats.extend(scope_decls);
                if let Some(test) = test_expr {
                    let next_idx = case_index + (pattern_labels.len().max(1) as i32);
                    let not_test = Self::make_unary(ctx, cpos, UnaryOp::Not, test);
                    let idx_lhs = Self::make_ident(ctx, cpos, idx_var);
                    let idx_rhs = Self::make_int_lit(ctx, cpos, next_idx);
                    let set_idx = ctx.trees.alloc(TreeNode {
                        pos: cpos,
                        end_pos: cpos,
                        ty: Some(ctx.symtab.int_type),
                        kind: TreeKind::Assign {
                            lhs: idx_lhs,
                            rhs: idx_rhs,
                        },
                    });
                    let set_idx_stmt =
                        ctx.trees.alloc(TreeNode::new(cpos, TreeKind::Exec { expr: set_idx }));
                    let cont_stmt = ctx.trees.alloc(TreeNode::new(
                        cpos,
                        TreeKind::Continue {
                            label: None,
                            target: Some(tree),
                        },
                    ));
                    let fail_block = ctx.trees.alloc(TreeNode {
                        pos: cpos,
                        end_pos: cpos,
                        ty: None,
                        kind: TreeKind::Block {
                            flags: 0,
                            stats: vec![set_idx_stmt, cont_stmt],
                            endpos: cpos,
                        },
                    });
                    let guard_if = ctx.trees.alloc(TreeNode::new(
                        cpos,
                        TreeKind::If {
                            cond: not_test,
                            thenpart: fail_block,
                            elsepart: None,
                        },
                    ));
                    new_stats.push(guard_if);
                }
                new_stats.extend(translated_body);
            } else {
                new_stats = stats.into_iter().map(|s| self.translate(ctx, s)).collect();
            }

            // Convert labels to integer constant labels (or default), flattening multi-label cases
            // into separate single-label `Case`s so `Gen.handle_switch` handles every label!
            let mut int_labels: Vec<TreeId> = Vec::new();
            let mut default_added = false;
            for lbl in labels {
                if default_added {
                    break;
                }
                if matches!(ctx.trees[lbl].kind, TreeKind::DefaultCaseLabel) {
                    int_labels.push(lbl);
                    has_default = true;
                    default_added = true;
                } else if has_total_pattern
                    && !has_default
                    && Some(case_tree) == last_case_id
                    && matches!(ctx.trees[lbl].kind, TreeKind::PatternCaseLabel { .. })
                {
                    let def_lbl = ctx
                        .trees
                        .alloc(TreeNode::new(cpos, TreeKind::DefaultCaseLabel));
                    int_labels.push(def_lbl);
                    has_default = true;
                    default_added = true;
                } else {
                    let val = if Self::is_null_case_label(ctx, lbl) {
                        -1
                    } else {
                        let v = case_index;
                        case_index += 1;
                        v
                    };
                    let lit = Self::make_int_lit(ctx, cpos, val);
                    let clbl = ctx.trees.alloc(TreeNode::new(
                        cpos,
                        TreeKind::ConstantCaseLabel { expr: lit },
                    ));
                    int_labels.push(clbl);
                }
            }

            if int_labels.len() <= 1 {
                if let TreeKind::Case {
                    labels: ref mut ls,
                    guard: ref mut g,
                    stats: ref mut ss,
                    ..
                } = ctx.trees[case_tree].kind
                {
                    *ls = int_labels;
                    *g = None;
                    *ss = new_stats;
                }
                final_cases.push(case_tree);
            } else {
                let last_idx = int_labels.len() - 1;
                for (li, lbl) in int_labels.into_iter().enumerate() {
                    let case_stats = if li == last_idx {
                        std::mem::take(&mut new_stats)
                    } else {
                        Vec::new()
                    };
                    let cnode = ctx.trees.alloc(TreeNode::new(
                        cpos,
                        TreeKind::Case {
                            case_kind,
                            labels: vec![lbl],
                            guard: None,
                            stats: case_stats,
                            completes_normally: li != last_idx || completes_normally,
                        },
                    ));
                    final_cases.push(cnode);
                }
            }
        }

        // If exhaustive switch expression or sealed switch lacks default, synthesize
        // `default: throw new MatchException(null, null);`.
        if !has_default && is_expr {
            let match_exc_ty = ctx.symtab.match_exception_type;
            let ctor = Self::lookup_ctor_by_sig(
                ctx,
                match_exc_ty,
                &[ctx.symtab.string_type, ctx.symtab.throwable_type],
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
            let throw_me = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Throw { expr: new_me },
            ));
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
            // Matches `TransPatterns.handleSwitch`: synthetic exhaustive `default: throw new MatchException(null, null)`
            // is prepended before the user cases.
            final_cases.insert(0, def_case);
        }
        self.scopes.pop();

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
                *s = indy_call;
                *cs = final_cases;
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
                    defs: prelude_stats,
                    expr: tree,
                },
            })
        } else {
            prelude_stats.push(tree);
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: prelude_stats,
                    endpos: pos,
                },
            })
        }
    }

    // ========================================================================
    // AST visitor
    // ========================================================================

    fn translate_list(&mut self, ctx: &mut CompilerContext<'_>, list: Vec<TreeId>) -> Vec<TreeId> {
        list.into_iter().map(|t| self.translate(ctx, t)).collect()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "1:1 javac TransPatterns.java visitor across all JCTree variants"
    )]
    fn translate(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl { defs, sym, .. } => {
                let prev_class = self.current_class;
                let prev_method = self.current_method;
                self.current_class = sym;
                self.current_method = None;
                self.scopes.push(BindingScope::fence());
                let new_defs = self.translate_list(ctx, defs);
                self.scopes.pop();
                if let TreeKind::ClassDecl {
                    defs: ref mut ds, ..
                } = ctx.trees[tree].kind
                {
                    *ds = new_defs;
                }
                self.current_class = prev_class;
                self.current_method = prev_method;
                tree
            }
            TreeKind::MethodDecl { body, sym, .. } => {
                let prev_method = self.current_method;
                let prev_idx = self.var_index;
                self.current_method = sym;
                self.var_index = 0;
                self.scopes.push(BindingScope::fence());
                let new_body = body.map(|b| self.translate(ctx, b));
                self.scopes.pop();
                if let TreeKind::MethodDecl {
                    body: ref mut bd, ..
                } = ctx.trees[tree].kind
                {
                    *bd = new_body;
                }
                self.current_method = prev_method;
                self.var_index = prev_idx;
                tree
            }
            TreeKind::Block { stats, .. } => {
                self.scopes.push(BindingScope::block_fence());
                let mut out_stats = Vec::with_capacity(stats.len());
                for i in 0..stats.len() {
                    let mut used_later = HashSet::new();
                    for &later in &stats[i + 1..] {
                        Self::collect_match_binding_refs(ctx, later, &mut used_later);
                    }
                    if let Some(scope) = self.scopes.last_mut() {
                        scope.used_later = used_later;
                    }
                    let translated = self.translate(ctx, stats[i]);
                    if let Some(scope) = self.scopes.last_mut()
                        && !scope.hoisted_for_stmt.is_empty()
                    {
                        out_stats.extend(scope.hoisted_for_stmt.drain(..));
                    }
                    out_stats.push(translated);
                }
                self.scopes.pop();
                if let TreeKind::Block {
                    stats: ref mut ss, ..
                } = ctx.trees[tree].kind
                {
                    *ss = out_stats;
                }
                tree
            }
            TreeKind::InstanceOf { expr, pattern } => {
                let is_pat = matches!(
                    ctx.trees[pattern].kind,
                    TreeKind::BindingPattern { .. }
                        | TreeKind::RecordPattern { .. }
                        | TreeKind::AnyPattern
                );
                if !is_pat {
                    let new_expr = self.translate(ctx, expr);
                    if let TreeKind::InstanceOf {
                        expr: ref mut e, ..
                    } = ctx.trees[tree].kind
                    {
                        *e = new_expr;
                    }
                    return tree;
                }

                let pos = ctx.trees[tree].pos;
                let allow_null = self.allow_null_tests.remove(&tree).unwrap_or(false);
                let mut extra_cond: Option<TreeId> = None;
                let primary_pat = if matches!(ctx.trees[pattern].kind, TreeKind::RecordPattern { .. })
                {
                    let unrolled = self.unroll_record_pattern(ctx, pattern);
                    extra_cond = unrolled.guard;
                    unrolled.primary_pattern
                } else {
                    pattern
                };

                self.scopes.push(BindingScope::basic());
                let prev_val = self.current_value;

                let translated_expr = self.translate(ctx, expr);
                let expr_ty = ctx.trees[translated_expr]
                    .ty
                    .map(|t| {
                        if ctx.types[t].tag == TypeTag::Bot {
                            ctx.symtab.object_type
                        } else {
                            t
                        }
                    })
                    .unwrap_or(ctx.symtab.object_type);

                let expr_local_sym = tree_info::symbol(&ctx.trees, translated_expr).filter(|&s| {
                    ctx.syms[s].kind == Kind::Var
                        && ctx.syms[s]
                            .owner
                            .is_some_and(|o| matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var))
                });
                let temp_sym = if let Some(existing) = expr_local_sym {
                    existing
                } else {
                    let tname = self.fresh_name(ctx, "patt");
                    self.make_local_var(ctx, pos, tname, expr_ty, flags::FINAL)
                };
                self.current_value = Some(temp_sym);

                let principal_ty = Self::primary_pattern_type(ctx, primary_pat);
                let mut res_expr = self.translate(ctx, primary_pat);

                if !allow_null || !types::is_subtype(ctx, ctx.syms[temp_sym].ty, principal_ty) {
                    let t_ident = Self::make_ident(ctx, pos, temp_sym);
                    let tt = Self::make_type_test(ctx, pos, t_ident, principal_ty);
                    res_expr = Self::make_binary(ctx, pos, BinaryOp::And, tt, res_expr);
                }

                if let Some(ec) = extra_cond {
                    let tec = self.translate(ctx, ec);
                    res_expr = Self::make_binary(ctx, pos, BinaryOp::And, res_expr, tec);
                }

                if expr_local_sym != Some(temp_sym) {
                    let temp_decl = Self::make_var_decl(ctx, pos, temp_sym, Some(translated_expr));
                    res_expr = ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: Some(ctx.symtab.boolean_type),
                        kind: TreeKind::LetExpr {
                            defs: vec![temp_decl],
                            expr: res_expr,
                        },
                    });
                }

                let decorated = self.decorate_expression(ctx, res_expr);
                self.current_value = prev_val;
                self.scopes.pop();
                decorated
            }
            TreeKind::AnyPattern => Self::make_bool_lit(ctx, ctx.trees[tree].pos, true),
            TreeKind::BindingPattern { var } => {
                let pos = ctx.trees[tree].pos;
                let orig_sym = match ctx.trees[var].kind {
                    TreeKind::VarDecl { sym: Some(s), .. } => s,
                    _ => return Self::make_bool_lit(ctx, pos, true),
                };
                let cast_ty = Self::primary_pattern_type(ctx, tree);
                if let Some(binding_var) = self.declare_binding(ctx, pos, orig_sym)
                    && let Some(cur_val) = self.current_value
                {
                    let val_ident = Self::make_ident(ctx, pos, cur_val);
                    let cast_val = Self::make_cast(ctx, pos, val_ident, cast_ty);
                    let assign_lhs = Self::make_ident(ctx, pos, binding_var);
                    let assign = ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: Some(ctx.syms[binding_var].ty),
                        kind: TreeKind::Assign {
                            lhs: assign_lhs,
                            rhs: cast_val,
                        },
                    });
                    let exec = ctx.trees.alloc(TreeNode::new(pos, TreeKind::Exec { expr: assign }));
                    let true_lit = Self::make_bool_lit(ctx, pos, true);
                    ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: Some(ctx.symtab.boolean_type),
                        kind: TreeKind::LetExpr {
                            defs: vec![exec],
                            expr: true_lit,
                        },
                    })
                } else {
                    Self::make_bool_lit(ctx, pos, true)
                }
            }
            TreeKind::Ident { sym: Some(s), .. } => {
                if (ctx.syms[s].flags & flags::MATCH_BINDING) != 0
                    && let Some(mapped) = self.lookup_binding(s)
                {
                    return Self::make_ident(ctx, ctx.trees[tree].pos, mapped);
                }
                tree
            }
            TreeKind::Switch {
                selector,
                cases,
                has_total_pattern,
                pattern_switch,
            } => self.handle_switch(
                ctx,
                tree,
                selector,
                cases,
                has_total_pattern,
                pattern_switch,
                false,
            ),
            TreeKind::SwitchExpression {
                selector,
                cases,
                has_total_pattern,
                pattern_switch,
                ..
            } => self.handle_switch(
                ctx,
                tree,
                selector,
                cases,
                has_total_pattern,
                pattern_switch,
                true,
            ),
            TreeKind::Case {
                labels,
                guard,
                stats,
                ..
            } => {
                let new_labels = self.translate_list(ctx, labels);
                let new_guard = guard.map(|g| self.translate(ctx, g));
                let new_stats = self.translate_list(ctx, stats);
                if let TreeKind::Case {
                    labels: ref mut ls,
                    guard: ref mut g,
                    stats: ref mut ss,
                    ..
                } = ctx.trees[tree].kind
                {
                    *ls = new_labels;
                    *g = new_guard;
                    *ss = new_stats;
                }
                tree
            }
            TreeKind::Binary { lhs, rhs, .. } => {
                self.scopes.push(BindingScope::basic());
                let new_lhs = self.translate(ctx, lhs);
                let new_rhs = self.translate(ctx, rhs);
                if let TreeKind::Binary {
                    lhs: ref mut l,
                    rhs: ref mut r,
                    ..
                } = ctx.trees[tree].kind
                {
                    *l = new_lhs;
                    *r = new_rhs;
                }
                let res = self.decorate_expression(ctx, tree);
                self.scopes.pop();
                res
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                self.scopes.push(BindingScope::basic());
                let new_cond = self.translate(ctx, cond);
                let new_true = self.translate(ctx, truepart);
                let new_false = self.translate(ctx, falsepart);
                if let TreeKind::Conditional {
                    cond: ref mut c,
                    truepart: ref mut t,
                    falsepart: ref mut f,
                    ..
                } = ctx.trees[tree].kind
                {
                    *c = new_cond;
                    *t = new_true;
                    *f = new_false;
                }
                let res = self.decorate_expression(ctx, tree);
                self.scopes.pop();
                res
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                self.scopes.push(BindingScope::basic());
                let new_cond = self.translate(ctx, cond);
                let new_then = self.translate(ctx, thenpart);
                let new_else = elsepart.map(|e| self.translate(ctx, e));
                if let TreeKind::If {
                    cond: ref mut c,
                    thenpart: ref mut t,
                    elsepart: ref mut el,
                } = ctx.trees[tree].kind
                {
                    *c = new_cond;
                    *t = new_then;
                    *el = new_else;
                }
                let res = self.decorate_statement(ctx, tree);
                self.scopes.pop();
                res
            }
            TreeKind::WhileLoop { cond, body } => {
                self.scopes.push(BindingScope::basic());
                let new_cond = self.translate(ctx, cond);
                let new_body = self.translate(ctx, body);
                if let TreeKind::WhileLoop {
                    cond: ref mut c,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *c = new_cond;
                    *b = new_body;
                }
                let res = self.decorate_statement(ctx, tree);
                self.scopes.pop();
                res
            }
            TreeKind::DoWhileLoop { body, cond } => {
                self.scopes.push(BindingScope::basic());
                let new_body = self.translate(ctx, body);
                let new_cond = self.translate(ctx, cond);
                if let TreeKind::DoWhileLoop {
                    body: ref mut b,
                    cond: ref mut c,
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                    *c = new_cond;
                }
                let res = self.decorate_statement(ctx, tree);
                self.scopes.pop();
                res
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                self.scopes.push(BindingScope::basic());
                let new_init = self.translate_list(ctx, init);
                let new_cond = cond.map(|c| self.translate(ctx, c));
                let new_step = self.translate_list(ctx, step);
                let new_body = self.translate(ctx, body);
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
                let res = self.decorate_statement(ctx, tree);
                self.scopes.pop();
                res
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                let new_var = self.translate(ctx, var);
                let new_expr = self.translate(ctx, expr);
                let new_body = self.translate(ctx, body);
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
                let new_body = self.translate(ctx, body);
                if let TreeKind::LabeledStatement {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                }
                tree
            }
            TreeKind::Synchronized { lock, body } => {
                let new_lock = self.translate(ctx, lock);
                let new_body = self.translate(ctx, body);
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
                let new_res = self.translate_list(ctx, resources);
                let new_body = self.translate(ctx, body);
                let new_catchers = self.translate_list(ctx, catchers);
                let new_fin = finalizer.map(|f| self.translate(ctx, f));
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
                let new_body = self.translate(ctx, body);
                if let TreeKind::Catch {
                    param: _,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                }
                let _ = param;
                tree
            }
            TreeKind::VarDecl { init, .. } => {
                let new_init = init.map(|e| self.translate(ctx, e));
                if let TreeKind::VarDecl {
                    init: ref mut ini, ..
                } = ctx.trees[tree].kind
                {
                    *ini = new_init;
                }
                tree
            }
            TreeKind::Exec { expr } => {
                let new_expr = self.translate(ctx, expr);
                if let TreeKind::Exec { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Return { expr } => {
                let new_expr = expr.map(|e| self.translate(ctx, e));
                if let TreeKind::Return { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Yield { value, .. } => {
                let new_val = self.translate(ctx, value);
                if let TreeKind::Yield {
                    value: ref mut v, ..
                } = ctx.trees[tree].kind
                {
                    *v = new_val;
                }
                tree
            }
            TreeKind::Throw { expr } => {
                let new_expr = self.translate(ctx, expr);
                if let TreeKind::Throw { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Assert { cond, detail } => {
                let new_cond = self.translate(ctx, cond);
                let new_detail = detail.map(|d| self.translate(ctx, d));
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
            TreeKind::Apply { meth, args, .. } => {
                let new_meth = self.translate(ctx, meth);
                let new_args = self.translate_list(ctx, args);
                if let TreeKind::Apply {
                    meth: ref mut m,
                    args: ref mut a,
                    ..
                } = ctx.trees[tree].kind
                {
                    *m = new_meth;
                    *a = new_args;
                }
                tree
            }
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                let new_encl = encl.map(|e| self.translate(ctx, e));
                let new_args = self.translate_list(ctx, args);
                let new_def = def.map(|d| self.translate(ctx, d));
                if let TreeKind::NewClass {
                    encl: ref mut en,
                    args: ref mut a,
                    def: ref mut df,
                    ..
                } = ctx.trees[tree].kind
                {
                    *en = new_encl;
                    *a = new_args;
                    *df = new_def;
                }
                tree
            }
            TreeKind::NewArray { dims, elems, .. } => {
                let new_dims = self.translate_list(ctx, dims);
                let new_elems = elems.map(|es| self.translate_list(ctx, es));
                if let TreeKind::NewArray {
                    dims: ref mut ds,
                    elems: ref mut el,
                    ..
                } = ctx.trees[tree].kind
                {
                    *ds = new_dims;
                    *el = new_elems;
                }
                tree
            }
            TreeKind::Lambda { body, .. } => {
                self.scopes.push(BindingScope::fence());
                let new_body = self.translate(ctx, body);
                self.scopes.pop();
                if let TreeKind::Lambda {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                }
                tree
            }
            TreeKind::Parens { expr } => {
                let new_expr = self.translate(ctx, expr);
                if let TreeKind::Parens { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Assign { lhs, rhs } => {
                let new_lhs = self.translate(ctx, lhs);
                let new_rhs = self.translate(ctx, rhs);
                if let TreeKind::Assign {
                    lhs: ref mut l,
                    rhs: ref mut r,
                } = ctx.trees[tree].kind
                {
                    *l = new_lhs;
                    *r = new_rhs;
                }
                tree
            }
            TreeKind::AssignOp { lhs, rhs, .. } => {
                let new_lhs = self.translate(ctx, lhs);
                let new_rhs = self.translate(ctx, rhs);
                if let TreeKind::AssignOp {
                    lhs: ref mut l,
                    rhs: ref mut r,
                ..
                } = ctx.trees[tree].kind
                {
                    *l = new_lhs;
                    *r = new_rhs;
                }
                tree
            }
            TreeKind::Unary { arg, .. } => {
                let new_arg = self.translate(ctx, arg);
                if let TreeKind::Unary {
                    arg: ref mut a, ..
                } = ctx.trees[tree].kind
                {
                    *a = new_arg;
                }
                tree
            }
            TreeKind::TypeCast { expr, .. } => {
                let new_expr = self.translate(ctx, expr);
                if let TreeKind::TypeCast {
                    expr: ref mut e, ..
                } = ctx.trees[tree].kind
                {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Indexed { indexed, index } => {
                let new_arr = self.translate(ctx, indexed);
                let new_idx = self.translate(ctx, index);
                if let TreeKind::Indexed {
                    indexed: ref mut a,
                    index: ref mut i,
                } = ctx.trees[tree].kind
                {
                    *a = new_arr;
                    *i = new_idx;
                }
                tree
            }
            TreeKind::Select { selected, .. } => {
                let new_sel = self.translate(ctx, selected);
                if let TreeKind::Select {
                    selected: ref mut s,
                    ..
                } = ctx.trees[tree].kind
                {
                    *s = new_sel;
                }
                tree
            }
            TreeKind::MemberReference { expr, .. } => {
                let new_expr = self.translate(ctx, expr);
                if let TreeKind::MemberReference {
                    expr: ref mut e, ..
                } = ctx.trees[tree].kind
                {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::LetExpr { defs, expr } => {
                let new_defs = self.translate_list(ctx, defs);
                let new_expr = self.translate(ctx, expr);
                if let TreeKind::LetExpr {
                    defs: ref mut ds,
                    expr: ref mut ex,
                } = ctx.trees[tree].kind
                {
                    *ds = new_defs;
                    *ex = new_expr;
                }
                tree
            }
            _ => tree,
        }
    }
}
