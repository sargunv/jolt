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
//! Rust port of OpenJDK javac 25.0.3 `comp/Flow.java`.
//!
//! Runs the four dataflow analysis passes on each attributed class:
//! 1. [`AliveAnalyzer`]: reachability, missing return statements, normal completion flags.
//! 2. [`AssignAnalyzer`]: definite assignment (DA) and definite unassignment (DU) for locals and
//!    blank `final` fields.
//! 3. [`FlowAnalyzer`]: checked exception tracking, unreachable/duplicate `catch` clauses,
//!    precise rethrow, and try-with-resources `close()` exceptions.
//! 4. [`CaptureAnalyzer`]: effectively-final variable detection (`flags::EFFECTIVELY_FINAL`) and
//!    captured variable validation for lambdas and local/anonymous classes.

use hashbrown::{HashMap, HashSet};

use crate::code::{ConstValue, Kind, SymId, TypeId, TypeKind, TypeTag, flags, types};
use crate::comp::env::EnvId;
use crate::context::CompilerContext;
use crate::tree::{BinaryOp, CaseKind, TreeId, TreeKind, UnaryOp, tree_info};
use crate::util::Pos;

/// Entry point called by `JavaCompiler.compile_env` (`Flow.analyzeTree`).
pub(crate) fn analyze_tree(ctx: &mut CompilerContext<'_>, env: EnvId) {
    let tree = ctx.envs[env].tree;
    AliveAnalyzer::new().analyze_tree(ctx, tree);
    AssignAnalyzer::new(false).analyze_tree(ctx, tree);
    FlowAnalyzer::new().analyze_tree(ctx, tree);
    CaptureAnalyzer::new().analyze_tree(ctx, tree);
}

// ============================================================================
// Shared helpers
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Liveness {
    Alive,
    Dead,
    Recovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JumpKind {
    Break,
    Continue,
    Yield,
    Return,
    Throw,
}

fn is_const_bool(ctx: &CompilerContext<'_>, tree: TreeId, expected: bool) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    if let Some(ty) = ctx.trees[inner].ty
        && ctx.types[ty].tag == TypeTag::Boolean
        && let Some(ConstValue::Int(v)) = ctx.types[ty].metadata.const_value
    {
        return (v != 0) == expected;
    }
    if let TreeKind::Literal {
        typetag: TypeTag::Boolean,
        value: Some(ConstValue::Int(v)),
    } = ctx.trees[inner].kind
    {
        return (v != 0) == expected;
    }
    false
}

fn is_void_or_error(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    matches!(
        ctx.types[ty].tag,
        TypeTag::Void | TypeTag::None | TypeTag::Error
    )
}

fn format_sym_name(ctx: &CompilerContext<'_>, sym: SymId) -> String {
    ctx.names.as_str(ctx.syms[sym].name).to_owned()
}

fn format_type_name(ctx: &CompilerContext<'_>, ty: TypeId) -> String {
    if let Some(sym) = ctx.types[ty].tsym {
        ctx.names.as_str(types::qualified_name(ctx, sym)).to_owned()
    } else {
        format!("{:?}", ctx.types[ty].tag)
    }
}

fn is_local_var(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
    ctx.syms[sym].kind == Kind::Var
        && ctx.syms[sym]
            .owner
            .is_some_and(|o| matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var))
}

fn is_field_of(ctx: &CompilerContext<'_>, sym: SymId, class_sym: SymId) -> bool {
    ctx.syms[sym].kind == Kind::Var && ctx.syms[sym].owner == Some(class_sym)
}

/// Extract target variable symbol if `tree` is a simple variable reference (`x` or `this.x`).
fn simple_var_target(
    ctx: &CompilerContext<'_>,
    tree: TreeId,
    class_sym: Option<SymId>,
) -> Option<SymId> {
    let t = tree_info::skip_parens(&ctx.trees, tree);
    match ctx.trees[t].kind {
        TreeKind::Ident { sym: Some(s), .. } if ctx.syms[s].kind == Kind::Var => Some(s),
        TreeKind::Select {
            selected,
            sym: Some(s),
            ..
        } if ctx.syms[s].kind == Kind::Var => {
            if let Some(csym) = class_sym
                && is_field_of(ctx, s, csym)
            {
                let sel = tree_info::skip_parens(&ctx.trees, selected);
                if let TreeKind::Ident { name, .. } = ctx.trees[sel].kind
                    && name == ctx.names._this
                {
                    return Some(s);
                }
            }
            None
        }
        _ => None,
    }
}

/// Extract binding variables declared inside a pattern tree.
fn collect_pattern_bindings(ctx: &CompilerContext<'_>, pat: TreeId, out: &mut Vec<SymId>) {
    match ctx.trees[pat].kind.clone() {
        TreeKind::BindingPattern { var } => {
            if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[var].kind {
                out.push(s);
            }
        }
        TreeKind::RecordPattern { nested, .. } => {
            for n in nested {
                collect_pattern_bindings(ctx, n, out);
            }
        }
        TreeKind::PatternCaseLabel { pat: inner } => collect_pattern_bindings(ctx, inner, out),
        _ => {}
    }
}

fn is_pattern_tree(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    matches!(
        ctx.trees[tree].kind,
        TreeKind::BindingPattern { .. }
            | TreeKind::RecordPattern { .. }
            | TreeKind::AnyPattern
    )
}

// ============================================================================
// Compact BitSet (`util/Bits.java`)
// ============================================================================

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Bits {
    words: Vec<u64>,
}

impl Bits {
    fn ensure_word(&mut self, w: usize) {
        if self.words.len() <= w {
            self.words.resize(w + 1, 0);
        }
    }

    fn incl(&mut self, bit: usize) {
        let w = bit / 64;
        self.ensure_word(w);
        self.words[w] |= 1u64 << (bit % 64);
    }

    fn excl(&mut self, bit: usize) {
        let w = bit / 64;
        if w < self.words.len() {
            self.words[w] &= !(1u64 << (bit % 64));
        }
    }

    fn is_member(&self, bit: usize) -> bool {
        let w = bit / 64;
        w < self.words.len() && (self.words[w] & (1u64 << (bit % 64))) != 0
    }

    fn incl_range(&mut self, start: usize, end: usize) {
        for b in start..end {
            self.incl(b);
        }
    }

    fn and_set(&mut self, other: &Self) {
        let common = self.words.len().min(other.words.len());
        for i in 0..common {
            self.words[i] &= other.words[i];
        }
        for w in &mut self.words[common..] {
            *w = 0;
        }
    }

    fn or_set(&mut self, other: &Self) {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        for i in 0..other.words.len() {
            self.words[i] |= other.words[i];
        }
    }

    fn clear(&mut self) {
        self.words.clear();
    }
}

// ============================================================================
// 1. AliveAnalyzer (`Flow.AliveAnalyzer`)
// ============================================================================

#[derive(Debug, Clone)]
struct AliveExit {
    kind: JumpKind,
    target: Option<TreeId>,
}

struct AliveAnalyzer {
    alive: Liveness,
    pending_exits: Vec<AliveExit>,
}

impl AliveAnalyzer {
    fn new() -> Self {
        Self {
            alive: Liveness::Alive,
            pending_exits: Vec::new(),
        }
    }

    fn analyze_tree(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        self.alive = Liveness::Alive;
        self.pending_exits.clear();
        self.scan_def(ctx, tree);
    }

    fn mark_dead(&mut self) {
        self.alive = Liveness::Dead;
    }

    fn record_exit(&mut self, kind: JumpKind, target: Option<TreeId>) {
        self.pending_exits.push(AliveExit { kind, target });
        self.mark_dead();
    }

    fn resolve_jumps(&mut self, target: TreeId, kind: JumpKind) -> bool {
        let mut resolved = false;
        let mut remaining = Vec::with_capacity(self.pending_exits.len());
        for exit in self.pending_exits.drain(..) {
            if exit.kind == kind && exit.target == Some(target) {
                resolved = true;
            } else {
                remaining.push(exit);
            }
        }
        self.pending_exits = remaining;
        if resolved {
            self.alive = Liveness::Alive;
        }
        resolved
    }

    fn scan_def(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl { defs, .. } => {
                let prev_alive = self.alive;
                let prev_exits = std::mem::take(&mut self.pending_exits);
                for def in defs {
                    self.alive = Liveness::Alive;
                    self.pending_exits.clear();
                    match ctx.trees[def].kind.clone() {
                        TreeKind::Block { stats, .. } => {
                            self.scan_stats(ctx, &stats);
                            if self.alive == Liveness::Dead {
                                let pos = ctx.trees[def].pos;
                                ctx.log.error(
                                    pos,
                                    "compiler.err.initializer.must.be.able.to.complete.normally",
                                    Vec::new(),
                                    "initializer must be able to complete normally".to_owned(),
                                );
                            }
                        }
                        TreeKind::VarDecl { init, .. } => {
                            if let Some(e) = init {
                                self.scan_expr(ctx, e);
                            }
                        }
                        _ => self.scan_def(ctx, def),
                    }
                }
                self.alive = prev_alive;
                self.pending_exits = prev_exits;
            }
            TreeKind::MethodDecl {
                name, body, sym, ..
            } => {
                let Some(body_tree) = body else { return };
                let prev_alive = self.alive;
                let prev_exits = std::mem::take(&mut self.pending_exits);
                self.alive = Liveness::Alive;

                self.scan_stat(ctx, body_tree);

                let is_ctor = name == ctx.names.init;
                let ret_ty = sym
                    .map(|s| types::return_type(ctx, ctx.syms[s].ty))
                    .unwrap_or(ctx.symtab.void_type);

                if self.alive == Liveness::Alive && !is_ctor && !is_void_or_error(ctx, ret_ty) {
                    let pos = if ctx.trees[body_tree].end_pos > 0 {
                        ctx.trees[body_tree].end_pos - 1
                    } else {
                        ctx.trees[body_tree].pos
                    };
                    ctx.log.error(
                        pos,
                        "compiler.err.missing.ret.stmt",
                        Vec::new(),
                        "missing return statement".to_owned(),
                    );
                }

                self.alive = prev_alive;
                self.pending_exits = prev_exits;
            }
            _ => self.scan_stat(ctx, tree),
        }
    }

    fn scan_stats(&mut self, ctx: &mut CompilerContext<'_>, stats: &[TreeId]) {
        for &s in stats {
            self.scan_stat(ctx, s);
        }
    }

    fn scan_stat(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        if self.alive == Liveness::Dead {
            let pos = ctx.trees[tree].pos;
            ctx.log.error(
                pos,
                "compiler.err.unreachable.stmt",
                Vec::new(),
                "unreachable statement".to_owned(),
            );
            self.alive = Liveness::Recovery;
        }
        self.scan_stat_no_reach(ctx, tree);
    }

    fn scan_stat_no_reach(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::Skip => {}
            TreeKind::ClassDecl { .. } => self.scan_def(ctx, tree),
            TreeKind::VarDecl { init, .. } => {
                if let Some(e) = init {
                    self.scan_expr(ctx, e);
                }
            }
            TreeKind::Block { stats, .. } => {
                self.scan_stats(ctx, &stats);
            }
            TreeKind::DoWhileLoop { body, cond } => {
                self.scan_stat(ctx, body);
                self.resolve_jumps(tree, JumpKind::Continue);
                self.scan_expr(ctx, cond);
                self.alive = if self.alive == Liveness::Alive && !is_const_bool(ctx, cond, true) {
                    Liveness::Alive
                } else {
                    Liveness::Dead
                };
                self.resolve_jumps(tree, JumpKind::Break);
            }
            TreeKind::WhileLoop { cond, body } => {
                self.scan_expr(ctx, cond);
                self.alive = if is_const_bool(ctx, cond, false) {
                    Liveness::Dead
                } else {
                    Liveness::Alive
                };
                self.scan_stat(ctx, body);
                self.resolve_jumps(tree, JumpKind::Continue);
                self.alive = if is_const_bool(ctx, cond, true) {
                    Liveness::Dead
                } else {
                    Liveness::Alive
                };
                self.resolve_jumps(tree, JumpKind::Break);
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                self.scan_stats(ctx, &init);
                if let Some(c) = cond {
                    self.scan_expr(ctx, c);
                    self.alive = if is_const_bool(ctx, c, false) {
                        Liveness::Dead
                    } else {
                        Liveness::Alive
                    };
                } else {
                    self.alive = Liveness::Alive;
                }
                self.scan_stat(ctx, body);
                self.resolve_jumps(tree, JumpKind::Continue);
                // Matches `Flow.AliveAnalyzer.visitForLoop`: `scan(tree.step)` does not check reachability.
                for &s in &step {
                    self.scan_stat_no_reach(ctx, s);
                }
                self.alive = if let Some(c) = cond {
                    if is_const_bool(ctx, c, true) {
                        Liveness::Dead
                    } else {
                        Liveness::Alive
                    }
                } else {
                    Liveness::Dead
                };
                self.resolve_jumps(tree, JumpKind::Break);
            }
            TreeKind::EnhancedForLoop { expr, body, .. } => {
                self.scan_expr(ctx, expr);
                self.scan_stat(ctx, body);
                self.resolve_jumps(tree, JumpKind::Continue);
                self.alive = Liveness::Alive;
                self.resolve_jumps(tree, JumpKind::Break);
            }
            TreeKind::LabeledStatement { body, .. } => {
                self.scan_stat(ctx, body);
                self.resolve_jumps(tree, JumpKind::Break);
            }
            TreeKind::Switch {
                selector,
                cases,
                has_total_pattern,
                ..
            } => {
                self.scan_expr(ctx, selector);
                let mut has_default = has_total_pattern;
                let mut any_rule_completes = false;
                let mut last_case_kind = CaseKind::Statement;
                let mut last_alive = Liveness::Alive;

                for &case_tree in &cases {
                    self.alive = Liveness::Alive;
                    let (case_kind, labels, guard, stats) = match ctx.trees[case_tree].kind.clone() {
                        TreeKind::Case {
                            case_kind,
                            labels,
                            guard,
                            stats,
                            ..
                        } => (case_kind, labels, guard, stats),
                        _ => continue,
                    };
                    last_case_kind = case_kind;
                    for &lbl in &labels {
                        match ctx.trees[lbl].kind {
                            TreeKind::DefaultCaseLabel => {
                                if guard.is_none() {
                                    has_default = true;
                                }
                            }
                            TreeKind::ConstantCaseLabel { expr } => self.scan_expr(ctx, expr),
                            TreeKind::PatternCaseLabel { .. } => {}
                            _ => {}
                        }
                    }
                    if let Some(g) = guard {
                        self.scan_expr(ctx, g);
                    }
                    self.scan_stats(ctx, &stats);
                    let completes = self.alive == Liveness::Alive;
                    if let TreeKind::Case {
                        ref mut completes_normally,
                        ..
                    } = ctx.trees[case_tree].kind
                    {
                        *completes_normally = completes;
                    }
                    if case_kind == CaseKind::Rule && completes {
                        any_rule_completes = true;
                    }
                    last_alive = self.alive;
                }

                if cases.is_empty() || !has_default || any_rule_completes {
                    self.alive = Liveness::Alive;
                } else if last_case_kind == CaseKind::Statement {
                    self.alive = last_alive;
                } else {
                    self.alive = Liveness::Dead;
                }
                self.resolve_jumps(tree, JumpKind::Break);
            }
            TreeKind::Synchronized { lock, body } => {
                self.scan_expr(ctx, lock);
                self.scan_stat(ctx, body);
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                for r in resources {
                    match ctx.trees[r].kind {
                        TreeKind::VarDecl { .. } => self.scan_stat(ctx, r),
                        _ => self.scan_expr(ctx, r),
                    }
                }
                let prev_exits = std::mem::take(&mut self.pending_exits);
                self.scan_stat(ctx, body);
                let mut alive_end = self.alive;
                for c in catchers {
                    if let TreeKind::Catch { body: cbody, .. } = ctx.trees[c].kind {
                        self.alive = Liveness::Alive;
                        self.scan_stat(ctx, cbody);
                        if self.alive == Liveness::Alive {
                            alive_end = Liveness::Alive;
                        }
                    }
                }
                if let Some(fin) = finalizer {
                    let try_exits = std::mem::take(&mut self.pending_exits);
                    self.alive = Liveness::Alive;
                    self.scan_stat(ctx, fin);
                    let fin_normal = self.alive == Liveness::Alive;
                    if let TreeKind::Try {
                        ref mut finally_can_complete_normally,
                        ..
                    } = ctx.trees[tree].kind
                    {
                        *finally_can_complete_normally = fin_normal;
                    }
                    if fin_normal {
                        let fin_exits = std::mem::take(&mut self.pending_exits);
                        self.pending_exits = prev_exits;
                        self.pending_exits.extend(try_exits);
                        self.pending_exits.extend(fin_exits);
                        self.alive = alive_end;
                    } else {
                        let fin_exits = std::mem::take(&mut self.pending_exits);
                        self.pending_exits = prev_exits;
                        self.pending_exits.extend(fin_exits);
                        self.alive = Liveness::Dead;
                    }
                } else {
                    let try_exits = std::mem::take(&mut self.pending_exits);
                    self.pending_exits = prev_exits;
                    self.pending_exits.extend(try_exits);
                    self.alive = alive_end;
                }
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                self.scan_expr(ctx, cond);
                self.scan_stat(ctx, thenpart);
                let then_alive = self.alive;
                if let Some(el) = elsepart {
                    self.alive = Liveness::Alive;
                    self.scan_stat(ctx, el);
                    self.alive = if then_alive == Liveness::Alive || self.alive == Liveness::Alive {
                        Liveness::Alive
                    } else {
                        Liveness::Dead
                    };
                } else {
                    self.alive = Liveness::Alive;
                }
            }
            TreeKind::Exec { expr } => self.scan_expr(ctx, expr),
            TreeKind::Break { target, .. } => self.record_exit(JumpKind::Break, target),
            TreeKind::Continue { target, .. } => self.record_exit(JumpKind::Continue, target),
            TreeKind::Yield { value, target } => {
                self.scan_expr(ctx, value);
                self.record_exit(JumpKind::Yield, target);
            }
            TreeKind::Return { expr } => {
                if let Some(e) = expr {
                    self.scan_expr(ctx, e);
                }
                self.mark_dead();
            }
            TreeKind::Throw { expr } => {
                self.scan_expr(ctx, expr);
                self.mark_dead();
            }
            TreeKind::Assert { cond, detail } => {
                self.scan_expr(ctx, cond);
                if let Some(d) = detail {
                    self.scan_expr(ctx, d);
                }
            }
            _ => self.scan_expr(ctx, tree),
        }
    }

    fn scan_expr(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::Lambda { body, targets, .. } => {
                let prev_alive = self.alive;
                let prev_exits = std::mem::take(&mut self.pending_exits);
                self.alive = Liveness::Alive;

                let is_block = matches!(ctx.trees[body].kind, TreeKind::Block { .. });
                if is_block {
                    self.scan_stat(ctx, body);
                } else {
                    self.scan_expr(ctx, body);
                }

                let completes = self.alive == Liveness::Alive;
                if let TreeKind::Lambda {
                    ref mut can_complete_normally,
                    ..
                } = ctx.trees[tree].kind
                {
                    *can_complete_normally = completes;
                }

                if is_block && completes {
                    let target_ty = targets.first().copied().or(ctx.trees[tree].ty);
                    if let Some(tty) = target_ty
                        && let Some(desc) = types::find_descriptor_type(ctx, tty)
                    {
                        let ret = types::return_type(ctx, desc);
                        if !is_void_or_error(ctx, ret) {
                            let pos = if ctx.trees[body].end_pos > 0 {
                                ctx.trees[body].end_pos - 1
                            } else {
                                ctx.trees[body].pos
                            };
                            ctx.log.error(
                                pos,
                                "compiler.err.missing.ret.stmt",
                                Vec::new(),
                                "missing return statement".to_owned(),
                            );
                        }
                    }
                }

                self.alive = prev_alive;
                self.pending_exits = prev_exits;
            }
            TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                self.scan_expr(ctx, selector);
                let prev_alive = self.alive;
                let prev_exits = std::mem::take(&mut self.pending_exits);

                let mut last_case_kind = CaseKind::Statement;
                let mut last_case_alive = Liveness::Dead;
                for &case_tree in &cases {
                    self.alive = Liveness::Alive;
                    let (case_kind, labels, guard, stats) = match ctx.trees[case_tree].kind.clone() {
                        TreeKind::Case {
                            case_kind,
                            labels,
                            guard,
                            stats,
                            ..
                        } => (case_kind, labels, guard, stats),
                        _ => continue,
                    };
                    last_case_kind = case_kind;
                    for &lbl in &labels {
                        if let TreeKind::ConstantCaseLabel { expr } = ctx.trees[lbl].kind {
                            self.scan_expr(ctx, expr);
                        }
                    }
                    if let Some(g) = guard {
                        self.scan_expr(ctx, g);
                    }
                    self.scan_stats(ctx, &stats);
                    let completes = self.alive == Liveness::Alive;
                    if let TreeKind::Case {
                        ref mut completes_normally,
                        ..
                    } = ctx.trees[case_tree].kind
                    {
                        *completes_normally = completes;
                    }
                    if case_kind == CaseKind::Rule && completes {
                        let pos = ctx.trees[case_tree].pos;
                        ctx.log.error(
                            pos,
                            "compiler.err.rule.completes.normally",
                            Vec::new(),
                            "switch rule completes without providing a value".to_owned(),
                        );
                    }
                    last_case_alive = self.alive;
                }
                if !cases.is_empty()
                    && last_case_kind == CaseKind::Statement
                    && last_case_alive == Liveness::Alive
                {
                    let pos = ctx.trees[tree].pos;
                    ctx.log.error(
                        pos,
                        "compiler.err.switch.expression.completes.normally",
                        Vec::new(),
                        "switch expression completes without providing a value".to_owned(),
                    );
                }

                let yielded = self.resolve_jumps(tree, JumpKind::Yield);
                let remaining = std::mem::take(&mut self.pending_exits);
                self.pending_exits = prev_exits;
                self.pending_exits.extend(remaining);
                self.alive = if yielded { prev_alive } else { prev_alive };
            }
            TreeKind::Apply { meth, args, .. } => {
                self.scan_expr(ctx, meth);
                for a in args {
                    self.scan_expr(ctx, a);
                }
            }
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                if let Some(e) = encl {
                    self.scan_expr(ctx, e);
                }
                for a in args {
                    self.scan_expr(ctx, a);
                }
                if let Some(d) = def {
                    self.scan_def(ctx, d);
                }
            }
            TreeKind::NewArray { dims, elems, .. } => {
                for d in dims {
                    self.scan_expr(ctx, d);
                }
                if let Some(el) = elems {
                    for e in el {
                        self.scan_expr(ctx, e);
                    }
                }
            }
            TreeKind::Parens { expr }
            | TreeKind::Unary { arg: expr, .. }
            | TreeKind::TypeCast { expr, .. }
            | TreeKind::InstanceOf { expr, .. }
            | TreeKind::Select { selected: expr, .. }
            | TreeKind::MemberReference { expr, .. } => {
                self.scan_expr(ctx, expr);
            }
            TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Binary { lhs, rhs, .. }
            | TreeKind::Indexed {
                indexed: lhs,
                index: rhs,
            } => {
                self.scan_expr(ctx, lhs);
                self.scan_expr(ctx, rhs);
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                self.scan_expr(ctx, cond);
                self.scan_expr(ctx, truepart);
                self.scan_expr(ctx, falsepart);
            }
            TreeKind::LetExpr { defs, expr } => {
                self.scan_stats(ctx, &defs);
                self.scan_expr(ctx, expr);
            }
            _ => {}
        }
    }
}

// ============================================================================
// 2. AssignAnalyzer (`Flow.AssignAnalyzer`) & 4. CaptureAnalyzer
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlowKind {
    Normal,
    SpeculativeLoop,
}

#[derive(Debug, Clone)]
struct AssignExit {
    kind: JumpKind,
    target: Option<TreeId>,
    inits: Bits,
    uninits: Bits,
    /// For `Yield` targeting a boolean `SwitchExpression` (`Flow.AssignAnalyzer.visitYield`):
    /// `(inits_when_true, inits_when_false, uninits_when_true, uninits_when_false)`.
    bool_split: Option<(Bits, Bits, Bits, Bits)>,
}

struct AssignAnalyzer {
    /// `false` = standard `AssignAnalyzer` (DA/DU errors), `true` = `CaptureAnalyzer` mode.
    capture_mode: bool,
    vardecls: Vec<SymId>,
    var_to_adr: HashMap<SymId, usize>,
    nextadr: usize,
    firstadr: usize,
    inits: Bits,
    uninits: Bits,
    uninits_try: Bits,
    inits_when_true: Bits,
    inits_when_false: Bits,
    uninits_when_true: Bits,
    uninits_when_false: Bits,
    is_cond: bool,
    flow_kind: FlowKind,
    pending_exits: Vec<AssignExit>,
    current_class: Option<SymId>,
    /// Enclosing capture boundary stack (class, lambda, or switch guard) for `CaptureAnalyzer`.
    capture_boundaries: Vec<CaptureBoundary>,
    /// Variables declared inside the current switch `case ... when <guard>` expression (`CaptureAnalyzer.declaredInsideGuard`).
    declared_inside_guard: Option<HashSet<SymId>>,
    /// Variables already reported in capture errors to avoid duplicate noise.
    reported_capture: HashSet<(Pos, SymId)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureKind {
    Lambda,
    InnerClass,
    Guard,
}

#[derive(Debug, Clone, Copy)]
struct CaptureBoundary {
    /// `firstadr` upon entering this boundary — any tracked local with `adr < firstadr` is captured.
    outer_limit: usize,
    /// Diagnostic fragment kind (`lambda`, `inner.class`, or `guard`).
    kind: CaptureKind,
}

impl AssignAnalyzer {
    fn new(capture_mode: bool) -> Self {
        Self {
            capture_mode,
            vardecls: Vec::new(),
            var_to_adr: HashMap::new(),
            nextadr: 0,
            firstadr: 0,
            inits: Bits::default(),
            uninits: Bits::default(),
            uninits_try: Bits::default(),
            inits_when_true: Bits::default(),
            inits_when_false: Bits::default(),
            uninits_when_true: Bits::default(),
            uninits_when_false: Bits::default(),
            is_cond: false,
            flow_kind: FlowKind::Normal,
            pending_exits: Vec::new(),
            current_class: None,
            capture_boundaries: Vec::new(),
            declared_inside_guard: None,
            reported_capture: HashSet::new(),
        }
    }

    fn analyze_tree(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        self.scan_def(ctx, tree);
    }

    fn new_var(&mut self, ctx: &mut CompilerContext<'_>, sym: SymId) -> usize {
        if let Some(&existing) = self.var_to_adr.get(&sym) {
            return existing;
        }
        let adr = self.nextadr;
        self.nextadr += 1;
        if self.vardecls.len() <= adr {
            self.vardecls.push(sym);
        } else {
            self.vardecls[adr] = sym;
        }
        self.var_to_adr.insert(sym, adr);
        self.inits.excl(adr);
        self.uninits.incl(adr);
        if !self.capture_mode && is_local_var(ctx, sym) && (ctx.syms[sym].flags & flags::FINAL) == 0 {
            ctx.syms[sym].flags |= flags::EFFECTIVELY_FINAL;
        }
        if let Some(ref mut declared) = self.declared_inside_guard {
            declared.insert(sym);
        }
        adr
    }

    fn let_init_adr(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, adr: usize) {
        let sym = self.vardecls[adr];
        let is_final = (ctx.syms[sym].flags & flags::FINAL) != 0;
        let is_uninit = self.uninits.is_member(adr);

        if !self.capture_mode && !is_uninit && is_local_var(ctx, sym) {
            ctx.syms[sym].flags &= !flags::EFFECTIVELY_FINAL;
        }
        if !self.capture_mode && is_final && !is_uninit {
            let name = format_sym_name(ctx, sym);
            let (key, msg) = match self.flow_kind {
                FlowKind::Normal => (
                    "compiler.err.var.might.already.be.assigned",
                    format!("variable {name} might already have been assigned"),
                ),
                FlowKind::SpeculativeLoop => (
                    "compiler.err.var.might.be.assigned.in.loop",
                    format!("variable {name} might be assigned in loop"),
                ),
            };
            ctx.log.error(pos, key, vec![name], msg);
        }

        self.inits.incl(adr);
        self.uninits.excl(adr);
        self.uninits_try.excl(adr);
    }

    fn let_init(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) {
        if let Some(&adr) = self.var_to_adr.get(&sym) {
            self.let_init_adr(ctx, pos, adr);
        } else if self.capture_mode && is_local_var(ctx, sym) {
            ctx.syms[sym].flags &= !flags::EFFECTIVELY_FINAL;
        }
    }

    fn check_init(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) {
        let Some(&adr) = self.var_to_adr.get(&sym) else {
            return;
        };
        if !self.capture_mode && !self.inits.is_member(adr) {
            let name = format_sym_name(ctx, sym);
            ctx.log.error(
                pos,
                "compiler.err.var.might.not.have.been.initialized",
                vec![name.clone()],
                format!("variable {name} might not have been initialized"),
            );
            self.inits.incl(adr);
        }
    }

    fn check_guard_assign(&mut self, ctx: &mut CompilerContext<'_>, lhs_tree: TreeId) -> bool {
        if !self.capture_mode {
            return false;
        }
        let Some(ref declared) = self.declared_inside_guard else {
            return false;
        };
        let inner = tree_info::skip_parens(&ctx.trees, lhs_tree);
        if matches!(
            ctx.trees[inner].kind,
            TreeKind::Ident { .. } | TreeKind::Select { .. }
        ) && let Some(sym) = tree_info::symbol(&ctx.trees, inner)
        {
            if !declared.contains(&sym) {
                let name = format_sym_name(ctx, sym);
                ctx.log.error(
                    ctx.trees[inner].pos,
                    "compiler.err.cannot.assign.not.declared.guard",
                    vec![name.clone()],
                    format!("variable {name} cannot be assigned inside a guard"),
                );
            }
            return true;
        }
        false
    }

    fn check_capture(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) {
        if !self.capture_mode || !is_local_var(ctx, sym) {
            return;
        }
        let Some(&adr) = self.var_to_adr.get(&sym) else {
            return;
        };
        if let Some(&boundary) = self.capture_boundaries.last()
            && adr < boundary.outer_limit
        {
            let f = ctx.syms[sym].flags;
            if (f & (flags::FINAL | flags::EFFECTIVELY_FINAL)) == 0
                && self.reported_capture.insert((pos, sym))
            {
                let name = format_sym_name(ctx, sym);
                let (frag, kind_str) = match boundary.kind {
                    CaptureKind::Lambda => ("(compiler.misc.lambda)", "lambda expression"),
                    CaptureKind::InnerClass => ("(compiler.misc.inner.class)", "inner class"),
                    CaptureKind::Guard => ("(compiler.misc.guard)", "guard"),
                };
                ctx.log.error(
                    pos,
                    "compiler.err.cant.ref.non.effectively.final.var",
                    vec![name.clone(), frag.to_owned()],
                    format!(
                        "local variables referenced from a {kind_str} must be final or effectively final: {name}"
                    ),
                );
            }
        }
    }

    fn split(&mut self, set_to_null: bool) {
        if !self.is_cond {
            self.inits_when_true = self.inits.clone();
            self.inits_when_false = self.inits.clone();
            self.uninits_when_true = self.uninits.clone();
            self.uninits_when_false = self.uninits.clone();
            self.is_cond = true;
        }
        if set_to_null {
            self.inits.clear();
            self.uninits.clear();
        }
    }

    fn merge(&mut self) {
        if self.is_cond {
            self.inits = self.inits_when_true.clone();
            self.inits.and_set(&self.inits_when_false);
            self.uninits = self.uninits_when_true.clone();
            self.uninits.and_set(&self.uninits_when_false);
            self.is_cond = false;
        }
    }

    fn scan_cond(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        if is_const_bool(ctx, tree, true) {
            self.scan_expr(ctx, tree);
            self.merge();
            self.inits_when_true = self.inits.clone();
            self.uninits_when_true = self.uninits.clone();
            self.inits_when_false.incl_range(self.firstadr, self.nextadr);
            self.uninits_when_false.incl_range(self.firstadr, self.nextadr);
            self.is_cond = true;
        } else if is_const_bool(ctx, tree, false) {
            self.scan_expr(ctx, tree);
            self.merge();
            self.inits_when_false = self.inits.clone();
            self.uninits_when_false = self.uninits.clone();
            self.inits_when_true.incl_range(self.firstadr, self.nextadr);
            self.uninits_when_true.incl_range(self.firstadr, self.nextadr);
            self.is_cond = true;
        } else {
            self.scan_expr(ctx, tree);
            self.split(false);
        }
    }

    fn record_exit(&mut self, kind: JumpKind, target: Option<TreeId>) {
        self.merge();
        self.pending_exits.push(AssignExit {
            kind,
            target,
            inits: self.inits.clone(),
            uninits: self.uninits.clone(),
            bool_split: None,
        });
        // After an abrupt completion, all vars are vacuously DA and DU.
        self.inits.incl_range(self.firstadr, self.nextadr);
        self.uninits.incl_range(self.firstadr, self.nextadr);
    }

    fn record_bool_yield_exit(&mut self, target: Option<TreeId>) {
        let split = (
            self.inits_when_true.clone(),
            self.inits_when_false.clone(),
            self.uninits_when_true.clone(),
            self.uninits_when_false.clone(),
        );
        self.merge();
        self.pending_exits.push(AssignExit {
            kind: JumpKind::Yield,
            target,
            inits: self.inits.clone(),
            uninits: self.uninits.clone(),
            bool_split: Some(split),
        });
        self.inits.incl_range(self.firstadr, self.nextadr);
        self.uninits.incl_range(self.firstadr, self.nextadr);
    }

    fn resolve_bool_yields(&mut self, target: TreeId) {
        self.inits_when_true.clear();
        self.inits_when_false.clear();
        self.uninits_when_true.clear();
        self.uninits_when_false.clear();
        self.inits_when_true.incl_range(self.firstadr, self.nextadr);
        self.inits_when_false.incl_range(self.firstadr, self.nextadr);
        self.uninits_when_true
            .incl_range(self.firstadr, self.nextadr);
        self.uninits_when_false
            .incl_range(self.firstadr, self.nextadr);

        let mut remaining = Vec::with_capacity(self.pending_exits.len());
        for exit in self.pending_exits.drain(..) {
            if exit.kind == JumpKind::Yield && exit.target == Some(target) {
                if let Some((it, if_, ut, uf)) = exit.bool_split {
                    self.inits_when_true.and_set(&it);
                    self.inits_when_false.and_set(&if_);
                    self.uninits_when_true.and_set(&ut);
                    self.uninits_when_false.and_set(&uf);
                } else {
                    self.inits_when_true.and_set(&exit.inits);
                    self.inits_when_false.and_set(&exit.inits);
                    self.uninits_when_true.and_set(&exit.uninits);
                    self.uninits_when_false.and_set(&exit.uninits);
                }
            } else {
                remaining.push(exit);
            }
        }
        self.pending_exits = remaining;
        self.is_cond = true;
    }

    fn resolve_jumps(&mut self, target: TreeId, kind: JumpKind) -> bool {
        self.merge();
        let mut resolved = false;
        let mut remaining = Vec::with_capacity(self.pending_exits.len());
        for exit in self.pending_exits.drain(..) {
            if exit.kind == kind && exit.target == Some(target) {
                self.inits.and_set(&exit.inits);
                self.uninits.and_set(&exit.uninits);
                resolved = true;
            } else {
                remaining.push(exit);
            }
        }
        self.pending_exits = remaining;
        resolved
    }

    fn scan_def(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl { defs, sym, .. } => {
                let Some(csym) = sym else { return };
                let prev_class = self.current_class;
                let prev_firstadr = self.firstadr;
                let prev_inits = self.inits.clone();
                let prev_uninits = self.uninits.clone();
                let prev_uninits_try = self.uninits_try.clone();
                let prev_exits = std::mem::take(&mut self.pending_exits);

                let is_local_or_anon = ctx.syms[csym]
                    .owner
                    .is_some_and(|o| matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var));
                if is_local_or_anon {
                    self.capture_boundaries.push(CaptureBoundary {
                        outer_limit: self.nextadr,
                        kind: CaptureKind::InnerClass,
                    });
                }

                self.current_class = Some(csym);
                self.firstadr = self.nextadr;

                // 1. Register all blank final fields of this class.
                let mut blank_final_fields: Vec<(SymId, usize, Pos, bool)> = Vec::new();
                for &def in &defs {
                    if let TreeKind::VarDecl {
                        init,
                        sym: Some(vsym),
                        ..
                    } = ctx.trees[def].kind
                        && (ctx.syms[vsym].flags & flags::FINAL) != 0
                        && init.is_none()
                    {
                        let adr = self.new_var(ctx, vsym);
                        let is_static = ctx.syms[vsym].is_static();
                        blank_final_fields.push((vsym, adr, ctx.trees[def].pos, is_static));
                    }
                }

                // 2. Analyze static field initializers & static blocks in textual order.
                for &def in &defs {
                    match ctx.trees[def].kind.clone() {
                        TreeKind::VarDecl {
                            init: Some(init_expr),
                            sym: Some(vsym),
                            ..
                        } if ctx.syms[vsym].is_static() => {
                            self.scan_expr(ctx, init_expr);
                            self.merge();
                        }
                        TreeKind::Block { flags: bf, .. } if (bf & flags::STATIC) != 0 => {
                            self.scan_stat(ctx, def);
                        }
                        _ => {}
                    }
                }

                // Check all static blank final fields are definitely assigned.
                if !self.capture_mode {
                    for &(vsym, adr, pos, is_static) in &blank_final_fields {
                        if is_static && !self.inits.is_member(adr) {
                            let name = format_sym_name(ctx, vsym);
                            ctx.log.error(
                                pos,
                                "compiler.err.var.might.not.have.been.initialized",
                                vec![name.clone()],
                                format!("variable {name} might not have been initialized"),
                            );
                        }
                    }
                }

                // 3. Analyze instance field initializers & instance init blocks in textual order.
                for &def in &defs {
                    match ctx.trees[def].kind.clone() {
                        TreeKind::VarDecl {
                            init: Some(init_expr),
                            sym: Some(vsym),
                            ..
                        } if !ctx.syms[vsym].is_static() => {
                            self.scan_expr(ctx, init_expr);
                            self.merge();
                        }
                        TreeKind::Block { flags: bf, .. } if (bf & flags::STATIC) == 0 => {
                            self.scan_stat(ctx, def);
                        }
                        _ => {}
                    }
                }

                let init_inits = self.inits.clone();
                let init_uninits = self.uninits.clone();

                // 4. Analyze constructors and methods and nested classes.
                let is_record = ctx.syms[csym].is_record();
                for &def in &defs {
                    match ctx.trees[def].kind.clone() {
                        TreeKind::MethodDecl {
                            name,
                            params,
                            body,
                            sym: msym,
                            ..
                        } => {
                            let Some(body_tree) = body else { continue };
                            let is_ctor = name == ctx.names.init;
                            let saved_nextadr = self.nextadr;
                            self.pending_exits.clear();

                            let is_self = is_ctor
                                && matches!(&ctx.trees[body_tree].kind, TreeKind::Block { stats, .. } if stats.first().is_some_and(|&s| tree_info::is_self_call(&ctx.trees, s, &ctx.names)));

                            if is_ctor && !is_self {
                                self.inits = init_inits.clone();
                                self.uninits = init_uninits.clone();
                            } else {
                                // Methods and `this(...)` constructors see all fields as initialized
                                // (and `this(...)` cannot re-assign blank final fields).
                                self.inits = init_inits.clone();
                                self.uninits = init_uninits.clone();
                                for &(_, adr, _, _) in &blank_final_fields {
                                    self.inits.incl(adr);
                                    self.uninits.excl(adr);
                                }
                            }
                            self.uninits_try = self.uninits.clone();

                            for &p in &params {
                                if let TreeKind::VarDecl { sym: Some(psym), .. } =
                                    ctx.trees[p].kind
                                {
                                    let padr = self.new_var(ctx, psym);
                                    self.inits.incl(padr);
                                    self.uninits.excl(padr);
                                }
                            }

                            self.scan_stat(ctx, body_tree);

                            if is_ctor && !is_self && !self.capture_mode {
                                // Merge all `return` exits into post-constructor state.
                                self.resolve_jumps(body_tree, JumpKind::Return);
                                // Also merge any un-targeted Return exits.
                                let ret_exits: Vec<_> = self
                                    .pending_exits
                                    .drain(..)
                                    .filter(|e| e.kind == JumpKind::Return)
                                    .collect();
                                for e in ret_exits {
                                    self.inits.and_set(&e.inits);
                                    self.uninits.and_set(&e.uninits);
                                }
                                let is_compact_record = is_record
                                    && msym.is_some_and(|s| {
                                        (ctx.syms[s].flags & flags::COMPACT_RECORD_CONSTRUCTOR) != 0
                                    });
                                if !is_compact_record {
                                    let ctor_pos = if ctx.trees[body_tree].end_pos > 0 {
                                        ctx.trees[body_tree].end_pos - 1
                                    } else {
                                        ctx.trees[def].pos
                                    };
                                    for &(vsym, adr, _, is_static) in &blank_final_fields {
                                        if !is_static && !self.inits.is_member(adr) {
                                            let name = format_sym_name(ctx, vsym);
                                            ctx.log.error(
                                                ctor_pos,
                                                "compiler.err.var.might.not.have.been.initialized",
                                                vec![name.clone()],
                                                format!(
                                                    "variable {name} might not have been initialized"
                                                ),
                                            );
                                        }
                                    }
                                }
                            }

                            self.nextadr = saved_nextadr;
                        }
                        TreeKind::ClassDecl { .. } => {
                            self.scan_def(ctx, def);
                        }
                        _ => {}
                    }
                }

                if is_local_or_anon {
                    self.capture_boundaries.pop();
                }

                self.current_class = prev_class;
                self.firstadr = prev_firstadr;
                self.inits = prev_inits;
                self.uninits = prev_uninits;
                self.uninits_try = prev_uninits_try;
                self.pending_exits = prev_exits;
            }
            _ => self.scan_stat(ctx, tree),
        }
    }

    fn scan_stats(&mut self, ctx: &mut CompilerContext<'_>, stats: &[TreeId]) {
        for &s in stats {
            self.scan_stat(ctx, s);
        }
    }

    fn scan_stat(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        self.merge();
        match ctx.trees[tree].kind.clone() {
            TreeKind::Skip => {}
            TreeKind::ClassDecl { .. } => self.scan_def(ctx, tree),
            TreeKind::VarDecl { init, sym, .. } => {
                if let Some(vsym) = sym {
                    let adr = self.new_var(ctx, vsym);
                    if let Some(init_expr) = init {
                        self.scan_expr(ctx, init_expr);
                        self.merge();
                        self.inits.incl(adr);
                        self.uninits.excl(adr);
                    }
                } else if let Some(init_expr) = init {
                    self.scan_expr(ctx, init_expr);
                    self.merge();
                }
            }
            TreeKind::Block { stats, .. } => {
                let saved_nextadr = self.nextadr;
                self.scan_stats(ctx, &stats);
                self.nextadr = saved_nextadr;
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                self.scan_cond(ctx, cond);
                let inits_false = self.inits_when_false.clone();
                let uninits_false = self.uninits_when_false.clone();
                self.inits = self.inits_when_true.clone();
                self.uninits = self.uninits_when_true.clone();
                self.is_cond = false;
                self.scan_stat(ctx, thenpart);
                let inits_then = self.inits.clone();
                let uninits_then = self.uninits.clone();
                self.inits = inits_false;
                self.uninits = uninits_false;
                if let Some(el) = elsepart {
                    self.scan_stat(ctx, el);
                }
                self.inits.and_set(&inits_then);
                self.uninits.and_set(&uninits_then);
            }
            TreeKind::WhileLoop { cond, body } => {
                let prev_flow = self.flow_kind;
                let prev_exits = std::mem::take(&mut self.pending_exits);
                let init_inits = self.inits.clone();
                let mut init_uninits = self.uninits.clone();

                for pass in 0..2 {
                    self.flow_kind = if pass == 0 {
                        FlowKind::Normal
                    } else {
                        FlowKind::SpeculativeLoop
                    };
                    self.inits = init_inits.clone();
                    self.uninits = init_uninits.clone();
                    self.pending_exits.clear();

                    self.scan_cond(ctx, cond);
                    let inits_exit = self.inits_when_false.clone();
                    let uninits_exit = self.uninits_when_false.clone();
                    self.inits = self.inits_when_true.clone();
                    self.uninits = self.uninits_when_true.clone();
                    self.is_cond = false;
                    self.scan_stat(ctx, body);
                    self.resolve_jumps(tree, JumpKind::Continue);

                    let mut next_uninits = init_uninits.clone();
                    next_uninits.and_set(&self.uninits);
                    let changed = next_uninits != init_uninits;
                    if pass == 0 && changed {
                        init_uninits = next_uninits;
                        continue;
                    }
                    self.inits = inits_exit;
                    self.uninits = uninits_exit;
                    self.resolve_jumps(tree, JumpKind::Break);
                    break;
                }

                let remaining = std::mem::take(&mut self.pending_exits);
                self.pending_exits = prev_exits;
                self.pending_exits.extend(remaining);
                self.flow_kind = prev_flow;
            }
            TreeKind::DoWhileLoop { body, cond } => {
                let prev_flow = self.flow_kind;
                let prev_exits = std::mem::take(&mut self.pending_exits);
                let init_inits = self.inits.clone();
                let mut init_uninits = self.uninits.clone();

                for pass in 0..2 {
                    self.flow_kind = if pass == 0 {
                        FlowKind::Normal
                    } else {
                        FlowKind::SpeculativeLoop
                    };
                    self.inits = init_inits.clone();
                    self.uninits = init_uninits.clone();
                    self.pending_exits.clear();

                    self.scan_stat(ctx, body);
                    self.resolve_jumps(tree, JumpKind::Continue);
                    self.scan_cond(ctx, cond);

                    let mut next_uninits = init_uninits.clone();
                    next_uninits.and_set(&self.uninits_when_true);
                    let changed = next_uninits != init_uninits;
                    if pass == 0 && changed {
                        init_uninits = next_uninits;
                        continue;
                    }
                    self.inits = self.inits_when_false.clone();
                    self.uninits = self.uninits_when_false.clone();
                    self.is_cond = false;
                    self.resolve_jumps(tree, JumpKind::Break);
                    break;
                }

                let remaining = std::mem::take(&mut self.pending_exits);
                self.pending_exits = prev_exits;
                self.pending_exits.extend(remaining);
                self.flow_kind = prev_flow;
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                let saved_nextadr = self.nextadr;
                self.scan_stats(ctx, &init);

                let prev_flow = self.flow_kind;
                let prev_exits = std::mem::take(&mut self.pending_exits);
                let init_inits = self.inits.clone();
                let mut init_uninits = self.uninits.clone();

                for pass in 0..2 {
                    self.flow_kind = if pass == 0 {
                        FlowKind::Normal
                    } else {
                        FlowKind::SpeculativeLoop
                    };
                    self.inits = init_inits.clone();
                    self.uninits = init_uninits.clone();
                    self.pending_exits.clear();

                    let (inits_exit, uninits_exit) = if let Some(c) = cond {
                        self.scan_cond(ctx, c);
                        let ie = self.inits_when_false.clone();
                        let ue = self.uninits_when_false.clone();
                        self.inits = self.inits_when_true.clone();
                        self.uninits = self.uninits_when_true.clone();
                        self.is_cond = false;
                        (ie, ue)
                    } else {
                        let mut ie = Bits::default();
                        let mut ue = Bits::default();
                        ie.incl_range(self.firstadr, self.nextadr);
                        ue.incl_range(self.firstadr, self.nextadr);
                        (ie, ue)
                    };

                    self.scan_stat(ctx, body);
                    self.resolve_jumps(tree, JumpKind::Continue);
                    self.scan_stats(ctx, &step);

                    let mut next_uninits = init_uninits.clone();
                    next_uninits.and_set(&self.uninits);
                    let changed = next_uninits != init_uninits;
                    if pass == 0 && changed {
                        init_uninits = next_uninits;
                        continue;
                    }
                    self.inits = inits_exit;
                    self.uninits = uninits_exit;
                    self.resolve_jumps(tree, JumpKind::Break);
                    break;
                }

                let remaining = std::mem::take(&mut self.pending_exits);
                self.pending_exits = prev_exits;
                self.pending_exits.extend(remaining);
                self.flow_kind = prev_flow;
                self.nextadr = saved_nextadr;
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                let saved_nextadr = self.nextadr;
                self.scan_expr(ctx, expr);
                self.merge();
                if let TreeKind::VarDecl { sym: Some(vsym), .. } = ctx.trees[var].kind {
                    let adr = self.new_var(ctx, vsym);
                    self.inits.incl(adr);
                    self.uninits.excl(adr);
                }

                let prev_flow = self.flow_kind;
                let prev_exits = std::mem::take(&mut self.pending_exits);
                let init_inits = self.inits.clone();
                let mut init_uninits = self.uninits.clone();

                for pass in 0..2 {
                    self.flow_kind = if pass == 0 {
                        FlowKind::Normal
                    } else {
                        FlowKind::SpeculativeLoop
                    };
                    self.inits = init_inits.clone();
                    self.uninits = init_uninits.clone();
                    self.pending_exits.clear();

                    self.scan_stat(ctx, body);
                    self.resolve_jumps(tree, JumpKind::Continue);

                    let mut next_uninits = init_uninits.clone();
                    next_uninits.and_set(&self.uninits);
                    let changed = next_uninits != init_uninits;
                    if pass == 0 && changed {
                        init_uninits = next_uninits;
                        continue;
                    }
                    self.inits = init_inits.clone();
                    self.uninits = init_uninits.clone();
                    self.resolve_jumps(tree, JumpKind::Break);
                    break;
                }

                let remaining = std::mem::take(&mut self.pending_exits);
                self.pending_exits = prev_exits;
                self.pending_exits.extend(remaining);
                self.flow_kind = prev_flow;
                self.nextadr = saved_nextadr;
            }
            TreeKind::LabeledStatement { body, .. } => {
                self.scan_stat(ctx, body);
                self.resolve_jumps(tree, JumpKind::Break);
            }
            TreeKind::Switch {
                selector,
                cases,
                has_total_pattern,
                ..
            } => {
                self.scan_switch_common(ctx, tree, selector, &cases, has_total_pattern, false);
            }
            TreeKind::Synchronized { lock, body } => {
                self.scan_expr(ctx, lock);
                self.merge();
                self.scan_stat(ctx, body);
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                finally_can_complete_normally,
            } => {
                let saved_nextadr = self.nextadr;
                for r in &resources {
                    match ctx.trees[*r].kind {
                        TreeKind::VarDecl { .. } => self.scan_stat(ctx, *r),
                        _ => {
                            self.scan_expr(ctx, *r);
                            self.merge();
                            if self.capture_mode
                                && let Some(vsym) = tree_info::symbol(&ctx.trees, *r)
                                && is_local_var(ctx, vsym)
                            {
                                let f = ctx.syms[vsym].flags;
                                if (f & (flags::FINAL | flags::EFFECTIVELY_FINAL)) == 0 {
                                    let name = format_sym_name(ctx, vsym);
                                    ctx.log.error(
                                        ctx.trees[*r].pos,
                                        "compiler.err.try.with.resources.expr.effectively.final.var",
                                        vec![name.clone()],
                                        format!(
                                            "variable {name} used as a try-with-resources resource neither final nor effectively final"
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }

                let prev_exits = std::mem::take(&mut self.pending_exits);
                let prev_uninits_try = self.uninits_try.clone();
                let inits_try_entry = self.inits.clone();
                self.uninits_try = self.uninits.clone();

                self.scan_stat(ctx, body);
                let mut inits_end = self.inits.clone();
                let mut uninits_end = self.uninits.clone();
                let uninits_catch_entry = self.uninits_try.clone();

                let mut uninits_all_try_catch = uninits_catch_entry.clone();
                for &c in &catchers {
                    if let TreeKind::Catch { param, body: cbody } = ctx.trees[c].kind {
                        let catch_nextadr = self.nextadr;
                        self.inits = inits_try_entry.clone();
                        self.uninits = uninits_catch_entry.clone();
                        self.uninits_try = uninits_catch_entry.clone();
                        if let TreeKind::VarDecl { sym: Some(psym), .. } = ctx.trees[param].kind {
                            let padr = self.new_var(ctx, psym);
                            self.inits.incl(padr);
                            self.uninits.excl(padr);
                        }
                        self.scan_stat(ctx, cbody);
                        inits_end.and_set(&self.inits);
                        uninits_end.and_set(&self.uninits);
                        uninits_all_try_catch.and_set(&self.uninits_try);
                        self.nextadr = catch_nextadr;
                    }
                }

                if let Some(fin) = finalizer {
                    let mut try_exits = std::mem::take(&mut self.pending_exits);
                    self.inits = inits_try_entry;
                    self.uninits = uninits_all_try_catch;
                    self.uninits_try = prev_uninits_try.clone();
                    self.uninits_try.and_set(&self.uninits);
                    self.scan_stat(ctx, fin);

                    if finally_can_complete_normally {
                        let fin_inits = self.inits.clone();
                        let fin_uninits = self.uninits.clone();
                        inits_end.or_set(&fin_inits);
                        uninits_end.and_set(&fin_uninits);
                        for exit in &mut try_exits {
                            exit.inits.or_set(&fin_inits);
                            exit.uninits.and_set(&fin_uninits);
                            if let Some((ref mut it, ref mut if_, ref mut ut, ref mut uf)) =
                                exit.bool_split
                            {
                                it.or_set(&fin_inits);
                                if_.or_set(&fin_inits);
                                ut.and_set(&fin_uninits);
                                uf.and_set(&fin_uninits);
                            }
                        }
                        let fin_exits = std::mem::take(&mut self.pending_exits);
                        self.pending_exits = prev_exits;
                        self.pending_exits.extend(try_exits);
                        self.pending_exits.extend(fin_exits);
                        self.inits = inits_end;
                        self.uninits = uninits_end;
                    } else {
                        let fin_exits = std::mem::take(&mut self.pending_exits);
                        self.pending_exits = prev_exits;
                        self.pending_exits.extend(fin_exits);
                        self.inits.incl_range(self.firstadr, self.nextadr);
                        self.uninits.incl_range(self.firstadr, self.nextadr);
                    }
                } else {
                    let try_exits = std::mem::take(&mut self.pending_exits);
                    self.pending_exits = prev_exits;
                    self.pending_exits.extend(try_exits);
                    self.inits = inits_end;
                    self.uninits = uninits_end;
                }

                self.uninits_try = prev_uninits_try;
                self.uninits_try.and_set(&self.uninits);
                self.nextadr = saved_nextadr;
            }
            TreeKind::Exec { expr } => {
                self.scan_expr(ctx, expr);
                self.merge();
            }
            TreeKind::Break { target, .. } => self.record_exit(JumpKind::Break, target),
            TreeKind::Continue { target, .. } => self.record_exit(JumpKind::Continue, target),
            TreeKind::Yield { value, target } => {
                let is_bool_switch = target
                    .and_then(|t| ctx.trees[t].ty)
                    .is_some_and(|ty| ctx.types[ty].tag == TypeTag::Boolean);
                if is_bool_switch {
                    self.scan_cond(ctx, value);
                    self.record_bool_yield_exit(target);
                } else {
                    self.scan_expr(ctx, value);
                    self.record_exit(JumpKind::Yield, target);
                }
            }
            TreeKind::Return { expr } => {
                if let Some(e) = expr {
                    self.scan_expr(ctx, e);
                }
                self.record_exit(JumpKind::Return, None);
            }
            TreeKind::Throw { expr } => {
                self.scan_expr(ctx, expr);
                self.record_exit(JumpKind::Throw, None);
            }
            TreeKind::Assert { cond, detail } => {
                let prev_inits = self.inits.clone();
                let prev_uninits = self.uninits.clone();
                self.scan_cond(ctx, cond);
                let inits_true = self.inits_when_true.clone();
                let uninits_true = self.uninits_when_true.clone();
                if let Some(d) = detail {
                    self.inits = self.inits_when_false.clone();
                    self.uninits = self.uninits_when_false.clone();
                    self.is_cond = false;
                    self.scan_expr(ctx, d);
                }
                self.inits = prev_inits;
                self.inits.and_set(&inits_true);
                self.uninits = prev_uninits;
                self.uninits.and_set(&uninits_true);
                self.is_cond = false;
            }
            _ => {
                self.scan_expr(ctx, tree);
                self.merge();
            }
        }
    }

    fn scan_switch_common(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        selector: TreeId,
        cases: &[TreeId],
        has_total_pattern: bool,
        is_expr: bool,
    ) {
        let saved_nextadr = self.nextadr;
        self.scan_expr(ctx, selector);
        self.merge();
        let inits_switch = self.inits.clone();
        let uninits_switch = self.uninits.clone();

        let mut has_default = has_total_pattern;
        let mut rule_inits_end = Bits::default();
        let mut rule_uninits_end = Bits::default();
        rule_inits_end.incl_range(self.firstadr, self.nextadr);
        rule_uninits_end.incl_range(self.firstadr, self.nextadr);
        let mut any_rule = false;

        for &case_tree in cases {
            let (case_kind, labels, guard, stats) = match ctx.trees[case_tree].kind.clone() {
                TreeKind::Case {
                    case_kind,
                    labels,
                    guard,
                    stats,
                    ..
                } => (case_kind, labels, guard, stats),
                _ => continue,
            };
            if case_kind == CaseKind::Rule {
                any_rule = true;
                self.inits = inits_switch.clone();
                self.uninits = uninits_switch.clone();
            } else {
                self.inits.and_set(&inits_switch);
                self.uninits.and_set(&uninits_switch);
            }

            let mut bindings = Vec::new();
            for &lbl in &labels {
                match ctx.trees[lbl].kind {
                    TreeKind::DefaultCaseLabel => {
                        if guard.is_none() {
                            has_default = true;
                        }
                    }
                    TreeKind::ConstantCaseLabel { expr } => {
                        self.scan_expr(ctx, expr);
                        self.merge();
                    }
                    TreeKind::PatternCaseLabel { pat } => {
                        collect_pattern_bindings(ctx, pat, &mut bindings);
                    }
                    _ => {}
                }
            }
            for bsym in bindings {
                let adr = self.new_var(ctx, bsym);
                self.inits.incl(adr);
                self.uninits.excl(adr);
            }
            if let Some(g) = guard {
                let prev_guard = self.declared_inside_guard.take();
                if self.capture_mode {
                    self.capture_boundaries.push(CaptureBoundary {
                        outer_limit: self.nextadr,
                        kind: CaptureKind::Guard,
                    });
                    self.declared_inside_guard = Some(HashSet::new());
                }
                self.scan_cond(ctx, g);
                if self.capture_mode {
                    self.capture_boundaries.pop();
                    self.declared_inside_guard = prev_guard;
                }
                self.inits = self.inits_when_true.clone();
                self.uninits = self.uninits_when_true.clone();
                self.is_cond = false;
            }
            self.scan_stats(ctx, &stats);
            if case_kind == CaseKind::Rule {
                rule_inits_end.and_set(&self.inits);
                rule_uninits_end.and_set(&self.uninits);
            }
        }

        if any_rule {
            self.inits = rule_inits_end;
            self.uninits = rule_uninits_end;
        }
        if !has_default && !is_expr {
            self.inits.and_set(&inits_switch);
            self.uninits.and_set(&uninits_switch);
        }
        if is_expr {
            let is_bool_switch = ctx.trees[tree]
                .ty
                .is_some_and(|ty| ctx.types[ty].tag == TypeTag::Boolean);
            self.inits.incl_range(self.firstadr, self.nextadr);
            self.uninits.incl_range(self.firstadr, self.nextadr);
            if is_bool_switch {
                self.resolve_bool_yields(tree);
            } else {
                self.resolve_jumps(tree, JumpKind::Yield);
            }
        } else {
            self.resolve_jumps(tree, JumpKind::Break);
        }
        self.nextadr = saved_nextadr;
    }

    fn scan_expr(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::Ident { sym: Some(s), .. } => {
                let pos = ctx.trees[tree].pos;
                self.check_init(ctx, pos, s);
                self.check_capture(ctx, pos, s);
            }
            TreeKind::Select { selected, .. } => {
                self.scan_expr(ctx, selected);
                self.merge();
            }
            TreeKind::Assign { lhs, rhs } => {
                let pos = ctx.trees[tree].pos;
                if self.declared_inside_guard.is_some() {
                    let lhs_inner = tree_info::skip_parens(&ctx.trees, lhs);
                    if !matches!(ctx.trees[lhs_inner].kind, TreeKind::Ident { .. }) {
                        self.scan_expr(ctx, lhs_inner);
                        self.merge();
                    }
                    self.scan_expr(ctx, rhs);
                    self.merge();
                    self.check_guard_assign(ctx, lhs_inner);
                } else if let Some(target_sym) = simple_var_target(ctx, lhs, self.current_class) {
                    self.scan_expr(ctx, rhs);
                    self.merge();
                    self.let_init(ctx, pos, target_sym);
                    self.check_capture(ctx, pos, target_sym);
                } else {
                    self.scan_expr(ctx, lhs);
                    self.merge();
                    self.scan_expr(ctx, rhs);
                    self.merge();
                }
            }
            TreeKind::AssignOp { lhs, rhs, .. } => {
                let pos = ctx.trees[tree].pos;
                if self.declared_inside_guard.is_some() {
                    self.scan_expr(ctx, lhs);
                    self.merge();
                    self.scan_expr(ctx, rhs);
                    self.merge();
                    self.check_guard_assign(ctx, lhs);
                } else if let Some(target_sym) = simple_var_target(ctx, lhs, self.current_class) {
                    self.check_init(ctx, pos, target_sym);
                    self.scan_expr(ctx, rhs);
                    self.merge();
                    self.let_init(ctx, pos, target_sym);
                    self.check_capture(ctx, pos, target_sym);
                } else {
                    self.scan_expr(ctx, lhs);
                    self.merge();
                    self.scan_expr(ctx, rhs);
                    self.merge();
                }
            }
            TreeKind::Unary { op, arg, .. } => {
                let pos = ctx.trees[tree].pos;
                match op {
                    UnaryOp::Not => {
                        self.scan_cond(ctx, arg);
                        std::mem::swap(&mut self.inits_when_true, &mut self.inits_when_false);
                        std::mem::swap(&mut self.uninits_when_true, &mut self.uninits_when_false);
                    }
                    UnaryOp::PreInc | UnaryOp::PostInc | UnaryOp::PreDec | UnaryOp::PostDec => {
                        if self.declared_inside_guard.is_some() {
                            self.scan_expr(ctx, arg);
                            self.merge();
                            self.check_guard_assign(ctx, arg);
                        } else if let Some(target_sym) =
                            simple_var_target(ctx, arg, self.current_class)
                        {
                            self.check_init(ctx, pos, target_sym);
                            self.let_init(ctx, pos, target_sym);
                            self.check_capture(ctx, pos, target_sym);
                        } else {
                            self.scan_expr(ctx, arg);
                            self.merge();
                        }
                    }
                    _ => {
                        self.scan_expr(ctx, arg);
                        self.merge();
                    }
                }
            }
            TreeKind::Binary { op, lhs, rhs, .. } => match op {
                BinaryOp::And => {
                    self.scan_cond(ctx, lhs);
                    let inits_false = self.inits_when_false.clone();
                    let uninits_false = self.uninits_when_false.clone();
                    self.inits = self.inits_when_true.clone();
                    self.uninits = self.uninits_when_true.clone();
                    self.is_cond = false;
                    self.scan_cond(ctx, rhs);
                    self.inits_when_false.and_set(&inits_false);
                    self.uninits_when_false.and_set(&uninits_false);
                }
                BinaryOp::Or => {
                    self.scan_cond(ctx, lhs);
                    let inits_true = self.inits_when_true.clone();
                    let uninits_true = self.uninits_when_true.clone();
                    self.inits = self.inits_when_false.clone();
                    self.uninits = self.uninits_when_false.clone();
                    self.is_cond = false;
                    self.scan_cond(ctx, rhs);
                    self.inits_when_true.and_set(&inits_true);
                    self.uninits_when_true.and_set(&uninits_true);
                }
                _ => {
                    self.scan_expr(ctx, lhs);
                    self.merge();
                    self.scan_expr(ctx, rhs);
                    self.merge();
                }
            },
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let is_bool = ctx.trees[tree]
                    .ty
                    .is_some_and(|t| ctx.types[t].tag == TypeTag::Boolean);
                self.scan_cond(ctx, cond);
                let inits_false = self.inits_when_false.clone();
                let uninits_false = self.uninits_when_false.clone();
                self.inits = self.inits_when_true.clone();
                self.uninits = self.uninits_when_true.clone();
                self.is_cond = false;
                if is_bool {
                    self.scan_cond(ctx, truepart);
                    let tt = self.inits_when_true.clone();
                    let tf = self.inits_when_false.clone();
                    let ut = self.uninits_when_true.clone();
                    let uf = self.uninits_when_false.clone();
                    self.inits = inits_false;
                    self.uninits = uninits_false;
                    self.is_cond = false;
                    self.scan_cond(ctx, falsepart);
                    self.inits_when_true.and_set(&tt);
                    self.inits_when_false.and_set(&tf);
                    self.uninits_when_true.and_set(&ut);
                    self.uninits_when_false.and_set(&uf);
                } else {
                    self.scan_expr(ctx, truepart);
                    self.merge();
                    let it = self.inits.clone();
                    let ut = self.uninits.clone();
                    self.inits = inits_false;
                    self.uninits = uninits_false;
                    self.scan_expr(ctx, falsepart);
                    self.merge();
                    self.inits.and_set(&it);
                    self.uninits.and_set(&ut);
                }
            }
            TreeKind::InstanceOf { expr, pattern } => {
                self.scan_expr(ctx, expr);
                self.merge();
                if is_pattern_tree(ctx, pattern) {
                    let mut bindings = Vec::new();
                    collect_pattern_bindings(ctx, pattern, &mut bindings);
                    if !bindings.is_empty() {
                        self.split(false);
                        for bsym in bindings {
                            let adr = self.new_var(ctx, bsym);
                            self.inits_when_true.incl(adr);
                            self.uninits_when_true.excl(adr);
                        }
                    }
                }
            }
            TreeKind::Lambda { params, body, .. } => {
                self.merge();
                let saved_inits = self.inits.clone();
                let saved_uninits = self.uninits.clone();
                let saved_uninits_try = self.uninits_try.clone();
                let saved_exits = std::mem::take(&mut self.pending_exits);
                let saved_nextadr = self.nextadr;

                self.capture_boundaries.push(CaptureBoundary {
                    outer_limit: self.nextadr,
                    kind: CaptureKind::Lambda,
                });

                for p in params {
                    if let TreeKind::VarDecl { sym: Some(psym), .. } = ctx.trees[p].kind {
                        let adr = self.new_var(ctx, psym);
                        self.inits.incl(adr);
                        self.uninits.excl(adr);
                    }
                }
                if matches!(ctx.trees[body].kind, TreeKind::Block { .. }) {
                    self.scan_stat(ctx, body);
                } else {
                    self.scan_expr(ctx, body);
                    self.merge();
                }

                self.capture_boundaries.pop();
                self.nextadr = saved_nextadr;
                self.inits = saved_inits;
                self.uninits = saved_uninits;
                self.uninits_try = saved_uninits_try;
                self.pending_exits = saved_exits;
            }
            TreeKind::SwitchExpression {
                selector,
                cases,
                has_total_pattern,
                ..
            } => {
                self.scan_switch_common(ctx, tree, selector, &cases, has_total_pattern, true);
            }
            TreeKind::Apply { meth, args, .. } => {
                self.scan_expr(ctx, meth);
                self.merge();
                for a in args {
                    self.scan_expr(ctx, a);
                    self.merge();
                }
            }
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                if let Some(e) = encl {
                    self.scan_expr(ctx, e);
                    self.merge();
                }
                for a in args {
                    self.scan_expr(ctx, a);
                    self.merge();
                }
                if let Some(d) = def {
                    self.scan_def(ctx, d);
                }
            }
            TreeKind::NewArray { dims, elems, .. } => {
                for d in dims {
                    self.scan_expr(ctx, d);
                    self.merge();
                }
                if let Some(el) = elems {
                    for e in el {
                        self.scan_expr(ctx, e);
                        self.merge();
                    }
                }
            }
            TreeKind::Parens { expr } => self.scan_expr(ctx, expr),
            TreeKind::TypeCast { expr, .. } | TreeKind::MemberReference { expr, .. } => {
                self.scan_expr(ctx, expr);
                self.merge();
            }
            TreeKind::Indexed { indexed, index } => {
                self.scan_expr(ctx, indexed);
                self.merge();
                self.scan_expr(ctx, index);
                self.merge();
            }
            TreeKind::LetExpr { defs, expr } => {
                self.scan_stats(ctx, &defs);
                self.scan_expr(ctx, expr);
            }
            _ => {}
        }
    }
}

// ============================================================================
// 4. CaptureAnalyzer (`Flow.CaptureAnalyzer`)
// ============================================================================

struct CaptureAnalyzer {
    inner: AssignAnalyzer,
}

impl CaptureAnalyzer {
    fn new() -> Self {
        Self {
            inner: AssignAnalyzer::new(true),
        }
    }

    fn analyze_tree(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        self.inner.analyze_tree(ctx, tree);
    }
}

// ============================================================================
// 3. FlowAnalyzer (`Flow.FlowAnalyzer`) - Checked Exception Analysis
// ============================================================================

#[derive(Debug, Clone)]
struct ThrownExit {
    pos: Pos,
    thrown: TypeId,
}

struct FlowAnalyzer {
    thrown: Vec<TypeId>,
    caught: Vec<TypeId>,
    pending_exits: Vec<ThrownExit>,
    /// Precise rethrow exception types for effectively-final catch parameters (`preciseRethrowTypes`).
    precise_rethrow: HashMap<SymId, Vec<TypeId>>,
}

impl FlowAnalyzer {
    fn new() -> Self {
        Self {
            thrown: Vec::new(),
            caught: Vec::new(),
            pending_exits: Vec::new(),
            precise_rethrow: HashMap::new(),
        }
    }

    fn analyze_tree(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        self.scan_def(ctx, tree);
    }

    fn is_unchecked(ctx: &mut CompilerContext<'_>, ty: TypeId) -> bool {
        if matches!(
            ctx.types[ty].tag,
            TypeTag::Error | TypeTag::None | TypeTag::Bot
        ) {
            return true;
        }
        types::is_subtype(ctx, ty, ctx.symtab.runtime_exception_type)
            || types::is_subtype(ctx, ty, ctx.symtab.error_type)
    }

    fn is_handled(ctx: &mut CompilerContext<'_>, exc: TypeId, handlers: &[TypeId]) -> bool {
        if Self::is_unchecked(ctx, exc) {
            return true;
        }
        for &h in handlers {
            if types::is_subtype(ctx, exc, h) {
                return true;
            }
        }
        false
    }

    fn add_thrown(ctx: &mut CompilerContext<'_>, list: &mut Vec<TypeId>, exc: TypeId) {
        if !list.iter().any(|&t| types::is_same_type(ctx, t, exc)) {
            list.push(exc);
        }
    }

    fn mark_thrown(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, exc: TypeId) {
        if Self::is_unchecked(ctx, exc) {
            return;
        }
        Self::add_thrown(ctx, &mut self.thrown, exc);
        if !Self::is_handled(ctx, exc, &self.caught) {
            self.pending_exits.push(ThrownExit { pos, thrown: exc });
        }
    }

    fn report_unreported(&mut self, ctx: &mut CompilerContext<'_>) {
        for exit in self.pending_exits.drain(..) {
            if !Self::is_handled(ctx, exit.thrown, &self.caught) {
                let tname = format_type_name(ctx, exit.thrown);
                ctx.log.error(
                    exit.pos,
                    "compiler.err.unreported.exception.need.to.catch.or.throw",
                    vec![tname.clone()],
                    format!("unreported exception {tname}; must be caught or declared to be thrown"),
                );
            }
        }
    }

    fn catch_alternatives(ctx: &CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
        if let TypeKind::Class(ref c) = ctx.types[ty].kind
            && c.is_union
            && !c.alternatives.is_empty()
        {
            return c.alternatives.clone();
        }
        vec![ty]
    }

    fn scan_def(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl { defs, .. } => {
                let prev_thrown = std::mem::take(&mut self.thrown);
                let prev_caught = std::mem::take(&mut self.caught);
                let prev_exits = std::mem::take(&mut self.pending_exits);

                // Collect exceptions allowed by all constructors (for instance initializers).
                let mut ctor_caught: Option<Vec<TypeId>> = None;
                for &def in &defs {
                    if let TreeKind::MethodDecl {
                        name,
                        sym: Some(msym),
                        ..
                    } = ctx.trees[def].kind
                        && name == ctx.names.init
                    {
                        let ct = types::thrown_types(ctx, ctx.syms[msym].ty);
                        ctor_caught = Some(match ctor_caught {
                            None => ct,
                            Some(prev) => prev
                                .into_iter()
                                .filter(|&t| Self::is_handled(ctx, t, &ct))
                                .collect(),
                        });
                    }
                }
                let inst_caught = ctor_caught.unwrap_or_default();

                for &def in &defs {
                    self.thrown.clear();
                    self.pending_exits.clear();
                    match ctx.trees[def].kind.clone() {
                        TreeKind::VarDecl {
                            init: Some(init_expr),
                            sym,
                            ..
                        } => {
                            let is_static = sym.is_some_and(|s| ctx.syms[s].is_static());
                            self.caught = if is_static {
                                Vec::new()
                            } else {
                                inst_caught.clone()
                            };
                            self.scan_expr(ctx, init_expr);
                            self.report_unreported(ctx);
                        }
                        TreeKind::Block { flags: bf, .. } => {
                            self.caught = if (bf & flags::STATIC) != 0 {
                                Vec::new()
                            } else {
                                inst_caught.clone()
                            };
                            self.scan_stat(ctx, def);
                            self.report_unreported(ctx);
                        }
                        TreeKind::MethodDecl { .. } | TreeKind::ClassDecl { .. } => {
                            self.scan_def(ctx, def);
                        }
                        _ => {}
                    }
                }

                self.thrown = prev_thrown;
                self.caught = prev_caught;
                self.pending_exits = prev_exits;
            }
            TreeKind::MethodDecl { body, sym, .. } => {
                let Some(body_tree) = body else { return };
                let prev_thrown = std::mem::take(&mut self.thrown);
                let prev_caught = std::mem::take(&mut self.caught);
                let prev_exits = std::mem::take(&mut self.pending_exits);

                if let Some(msym) = sym {
                    self.caught = types::thrown_types(ctx, ctx.syms[msym].ty);
                }

                self.scan_stat(ctx, body_tree);
                self.report_unreported(ctx);

                self.thrown = prev_thrown;
                self.caught = prev_caught;
                self.pending_exits = prev_exits;
            }
            _ => self.scan_stat(ctx, tree),
        }
    }

    fn scan_stats(&mut self, ctx: &mut CompilerContext<'_>, stats: &[TreeId]) {
        for &s in stats {
            self.scan_stat(ctx, s);
        }
    }

    fn scan_stat(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::Skip => {}
            TreeKind::ClassDecl { .. } => self.scan_def(ctx, tree),
            TreeKind::VarDecl { init, .. } => {
                if let Some(e) = init {
                    self.scan_expr(ctx, e);
                }
            }
            TreeKind::Block { stats, .. } => self.scan_stats(ctx, &stats),
            TreeKind::DoWhileLoop { body, cond } | TreeKind::WhileLoop { cond, body } => {
                self.scan_expr(ctx, cond);
                self.scan_stat(ctx, body);
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                self.scan_stats(ctx, &init);
                if let Some(c) = cond {
                    self.scan_expr(ctx, c);
                }
                self.scan_stat(ctx, body);
                self.scan_stats(ctx, &step);
            }
            TreeKind::EnhancedForLoop { expr, body, .. } => {
                self.scan_expr(ctx, expr);
                self.scan_stat(ctx, body);
            }
            TreeKind::LabeledStatement { body, .. } => self.scan_stat(ctx, body),
            TreeKind::Switch {
                selector, cases, ..
            } => {
                self.scan_expr(ctx, selector);
                for c in cases {
                    if let TreeKind::Case {
                        labels,
                        guard,
                        stats,
                        ..
                    } = ctx.trees[c].kind.clone()
                    {
                        for lbl in labels {
                            if let TreeKind::ConstantCaseLabel { expr } = ctx.trees[lbl].kind {
                                self.scan_expr(ctx, expr);
                            }
                        }
                        if let Some(g) = guard {
                            self.scan_expr(ctx, g);
                        }
                        self.scan_stats(ctx, &stats);
                    }
                }
            }
            TreeKind::Synchronized { lock, body } => {
                self.scan_expr(ctx, lock);
                self.scan_stat(ctx, body);
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                finally_can_complete_normally,
            } => {
                let prev_thrown = std::mem::take(&mut self.thrown);
                let prev_caught = self.caught.clone();
                let prev_exits = std::mem::take(&mut self.pending_exits);

                // Add all catch clause exception types to `self.caught`.
                let mut catch_types_per_clause: Vec<(TreeId, Option<SymId>, Vec<TypeId>)> =
                    Vec::with_capacity(catchers.len());
                for &c in &catchers {
                    if let TreeKind::Catch { param, .. } = ctx.trees[c].kind {
                        let psym = match ctx.trees[param].kind {
                            TreeKind::VarDecl { sym, .. } => sym,
                            _ => None,
                        };
                        let pty = psym
                            .map(|s| ctx.syms[s].ty)
                            .or(ctx.trees[param].ty)
                            .unwrap_or(ctx.symtab.err_type);
                        let alts = Self::catch_alternatives(ctx, pty);
                        for &alt in &alts {
                            self.caught.push(alt);
                        }
                        catch_types_per_clause.push((c, psym, alts));
                    }
                }

                // Scan resources & implicit close() exceptions.
                for &r in &resources {
                    let r_ty = match ctx.trees[r].kind {
                        TreeKind::VarDecl { init, sym, .. } => {
                            if let Some(e) = init {
                                self.scan_expr(ctx, e);
                            }
                            sym.map(|s| ctx.syms[s].ty).or(ctx.trees[r].ty)
                        }
                        _ => {
                            self.scan_expr(ctx, r);
                            ctx.trees[r].ty
                        }
                    };
                    if let Some(ty) = r_ty {
                        let close_throws = self.close_thrown_types(ctx, ty);
                        let rpos = ctx.trees[r].pos;
                        for exc in close_throws {
                            self.mark_thrown(ctx, rpos, exc);
                        }
                    }
                }

                self.scan_stat(ctx, body);

                let thrown_in_try = std::mem::take(&mut self.thrown);
                let try_exits = std::mem::take(&mut self.pending_exits);

                // Restore outer `caught` for catch blocks.
                self.caught = prev_caught.clone();

                // Validate each catch clause and analyze catch bodies.
                let mut seen_caught: Vec<TypeId> = Vec::new();
                let mut catch_thrown: Vec<TypeId> = Vec::new();
                let mut catch_exits: Vec<ThrownExit> = Vec::new();

                for (c, psym, alts) in catch_types_per_clause {
                    let cpos = ctx.trees[c].pos;
                    let mut precise_types = Vec::new();
                    for &alt in &alts {
                        if seen_caught.iter().any(|&prev| types::is_subtype(ctx, alt, prev)) {
                            let tname = format_type_name(ctx, alt);
                            ctx.log.error(
                                cpos,
                                "compiler.err.except.already.caught",
                                vec![tname.clone()],
                                format!("exception {tname} has already been caught"),
                            );
                        } else if !Self::is_unchecked(ctx, alt)
                            && !types::is_same_type(ctx, alt, ctx.symtab.throwable_type)
                            && !types::is_same_type(ctx, alt, ctx.symtab.exception_type)
                        {
                            let catchable: Vec<TypeId> = thrown_in_try
                                .iter()
                                .copied()
                                .filter(|&t| {
                                    types::is_subtype(ctx, t, alt)
                                        || types::is_subtype(ctx, alt, t)
                                })
                                .collect();
                            if catchable.is_empty() {
                                let tname = format_type_name(ctx, alt);
                                ctx.log.error(
                                    cpos,
                                    "compiler.err.except.never.thrown.in.try",
                                    vec![tname.clone()],
                                    format!(
                                        "exception {tname} is never thrown in body of corresponding try statement"
                                    ),
                                );
                            } else {
                                // `Flow.FlowAnalyzer.checkCaughtType`: warn when every catchable
                                // thrown exception type was already caught by earlier catch clauses.
                                let all_caught = catchable.iter().all(|&t| {
                                    seen_caught.iter().any(|&prev| types::is_subtype(ctx, t, prev))
                                });
                                if all_caught {
                                    let names_str = catchable
                                        .iter()
                                        .map(|&t| format_type_name(ctx, t))
                                        .collect::<Vec<_>>()
                                        .join(",");
                                    let key = if catchable.len() == 1 {
                                        "compiler.warn.unreachable.catch"
                                    } else {
                                        "compiler.warn.unreachable.catch.1"
                                    };
                                    ctx.log.warning(
                                        cpos,
                                        key,
                                        vec![names_str.clone()],
                                        format!(
                                            "unreachable catch clause; thrown type {names_str} has already been caught"
                                        ),
                                    );
                                }
                            }
                        }

                        // Compute precise rethrow types (JLS §11.2.2).
                        for &t in &thrown_in_try {
                            if types::is_subtype(ctx, t, alt)
                                && !seen_caught.iter().any(|&prev| types::is_subtype(ctx, t, prev))
                            {
                                Self::add_thrown(ctx, &mut precise_types, t);
                            }
                        }
                        seen_caught.push(alt);
                    }

                    if let Some(sym) = psym {
                        self.precise_rethrow.insert(sym, precise_types);
                    }

                    if let TreeKind::Catch { body: cbody, .. } = ctx.trees[c].kind {
                        self.thrown.clear();
                        self.pending_exits.clear();
                        self.scan_stat(ctx, cbody);
                        for t in self.thrown.drain(..) {
                            Self::add_thrown(ctx, &mut catch_thrown, t);
                        }
                        catch_exits.extend(self.pending_exits.drain(..));
                    }

                    if let Some(sym) = psym {
                        self.precise_rethrow.remove(&sym);
                    }
                }

                // Combine uncaught exceptions from try + catch.
                let mut combined_thrown = Vec::new();
                for t in thrown_in_try {
                    if !seen_caught.iter().any(|&c| types::is_subtype(ctx, t, c)) {
                        Self::add_thrown(ctx, &mut combined_thrown, t);
                    }
                }
                for t in catch_thrown {
                    Self::add_thrown(ctx, &mut combined_thrown, t);
                }

                // Handle `finally`.
                if let Some(fin) = finalizer {
                    self.thrown.clear();
                    self.pending_exits.clear();
                    self.scan_stat(ctx, fin);
                    let fin_thrown = std::mem::take(&mut self.thrown);
                    let fin_exits = std::mem::take(&mut self.pending_exits);

                    self.thrown = prev_thrown;
                    self.pending_exits = prev_exits;
                    if finally_can_complete_normally {
                        for t in combined_thrown {
                            Self::add_thrown(ctx, &mut self.thrown, t);
                        }
                        self.pending_exits.extend(try_exits);
                        self.pending_exits.extend(catch_exits);
                    }
                    for t in fin_thrown {
                        Self::add_thrown(ctx, &mut self.thrown, t);
                    }
                    self.pending_exits.extend(fin_exits);
                } else {
                    self.thrown = prev_thrown;
                    self.pending_exits = prev_exits;
                    for t in combined_thrown {
                        Self::add_thrown(ctx, &mut self.thrown, t);
                    }
                    self.pending_exits.extend(try_exits);
                    self.pending_exits.extend(catch_exits);
                }
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                self.scan_expr(ctx, cond);
                self.scan_stat(ctx, thenpart);
                if let Some(el) = elsepart {
                    self.scan_stat(ctx, el);
                }
            }
            TreeKind::Exec { expr } => self.scan_expr(ctx, expr),
            TreeKind::Yield { value, .. } => self.scan_expr(ctx, value),
            TreeKind::Return { expr } => {
                if let Some(e) = expr {
                    self.scan_expr(ctx, e);
                }
            }
            TreeKind::Throw { expr } => {
                self.scan_expr(ctx, expr);
                let pos = ctx.trees[tree].pos;
                let inner = tree_info::skip_parens(&ctx.trees, expr);
                // Check for precise rethrow of final or effectively final catch parameter (`Flow.FlowAnalyzer.visitThrow`).
                if let TreeKind::Ident { sym: Some(s), .. } = ctx.trees[inner].kind
                    && (ctx.syms[s].flags & (flags::FINAL | flags::EFFECTIVELY_FINAL)) != 0
                    && let Some(precise) = self.precise_rethrow.get(&s).cloned()
                {
                    for exc in precise {
                        self.mark_thrown(ctx, pos, exc);
                    }
                } else if let Some(ty) = ctx.trees[expr].ty {
                    self.mark_thrown(ctx, pos, ty);
                }
            }
            TreeKind::Assert { cond, detail } => {
                self.scan_expr(ctx, cond);
                if let Some(d) = detail {
                    self.scan_expr(ctx, d);
                }
            }
            _ => self.scan_expr(ctx, tree),
        }
    }

    fn close_thrown_types(&self, ctx: &mut CompilerContext<'_>, resource_ty: TypeId) -> Vec<TypeId> {
        let Some(csym) = ctx.types[resource_ty].tsym else {
            return Vec::new();
        };
        ctx.complete(csym);
        let close_name = ctx.names.close;
        let members = types::members_closure_symbols(ctx, resource_ty, false);
        for msym in members {
            if ctx.syms[msym].kind == Kind::Mth
                && ctx.syms[msym].name == close_name
                && types::param_types(ctx, ctx.syms[msym].ty).is_empty()
            {
                let mty = types::member_type(ctx, resource_ty, msym);
                return types::thrown_types(ctx, mty);
            }
        }
        Vec::new()
    }

    fn scan_expr(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::Apply { meth, args, .. } => {
                self.scan_expr(ctx, meth);
                for a in args {
                    self.scan_expr(ctx, a);
                }
                let pos = ctx.trees[tree].pos;
                if let Some(mty) = ctx.trees[meth].ty {
                    for exc in types::thrown_types(ctx, mty) {
                        self.mark_thrown(ctx, pos, exc);
                    }
                }
            }
            TreeKind::NewClass {
                encl,
                args,
                def,
                constructor,
                constructor_type,
                ..
            } => {
                if let Some(e) = encl {
                    self.scan_expr(ctx, e);
                }
                for a in args {
                    self.scan_expr(ctx, a);
                }
                let pos = ctx.trees[tree].pos;
                let cty = constructor_type.or_else(|| constructor.map(|s| ctx.syms[s].ty));
                if let Some(mty) = cty {
                    for exc in types::thrown_types(ctx, mty) {
                        self.mark_thrown(ctx, pos, exc);
                    }
                }
                if let Some(d) = def {
                    self.scan_def(ctx, d);
                }
            }
            TreeKind::Lambda { body, targets, .. } => {
                let prev_thrown = std::mem::take(&mut self.thrown);
                let prev_caught = std::mem::take(&mut self.caught);
                let prev_exits = std::mem::take(&mut self.pending_exits);

                let target_ty = targets.first().copied().or(ctx.trees[tree].ty);
                if let Some(tty) = target_ty
                    && let Some(desc) = types::find_descriptor_type(ctx, tty)
                {
                    self.caught = types::thrown_types(ctx, desc);
                }

                if matches!(ctx.trees[body].kind, TreeKind::Block { .. }) {
                    self.scan_stat(ctx, body);
                } else {
                    self.scan_expr(ctx, body);
                }
                self.report_unreported(ctx);

                self.thrown = prev_thrown;
                self.caught = prev_caught;
                self.pending_exits = prev_exits;
            }
            TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                self.scan_expr(ctx, selector);
                for c in cases {
                    if let TreeKind::Case {
                        labels,
                        guard,
                        stats,
                        ..
                    } = ctx.trees[c].kind.clone()
                    {
                        for lbl in labels {
                            if let TreeKind::ConstantCaseLabel { expr } = ctx.trees[lbl].kind {
                                self.scan_expr(ctx, expr);
                            }
                        }
                        if let Some(g) = guard {
                            self.scan_expr(ctx, g);
                        }
                        self.scan_stats(ctx, &stats);
                    }
                }
            }
            TreeKind::NewArray { dims, elems, .. } => {
                for d in dims {
                    self.scan_expr(ctx, d);
                }
                if let Some(el) = elems {
                    for e in el {
                        self.scan_expr(ctx, e);
                    }
                }
            }
            TreeKind::Parens { expr }
            | TreeKind::Unary { arg: expr, .. }
            | TreeKind::TypeCast { expr, .. }
            | TreeKind::InstanceOf { expr, .. }
            | TreeKind::Select { selected: expr, .. }
            | TreeKind::MemberReference { expr, .. } => self.scan_expr(ctx, expr),
            TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Binary { lhs, rhs, .. }
            | TreeKind::Indexed {
                indexed: lhs,
                index: rhs,
            } => {
                self.scan_expr(ctx, lhs);
                self.scan_expr(ctx, rhs);
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                self.scan_expr(ctx, cond);
                self.scan_expr(ctx, truepart);
                self.scan_expr(ctx, falsepart);
            }
            TreeKind::LetExpr { defs, expr } => {
                self.scan_stats(ctx, &defs);
                self.scan_expr(ctx, expr);
            }
            _ => {}
        }
    }
}
