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

use hashbrown::HashMap;

use crate::code::{
    BootstrapStaticArg, Completer, ConstValue, DynamicMeta, Kind, MethodSymData, SymData, SymId,
    SymKind, TypeId, TypeKind, TypeTag, VarSymData, flags, types,
};
use crate::comp::env::EnvId;
use crate::comp::operators;
use crate::context::CompilerContext;
use crate::jvm::class_file::REF_INVOKESTATIC;
use crate::tree::jctree::PatternMatchingCatch;
use crate::tree::{BinaryOp, CaseKind, PolyKind, TreeId, TreeKind, TreeNode, UnaryOp, tree_info};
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
    /// True for `Block` declaration fences that accept preserved (`MATCH_BINDING_TO_OUTER`)
    /// vars via statement prepending (`tryPrepend`).
    can_hoist_stmt: bool,
    /// Ordered map from original binding symbol -> hoisted local `VarSymbol` (`LinkedHashMap`).
    vars: Vec<(SymId, SymId)>,
    /// For `Block` fence: hoisted decls to prepend before the current statement.
    hoisted_for_stmt: Vec<TreeId>,
}

impl BindingScope {
    fn basic() -> Self {
        Self {
            is_fence: false,
            can_hoist_stmt: false,
            vars: Vec::new(),
            hoisted_for_stmt: Vec::new(),
        }
    }

    fn fence() -> Self {
        Self {
            is_fence: true,
            can_hoist_stmt: false,
            vars: Vec::new(),
            hoisted_for_stmt: Vec::new(),
        }
    }

    fn block_fence() -> Self {
        Self {
            is_fence: true,
            can_hoist_stmt: true,
            vars: Vec::new(),
            hoisted_for_stmt: Vec::new(),
        }
    }

    fn get(&self, orig_sym: SymId) -> Option<SymId> {
        self.vars
            .iter()
            .find_map(|&(k, v)| (k == orig_sym).then_some(v))
    }

    fn insert(&mut self, orig_sym: SymId, local_sym: SymId) {
        if let Some(entry) = self.vars.iter_mut().find(|(k, _)| *k == orig_sym) {
            entry.1 = local_sym;
        } else {
            self.vars.push((orig_sym, local_sym));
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
    /// Record component accessor calls collected within the current enclosing block
    /// (`TransPatterns.deconstructorCalls`).
    deconstructor_calls: Option<Vec<TreeId>>,
    /// Current `TreeMaker.pos` mirrored from `TransPatterns.make.pos`.
    make_pos: Pos,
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
            deconstructor_calls: None,
            make_pos: 0,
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
        // Use non-constant `boolean_type` so `Lower.visitLetExpr` copying `expr.ty` onto an
        // enclosing `LetExpr([Exec(binding = ...)], true)` does not mark the side-effecting
        // `LetExpr` as compile-time constant `true` (which `Lower.visitBinary` would fold away).
        // `Gen.visit_literal` still creates an immediate `CondItem` from `value`.
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ctx.symtab.boolean_type),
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

    fn make_unary(ctx: &mut CompilerContext<'_>, pos: Pos, op: UnaryOp, arg: TreeId) -> TreeId {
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

    fn make_cast(ctx: &mut CompilerContext<'_>, pos: Pos, expr: TreeId, target: TypeId) -> TreeId {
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
            TreeKind::RecordPattern {
                record: Some(r), ..
            } => types::erasure(ctx, ctx.syms[r].ty),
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

    /// Declare a binding variable in the outermost active `BasicBindingContext` directly inside
    /// the nearest enclosing declaration fence (`TransPatterns.BasicBindingContext.bindingDeclared`).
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
            self.scopes[idx].insert(orig_sym, local_sym);
        } else if let Some(scope) = self.scopes.last_mut() {
            scope.insert(orig_sym, local_sym);
            if scope.can_hoist_stmt {
                let decl = Self::make_var_decl(ctx, pos, local_sym, None);
                scope.hoisted_for_stmt.push(decl);
            }
        }
        Some(local_sym)
    }

    fn lookup_binding(&self, orig_sym: SymId) -> Option<SymId> {
        for scope in self.scopes.iter().rev() {
            if let Some(v) = scope.get(orig_sym) {
                return Some(v);
            }
        }
        None
    }

    /// Emit hoisted `VarDecl`s for the current `BasicBindingContext`, prepending preserved
    /// bindings (`flags::MATCH_BINDING_TO_OUTER`) into the immediate parent `Block` fence
    /// (`TransPatterns.BasicBindingContext.bindingVars`).
    fn binding_vars(&mut self, ctx: &mut CompilerContext<'_>, diag_pos: Pos) -> Vec<TreeId> {
        let len = self.scopes.len();
        if len == 0 || self.scopes[len - 1].vars.is_empty() {
            return Vec::new();
        }
        let vars = std::mem::take(&mut self.scopes[len - 1].vars);
        let parent_can_hoist = len >= 2 && self.scopes[len - 2].can_hoist_stmt;
        let mut stats = Vec::with_capacity(vars.len());
        for (orig_sym, local_sym) in vars {
            let decl = Self::make_var_decl(ctx, diag_pos, local_sym, None);
            let is_preserved = (ctx.syms[orig_sym].flags & flags::MATCH_BINDING_TO_OUTER) != 0;
            if is_preserved && parent_can_hoist {
                self.scopes[len - 2].insert(orig_sym, local_sym);
                self.scopes[len - 2].hoisted_for_stmt.push(decl);
            } else {
                stats.push(decl);
            }
        }
        stats
    }

    /// Wrap `expr` in nested single-decl `LetExpr`s matching `TransPatterns.BasicBindingContext.decorateExpression`.
    fn decorate_expression(&mut self, ctx: &mut CompilerContext<'_>, expr: TreeId) -> TreeId {
        let Some(scope) = self.scopes.last_mut() else {
            return expr;
        };
        if scope.vars.is_empty() {
            return expr;
        }
        let vars = std::mem::take(&mut scope.vars);
        let pos = ctx.trees[expr].pos;
        let ty = ctx.trees[expr].ty;
        let mut cur = expr;
        for (_, local_sym) in vars {
            let decl = Self::make_var_decl(ctx, pos, local_sym, None);
            cur = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty,
                kind: TreeKind::LetExpr {
                    defs: vec![decl],
                    expr: cur,
                },
            });
        }
        cur
    }

    /// Wrap `stat` in a `Block` with non-preserved hoisted `VarDecl`s (`TransPatterns.BasicBindingContext.decorateStatement`).
    fn decorate_statement(&mut self, ctx: &mut CompilerContext<'_>, stat: TreeId) -> TreeId {
        let pos = ctx.trees[stat].pos;
        let mut stats = self.binding_vars(ctx, pos);
        if stats.is_empty() {
            return stat;
        }
        stats.push(stat);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: crate::util::NOPOS,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats,
                endpos: crate::util::NOPOS,
            },
        })
    }

    // ========================================================================
    // Record pattern unrolling + shared PatternMatchingCatch (`TransPatterns.java`)
    // ========================================================================

    /// Attach a shared `catch (Throwable t) { throw new MatchException(t.toString(), t); }`
    /// handler to `block` for all collected `deconstructor_calls`
    /// (`TransPatterns.preparePatternMatchingCatchIfNeeded`).
    fn prepare_pattern_matching_catch_if_needed(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        block: TreeId,
    ) {
        let Some(calls) = self.deconstructor_calls.take() else {
            return;
        };
        if calls.is_empty() {
            return;
        }
        let pos = self.make_pos;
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
        let match_exc_ctor =
            Self::lookup_ctor_by_sig(ctx, match_exc_ty, &[ctx.symtab.string_type, thr_ty]);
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
        ctx.trees.pattern_matching_catches.insert(
            block,
            PatternMatchingCatch {
                handler: catch_tree,
                calls_to_handle: calls,
            },
        );
    }

    /// Right-associative `&&` join matching `TransPatterns.mergeConditions`.
    fn merge_conditions(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        left: TreeId,
        right: TreeId,
    ) -> TreeId {
        if let TreeKind::Binary {
            op: BinaryOp::And,
            rhs,
            ..
        } = ctx.trees[left].kind
        {
            let new_rhs = Self::merge_conditions(ctx, pos, rhs, right);
            if let TreeKind::Binary { rhs: ref mut r, .. } = ctx.trees[left].kind {
                *r = new_rhs;
            }
            left
        } else {
            Self::make_binary(ctx, pos, BinaryOp::And, left, right)
        }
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
                            Some(prev) => Self::merge_conditions(ctx, pos, prev, g),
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
            let acc_ret_ty =
                types::erasure(ctx, types::return_type(ctx, ctx.syms[accessor_sym].ty));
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
            self.make_pos = pos;
            self.deconstructor_calls
                .get_or_insert_with(Vec::new)
                .push(acc_call);
            let cast_val = Self::make_cast(ctx, pos, acc_call, comp_ty);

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
                Some(prev) => Self::merge_conditions(ctx, pos, prev, check),
            });
        }

        let guard = match (first_level, second_level) {
            (Some(f), Some(s)) => Some(Self::merge_conditions(ctx, pos, f, s)),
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

        let enum_flat = ctx
            .names
            .as_str(types::flat_name(ctx, enum_class))
            .to_owned();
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
                let inner_expr = tree_info::skip_parens(&ctx.trees, expr);
                if let Some(sym) = tree_info::symbol(&ctx.trees, inner_expr)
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
                    TypeTag::Boolean => {
                        Some(Self::make_boolean_condy(ctx, cv.as_int().unwrap_or(0)))
                    }
                    _ => Some(BootstrapStaticArg::Const(cv)),
                }
            }
            _ => None,
        }
    }

    // ========================================================================
    // Nested record-pattern switch grouping (`TransPatterns.processCases`, `fixupContinue`,
    // `patchCompletingNormallyCases`, `ReplaceVar`, `TreeDiffer`)
    // ========================================================================

    /// Replace all `Ident` references to `from` with `to` across `tree` (including synthetic guards).
    fn replace_var(&self, ctx: &mut CompilerContext<'_>, tree: TreeId, from: SymId, to: SymId) {
        if from == to {
            return;
        }
        match ctx.trees[tree].kind.clone() {
            TreeKind::Ident { sym: Some(s), .. } if s == from => {
                let to_name = ctx.syms[to].name;
                if let TreeKind::Ident {
                    ref mut name,
                    ref mut sym,
                } = ctx.trees[tree].kind
                {
                    *name = to_name;
                    *sym = Some(to);
                }
            }
            TreeKind::PatternCaseLabel { pat } => {
                self.replace_var(ctx, pat, from, to);
                if let Some(&sg) = self.synthetic_guards.get(&tree) {
                    self.replace_var(ctx, sg, from, to);
                }
            }
            TreeKind::Case {
                labels,
                guard,
                stats,
                ..
            } => {
                for l in labels {
                    self.replace_var(ctx, l, from, to);
                }
                if let Some(g) = guard {
                    self.replace_var(ctx, g, from, to);
                }
                for s in stats {
                    self.replace_var(ctx, s, from, to);
                }
            }
            TreeKind::Block { stats, .. } => {
                for s in stats {
                    self.replace_var(ctx, s, from, to);
                }
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                self.replace_var(ctx, cond, from, to);
                self.replace_var(ctx, thenpart, from, to);
                if let Some(e) = elsepart {
                    self.replace_var(ctx, e, from, to);
                }
            }
            TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
                self.replace_var(ctx, cond, from, to);
                self.replace_var(ctx, body, from, to);
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                for s in init {
                    self.replace_var(ctx, s, from, to);
                }
                if let Some(c) = cond {
                    self.replace_var(ctx, c, from, to);
                }
                for s in step {
                    self.replace_var(ctx, s, from, to);
                }
                self.replace_var(ctx, body, from, to);
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                self.replace_var(ctx, var, from, to);
                self.replace_var(ctx, expr, from, to);
                self.replace_var(ctx, body, from, to);
            }
            TreeKind::LabeledStatement { body, .. } => self.replace_var(ctx, body, from, to),
            TreeKind::Synchronized { lock, body } => {
                self.replace_var(ctx, lock, from, to);
                self.replace_var(ctx, body, from, to);
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                for r in resources {
                    self.replace_var(ctx, r, from, to);
                }
                self.replace_var(ctx, body, from, to);
                for c in catchers {
                    self.replace_var(ctx, c, from, to);
                }
                if let Some(f) = finalizer {
                    self.replace_var(ctx, f, from, to);
                }
            }
            TreeKind::Catch { body, .. } => self.replace_var(ctx, body, from, to),
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                self.replace_var(ctx, selector, from, to);
                for c in cases {
                    self.replace_var(ctx, c, from, to);
                }
            }
            TreeKind::ConstantCaseLabel { expr }
            | TreeKind::Exec { expr }
            | TreeKind::Throw { expr }
            | TreeKind::Yield { value: expr, .. }
            | TreeKind::Parens { expr }
            | TreeKind::Unary { arg: expr, .. }
            | TreeKind::TypeCast { expr, .. }
            | TreeKind::Select { selected: expr, .. }
            | TreeKind::MemberReference { expr, .. } => {
                self.replace_var(ctx, expr, from, to);
            }
            TreeKind::InstanceOf { expr, pattern } => {
                self.replace_var(ctx, expr, from, to);
                self.replace_var(ctx, pattern, from, to);
            }
            TreeKind::Return { expr } | TreeKind::VarDecl { init: expr, .. } => {
                if let Some(e) = expr {
                    self.replace_var(ctx, e, from, to);
                }
            }
            TreeKind::Assert { cond, detail } => {
                self.replace_var(ctx, cond, from, to);
                if let Some(d) = detail {
                    self.replace_var(ctx, d, from, to);
                }
            }
            TreeKind::Binary { lhs, rhs, .. }
            | TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Indexed {
                indexed: lhs,
                index: rhs,
            } => {
                self.replace_var(ctx, lhs, from, to);
                self.replace_var(ctx, rhs, from, to);
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                self.replace_var(ctx, cond, from, to);
                self.replace_var(ctx, truepart, from, to);
                self.replace_var(ctx, falsepart, from, to);
            }
            TreeKind::Apply { meth, args, .. } => {
                self.replace_var(ctx, meth, from, to);
                for a in args {
                    self.replace_var(ctx, a, from, to);
                }
            }
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                if let Some(e) = encl {
                    self.replace_var(ctx, e, from, to);
                }
                for a in args {
                    self.replace_var(ctx, a, from, to);
                }
                if let Some(d) = def {
                    self.replace_var(ctx, d, from, to);
                }
            }
            TreeKind::NewArray { dims, elems, .. } => {
                for d in dims {
                    self.replace_var(ctx, d, from, to);
                }
                if let Some(es) = elems {
                    for e in es {
                        self.replace_var(ctx, e, from, to);
                    }
                }
            }
            TreeKind::Lambda { body, .. } => self.replace_var(ctx, body, from, to),
            TreeKind::LetExpr { defs, expr } => {
                for d in defs {
                    self.replace_var(ctx, d, from, to);
                }
                self.replace_var(ctx, expr, from, to);
            }
            _ => {}
        }
    }

    /// Structural tree equivalence modulo alpha-renaming of bound variables (`TreeDiffer`).
    fn trees_equiv(
        ctx: &mut CompilerContext<'_>,
        a: TreeId,
        b: TreeId,
        var_map: &mut HashMap<SymId, SymId>,
    ) -> bool {
        let ta = ctx.trees[a].ty;
        let tb = ctx.trees[b].ty;
        if let (Some(xa), Some(xb)) = (ta, tb)
            && !types::is_same_type(ctx, xa, xb)
        {
            return false;
        }
        match (ctx.trees[a].kind.clone(), ctx.trees[b].kind.clone()) {
            (TreeKind::Ident { sym: sa, .. }, TreeKind::Ident { sym: sb, .. }) => match (sa, sb) {
                (Some(xa), Some(xb)) => var_map.get(&xa).copied().unwrap_or(xa) == xb,
                (None, None) => true,
                _ => false,
            },
            (
                TreeKind::Select {
                    selected: sa,
                    sym: syma,
                    ..
                },
                TreeKind::Select {
                    selected: sb,
                    sym: symb,
                    ..
                },
            ) => syma == symb && Self::trees_equiv(ctx, sa, sb, var_map),
            (
                TreeKind::Apply {
                    meth: ma, args: aa, ..
                },
                TreeKind::Apply {
                    meth: mb, args: ab, ..
                },
            ) => {
                aa.len() == ab.len()
                    && Self::trees_equiv(ctx, ma, mb, var_map)
                    && aa
                        .iter()
                        .zip(ab.iter())
                        .all(|(&x, &y)| Self::trees_equiv(ctx, x, y, var_map))
            }
            (TreeKind::TypeCast { expr: ea, .. }, TreeKind::TypeCast { expr: eb, .. }) => {
                Self::trees_equiv(ctx, ea, eb, var_map)
            }
            (TreeKind::Parens { expr: ea }, TreeKind::Parens { expr: eb }) => {
                Self::trees_equiv(ctx, ea, eb, var_map)
            }
            (
                TreeKind::LetExpr { defs: da, expr: ea },
                TreeKind::LetExpr { defs: db, expr: eb },
            ) => {
                da.len() == db.len()
                    && da
                        .iter()
                        .zip(db.iter())
                        .all(|(&x, &y)| Self::trees_equiv(ctx, x, y, var_map))
                    && Self::trees_equiv(ctx, ea, eb, var_map)
            }
            (
                TreeKind::VarDecl {
                    init: ia, sym: sa, ..
                },
                TreeKind::VarDecl {
                    init: ib, sym: sb, ..
                },
            ) => {
                let init_ok = match (ia, ib) {
                    (Some(x), Some(y)) => Self::trees_equiv(ctx, x, y, var_map),
                    (None, None) => true,
                    _ => false,
                };
                if !init_ok {
                    return false;
                }
                if let (Some(xa), Some(xb)) = (sa, sb) {
                    var_map.insert(xa, xb);
                }
                true
            }
            (TreeKind::Block { stats: sa, .. }, TreeKind::Block { stats: sb, .. }) => {
                sa.len() == sb.len()
                    && sa
                        .iter()
                        .zip(sb.iter())
                        .all(|(&x, &y)| Self::trees_equiv(ctx, x, y, var_map))
            }
            (
                TreeKind::Try {
                    resources: ra,
                    body: ba,
                    catchers: ca,
                    finalizer: fa,
                    ..
                },
                TreeKind::Try {
                    resources: rb,
                    body: bb,
                    catchers: cb,
                    finalizer: fb,
                    ..
                },
            ) => {
                ra.len() == rb.len()
                    && ca.len() == cb.len()
                    && ra
                        .iter()
                        .zip(rb.iter())
                        .all(|(&x, &y)| Self::trees_equiv(ctx, x, y, var_map))
                    && Self::trees_equiv(ctx, ba, bb, var_map)
                    && ca
                        .iter()
                        .zip(cb.iter())
                        .all(|(&x, &y)| Self::trees_equiv(ctx, x, y, var_map))
                    && match (fa, fb) {
                        (Some(x), Some(y)) => Self::trees_equiv(ctx, x, y, var_map),
                        (None, None) => true,
                        _ => false,
                    }
            }
            (
                TreeKind::Catch {
                    param: pa,
                    body: ba,
                },
                TreeKind::Catch {
                    param: pb,
                    body: bb,
                },
            ) => Self::trees_equiv(ctx, pa, pb, var_map) && Self::trees_equiv(ctx, ba, bb, var_map),
            (TreeKind::Exec { expr: ea }, TreeKind::Exec { expr: eb })
            | (TreeKind::Throw { expr: ea }, TreeKind::Throw { expr: eb }) => {
                Self::trees_equiv(ctx, ea, eb, var_map)
            }
            (TreeKind::Assign { lhs: la, rhs: ra }, TreeKind::Assign { lhs: lb, rhs: rb }) => {
                Self::trees_equiv(ctx, la, lb, var_map) && Self::trees_equiv(ctx, ra, rb, var_map)
            }
            (
                TreeKind::NewClass {
                    constructor: ca,
                    args: aa,
                    ..
                },
                TreeKind::NewClass {
                    constructor: cb,
                    args: ab,
                    ..
                },
            ) => {
                ca == cb
                    && aa.len() == ab.len()
                    && aa
                        .iter()
                        .zip(ab.iter())
                        .all(|(&x, &y)| Self::trees_equiv(ctx, x, y, var_map))
            }
            (
                TreeKind::Literal {
                    typetag: ta,
                    value: va,
                },
                TreeKind::Literal {
                    typetag: tb,
                    value: vb,
                },
            ) => ta == tb && va == vb,
            _ => false,
        }
    }

    /// Duplicate fall-through case bodies when the next case has a guard (`TransPatterns.patchCompletingNormallyCases`).
    fn patch_completing_normally_cases(&self, ctx: &mut CompilerContext<'_>, cases: &[TreeId]) {
        for i in 0..cases.len().saturating_sub(1) {
            let cur = cases[i];
            let next = cases[i + 1];
            let cur_falls_through = matches!(
                ctx.trees[cur].kind,
                TreeKind::Case {
                    case_kind: CaseKind::Statement,
                    completes_normally: true,
                    ..
                }
            );
            if !cur_falls_through {
                continue;
            }
            let next_has_guard = match &ctx.trees[next].kind {
                TreeKind::Case { labels, guard, .. } => {
                    guard.is_some() || labels.iter().any(|l| self.synthetic_guards.contains_key(l))
                }
                _ => false,
            };
            if !next_has_guard {
                continue;
            }
            let mut new_stats = Vec::new();
            for &c in &cases[i..] {
                if let TreeKind::Case {
                    ref stats,
                    completes_normally,
                    ..
                } = ctx.trees[c].kind
                {
                    new_stats.extend(stats.iter().copied());
                    if !completes_normally {
                        break;
                    }
                }
            }
            if let TreeKind::Case {
                ref mut stats,
                ref mut completes_normally,
                ..
            } = ctx.trees[cur].kind
            {
                *stats = new_stats;
                *completes_normally = false;
            }
        }
    }

    fn is_unnamed_var(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
        let name = ctx.syms[sym].name;
        name == ctx.names.underscore || name == ctx.names.empty
    }

    /// Group consecutive record-pattern cases with the same primary binding type and equivalent
    /// first-component accessor check into a shared nested pattern switch (`TransPatterns.processCases`).
    fn process_cases(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        current_switch: TreeId,
        input_cases: Vec<TreeId>,
    ) -> Vec<TreeId> {
        let mut accummulator: Vec<TreeId> = Vec::new();
        let mut result: Vec<TreeId> = Vec::new();

        let resolve_acc = |this: &mut Self,
                           ctx: &mut CompilerContext<'_>,
                           acc: &mut Vec<TreeId>,
                           out: &mut Vec<TreeId>,
                           common_binding: Option<SymId>,
                           common_nested_expr: Option<TreeId>| {
            if acc.len() > 1 {
                let common_binding = common_binding.expect("common_binding set when acc.len() > 1");
                let common_nested_expr =
                    common_nested_expr.expect("common_nested_expr set when acc.len() > 1");
                let acc_len = acc.len();
                let mut nested_cases: Vec<TreeId> = Vec::with_capacity(acc_len + 1);
                let mut has_unconditional = false;
                let mut has_guard = false;
                let mut leading_label = None;

                let sw_pos = this.make_pos;
                for (idx, &acc_case) in acc.iter().enumerate() {
                    let (acc_labels, acc_guard, acc_stats) = match ctx.trees[acc_case].kind.clone()
                    {
                        TreeKind::Case {
                            labels,
                            guard,
                            stats,
                            ..
                        } => (labels, guard, stats),
                        _ => continue,
                    };
                    let first_lbl = acc_labels[0];
                    if idx == 0 {
                        leading_label = Some(first_lbl);
                    }
                    let acc_binding = match ctx.trees[first_lbl].kind {
                        TreeKind::PatternCaseLabel { pat } => match ctx.trees[pat].kind {
                            TreeKind::BindingPattern { var } => match ctx.trees[var].kind {
                                TreeKind::VarDecl { sym: Some(s), .. } => s,
                                _ => continue,
                            },
                            _ => continue,
                        },
                        _ => continue,
                    };
                    this.replace_var(ctx, acc_case, acc_binding, common_binding);

                    let synth_guard = this.synthetic_guards.remove(&first_lbl);
                    let (instanceof_check, new_guard) = match synth_guard {
                        Some(sg) => match ctx.trees[sg].kind {
                            TreeKind::Binary {
                                op: BinaryOp::And,
                                lhs,
                                rhs,
                                ..
                            } => (lhs, Some(rhs)),
                            _ => (sg, None),
                        },
                        None => continue,
                    };
                    let binding_pat = match ctx.trees[instanceof_check].kind {
                        TreeKind::InstanceOf { pattern, .. } => pattern,
                        _ => continue,
                    };
                    let allow_null = this
                        .allow_null_tests
                        .get(&instanceof_check)
                        .copied()
                        .unwrap_or(false);
                    let bty = Self::primary_pattern_type(ctx, binding_pat);
                    let nested_expr_ty = ctx.trees[common_nested_expr]
                        .ty
                        .unwrap_or(ctx.symtab.object_type);
                    let is_last = idx + 1 == acc_len;
                    has_unconditional = if !types::is_primitive(ctx, bty) {
                        allow_null
                    } else {
                        types::is_same_type(ctx, nested_expr_ty, bty)
                    } && is_last;

                    let new_pat_lbl = ctx.trees.alloc(TreeNode::new(
                        sw_pos,
                        TreeKind::PatternCaseLabel { pat: binding_pat },
                    ));
                    if let Some(ng) = new_guard {
                        this.synthetic_guards.insert(new_pat_lbl, ng);
                    }
                    let new_labels = if has_unconditional {
                        let null_lit = Self::make_null_lit(ctx, sw_pos);
                        let null_lbl = ctx.trees.alloc(TreeNode::new(
                            sw_pos,
                            TreeKind::ConstantCaseLabel { expr: null_lit },
                        ));
                        vec![null_lbl, new_pat_lbl]
                    } else {
                        vec![new_pat_lbl]
                    };
                    let nested_case = ctx.trees.alloc(TreeNode::new(
                        sw_pos,
                        TreeKind::Case {
                            case_kind: CaseKind::Statement,
                            labels: new_labels,
                            guard: acc_guard,
                            stats: acc_stats,
                            completes_normally: false,
                        },
                    ));
                    nested_cases.push(nested_case);
                    has_guard = new_guard.is_some() || acc_guard.is_some();
                }

                if has_guard || !has_unconditional {
                    let cont = ctx.trees.alloc(TreeNode::new(
                        sw_pos,
                        TreeKind::Continue {
                            label: None,
                            target: Some(current_switch),
                        },
                    ));
                    let def_lbl = ctx
                        .trees
                        .alloc(TreeNode::new(sw_pos, TreeKind::DefaultCaseLabel));
                    let labels = if has_unconditional {
                        vec![def_lbl]
                    } else {
                        let null_lit = Self::make_null_lit(ctx, sw_pos);
                        let null_lbl = ctx.trees.alloc(TreeNode::new(
                            sw_pos,
                            TreeKind::ConstantCaseLabel { expr: null_lit },
                        ));
                        vec![null_lbl, def_lbl]
                    };
                    let cont_case = ctx.trees.alloc(TreeNode::new(
                        sw_pos,
                        TreeKind::Case {
                            case_kind: CaseKind::Statement,
                            labels,
                            guard: None,
                            stats: vec![cont],
                            completes_normally: false,
                        },
                    ));
                    nested_cases.push(cont_case);
                }

                let new_switch = ctx.trees.alloc(TreeNode::new(
                    sw_pos,
                    TreeKind::Switch {
                        selector: common_nested_expr,
                        cases: nested_cases,
                        has_total_pattern: has_unconditional,
                        pattern_switch: true,
                    },
                ));
                let lead_lbl = leading_label.expect("leading_label set");
                this.synthetic_guards.remove(&lead_lbl);
                let merged_case = ctx.trees.alloc(TreeNode::new(
                    sw_pos,
                    TreeKind::Case {
                        case_kind: CaseKind::Statement,
                        labels: vec![lead_lbl],
                        guard: None,
                        stats: vec![new_switch],
                        completes_normally: false,
                    },
                ));
                out.push(merged_case);
            } else {
                out.extend(acc.iter().copied());
            }
            acc.clear();
        };

        let mut common_binding: Option<SymId> = None;
        let mut common_nested_expr: Option<TreeId> = None;
        let mut previous_nullable = false;
        let mut previous_completes_normally = false;

        for case_tree in input_cases {
            let (labels, cur_completes) = match ctx.trees[case_tree].kind.clone() {
                TreeKind::Case {
                    labels,
                    completes_normally,
                    ..
                } => (labels, completes_normally),
                _ => {
                    resolve_acc(
                        self,
                        ctx,
                        &mut accummulator,
                        &mut result,
                        common_binding,
                        common_nested_expr,
                    );
                    common_binding = None;
                    common_nested_expr = None;
                    result.push(case_tree);
                    continue;
                }
            };

            let mut current_binding: Option<SymId> = None;
            let mut current_nullable = false;
            let mut current_nested_expr: Option<TreeId> = None;

            if labels.len() == 1
                && let TreeKind::PatternCaseLabel { pat } = ctx.trees[labels[0]].kind
                && let TreeKind::BindingPattern { var } = ctx.trees[pat].kind
                && let TreeKind::VarDecl {
                    sym: Some(bsym), ..
                } = ctx.trees[var].kind
                && let Some(&sg) = self.synthetic_guards.get(&labels[0])
            {
                let maybe_inst = match ctx.trees[sg].kind {
                    TreeKind::Binary {
                        op: BinaryOp::And,
                        lhs,
                        ..
                    } => Some(lhs),
                    TreeKind::InstanceOf { .. } => Some(sg),
                    _ => None,
                };
                if let Some(inst) = maybe_inst
                    && let TreeKind::InstanceOf { expr, pattern } = ctx.trees[inst].kind
                    && matches!(ctx.trees[pattern].kind, TreeKind::BindingPattern { .. })
                {
                    current_binding = Some(bsym);
                    current_nullable = self.allow_null_tests.get(&inst).copied().unwrap_or(false);
                    current_nested_expr = Some(expr);
                }
            }

            if common_binding.is_none() {
                if current_binding.is_some() {
                    common_binding = current_binding;
                    common_nested_expr = current_nested_expr;
                    accummulator.push(case_tree);
                } else {
                    result.push(case_tree);
                }
            } else if let (Some(cb), Some(cur_b), Some(cne), Some(cur_ne)) = (
                common_binding,
                current_binding,
                common_nested_expr,
                current_nested_expr,
            ) && ctx.types[ctx.syms[cb].ty].tsym == ctx.types[ctx.syms[cur_b].ty].tsym
                && Self::is_unnamed_var(ctx, cb) == Self::is_unnamed_var(ctx, cur_b)
                && !previous_nullable
                && !current_nullable
                && !previous_completes_normally
                && !cur_completes
                && {
                    let mut vmap = HashMap::new();
                    vmap.insert(cb, cur_b);
                    Self::trees_equiv(ctx, cne, cur_ne, &mut vmap)
                }
            {
                accummulator.push(case_tree);
            } else {
                resolve_acc(
                    self,
                    ctx,
                    &mut accummulator,
                    &mut result,
                    common_binding,
                    common_nested_expr,
                );
                if current_binding.is_some() {
                    accummulator.push(case_tree);
                } else {
                    result.push(case_tree);
                }
                common_binding = current_binding;
                common_nested_expr = current_nested_expr;
            }
            previous_nullable = current_nullable;
            previous_completes_normally = cur_completes;
        }
        resolve_acc(
            self,
            ctx,
            &mut accummulator,
            &mut result,
            common_binding,
            common_nested_expr,
        );
        result
    }

    fn contains_continue_for(ctx: &CompilerContext<'_>, switch_tree: TreeId, tree: TreeId) -> bool {
        match &ctx.trees[tree].kind {
            TreeKind::Continue { target, .. } => *target == Some(switch_tree),
            TreeKind::Case { stats, .. } | TreeKind::Block { stats, .. } => stats
                .iter()
                .any(|&s| Self::contains_continue_for(ctx, switch_tree, s)),
            TreeKind::Switch { cases, .. } | TreeKind::SwitchExpression { cases, .. } => cases
                .iter()
                .any(|&c| Self::contains_continue_for(ctx, switch_tree, c)),
            TreeKind::If {
                thenpart, elsepart, ..
            } => {
                Self::contains_continue_for(ctx, switch_tree, *thenpart)
                    || elsepart.is_some_and(|e| Self::contains_continue_for(ctx, switch_tree, e))
            }
            TreeKind::LetExpr { defs, expr } => {
                defs.iter()
                    .any(|&d| Self::contains_continue_for(ctx, switch_tree, d))
                    || Self::contains_continue_for(ctx, switch_tree, *expr)
            }
            TreeKind::Try {
                body,
                catchers,
                finalizer,
                ..
            } => {
                Self::contains_continue_for(ctx, switch_tree, *body)
                    || catchers
                        .iter()
                        .any(|&c| Self::contains_continue_for(ctx, switch_tree, c))
                    || finalizer.is_some_and(|f| Self::contains_continue_for(ctx, switch_tree, f))
            }
            TreeKind::Catch { body, .. }
            | TreeKind::LabeledStatement { body, .. }
            | TreeKind::Synchronized { body, .. } => {
                Self::contains_continue_for(ctx, switch_tree, *body)
            }
            _ => false,
        }
    }

    fn is_unconditional_pattern(
        ctx: &mut CompilerContext<'_>,
        sel_ty: TypeId,
        pat: TreeId,
    ) -> bool {
        match ctx.trees[pat].kind.clone() {
            TreeKind::AnyPattern => true,
            TreeKind::BindingPattern { var } => {
                let pty = ctx.trees[var]
                    .ty
                    .or(ctx.trees[pat].ty)
                    .unwrap_or(ctx.symtab.object_type);
                let es = types::erasure(ctx, sel_ty);
                let ep = types::erasure(ctx, pty);
                types::is_subtype(ctx, es, ep)
            }
            TreeKind::RecordPattern {
                deconstructor,
                nested,
                ..
            } => {
                let rty = ctx.trees[pat]
                    .ty
                    .or(ctx.trees[deconstructor].ty)
                    .unwrap_or(ctx.symtab.object_type);
                let es = types::erasure(ctx, sel_ty);
                let er = types::erasure(ctx, rty);
                if !types::is_subtype(ctx, es, er) {
                    return false;
                }
                let Some(rsym) = ctx.types[er].tsym else {
                    return false;
                };
                let comp_syms: Vec<SymId> = match &ctx.syms[rsym].detail {
                    SymKind::Class(c) => c.record_components.clone(),
                    _ => Vec::new(),
                };
                if nested.len() != comp_syms.len() {
                    return false;
                }
                nested.into_iter().enumerate().all(|(i, sub)| {
                    let cty = types::member_type(ctx, sel_ty, comp_syms[i]);
                    Self::is_unconditional_pattern(ctx, cty, sub)
                })
            }
            _ => false,
        }
    }

    /// Inject `index = current_case_index + 1;` before any `continue` targeting `switch_tree`
    /// inside nested switch cases (`TransPatterns.fixupContinue`).
    fn fixup_continue(
        ctx: &mut CompilerContext<'_>,
        switch_tree: TreeId,
        tree: TreeId,
        index_var: SymId,
        current_case_index: i32,
        make_pos: Pos,
    ) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::Case { stats, .. } => {
                if stats.len() == 1
                    && let TreeKind::Continue { target, .. } = ctx.trees[stats[0]].kind
                    && target == Some(switch_tree)
                {
                    let lhs = Self::make_ident(ctx, make_pos, index_var);
                    let rhs = Self::make_int_lit(ctx, make_pos, current_case_index + 1);
                    let assign = ctx.trees.alloc(TreeNode {
                        pos: make_pos,
                        end_pos: make_pos,
                        ty: Some(ctx.symtab.int_type),
                        kind: TreeKind::Assign { lhs, rhs },
                    });
                    let exec = ctx
                        .trees
                        .alloc(TreeNode::new(make_pos, TreeKind::Exec { expr: assign }));
                    if let TreeKind::Case {
                        stats: ref mut ss, ..
                    } = ctx.trees[tree].kind
                    {
                        ss.insert(0, exec);
                    }
                    return;
                }
                for s in stats {
                    Self::fixup_continue(
                        ctx,
                        switch_tree,
                        s,
                        index_var,
                        current_case_index,
                        make_pos,
                    );
                }
            }
            TreeKind::Block { stats, .. } => {
                for s in stats {
                    Self::fixup_continue(
                        ctx,
                        switch_tree,
                        s,
                        index_var,
                        current_case_index,
                        make_pos,
                    );
                }
            }
            TreeKind::Switch { cases, .. } | TreeKind::SwitchExpression { cases, .. } => {
                for c in cases {
                    Self::fixup_continue(
                        ctx,
                        switch_tree,
                        c,
                        index_var,
                        current_case_index,
                        make_pos,
                    );
                }
            }
            TreeKind::If {
                thenpart, elsepart, ..
            } => {
                Self::fixup_continue(
                    ctx,
                    switch_tree,
                    thenpart,
                    index_var,
                    current_case_index,
                    make_pos,
                );
                if let Some(el) = elsepart {
                    Self::fixup_continue(
                        ctx,
                        switch_tree,
                        el,
                        index_var,
                        current_case_index,
                        make_pos,
                    );
                }
            }
            TreeKind::LetExpr { defs, expr } => {
                for d in defs {
                    Self::fixup_continue(
                        ctx,
                        switch_tree,
                        d,
                        index_var,
                        current_case_index,
                        make_pos,
                    );
                }
                Self::fixup_continue(
                    ctx,
                    switch_tree,
                    expr,
                    index_var,
                    current_case_index,
                    make_pos,
                );
            }
            TreeKind::LabeledStatement { body, .. } => {
                Self::fixup_continue(
                    ctx,
                    switch_tree,
                    body,
                    index_var,
                    current_case_index,
                    make_pos,
                );
            }
            _ => {}
        }
    }

    // ========================================================================
    // Pattern Switch translation (`TransPatterns.handleSwitch`)
    // ========================================================================

    #[expect(
        clippy::too_many_arguments,
        reason = "matches javac TransPatterns.handleSwitch"
    )]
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
        let orig_sel_ty = ctx.trees[selector].ty.unwrap_or(ctx.symtab.object_type);
        let needs_type_switch = if pattern_switch {
            true
        } else {
            let erased_sel = types::erasure(ctx, orig_sel_ty);
            let is_classic_sel = matches!(
                ctx.types[erased_sel].tag,
                TypeTag::Byte | TypeTag::Short | TypeTag::Char | TypeTag::Int
            ) || types::is_same_type(ctx, erased_sel, ctx.symtab.string_type)
                || types::is_same_type(ctx, erased_sel, ctx.symtab.boxed_byte_type)
                || types::is_same_type(ctx, erased_sel, ctx.symtab.boxed_short_type)
                || types::is_same_type(ctx, erased_sel, ctx.symtab.boxed_char_type)
                || types::is_same_type(ctx, erased_sel, ctx.symtab.boxed_int_type)
                || ctx.types[erased_sel]
                    .tsym
                    .is_some_and(|s| ctx.syms[s].is_enum());
            !is_classic_sel
        };
        if !needs_type_switch {
            let new_sel = self.translate(ctx, selector);
            let new_cases: Vec<TreeId> =
                cases.into_iter().map(|c| self.translate(ctx, c)).collect();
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
            if case_kind == CaseKind::Rule || (idx + 1 == num_cases && completes_normally) {
                let pos_tree = stats.last().copied().unwrap_or(case_tree);
                let bpos = crate::comp::lower::tree_end_pos(ctx, pos_tree);
                self.make_pos = bpos;
                if !is_expr {
                    let brk = ctx.trees.alloc(TreeNode::new(
                        bpos,
                        TreeKind::Break {
                            label: None,
                            target: Some(tree),
                        },
                    ));
                    stats.push(brk);
                }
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

        self.patch_completing_normally_cases(ctx, &unrolled_cases);
        let unrolled_cases = self.process_cases(ctx, tree, unrolled_cases);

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
        self.make_pos = pos;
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
            let mut body_restarts = false;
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

                let fail_pos = pattern_labels.first().map_or(cpos, |&l| ctx.trees[l].pos);
                let scope_decls = self.binding_vars(ctx, cpos);
                self.scopes.pop();
                self.current_value = prev_val;

                let has_scope_decls = !scope_decls.is_empty();
                new_stats.extend(scope_decls);
                if let Some(test) = test_expr {
                    self.make_pos = fail_pos;
                    let next_idx = case_index + (pattern_labels.len().max(1) as i32);
                    let not_test = Self::make_unary(ctx, fail_pos, UnaryOp::Not, test);
                    let idx_lhs = Self::make_ident(ctx, fail_pos, idx_var);
                    let idx_rhs = Self::make_int_lit(ctx, fail_pos, next_idx);
                    let set_idx = ctx.trees.alloc(TreeNode {
                        pos: fail_pos,
                        end_pos: fail_pos,
                        ty: Some(ctx.symtab.int_type),
                        kind: TreeKind::Assign {
                            lhs: idx_lhs,
                            rhs: idx_rhs,
                        },
                    });
                    let set_idx_stmt = ctx
                        .trees
                        .alloc(TreeNode::new(fail_pos, TreeKind::Exec { expr: set_idx }));
                    let cont_stmt = ctx.trees.alloc(TreeNode::new(
                        fail_pos,
                        TreeKind::Continue {
                            label: None,
                            target: Some(tree),
                        },
                    ));
                    let fail_block = ctx.trees.alloc(TreeNode {
                        pos: fail_pos,
                        end_pos: fail_pos,
                        ty: None,
                        kind: TreeKind::Block {
                            flags: 0,
                            stats: vec![set_idx_stmt, cont_stmt],
                            endpos: fail_pos,
                        },
                    });
                    let guard_if = ctx.trees.alloc(TreeNode::new(
                        fail_pos,
                        TreeKind::If {
                            cond: not_test,
                            thenpart: fail_block,
                            elsepart: None,
                        },
                    ));
                    new_stats.push(guard_if);
                }
                if has_scope_decls {
                    self.make_pos = cpos;
                }
                body_restarts = translated_body
                    .iter()
                    .any(|&s| Self::contains_continue_for(ctx, tree, s));
                new_stats.extend(translated_body);
            } else {
                new_stats = stats.into_iter().map(|s| self.translate(ctx, s)).collect();
            }

            for &s in &new_stats {
                Self::fixup_continue(ctx, tree, s, idx_var, case_index, self.make_pos);
            }

            // Convert labels to integer constant labels (or default), flattening multi-label cases
            // into separate single-label `Case`s so `Gen.handle_switch` handles every label!
            let case_has_unconditional = has_total_pattern
                && !has_default
                && !body_restarts
                && guard.is_none()
                && Some(case_tree) == last_case_id
                && labels.iter().any(|&l| {
                    matches!(ctx.trees[l].kind, TreeKind::PatternCaseLabel { .. })
                        && match ctx.trees[l].kind {
                            TreeKind::PatternCaseLabel { pat } => {
                                Self::is_unconditional_pattern(ctx, sel_ty, pat)
                            }
                            _ => false,
                        }
                });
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
                } else if case_has_unconditional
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
            // Matches `TransPatterns.handleSwitch`: synthetic exhaustive `default: throw new MatchException(null, null)`
            // is prepended before the user cases.
            final_cases.insert(0, def_case);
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
        match &ctx.trees[tree].kind {
            TreeKind::ClassDecl { defs, sym, .. } => {
                let defs = defs.clone();
                let sym = *sym;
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
                let (body, sym) = (*body, *sym);
                let prev_method = self.current_method;
                let prev_idx = self.var_index;
                let prev_decon = self.deconstructor_calls.take();
                self.current_method = sym;
                self.var_index = 0;
                self.scopes.push(BindingScope::fence());
                let new_body = body.map(|b| self.translate(ctx, b));
                if let Some(b) = new_body {
                    self.prepare_pattern_matching_catch_if_needed(ctx, b);
                }
                self.scopes.pop();
                if let TreeKind::MethodDecl {
                    body: ref mut bd, ..
                } = ctx.trees[tree].kind
                {
                    *bd = new_body;
                }
                self.deconstructor_calls = prev_decon;
                self.current_method = prev_method;
                self.var_index = prev_idx;
                tree
            }
            TreeKind::Block { stats, .. } => {
                let stats = stats.clone();
                let is_init = self.current_method.is_none();
                let prev_decon = if is_init {
                    self.deconstructor_calls.take()
                } else {
                    None
                };
                self.scopes.push(BindingScope::block_fence());
                let mut out_stats = Vec::with_capacity(stats.len());
                for stmt in stats {
                    let translated = self.translate(ctx, stmt);
                    if let Some(scope) = self.scopes.last_mut()
                        && !scope.hoisted_for_stmt.is_empty()
                    {
                        out_stats.append(&mut scope.hoisted_for_stmt);
                    }
                    out_stats.push(translated);
                }
                if is_init {
                    self.prepare_pattern_matching_catch_if_needed(ctx, tree);
                    self.deconstructor_calls = prev_decon;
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
                let (expr, pattern) = (*expr, *pattern);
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
                let primary_pat =
                    if matches!(ctx.trees[pattern].kind, TreeKind::RecordPattern { .. }) {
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
                    let is_const_var = matches!(
                        &ctx.syms[s].detail,
                        SymKind::Var(v) if v.const_value.is_some()
                    );
                    ctx.syms[s].kind == Kind::Var
                        && !is_const_var
                        && ((ctx.syms[s].flags & flags::PARAMETER) != 0
                            || ctx.syms[s]
                                .owner
                                .is_some_and(|o| matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var)))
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
                    let temp_ty = ctx.syms[temp_sym].ty;
                    let tt = if types::is_primitive(ctx, temp_ty)
                        && types::is_same_type(ctx, temp_ty, principal_ty)
                    {
                        // Match `Lower.visitTypeTest`: `let final tmp$ = temp_sym; true`
                        // with `needsCond = false` so `Gen.genCond` evaluates it via `mkCond()`.
                        let tname = self.fresh_name(ctx, "tmp");
                        let tmp_sym = self.make_local_var(ctx, pos, tname, temp_ty, flags::FINAL);
                        let t_ident = Self::make_ident(ctx, pos, temp_sym);
                        let tmp_decl = Self::make_var_decl(ctx, pos, tmp_sym, Some(t_ident));
                        let true_lit = Self::make_bool_lit(ctx, pos, true);
                        let let_expr = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(ctx.symtab.boolean_type),
                            kind: TreeKind::LetExpr {
                                defs: vec![tmp_decl],
                                expr: true_lit,
                            },
                        });
                        ctx.trees.non_cond_let_exprs.insert(let_expr);
                        let_expr
                    } else {
                        let t_ident = Self::make_ident(ctx, pos, temp_sym);
                        Self::make_type_test(ctx, pos, t_ident, principal_ty)
                    };
                    res_expr = Self::make_binary(ctx, pos, BinaryOp::And, tt, res_expr);
                }

                if let Some(ec) = extra_cond {
                    let tec = self.translate(ctx, ec);
                    res_expr = Self::make_binary(ctx, pos, BinaryOp::And, res_expr, tec);
                }

                if expr_local_sym != Some(temp_sym) {
                    self.make_pos = pos;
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
                let var = *var;
                let pos = ctx.trees[tree].pos;
                self.make_pos = pos;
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
                    let exec = ctx
                        .trees
                        .alloc(TreeNode::new(pos, TreeKind::Exec { expr: assign }));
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
                let s = *s;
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
            } => {
                let (selector, has_total_pattern, pattern_switch) =
                    (*selector, *has_total_pattern, *pattern_switch);
                let cases = cases.clone();
                self.handle_switch(
                    ctx,
                    tree,
                    selector,
                    cases,
                    has_total_pattern,
                    pattern_switch,
                    false,
                )
            }
            TreeKind::SwitchExpression {
                selector,
                cases,
                has_total_pattern,
                pattern_switch,
                ..
            } => {
                let (selector, has_total_pattern, pattern_switch) =
                    (*selector, *has_total_pattern, *pattern_switch);
                let cases = cases.clone();
                self.handle_switch(
                    ctx,
                    tree,
                    selector,
                    cases,
                    has_total_pattern,
                    pattern_switch,
                    true,
                )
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
            TreeKind::Binary { .. } => {
                let mut chain: Vec<(TreeId, TreeId)> = Vec::new();
                let mut cur = tree;
                let base = loop {
                    if let TreeKind::Binary { lhs, rhs, .. } = ctx.trees[cur].kind {
                        self.scopes.push(BindingScope::basic());
                        chain.push((cur, rhs));
                        cur = lhs;
                    } else {
                        break cur;
                    }
                };
                let mut acc = self.translate(ctx, base);
                for (bin_tree, rhs) in chain.into_iter().rev() {
                    let new_rhs = self.translate(ctx, rhs);
                    if let TreeKind::Binary {
                        lhs: ref mut l,
                        rhs: ref mut r,
                        ..
                    } = ctx.trees[bin_tree].kind
                    {
                        *l = acc;
                        *r = new_rhs;
                    }
                    acc = self.decorate_expression(ctx, bin_tree);
                    self.scopes.pop();
                }
                acc
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let (cond, truepart, falsepart) = (*cond, *truepart, *falsepart);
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
            TreeKind::If { .. } => {
                let mut frames = Vec::new();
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
                    self.scopes.push(BindingScope::basic());
                    let new_cond = self.translate(ctx, cond);
                    let new_then = self.translate(ctx, thenpart);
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
                            tail_else = Some(self.translate(ctx, e));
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
                    acc = Some(self.decorate_statement(ctx, if_tree));
                    self.scopes.pop();
                }
                acc.unwrap()
            }
            TreeKind::WhileLoop { cond, body } => {
                let (cond, body) = (*cond, *body);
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
                let (body, cond) = (*body, *cond);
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
                let init = init.clone();
                let cond = *cond;
                let step = step.clone();
                let body = *body;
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
                let (var, expr, body) = (*var, *expr, *body);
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
                let body = *body;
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
                let (lock, body) = (*lock, *body);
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
                let resources = resources.clone();
                let body = *body;
                let catchers = catchers.clone();
                let finalizer = *finalizer;
                let new_res = self.translate_list(ctx, resources);
                let prev_decon = self.deconstructor_calls.take();
                let new_body = self.translate(ctx, body);
                self.prepare_pattern_matching_catch_if_needed(ctx, new_body);
                self.deconstructor_calls = prev_decon;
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
                let (param, body) = (*param, *body);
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
                let init = *init;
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
                let expr = *expr;
                let new_expr = self.translate(ctx, expr);
                if let TreeKind::Exec { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Return { expr } => {
                let expr = *expr;
                let new_expr = expr.map(|e| self.translate(ctx, e));
                if let TreeKind::Return { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Yield { value, .. } => {
                let value = *value;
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
                let expr = *expr;
                let new_expr = self.translate(ctx, expr);
                if let TreeKind::Throw { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Assert { cond, detail } => {
                let (cond, detail) = (*cond, *detail);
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
            TreeKind::Apply { .. } | TreeKind::Indexed { .. } | TreeKind::Select { .. } => {
                let mut steps = Vec::new();
                let mut cur = tree;
                let base = loop {
                    match ctx.trees[cur].kind {
                        TreeKind::Apply { meth, .. } => {
                            steps.push(cur);
                            cur = meth;
                        }
                        TreeKind::Indexed { indexed, .. } => {
                            steps.push(cur);
                            cur = indexed;
                        }
                        TreeKind::Select { selected, .. } => {
                            steps.push(cur);
                            cur = selected;
                        }
                        _ => break cur,
                    }
                };
                let mut acc = self.translate(ctx, base);
                for step in steps.into_iter().rev() {
                    match &ctx.trees[step].kind {
                        TreeKind::Apply { args, .. } => {
                            let args = args.clone();
                            let new_args = self.translate_list(ctx, args);
                            if let TreeKind::Apply {
                                meth: ref mut m,
                                args: ref mut a,
                                ..
                            } = ctx.trees[step].kind
                            {
                                *m = acc;
                                *a = new_args;
                            }
                        }
                        TreeKind::Indexed { index, .. } => {
                            let index = *index;
                            let new_idx = self.translate(ctx, index);
                            if let TreeKind::Indexed {
                                indexed: ref mut a,
                                index: ref mut i,
                            } = ctx.trees[step].kind
                            {
                                *a = acc;
                                *i = new_idx;
                            }
                        }
                        TreeKind::Select { .. } => {
                            if let TreeKind::Select {
                                selected: ref mut s,
                                ..
                            } = ctx.trees[step].kind
                            {
                                *s = acc;
                            }
                        }
                        _ => {}
                    }
                    acc = step;
                }
                acc
            }
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                let encl = *encl;
                let args = args.clone();
                let def = *def;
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
                let dims = dims.clone();
                let elems = elems.clone();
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
                let body = *body;
                self.scopes.push(BindingScope::fence());
                let prev_decon = self.deconstructor_calls.take();
                let mut new_body = self.translate(ctx, body);
                if self.deconstructor_calls.is_some() {
                    if !matches!(ctx.trees[new_body].kind, TreeKind::Block { .. }) {
                        let bpos = ctx.trees[new_body].pos;
                        let is_void = ctx.trees[new_body]
                            .ty
                            .is_some_and(|t| ctx.types[t].tag == TypeTag::Void);
                        let stmt = if is_void {
                            ctx.trees
                                .alloc(TreeNode::new(bpos, TreeKind::Exec { expr: new_body }))
                        } else {
                            ctx.trees.alloc(TreeNode::new(
                                bpos,
                                TreeKind::Return {
                                    expr: Some(new_body),
                                },
                            ))
                        };
                        new_body = ctx.trees.alloc(TreeNode {
                            pos: bpos,
                            end_pos: bpos,
                            ty: None,
                            kind: TreeKind::Block {
                                flags: 0,
                                stats: vec![stmt],
                                endpos: bpos,
                            },
                        });
                    }
                    self.prepare_pattern_matching_catch_if_needed(ctx, new_body);
                }
                self.deconstructor_calls = prev_decon;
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
                let expr = *expr;
                let new_expr = self.translate(ctx, expr);
                if let TreeKind::Parens { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::Assign { lhs, rhs } => {
                let (lhs, rhs) = (*lhs, *rhs);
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
                let (lhs, rhs) = (*lhs, *rhs);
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
                let arg = *arg;
                let new_arg = self.translate(ctx, arg);
                if let TreeKind::Unary { arg: ref mut a, .. } = ctx.trees[tree].kind {
                    *a = new_arg;
                }
                tree
            }
            TreeKind::TypeCast { expr, .. } => {
                let expr = *expr;
                let new_expr = self.translate(ctx, expr);
                if let TreeKind::TypeCast {
                    expr: ref mut e, ..
                } = ctx.trees[tree].kind
                {
                    *e = new_expr;
                }
                tree
            }
            TreeKind::MemberReference { expr, .. } => {
                let expr = *expr;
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
                let defs = defs.clone();
                let expr = *expr;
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
