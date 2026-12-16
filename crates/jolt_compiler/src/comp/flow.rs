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

use crate::code::{ConstValue, Kind, SymId, SymKind, TypeId, TypeTag, flags, types};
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

/// Returns true if `inner` is `outer` or is directly/indirectly enclosed by `outer`
/// (`ClassSymbol.isEnclosedBy`).
fn is_enclosed_by(ctx: &CompilerContext<'_>, inner: SymId, outer: SymId) -> bool {
    let mut cur = Some(inner);
    for _ in 0..64 {
        let Some(sym) = cur else {
            return false;
        };
        if sym == outer {
            return true;
        }
        cur = ctx.syms[sym].owner;
    }
    false
}

/// Returns true if `tree` (after stripping parentheses) is `this` or `T.this` (`TreeInfo.isThisQualifier`).
fn is_this_qualifier(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let t = tree_info::skip_parens(&ctx.trees, tree);
    match ctx.trees[t].kind {
        TreeKind::Ident { name, .. } => name == ctx.names._this,
        TreeKind::Select { name, .. } => name == ctx.names._this,
        _ => false,
    }
}

/// Returns true if `tree` (after stripping parentheses) is `x` or `this.x` (`TreeInfo.isIdentOrThisDotIdent`).
fn is_ident_or_this_dot_ident(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let t = tree_info::skip_parens(&ctx.trees, tree);
    match ctx.trees[t].kind {
        TreeKind::Ident { .. } => true,
        TreeKind::Select { selected, .. } => is_this_qualifier(ctx, selected),
        _ => false,
    }
}

/// Returns the identifier name of an `Ident` or `Select` tree (`TreeInfo.name`).
fn tree_name(ctx: &CompilerContext<'_>, tree: TreeId) -> Option<crate::util::NameId> {
    match ctx.trees[tree].kind {
        TreeKind::Ident { name, .. } | TreeKind::Select { name, .. } => Some(name),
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
        TreeKind::BindingPattern { .. } | TreeKind::RecordPattern { .. } | TreeKind::AnyPattern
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

    fn exclude_from(&mut self, start: usize) {
        let w = start / 64;
        if w < self.words.len() {
            let rem = start % 64;
            if rem == 0 {
                self.words[w] = 0;
            } else {
                self.words[w] &= (1u64 << rem) - 1;
            }
            for word in &mut self.words[w + 1..] {
                *word = 0;
            }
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

/// Compute pattern bindings introduced when `expr` evaluates to `(true, false)`
/// (`MatchBindingsComputer`).
fn compute_match_bindings(ctx: &CompilerContext<'_>, expr: TreeId) -> (Vec<SymId>, Vec<SymId>) {
    match ctx.trees[expr].kind.clone() {
        TreeKind::Parens { expr: inner } => compute_match_bindings(ctx, inner),
        TreeKind::InstanceOf { pattern, .. } if is_pattern_tree(ctx, pattern) => {
            let mut bindings = Vec::new();
            collect_pattern_bindings(ctx, pattern, &mut bindings);
            (bindings, Vec::new())
        }
        TreeKind::Unary {
            op: UnaryOp::Not,
            arg,
            ..
        } => {
            let (t, f) = compute_match_bindings(ctx, arg);
            (f, t)
        }
        TreeKind::Binary {
            op: BinaryOp::And, ..
        } => {
            let mut parts = Vec::new();
            let mut cur = expr;
            while let TreeKind::Binary {
                op: BinaryOp::And,
                lhs,
                rhs,
                ..
            } = ctx.trees[cur].kind
            {
                parts.push(rhs);
                cur = lhs;
            }
            let (mut lt, _) = compute_match_bindings(ctx, cur);
            for rhs in parts.into_iter().rev() {
                let (rt, _) = compute_match_bindings(ctx, rhs);
                lt.extend(rt);
            }
            (lt, Vec::new())
        }
        TreeKind::Binary {
            op: BinaryOp::Or, ..
        } => {
            let mut parts = Vec::new();
            let mut cur = expr;
            while let TreeKind::Binary {
                op: BinaryOp::Or,
                lhs,
                rhs,
                ..
            } = ctx.trees[cur].kind
            {
                parts.push(rhs);
                cur = lhs;
            }
            let (_, mut lf) = compute_match_bindings(ctx, cur);
            for rhs in parts.into_iter().rev() {
                let (_, rf) = compute_match_bindings(ctx, rhs);
                lf.extend(rf);
            }
            (Vec::new(), lf)
        }
        _ => (Vec::new(), Vec::new()),
    }
}

struct AliveAnalyzer {
    alive: Liveness,
    pending_exits: Vec<AliveExit>,
    /// Stack of enclosing `(labeled_stmt, labeled_body)` for `MATCH_BINDING_TO_OUTER` preservation.
    enclosing_labels: Vec<(TreeId, TreeId)>,
    /// Stack of enclosing `SwitchExpression` scopes; each set records statement targets declared
    /// inside that switch expression so `break`/`continue`/`return` attempting to escape are caught.
    switch_expr_targets: Vec<HashSet<TreeId>>,
    /// Stack of enclosing `Lambda` scopes; each set records statement targets declared inside
    /// that lambda so `break`/`continue` attempting to escape a lambda boundary are caught.
    lambda_targets: Vec<HashSet<TreeId>>,
    /// True while scanning statements in a constructor prologue before `super(...)`/`this(...)` (JEP 513).
    in_ctor_prologue: bool,
}

impl AliveAnalyzer {
    fn new() -> Self {
        Self {
            alive: Liveness::Alive,
            pending_exits: Vec::new(),
            enclosing_labels: Vec::new(),
            switch_expr_targets: Vec::new(),
            lambda_targets: Vec::new(),
            in_ctor_prologue: false,
        }
    }

    fn record_target(&mut self, tree: TreeId) {
        if let Some(top) = self.switch_expr_targets.last_mut() {
            top.insert(tree);
        }
        if let Some(top) = self.lambda_targets.last_mut() {
            top.insert(tree);
        }
    }

    /// Mark `bindings` with `flags::MATCH_BINDING_TO_OUTER` unless a reachable `break` targets
    /// an immediately enclosing labeled statement (`Attr.addBindings2Scope`).
    fn preserve_bindings(
        &self,
        ctx: &mut CompilerContext<'_>,
        mut introducing_stmt: TreeId,
        bindings: &[SymId],
    ) {
        if bindings.is_empty() {
            return;
        }
        for &(labeled, lbody) in self.enclosing_labels.iter().rev() {
            if lbody == introducing_stmt {
                if self
                    .pending_exits
                    .iter()
                    .any(|e| e.kind == JumpKind::Break && e.target == Some(labeled))
                {
                    return;
                }
                introducing_stmt = labeled;
            } else {
                break;
            }
        }
        for &sym in bindings {
            ctx.syms[sym].flags |= flags::MATCH_BINDING_TO_OUTER;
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
                let prev_switch_targets = std::mem::take(&mut self.switch_expr_targets);
                let prev_lambda_targets = std::mem::take(&mut self.lambda_targets);
                let prev_prologue = std::mem::replace(&mut self.in_ctor_prologue, false);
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
                self.switch_expr_targets = prev_switch_targets;
                self.lambda_targets = prev_lambda_targets;
                self.in_ctor_prologue = prev_prologue;
            }
            TreeKind::MethodDecl {
                name, body, sym, ..
            } => {
                let Some(body_tree) = body else { return };
                let prev_alive = self.alive;
                let prev_exits = std::mem::take(&mut self.pending_exits);
                let prev_prologue = std::mem::replace(&mut self.in_ctor_prologue, false);
                self.alive = Liveness::Alive;

                let is_ctor = name == ctx.names.init;
                if is_ctor
                    && let TreeKind::Block { ref stats, .. } = ctx.trees[body_tree].kind
                    && let Some(ctor_call_idx) = stats
                        .iter()
                        .position(|&s| tree_info::is_constructor_call(&ctx.trees, s, &ctx.names))
                    && ctor_call_idx > 0
                {
                    let stats = stats.clone();
                    self.in_ctor_prologue = true;
                    for &s in &stats[..ctor_call_idx] {
                        self.scan_stat(ctx, s);
                    }
                    self.in_ctor_prologue = false;
                    for &s in &stats[ctor_call_idx..] {
                        self.scan_stat(ctx, s);
                    }
                } else {
                    self.scan_stat(ctx, body_tree);
                }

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
                self.in_ctor_prologue = prev_prologue;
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
        match &ctx.trees[tree].kind {
            TreeKind::Skip => {}
            TreeKind::ClassDecl { .. } => self.scan_def(ctx, tree),
            TreeKind::VarDecl { init, .. } => {
                if let Some(e) = *init {
                    self.scan_expr(ctx, e);
                }
            }
            TreeKind::Block { stats, .. } => {
                let stats = stats.clone();
                self.scan_stats(ctx, &stats);
            }
            TreeKind::DoWhileLoop { body, cond } => {
                let (body, cond) = (*body, *cond);
                self.record_target(tree);
                self.scan_stat(ctx, body);
                self.resolve_jumps(tree, JumpKind::Continue);
                self.scan_expr(ctx, cond);
                let (_, when_false) = compute_match_bindings(ctx, cond);
                if !when_false.is_empty()
                    && !self
                        .pending_exits
                        .iter()
                        .any(|e| e.kind == JumpKind::Break && e.target == Some(tree))
                {
                    self.preserve_bindings(ctx, tree, &when_false);
                }
                self.alive = if self.alive == Liveness::Alive && !is_const_bool(ctx, cond, true) {
                    Liveness::Alive
                } else {
                    Liveness::Dead
                };
                self.resolve_jumps(tree, JumpKind::Break);
            }
            TreeKind::WhileLoop { cond, body } => {
                let (cond, body) = (*cond, *body);
                self.record_target(tree);
                self.scan_expr(ctx, cond);
                self.alive = if is_const_bool(ctx, cond, false) {
                    Liveness::Dead
                } else {
                    Liveness::Alive
                };
                self.scan_stat(ctx, body);
                self.resolve_jumps(tree, JumpKind::Continue);
                let (_, when_false) = compute_match_bindings(ctx, cond);
                if !when_false.is_empty()
                    && !self
                        .pending_exits
                        .iter()
                        .any(|e| e.kind == JumpKind::Break && e.target == Some(tree))
                {
                    self.preserve_bindings(ctx, tree, &when_false);
                }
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
                let init = init.clone();
                let cond = *cond;
                let step = step.clone();
                let body = *body;
                self.record_target(tree);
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
                if let Some(c) = cond {
                    let (_, when_false) = compute_match_bindings(ctx, c);
                    if !when_false.is_empty()
                        && !self
                            .pending_exits
                            .iter()
                            .any(|e| e.kind == JumpKind::Break && e.target == Some(tree))
                    {
                        self.preserve_bindings(ctx, tree, &when_false);
                    }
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
                let (expr, body) = (*expr, *body);
                self.record_target(tree);
                self.scan_expr(ctx, expr);
                self.scan_stat(ctx, body);
                self.resolve_jumps(tree, JumpKind::Continue);
                self.alive = Liveness::Alive;
                self.resolve_jumps(tree, JumpKind::Break);
            }
            TreeKind::LabeledStatement { body, .. } => {
                let body = *body;
                self.record_target(tree);
                self.enclosing_labels.push((tree, body));
                self.scan_stat(ctx, body);
                self.enclosing_labels.pop();
                self.resolve_jumps(tree, JumpKind::Break);
            }
            TreeKind::Switch {
                selector,
                cases,
                has_total_pattern,
                ..
            } => {
                let (selector, has_total_pattern) = (*selector, *has_total_pattern);
                let cases = cases.clone();
                self.record_target(tree);
                self.scan_expr(ctx, selector);
                check_switch_rules(ctx, tree, selector, &cases, false);
                let mut has_default = has_total_pattern;
                let mut any_rule_completes = false;
                let mut last_case_kind = CaseKind::Statement;
                let mut last_alive = Liveness::Alive;
                let mut prev_had_stats = false;

                for (ci, &case_tree) in cases.iter().enumerate() {
                    let prev_alive = last_alive;
                    self.alive = Liveness::Alive;
                    let (case_kind, labels, guard, stats) = match &ctx.trees[case_tree].kind {
                        TreeKind::Case {
                            case_kind,
                            labels,
                            guard,
                            stats,
                            ..
                        } => (*case_kind, labels.clone(), *guard, stats.clone()),
                        _ => continue,
                    };
                    let has_following_stats =
                        cases[ci..].iter().any(|&c| match &ctx.trees[c].kind {
                            TreeKind::Case { stats, .. } => !stats.is_empty(),
                            _ => false,
                        });
                    if ci > 0
                        && case_kind == CaseKind::Statement
                        && prev_alive == Liveness::Alive
                        && (prev_had_stats || has_following_stats)
                        && labels.iter().any(|&l| label_has_named_pattern(ctx, l))
                    {
                        ctx.log.error(
                            ctx.trees[case_tree].pos,
                            "compiler.err.flows.through.to.pattern",
                            Vec::new(),
                            "illegal fall-through to a pattern".to_owned(),
                        );
                    }
                    prev_had_stats = !stats.is_empty();
                    last_case_kind = case_kind;
                    for &lbl in &labels {
                        match ctx.trees[lbl].kind {
                            TreeKind::DefaultCaseLabel => {
                                if guard.is_none() {
                                    has_default = true;
                                }
                            }
                            TreeKind::ConstantCaseLabel { expr } => self.scan_expr(ctx, expr),
                            TreeKind::PatternCaseLabel { pat } => check_pattern_validity(ctx, pat),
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
                let (lock, body) = (*lock, *body);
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
                let resources = resources.clone();
                let body = *body;
                let catchers = catchers.clone();
                let finalizer = *finalizer;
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
            TreeKind::If { .. } => {
                let mut frames: Vec<(TreeId, Vec<SymId>, Vec<SymId>, bool)> = Vec::new();
                let mut cur = tree;
                let tail_alive;
                loop {
                    let TreeKind::If {
                        cond,
                        thenpart,
                        elsepart,
                    } = ctx.trees[cur].kind
                    else {
                        unreachable!();
                    };
                    self.scan_expr(ctx, cond);
                    let (when_true, when_false) = compute_match_bindings(ctx, cond);
                    self.scan_stat(ctx, thenpart);
                    let then_alive = self.alive == Liveness::Alive;
                    frames.push((cur, when_true, when_false, then_alive));
                    match elsepart {
                        Some(el) => {
                            self.alive = Liveness::Alive;
                            if matches!(ctx.trees[el].kind, TreeKind::If { .. }) {
                                cur = el;
                            } else {
                                self.scan_stat(ctx, el);
                                tail_alive = self.alive == Liveness::Alive;
                                break;
                            }
                        }
                        None => {
                            tail_alive = true;
                            break;
                        }
                    }
                }
                let mut else_alive = tail_alive;
                for (if_tree, when_true, when_false, then_alive) in frames.into_iter().rev() {
                    if then_alive && !else_alive {
                        self.preserve_bindings(ctx, if_tree, &when_true);
                    } else if else_alive && !then_alive {
                        self.preserve_bindings(ctx, if_tree, &when_false);
                    }
                    else_alive = then_alive || else_alive;
                }
                self.alive = if else_alive {
                    Liveness::Alive
                } else {
                    Liveness::Dead
                };
            }
            TreeKind::Exec { expr } => {
                let expr = *expr;
                self.scan_expr(ctx, expr);
            }
            TreeKind::Break { label, target } => {
                let (label, target) = (*label, *target);
                if let Some(top) = self.lambda_targets.last()
                    && let Some(t) = target
                    && !top.contains(&t)
                {
                    let lname = label.map_or_else(String::new, |n| ctx.names.as_str(n).to_owned());
                    ctx.log.error(
                        ctx.trees[tree].pos,
                        "compiler.err.undef.label",
                        vec![lname.clone()],
                        format!("undefined label: {lname}"),
                    );
                } else if let Some(top) = self.switch_expr_targets.last()
                    && let Some(t) = target
                    && !top.contains(&t)
                {
                    ctx.log.error(
                        ctx.trees[tree].pos,
                        "compiler.err.break.outside.switch.expression",
                        Vec::new(),
                        "break outside of enclosing switch expression".to_owned(),
                    );
                }
                self.record_exit(JumpKind::Break, target);
            }
            TreeKind::Continue { label, target } => {
                let (label, target) = (*label, *target);
                if let Some(top) = self.lambda_targets.last()
                    && let Some(t) = target
                    && !top.contains(&t)
                {
                    let lname = label.map_or_else(String::new, |n| ctx.names.as_str(n).to_owned());
                    ctx.log.error(
                        ctx.trees[tree].pos,
                        "compiler.err.undef.label",
                        vec![lname.clone()],
                        format!("undefined label: {lname}"),
                    );
                } else if let Some(top) = self.switch_expr_targets.last()
                    && let Some(t) = target
                    && !top.contains(&t)
                {
                    ctx.log.error(
                        ctx.trees[tree].pos,
                        "compiler.err.continue.outside.switch.expression",
                        Vec::new(),
                        "continue outside of enclosing switch expression".to_owned(),
                    );
                }
                self.record_exit(JumpKind::Continue, target);
            }
            TreeKind::Yield { value, target } => {
                let (value, target) = (*value, *target);
                self.scan_expr(ctx, value);
                self.record_exit(JumpKind::Yield, target);
            }
            TreeKind::Return { expr } => {
                let expr = *expr;
                if self.in_ctor_prologue {
                    ctx.log.error(
                        ctx.trees[tree].pos,
                        "compiler.err.return.before.superclass.initialized",
                        Vec::new(),
                        "return statement not allowed before superclass constructor has been called"
                            .to_owned(),
                    );
                }
                if !self.switch_expr_targets.is_empty() {
                    ctx.log.error(
                        ctx.trees[tree].pos,
                        "compiler.err.return.outside.switch.expression",
                        Vec::new(),
                        "return outside of enclosing switch expression".to_owned(),
                    );
                }
                if let Some(e) = expr {
                    self.scan_expr(ctx, e);
                }
                self.mark_dead();
            }
            TreeKind::Throw { expr } => {
                let expr = *expr;
                self.scan_expr(ctx, expr);
                self.mark_dead();
            }
            TreeKind::Assert { cond, detail } => {
                let (cond, detail) = (*cond, *detail);
                self.scan_expr(ctx, cond);
                if let Some(d) = detail {
                    self.scan_expr(ctx, d);
                }
            }
            _ => self.scan_expr(ctx, tree),
        }
    }

    fn scan_expr(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match &ctx.trees[tree].kind {
            TreeKind::Lambda { body, targets, .. } => {
                let body = *body;
                let targets = targets.clone();
                let prev_alive = self.alive;
                let prev_exits = std::mem::take(&mut self.pending_exits);
                let prev_switch_targets = std::mem::take(&mut self.switch_expr_targets);
                let prev_prologue = std::mem::replace(&mut self.in_ctor_prologue, false);
                self.lambda_targets.push(HashSet::new());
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

                self.lambda_targets.pop();
                self.alive = prev_alive;
                self.pending_exits = prev_exits;
                self.switch_expr_targets = prev_switch_targets;
                self.in_ctor_prologue = prev_prologue;
            }
            TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                let selector = *selector;
                let cases = cases.clone();
                self.scan_expr(ctx, selector);
                check_switch_rules(ctx, tree, selector, &cases, true);
                let prev_alive = self.alive;
                let prev_exits = std::mem::take(&mut self.pending_exits);
                self.switch_expr_targets.push(HashSet::new());

                let mut last_case_kind = CaseKind::Statement;
                let mut last_case_alive = Liveness::Dead;
                let mut prev_had_stats = false;
                for (ci, &case_tree) in cases.iter().enumerate() {
                    let prev_case_alive = last_case_alive;
                    self.alive = Liveness::Alive;
                    let (case_kind, labels, guard, stats) = match &ctx.trees[case_tree].kind {
                        TreeKind::Case {
                            case_kind,
                            labels,
                            guard,
                            stats,
                            ..
                        } => (*case_kind, labels.clone(), *guard, stats.clone()),
                        _ => continue,
                    };
                    let has_following_stats =
                        cases[ci..].iter().any(|&c| match &ctx.trees[c].kind {
                            TreeKind::Case { stats, .. } => !stats.is_empty(),
                            _ => false,
                        });
                    if ci > 0
                        && case_kind == CaseKind::Statement
                        && prev_case_alive == Liveness::Alive
                        && (prev_had_stats || has_following_stats)
                        && labels.iter().any(|&l| label_has_named_pattern(ctx, l))
                    {
                        ctx.log.error(
                            ctx.trees[case_tree].pos,
                            "compiler.err.flows.through.to.pattern",
                            Vec::new(),
                            "illegal fall-through to a pattern".to_owned(),
                        );
                    }
                    prev_had_stats = !stats.is_empty();
                    last_case_kind = case_kind;
                    for &lbl in &labels {
                        match ctx.trees[lbl].kind {
                            TreeKind::ConstantCaseLabel { expr } => self.scan_expr(ctx, expr),
                            TreeKind::PatternCaseLabel { pat } => check_pattern_validity(ctx, pat),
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

                self.switch_expr_targets.pop();
                let _ = self.resolve_jumps(tree, JumpKind::Yield);
                let remaining = std::mem::take(&mut self.pending_exits);
                self.pending_exits = prev_exits;
                self.pending_exits.extend(remaining);
                self.alive = prev_alive;
            }
            TreeKind::Apply { .. }
            | TreeKind::Select { .. }
            | TreeKind::Binary { .. }
            | TreeKind::Indexed { .. } => {
                let mut stack = vec![tree];
                while let Some(cur) = stack.pop() {
                    match &ctx.trees[cur].kind {
                        TreeKind::Apply { meth, args, .. } => {
                            stack.extend(args.iter().rev().copied());
                            stack.push(*meth);
                        }
                        TreeKind::Select { selected, .. } => stack.push(*selected),
                        TreeKind::Binary { lhs, rhs, .. }
                        | TreeKind::Indexed {
                            indexed: lhs,
                            index: rhs,
                        } => {
                            stack.push(*rhs);
                            stack.push(*lhs);
                        }
                        _ => self.scan_expr(ctx, cur),
                    }
                }
            }
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                let (encl, def) = (*encl, *def);
                let args = args.clone();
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
                let dims = dims.clone();
                let elems = elems.clone();
                for d in dims {
                    self.scan_expr(ctx, d);
                }
                if let Some(el) = elems {
                    for e in el {
                        self.scan_expr(ctx, e);
                    }
                }
            }
            TreeKind::InstanceOf { expr, pattern, .. } => {
                let (expr, pattern) = (*expr, *pattern);
                self.scan_expr(ctx, expr);
                check_pattern_validity(ctx, pattern);
            }
            TreeKind::Parens { expr }
            | TreeKind::Unary { arg: expr, .. }
            | TreeKind::TypeCast { expr, .. }
            | TreeKind::MemberReference { expr, .. } => {
                let expr = *expr;
                self.scan_expr(ctx, expr);
            }
            TreeKind::Assign { lhs, rhs } | TreeKind::AssignOp { lhs, rhs, .. } => {
                let (lhs, rhs) = (*lhs, *rhs);
                self.scan_expr(ctx, lhs);
                self.scan_expr(ctx, rhs);
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let (cond, truepart, falsepart) = (*cond, *truepart, *falsepart);
                self.scan_expr(ctx, cond);
                self.scan_expr(ctx, truepart);
                self.scan_expr(ctx, falsepart);
            }
            TreeKind::LetExpr { defs, expr } => {
                let defs = defs.clone();
                let expr = *expr;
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
    pos: Pos,
    inits: Bits,
    uninits: Bits,
    /// For `Yield` targeting a boolean `SwitchExpression` (`Flow.AssignAnalyzer.visitYield`):
    /// `(inits_when_true, inits_when_false, uninits_when_true, uninits_when_false)`.
    bool_split: Option<(Bits, Bits, Bits, Bits)>,
}

struct AssignAnalyzer {
    /// `false` = standard `AssignAnalyzer` (DA/DU errors), `true` = `CaptureAnalyzer` mode.
    capture_mode: bool,
    vardecls: Vec<(SymId, Pos)>,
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
    current_class_tree: Option<TreeId>,
    is_constructor: bool,
    is_compact_record_ctor: bool,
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
            current_class_tree: None,
            is_constructor: false,
            is_compact_record_ctor: false,
            capture_boundaries: Vec::new(),
            declared_inside_guard: None,
            reported_capture: HashSet::new(),
        }
    }

    fn analyze_tree(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        self.scan_def(ctx, tree);
    }

    fn truncate_vars(&mut self, saved_nextadr: usize) {
        for adr in saved_nextadr..self.nextadr {
            if let Some(&(sym, _)) = self.vardecls.get(adr)
                && self.var_to_adr.get(&sym) == Some(&adr)
            {
                self.var_to_adr.remove(&sym);
            }
        }
        self.nextadr = saved_nextadr;
    }

    /// Return the active DA/DU slot for `sym` if it is trackable in the current class
    /// (`Flow.AssignAnalyzer.trackable` + `isFinalUninitializedField`).
    fn trackable_adr(&self, ctx: &CompilerContext<'_>, sym: SymId) -> Option<usize> {
        let &adr = self.var_to_adr.get(&sym)?;
        if adr >= self.nextadr || self.vardecls.get(adr).is_none_or(|&(s, _)| s != sym) {
            return None;
        }
        if let Some(owner) = ctx.syms[sym].owner
            && ctx.syms[owner].kind == Kind::Typ
            && !self
                .current_class
                .is_some_and(|cur| is_enclosed_by(ctx, cur, owner))
        {
            return None;
        }
        Some(adr)
    }

    fn new_var(&mut self, ctx: &mut CompilerContext<'_>, sym: SymId, pos: Pos) -> usize {
        if let Some(existing) = self.trackable_adr(ctx, sym) {
            return existing;
        }
        let adr = self.nextadr;
        self.nextadr += 1;
        if self.vardecls.len() <= adr {
            self.vardecls.push((sym, pos));
        } else {
            self.vardecls[adr] = (sym, pos);
        }
        self.var_to_adr.insert(sym, adr);
        self.inits.excl(adr);
        self.uninits.incl(adr);
        if !self.capture_mode && is_local_var(ctx, sym) && (ctx.syms[sym].flags & flags::FINAL) == 0
        {
            ctx.syms[sym].flags |= flags::EFFECTIVELY_FINAL;
        }
        if let Some(ref mut declared) = self.declared_inside_guard {
            declared.insert(sym);
        }
        adr
    }

    fn let_init_adr(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, adr: usize) {
        let (sym, _) = self.vardecls[adr];
        let sflags = ctx.syms[sym].flags;
        let is_uninit = self.uninits.is_member(adr);

        if !self.capture_mode {
            if (sflags & flags::EFFECTIVELY_FINAL) != 0 {
                if !is_uninit {
                    ctx.syms[sym].flags &= !flags::EFFECTIVELY_FINAL;
                } else {
                    if !self.inits.is_member(adr) {
                        self.uninits.excl(adr);
                        self.uninits_try.excl(adr);
                    } else {
                        self.uninits.excl(adr);
                    }
                }
            } else if (sflags & flags::FINAL) != 0 {
                let name = format_sym_name(ctx, sym);
                if (sflags & flags::PARAMETER) != 0 {
                    if (sflags & flags::UNION) != 0 {
                        ctx.log.error(
                            pos,
                            "compiler.err.multicatch.parameter.may.not.be.assigned",
                            vec![name.clone()],
                            format!("multi-catch parameter {name} may not be assigned"),
                        );
                    } else {
                        ctx.log.error(
                            pos,
                            "compiler.err.final.parameter.may.not.be.assigned",
                            vec![name.clone()],
                            format!("final parameter {name} may not be assigned"),
                        );
                    }
                } else if !is_uninit {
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
                } else if !self.inits.is_member(adr) {
                    self.uninits.excl(adr);
                    self.uninits_try.excl(adr);
                } else {
                    self.uninits.excl(adr);
                }
            }
        }

        self.inits.incl(adr);
        if (sflags & (flags::EFFECTIVELY_FINAL | flags::FINAL)) == 0 {
            self.uninits.excl(adr);
            self.uninits_try.excl(adr);
        }
    }

    fn let_init(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) {
        if let Some(adr) = self.trackable_adr(ctx, sym)
            && adr >= self.firstadr
        {
            self.let_init_adr(ctx, pos, adr);
        } else if !self.capture_mode && (ctx.syms[sym].flags & flags::FINAL) != 0 {
            let name = format_sym_name(ctx, sym);
            if (ctx.syms[sym].flags & flags::PARAMETER) != 0 {
                if (ctx.syms[sym].flags & flags::UNION) != 0 {
                    ctx.log.error(
                        pos,
                        "compiler.err.multicatch.parameter.may.not.be.assigned",
                        vec![name.clone()],
                        format!("multi-catch parameter {name} may not be assigned"),
                    );
                } else {
                    ctx.log.error(
                        pos,
                        "compiler.err.final.parameter.may.not.be.assigned",
                        vec![name.clone()],
                        format!("final parameter {name} may not be assigned"),
                    );
                }
            } else {
                ctx.log.error(
                    pos,
                    "compiler.err.var.might.already.be.assigned",
                    vec![name.clone()],
                    format!("variable {name} might already have been assigned"),
                );
            }
        } else if !self.capture_mode && is_local_var(ctx, sym) {
            ctx.syms[sym].flags &= !flags::EFFECTIVELY_FINAL;
        }
    }

    /// `Flow.AssignAnalyzer.letInit(JCTree tree)`.
    fn let_init_tree(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        let inner = tree_info::skip_parens(&ctx.trees, tree);
        let pos = ctx.trees[inner].pos;
        match ctx.trees[inner].kind {
            TreeKind::Ident { .. } => {
                if let Some(sym) = tree_info::symbol(&ctx.trees, inner)
                    && ctx.syms[sym].kind == Kind::Var
                {
                    if !self.capture_mode
                        && self.is_compact_record_ctor
                        && (ctx.syms[sym].flags & flags::RECORD) != 0
                        && self.current_class.is_some_and(|c| is_field_of(ctx, sym, c))
                    {
                        let name = format_sym_name(ctx, sym);
                        ctx.log.error(
                            pos,
                            "compiler.err.cant.assign.val.to.var",
                            vec!["final".to_owned(), name.clone()],
                            format!("cannot assign a value to final variable {name}"),
                        );
                        return;
                    }
                    self.let_init(ctx, pos, sym);
                }
            }
            TreeKind::Select { selected, .. } => {
                if let Some(sym) = tree_info::symbol(&ctx.trees, inner)
                    && ctx.syms[sym].kind == Kind::Var
                {
                    if !self.capture_mode {
                        let sflags = ctx.syms[sym].flags;
                        let is_compact_rec_field = self.is_compact_record_ctor
                            && (sflags & flags::RECORD) != 0
                            && self.current_class.is_some_and(|c| is_field_of(ctx, sym, c));
                        if is_compact_rec_field
                            || ((sflags & flags::FINAL) != 0 && !is_this_qualifier(ctx, selected))
                        {
                            let name = format_sym_name(ctx, sym);
                            let mods = if (sflags & flags::STATIC) != 0 {
                                "static final"
                            } else {
                                "final"
                            };
                            ctx.log.error(
                                pos,
                                "compiler.err.cant.assign.val.to.var",
                                vec![mods.to_owned(), name.clone()],
                                format!("cannot assign a value to {mods} variable {name}"),
                            );
                            return;
                        }
                    }
                    self.let_init(ctx, pos, sym);
                }
            }
            _ => {}
        }
    }

    fn check_init(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) {
        let name = format_sym_name(ctx, sym);
        self.check_init_with_key(
            ctx,
            pos,
            sym,
            "compiler.err.var.might.not.have.been.initialized",
            format!("variable {name} might not have been initialized"),
        );
    }

    fn check_init_with_key(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        sym: SymId,
        key: &'static str,
        msg: String,
    ) {
        let Some(adr) = self.trackable_adr(ctx, sym) else {
            return;
        };
        let is_field = ctx.syms[sym]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Typ);
        if !self.capture_mode && (adr >= self.firstadr || !is_field) && !self.inits.is_member(adr) {
            let name = format_sym_name(ctx, sym);
            ctx.log.error(pos, key, vec![name], msg);
            self.inits.incl(adr);
        }
    }

    /// `Flow.CaptureAnalyzer.letInit(JCTree tree)`.
    fn capture_let_init(&mut self, ctx: &mut CompilerContext<'_>, lhs_tree: TreeId) {
        if !self.capture_mode {
            return;
        }
        let inner = tree_info::skip_parens(&ctx.trees, lhs_tree);
        if matches!(
            ctx.trees[inner].kind,
            TreeKind::Ident { .. } | TreeKind::Select { .. }
        ) && let Some(sym) = tree_info::symbol(&ctx.trees, inner)
        {
            let Some(&boundary) = self.capture_boundaries.last() else {
                return;
            };
            match boundary.kind {
                CaptureKind::Lambda | CaptureKind::InnerClass => {
                    if is_local_var(ctx, sym)
                        && let Some(&adr) = self.var_to_adr.get(&sym)
                        && adr < boundary.outer_limit
                    {
                        self.report_capture_error(ctx, ctx.trees[inner].pos, sym, boundary.kind);
                    }
                }
                CaptureKind::Guard => {
                    if let Some(ref declared) = self.declared_inside_guard
                        && !declared.contains(&sym)
                    {
                        let name = format_sym_name(ctx, sym);
                        ctx.log.error(
                            ctx.trees[inner].pos,
                            "compiler.err.cannot.assign.not.declared.guard",
                            vec![name.clone()],
                            format!("variable {name} cannot be assigned inside a guard"),
                        );
                    }
                }
            }
        }
    }

    fn report_capture_error(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        sym: SymId,
        kind: CaptureKind,
    ) {
        if self.reported_capture.insert((pos, sym)) {
            let name = format_sym_name(ctx, sym);
            let (frag, kind_str) = match kind {
                CaptureKind::Lambda => ("(compiler.misc.lambda)", "lambda expression"),
                CaptureKind::InnerClass => ("(compiler.misc.inner.cls)", "inner class"),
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
            if (f & (flags::FINAL | flags::EFFECTIVELY_FINAL)) == 0 {
                self.report_capture_error(ctx, pos, sym, boundary.kind);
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
            self.inits_when_false
                .incl_range(self.firstadr, self.nextadr);
            self.uninits_when_false
                .incl_range(self.firstadr, self.nextadr);
            self.is_cond = true;
        } else if is_const_bool(ctx, tree, false) {
            self.scan_expr(ctx, tree);
            self.merge();
            self.inits_when_false = self.inits.clone();
            self.uninits_when_false = self.uninits.clone();
            self.inits_when_true.incl_range(self.firstadr, self.nextadr);
            self.uninits_when_true
                .incl_range(self.firstadr, self.nextadr);
            self.is_cond = true;
        } else {
            self.scan_expr(ctx, tree);
            self.split(false);
        }
    }

    fn record_exit(&mut self, kind: JumpKind, target: Option<TreeId>, pos: Pos) {
        self.merge();
        self.pending_exits.push(AssignExit {
            kind,
            target,
            pos,
            inits: self.inits.clone(),
            uninits: self.uninits.clone(),
            bool_split: None,
        });
        // After an abrupt completion, all vars are vacuously DA and DU.
        self.inits.incl_range(self.firstadr, self.nextadr);
        self.uninits.incl_range(self.firstadr, self.nextadr);
    }

    fn record_bool_yield_exit(&mut self, target: Option<TreeId>, pos: Pos) {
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
            pos,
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
        self.inits_when_false
            .incl_range(self.firstadr, self.nextadr);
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

    fn scan_instance_initializers(&mut self, ctx: &mut CompilerContext<'_>, class_tree: TreeId) {
        let defs = match ctx.trees[class_tree].kind {
            TreeKind::ClassDecl { ref defs, .. } => defs.clone(),
            _ => return,
        };
        for def in defs {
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
    }

    fn scan_def(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl {
                name, defs, sym, ..
            } => {
                let Some(csym) = sym else { return };
                let prev_class = self.current_class;
                let prev_class_tree = self.current_class_tree;
                let prev_firstadr = self.firstadr;
                let prev_nextadr = self.nextadr;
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
                self.current_class_tree = Some(tree);
                if name != ctx.names.empty {
                    self.firstadr = self.nextadr;
                }

                if self.capture_mode {
                    // `Flow.CaptureAnalyzer.visitClassDef`: scan members once in textual order.
                    for &def in &defs {
                        match ctx.trees[def].kind.clone() {
                            TreeKind::VarDecl {
                                init: Some(init_expr),
                                ..
                            } => {
                                self.scan_expr(ctx, init_expr);
                                self.merge();
                            }
                            TreeKind::Block { .. } => {
                                self.scan_stat(ctx, def);
                            }
                            TreeKind::MethodDecl {
                                params,
                                body: Some(body_tree),
                                sym: msym,
                                ..
                            } => {
                                if msym.is_some_and(|s| (ctx.syms[s].flags & flags::SYNTHETIC) != 0)
                                {
                                    continue;
                                }
                                let saved_nextadr = self.nextadr;
                                for &p in &params {
                                    if let TreeKind::VarDecl {
                                        sym: Some(psym), ..
                                    } = ctx.trees[p].kind
                                    {
                                        self.new_var(ctx, psym, ctx.trees[p].pos);
                                    }
                                }
                                self.scan_stat(ctx, body_tree);
                                self.truncate_vars(saved_nextadr);
                            }
                            TreeKind::ClassDecl { .. } => {
                                self.scan_def(ctx, def);
                            }
                            _ => {}
                        }
                    }
                } else {
                    // 1. Define all static blank final fields (`Flow.AssignAnalyzer.visitClassDef`).
                    for &def in &defs {
                        if let TreeKind::VarDecl {
                            init,
                            sym: Some(vsym),
                            ..
                        } = ctx.trees[def].kind
                            && ctx.syms[vsym].is_static()
                            && (ctx.syms[vsym].flags & flags::FINAL) != 0
                            && init.is_none()
                        {
                            self.new_var(ctx, vsym, ctx.trees[def].pos);
                        }
                    }

                    // 2. Process all static initializers in textual order.
                    for &def in &defs {
                        match ctx.trees[def].kind.clone() {
                            TreeKind::VarDecl {
                                init: Some(init_expr),
                                sym: Some(vsym),
                                ..
                            } if ctx.syms[vsym].is_static() => {
                                self.scan_expr(ctx, init_expr);
                                self.merge();
                                self.pending_exits.clear();
                            }
                            TreeKind::Block { flags: bf, .. } if (bf & flags::STATIC) != 0 => {
                                self.scan_stat(ctx, def);
                                self.pending_exits.clear();
                            }
                            _ => {}
                        }
                    }

                    // 3. Verify all static blank final fields got initialized.
                    for i in self.firstadr..self.nextadr {
                        let (vsym, vpos) = self.vardecls[i];
                        if is_field_of(ctx, vsym, csym) && ctx.syms[vsym].is_static() {
                            self.check_init(ctx, vpos, vsym);
                        }
                    }

                    // 4. Define all instance blank final fields.
                    for &def in &defs {
                        if let TreeKind::VarDecl {
                            init,
                            sym: Some(vsym),
                            ..
                        } = ctx.trees[def].kind
                            && !ctx.syms[vsym].is_static()
                            && (ctx.syms[vsym].flags & flags::FINAL) != 0
                            && init.is_none()
                        {
                            self.new_var(ctx, vsym, ctx.trees[def].pos);
                        }
                    }

                    // 5. Process all constructors and methods.
                    let is_record = ctx.syms[csym].is_record();
                    for &def in &defs {
                        let TreeKind::MethodDecl {
                            name: mname,
                            params,
                            body: Some(body_tree),
                            sym: msym,
                            ..
                        } = ctx.trees[def].kind.clone()
                        else {
                            continue;
                        };
                        if msym.is_some_and(|s| (ctx.syms[s].flags & flags::SYNTHETIC) != 0) {
                            continue;
                        }
                        let is_ctor = mname == ctx.names.init;
                        let mflags = msym.map_or(0, |s| ctx.syms[s].flags);
                        let saved_inits = self.inits.clone();
                        let saved_uninits = self.uninits.clone();
                        let saved_uninits_try = self.uninits_try.clone();
                        let saved_nextadr = self.nextadr;
                        let saved_firstadr = self.firstadr;
                        let saved_is_ctor = self.is_constructor;
                        let saved_is_compact_record_ctor = self.is_compact_record_ctor;
                        self.pending_exits.clear();
                        self.is_constructor = is_ctor;
                        self.is_compact_record_ctor = is_ctor
                            && is_record
                            && (mflags & flags::COMPACT_RECORD_CONSTRUCTOR) != 0;

                        if !is_ctor {
                            self.firstadr = self.nextadr;
                        }

                        for &p in &params {
                            if let TreeKind::VarDecl {
                                sym: Some(psym), ..
                            } = ctx.trees[p].kind
                            {
                                let padr = self.new_var(ctx, psym, ctx.trees[p].pos);
                                self.inits.incl(padr);
                                self.uninits.excl(padr);
                            }
                        }
                        self.uninits_try = self.uninits.clone();

                        self.scan_stat(ctx, body_tree);

                        if is_ctor {
                            let mflags = msym.map_or(0, |s| ctx.syms[s].flags);
                            let is_synthesized = (mflags & flags::GENERATEDCONSTR) != 0;
                            let is_compact_or_gen_record = is_record
                                && ((mflags & flags::COMPACT_RECORD_CONSTRUCTOR) != 0
                                    || (mflags & (flags::GENERATEDCONSTR | flags::RECORD))
                                        == (flags::GENERATEDCONSTR | flags::RECORD));
                            let ctor_end_pos = if ctx.trees[body_tree].end_pos > 0 {
                                ctx.trees[body_tree].end_pos - 1
                            } else {
                                ctx.trees[def].pos
                            };
                            for i in self.firstadr..self.nextadr {
                                let (vsym, vpos) = self.vardecls[i];
                                if is_field_of(ctx, vsym, csym) && !ctx.syms[vsym].is_static() {
                                    if is_synthesized && !is_compact_or_gen_record {
                                        let fname = format_sym_name(ctx, vsym);
                                        self.check_init_with_key(
                                            ctx,
                                            vpos,
                                            vsym,
                                            "compiler.err.var.not.initialized.in.default.constructor",
                                            format!(
                                                "variable {fname} not initialized in the default constructor"
                                            ),
                                        );
                                    } else if !is_compact_or_gen_record {
                                        self.check_init(ctx, ctor_end_pos, vsym);
                                    }
                                }
                            }
                            let ret_exits: Vec<_> = self
                                .pending_exits
                                .drain(..)
                                .filter(|e| e.kind == JumpKind::Return)
                                .collect();
                            for exit in ret_exits {
                                self.inits = exit.inits;
                                for i in self.firstadr..self.nextadr {
                                    let (vsym, _) = self.vardecls[i];
                                    if is_field_of(ctx, vsym, csym) && !ctx.syms[vsym].is_static() {
                                        self.check_init(ctx, exit.pos, vsym);
                                    }
                                }
                            }
                        } else {
                            self.pending_exits.clear();
                        }

                        self.inits = saved_inits;
                        self.uninits = saved_uninits;
                        self.uninits_try = saved_uninits_try;
                        self.truncate_vars(saved_nextadr);
                        self.firstadr = saved_firstadr;
                        self.is_constructor = saved_is_ctor;
                        self.is_compact_record_ctor = saved_is_compact_record_ctor;
                    }

                    // 6. Process all nested classes.
                    for &def in &defs {
                        if matches!(ctx.trees[def].kind, TreeKind::ClassDecl { .. }) {
                            self.scan_def(ctx, def);
                        }
                    }
                }

                if is_local_or_anon {
                    self.capture_boundaries.pop();
                }

                self.current_class = prev_class;
                self.current_class_tree = prev_class_tree;
                self.firstadr = prev_firstadr;
                self.truncate_vars(prev_nextadr);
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
        match &ctx.trees[tree].kind {
            TreeKind::Skip => {}
            TreeKind::ClassDecl { .. } => self.scan_def(ctx, tree),
            TreeKind::VarDecl { init, sym, .. } => {
                let (init, sym) = (*init, *sym);
                if let Some(vsym) = sym {
                    let adr = self.new_var(ctx, vsym, ctx.trees[tree].pos);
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
                let stats = stats.clone();
                let saved_nextadr = self.nextadr;
                self.scan_stats(ctx, &stats);
                self.truncate_vars(saved_nextadr);
            }
            TreeKind::If { .. } => {
                let mut acc_inits: Option<Bits> = None;
                let mut acc_uninits: Option<Bits> = None;
                let mut cur = tree;
                loop {
                    let TreeKind::If {
                        cond,
                        thenpart,
                        elsepart,
                    } = ctx.trees[cur].kind
                    else {
                        unreachable!();
                    };
                    self.scan_cond(ctx, cond);
                    let inits_false = self.inits_when_false.clone();
                    let uninits_false = self.uninits_when_false.clone();
                    self.inits = self.inits_when_true.clone();
                    self.uninits = self.uninits_when_true.clone();
                    self.is_cond = false;
                    self.scan_stat(ctx, thenpart);
                    match (&mut acc_inits, &mut acc_uninits) {
                        (Some(ai), Some(au)) => {
                            ai.and_set(&self.inits);
                            au.and_set(&self.uninits);
                        }
                        _ => {
                            acc_inits = Some(self.inits.clone());
                            acc_uninits = Some(self.uninits.clone());
                        }
                    }
                    self.inits = inits_false;
                    self.uninits = uninits_false;
                    match elsepart {
                        Some(el) if matches!(ctx.trees[el].kind, TreeKind::If { .. }) => {
                            cur = el;
                        }
                        Some(el) => {
                            self.scan_stat(ctx, el);
                            break;
                        }
                        None => break,
                    }
                }
                if let (Some(ai), Some(au)) = (acc_inits, acc_uninits) {
                    self.inits.and_set(&ai);
                    self.uninits.and_set(&au);
                }
            }
            TreeKind::WhileLoop { cond, body } => {
                let (cond, body) = (*cond, *body);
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
                let (body, cond) = (*body, *cond);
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
                let init = init.clone();
                let cond = *cond;
                let step = step.clone();
                let body = *body;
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
                        ie.incl_range(0, self.nextadr);
                        ue.incl_range(0, self.nextadr);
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
                self.truncate_vars(saved_nextadr);
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                let (var, expr, body) = (*var, *expr, *body);
                let saved_nextadr = self.nextadr;
                self.scan_expr(ctx, expr);
                self.merge();
                if let TreeKind::VarDecl {
                    sym: Some(vsym), ..
                } = ctx.trees[var].kind
                {
                    let adr = self.new_var(ctx, vsym, ctx.trees[var].pos);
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
                self.truncate_vars(saved_nextadr);
            }
            TreeKind::LabeledStatement { body, .. } => {
                let body = *body;
                self.scan_stat(ctx, body);
                self.resolve_jumps(tree, JumpKind::Break);
            }
            TreeKind::Switch {
                selector,
                cases,
                has_total_pattern,
                ..
            } => {
                let (selector, has_total_pattern) = (*selector, *has_total_pattern);
                let cases = cases.clone();
                self.scan_switch_common(ctx, tree, selector, &cases, has_total_pattern, false);
            }
            TreeKind::Synchronized { lock, body } => {
                let (lock, body) = (*lock, *body);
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
                let resources = resources.clone();
                let body = *body;
                let catchers = catchers.clone();
                let finalizer = *finalizer;
                let finally_can_complete_normally = *finally_can_complete_normally;
                let saved_nextadr = self.nextadr;
                for r in &resources {
                    match ctx.trees[*r].kind {
                        TreeKind::VarDecl { .. } => self.scan_stat(ctx, *r),
                        _ => {
                            self.scan_expr(ctx, *r);
                            self.merge();
                            if self.capture_mode
                                && let Some(vsym) = tree_info::symbol(&ctx.trees, *r)
                                && ctx.syms[vsym].kind == Kind::Var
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
                        if let TreeKind::VarDecl {
                            sym: Some(psym), ..
                        } = ctx.trees[param].kind
                        {
                            let padr = self.new_var(ctx, psym, ctx.trees[param].pos);
                            self.inits.incl(padr);
                            self.uninits.excl(padr);
                        }
                        self.scan_stat(ctx, cbody);
                        inits_end.and_set(&self.inits);
                        uninits_end.and_set(&self.uninits);
                        uninits_all_try_catch.and_set(&self.uninits_try);
                        self.truncate_vars(catch_nextadr);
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
                self.truncate_vars(saved_nextadr);
            }
            TreeKind::Exec { expr } => {
                let expr = *expr;
                self.scan_expr(ctx, expr);
                self.merge();
            }
            TreeKind::Break { target, .. } => {
                let target = *target;
                self.record_exit(JumpKind::Break, target, ctx.trees[tree].pos);
            }
            TreeKind::Continue { target, .. } => {
                let target = *target;
                self.record_exit(JumpKind::Continue, target, ctx.trees[tree].pos);
            }
            TreeKind::Yield { value, target } => {
                let (value, target) = (*value, *target);
                let is_bool_switch = target
                    .and_then(|t| ctx.trees[t].ty)
                    .is_some_and(|ty| ctx.types[ty].tag == TypeTag::Boolean);
                let pos = ctx.trees[tree].pos;
                if is_bool_switch {
                    self.scan_cond(ctx, value);
                    self.record_bool_yield_exit(target, pos);
                } else {
                    self.scan_expr(ctx, value);
                    self.record_exit(JumpKind::Yield, target, pos);
                }
            }
            TreeKind::Return { expr } => {
                if let Some(e) = *expr {
                    self.scan_expr(ctx, e);
                }
                self.record_exit(JumpKind::Return, None, ctx.trees[tree].pos);
            }
            TreeKind::Throw { expr } => {
                let expr = *expr;
                self.scan_expr(ctx, expr);
                self.record_exit(JumpKind::Throw, None, ctx.trees[tree].pos);
            }
            TreeKind::Assert { cond, detail } => {
                let (cond, detail) = (*cond, *detail);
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
        let mut uninits_switch = self.uninits.clone();

        let mut has_default = has_total_pattern;
        let mut rule_inits_end = Bits::default();
        let mut rule_uninits_end = Bits::default();
        rule_inits_end.incl_range(0, self.nextadr);
        rule_uninits_end.incl_range(0, self.nextadr);
        let mut any_rule = false;

        for &case_tree in cases {
            // Variables declared inside earlier switch cases are definitely unassigned
            // when jumping directly from the switch selector to this case label (`Flow.visitSwitch`).
            uninits_switch.incl_range(saved_nextadr, self.nextadr);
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
                let adr = self.new_var(ctx, bsym, ctx.trees[case_tree].pos);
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
        self.truncate_vars(saved_nextadr);
    }

    fn scan_expr(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match &ctx.trees[tree].kind {
            TreeKind::Ident { sym: Some(s), .. } => {
                let s = *s;
                let pos = ctx.trees[tree].pos;
                self.check_init(ctx, pos, s);
                self.check_capture(ctx, pos, s);
            }
            TreeKind::Select { .. } | TreeKind::Apply { .. } | TreeKind::Indexed { .. } => {
                let mut steps = Vec::new();
                let mut cur = tree;
                let base = loop {
                    match ctx.trees[cur].kind {
                        TreeKind::Select { selected, .. } => {
                            steps.push(cur);
                            cur = selected;
                        }
                        TreeKind::Apply { meth, .. } => {
                            steps.push(cur);
                            cur = meth;
                        }
                        TreeKind::Indexed { indexed, .. } => {
                            steps.push(cur);
                            cur = indexed;
                        }
                        _ => break cur,
                    }
                };
                self.scan_expr(ctx, base);
                self.merge();
                for step in steps.into_iter().rev() {
                    match &ctx.trees[step].kind {
                        TreeKind::Select { selected, sym, .. } => {
                            let (selected, sym) = (*selected, *sym);
                            if is_this_qualifier(ctx, selected)
                                && let Some(s) = sym
                                && ctx.syms[s].kind == Kind::Var
                            {
                                self.check_init(ctx, ctx.trees[step].pos, s);
                            }
                        }
                        TreeKind::Apply { meth, args, .. } => {
                            let meth = *meth;
                            let args = args.clone();
                            for a in args {
                                self.scan_expr(ctx, a);
                                self.merge();
                            }
                            if !self.capture_mode && self.is_constructor {
                                let mname = tree_name(ctx, meth);
                                if mname == Some(ctx.names._super) {
                                    if let Some(ctree) = self.current_class_tree {
                                        self.scan_instance_initializers(ctx, ctree);
                                    }
                                } else if mname == Some(ctx.names._this) {
                                    let apply_pos = ctx.trees[step].pos;
                                    if let Some(csym) = self.current_class {
                                        let fields: Vec<SymId> = (self.firstadr..self.nextadr)
                                            .map(|i| self.vardecls[i].0)
                                            .filter(|&s| {
                                                is_field_of(ctx, s, csym)
                                                    && !ctx.syms[s].is_static()
                                                    && (ctx.syms[s].flags & flags::FINAL) != 0
                                            })
                                            .collect();
                                        for vsym in fields {
                                            self.let_init(ctx, apply_pos, vsym);
                                        }
                                    }
                                }
                            }
                        }
                        TreeKind::Indexed { index, .. } => {
                            let index = *index;
                            self.scan_expr(ctx, index);
                            self.merge();
                        }
                        _ => {}
                    }
                }
            }
            TreeKind::Assign { lhs, rhs } => {
                let (lhs, rhs) = (*lhs, *rhs);
                if self.capture_mode {
                    let lhs_inner = tree_info::skip_parens(&ctx.trees, lhs);
                    if !matches!(ctx.trees[lhs_inner].kind, TreeKind::Ident { .. }) {
                        self.scan_expr(ctx, lhs_inner);
                        self.merge();
                    }
                    self.scan_expr(ctx, rhs);
                    self.merge();
                    self.capture_let_init(ctx, lhs_inner);
                } else {
                    if !is_ident_or_this_dot_ident(ctx, lhs) {
                        self.scan_expr(ctx, lhs);
                        self.merge();
                    }
                    self.scan_expr(ctx, rhs);
                    self.merge();
                    self.let_init_tree(ctx, lhs);
                }
            }
            TreeKind::AssignOp { lhs, rhs, .. } => {
                let (lhs, rhs) = (*lhs, *rhs);
                self.scan_expr(ctx, lhs);
                self.merge();
                self.scan_expr(ctx, rhs);
                self.merge();
                if self.capture_mode {
                    self.capture_let_init(ctx, lhs);
                } else {
                    self.let_init_tree(ctx, lhs);
                }
            }
            TreeKind::Unary { op, arg, .. } => {
                let (op, arg) = (*op, *arg);
                match op {
                    UnaryOp::Not => {
                        self.scan_cond(ctx, arg);
                        std::mem::swap(&mut self.inits_when_true, &mut self.inits_when_false);
                        std::mem::swap(&mut self.uninits_when_true, &mut self.uninits_when_false);
                    }
                    UnaryOp::PreInc | UnaryOp::PostInc | UnaryOp::PreDec | UnaryOp::PostDec => {
                        self.scan_expr(ctx, arg);
                        self.merge();
                        if self.capture_mode {
                            self.capture_let_init(ctx, arg);
                        } else {
                            self.let_init_tree(ctx, arg);
                        }
                    }
                    _ => {
                        self.scan_expr(ctx, arg);
                        self.merge();
                    }
                }
            }
            TreeKind::Binary { op, .. } => match *op {
                BinaryOp::And | BinaryOp::Or => {
                    let mut chain: Vec<(BinaryOp, TreeId)> = Vec::new();
                    let mut cur = tree;
                    while let TreeKind::Binary {
                        op: bop @ (BinaryOp::And | BinaryOp::Or),
                        lhs,
                        rhs,
                        ..
                    } = ctx.trees[cur].kind
                    {
                        chain.push((bop, rhs));
                        cur = lhs;
                    }
                    self.scan_cond(ctx, cur);
                    for (bop, rhs) in chain.into_iter().rev() {
                        match bop {
                            BinaryOp::And => {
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
                                let inits_true = self.inits_when_true.clone();
                                let uninits_true = self.uninits_when_true.clone();
                                self.inits = self.inits_when_false.clone();
                                self.uninits = self.uninits_when_false.clone();
                                self.is_cond = false;
                                self.scan_cond(ctx, rhs);
                                self.inits_when_true.and_set(&inits_true);
                                self.uninits_when_true.and_set(&uninits_true);
                            }
                            _ => unreachable!(),
                        }
                    }
                }
                _ => {
                    let mut rhss = Vec::new();
                    let mut cur = tree;
                    while let TreeKind::Binary {
                        op: bop, lhs, rhs, ..
                    } = ctx.trees[cur].kind
                        && !matches!(bop, BinaryOp::And | BinaryOp::Or)
                    {
                        rhss.push(rhs);
                        cur = lhs;
                    }
                    self.scan_expr(ctx, cur);
                    self.merge();
                    for rhs in rhss.into_iter().rev() {
                        self.scan_expr(ctx, rhs);
                        self.merge();
                    }
                }
            },
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let (cond, truepart, falsepart) = (*cond, *truepart, *falsepart);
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
                let (expr, pattern) = (*expr, *pattern);
                self.scan_expr(ctx, expr);
                self.merge();
                if is_pattern_tree(ctx, pattern) {
                    let mut bindings = Vec::new();
                    collect_pattern_bindings(ctx, pattern, &mut bindings);
                    if !bindings.is_empty() {
                        self.split(false);
                        for bsym in bindings {
                            let adr = self.new_var(ctx, bsym, ctx.trees[pattern].pos);
                            self.inits_when_true.incl(adr);
                            self.uninits_when_true.excl(adr);
                        }
                    }
                }
            }
            TreeKind::Lambda { params, body, .. } => {
                let params = params.clone();
                let body = *body;
                self.merge();
                let saved_inits = self.inits.clone();
                let saved_uninits = self.uninits.clone();
                let saved_uninits_try = self.uninits_try.clone();
                let saved_exits = std::mem::take(&mut self.pending_exits);
                let saved_nextadr = self.nextadr;

                // JLS §16.1.10: no variable is definitely unassigned on entry to a lambda body.
                self.uninits.exclude_from(self.firstadr);

                self.capture_boundaries.push(CaptureBoundary {
                    outer_limit: self.nextadr,
                    kind: CaptureKind::Lambda,
                });

                for p in params {
                    if let TreeKind::VarDecl {
                        sym: Some(psym), ..
                    } = ctx.trees[p].kind
                    {
                        let adr = self.new_var(ctx, psym, ctx.trees[p].pos);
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
                self.truncate_vars(saved_nextadr);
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
                let (selector, has_total_pattern) = (*selector, *has_total_pattern);
                let cases = cases.clone();
                self.scan_switch_common(ctx, tree, selector, &cases, has_total_pattern, true);
            }
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                let (encl, def) = (*encl, *def);
                let args = args.clone();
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
                let dims = dims.clone();
                let elems = elems.clone();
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
            TreeKind::Parens { expr } => {
                let expr = *expr;
                self.scan_expr(ctx, expr);
            }
            TreeKind::TypeCast { expr, .. } | TreeKind::MemberReference { expr, .. } => {
                let expr = *expr;
                self.scan_expr(ctx, expr);
                self.merge();
            }
            TreeKind::LetExpr { defs, expr } => {
                let defs = defs.clone();
                let expr = *expr;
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
    /// When `Some(vsym)`, this exit came from the implicit `close()` of a TWR variable declaration.
    implicit_close_var: Option<SymId>,
}

struct FlowAnalyzer {
    class_def: Option<TreeId>,
    thrown: Vec<TypeId>,
    caught: Vec<TypeId>,
    pending_exits: Vec<ThrownExit>,
    /// Precise rethrow exception types for effectively-final catch parameters (`preciseRethrowTypes`).
    precise_rethrow: HashMap<SymId, Vec<TypeId>>,
}

impl FlowAnalyzer {
    fn new() -> Self {
        Self {
            class_def: None,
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

    fn is_exception_or_throwable(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
        let tsym = ctx.types[ty].tsym;
        tsym.is_some()
            && (tsym == ctx.types[ctx.symtab.throwable_type].tsym
                || tsym == ctx.types[ctx.symtab.exception_type].tsym)
    }

    /// `Check.subset(Type t, List<Type> ts)`
    fn chk_subset(ctx: &mut CompilerContext<'_>, t: TypeId, ts: &[TypeId]) -> bool {
        ts.iter().any(|&u| types::is_subtype(ctx, t, u))
    }

    /// `Check.intersects(Type t, List<Type> ts)`
    fn chk_intersects(ctx: &mut CompilerContext<'_>, t: TypeId, ts: &[TypeId]) -> bool {
        ts.iter()
            .any(|&u| types::is_subtype(ctx, t, u) || types::is_subtype(ctx, u, t))
    }

    /// `Check.excl(Type t, List<Type> ts)`
    fn chk_excl(ctx: &mut CompilerContext<'_>, t: TypeId, ts: &[TypeId]) -> Vec<TypeId> {
        ts.iter()
            .copied()
            .filter(|&u| !types::is_subtype(ctx, u, t))
            .collect()
    }

    /// `Check.incl(Type t, List<Type> ts)` — prepends `t` after excluding subtypes of `t`.
    fn chk_incl(ctx: &mut CompilerContext<'_>, t: TypeId, ts: Vec<TypeId>) -> Vec<TypeId> {
        if Self::chk_subset(ctx, t, &ts) {
            ts
        } else {
            let mut out = Vec::with_capacity(ts.len() + 1);
            out.push(t);
            for u in ts {
                if !types::is_subtype(ctx, u, t) {
                    out.push(u);
                }
            }
            out
        }
    }

    /// `Check.union(List<Type> ts1, List<Type> ts2)`
    fn chk_union(
        ctx: &mut CompilerContext<'_>,
        mut ts1: Vec<TypeId>,
        ts2: &[TypeId],
    ) -> Vec<TypeId> {
        for &t in ts2 {
            ts1 = Self::chk_incl(ctx, t, ts1);
        }
        ts1
    }

    /// `Check.diff(List<Type> ts1, List<Type> ts2)`
    fn chk_diff(
        ctx: &mut CompilerContext<'_>,
        mut ts1: Vec<TypeId>,
        ts2: &[TypeId],
    ) -> Vec<TypeId> {
        for &t in ts2 {
            ts1 = Self::chk_excl(ctx, t, &ts1);
        }
        ts1
    }

    /// `Check.intersect(List<Type> ts1, List<Type> ts2)`
    fn chk_intersect(ctx: &mut CompilerContext<'_>, ts1: &[TypeId], ts2: &[TypeId]) -> Vec<TypeId> {
        let mut ts = Vec::new();
        for &t in ts1 {
            if Self::chk_subset(ctx, t, ts2) {
                ts = Self::chk_incl(ctx, t, ts);
            }
        }
        for &t in ts2 {
            if Self::chk_subset(ctx, t, ts1) {
                ts = Self::chk_incl(ctx, t, ts);
            }
        }
        ts
    }

    fn is_handled(ctx: &mut CompilerContext<'_>, exc: TypeId, handlers: &[TypeId]) -> bool {
        Self::is_unchecked(ctx, exc) || Self::chk_subset(ctx, exc, handlers)
    }

    fn mark_thrown_inner(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        exc: TypeId,
        implicit_close_var: Option<SymId>,
    ) {
        if Self::is_unchecked(ctx, exc) {
            return;
        }
        if !Self::is_handled(ctx, exc, &self.caught) {
            self.pending_exits.push(ThrownExit {
                pos,
                thrown: exc,
                implicit_close_var,
            });
        }
        let thrown = std::mem::take(&mut self.thrown);
        self.thrown = Self::chk_incl(ctx, exc, thrown);
    }

    fn mark_thrown(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, exc: TypeId) {
        self.mark_thrown_inner(ctx, pos, exc, None);
    }

    fn report_unreported(&mut self, ctx: &mut CompilerContext<'_>) {
        let class_def_pos = self.class_def.map(|cd| ctx.trees[cd].pos);
        for exit in self.pending_exits.drain(..) {
            let tname = format_type_name(ctx, exit.thrown);
            if class_def_pos == Some(exit.pos) {
                ctx.log.error(
                    exit.pos,
                    "compiler.err.unreported.exception.default.constructor",
                    vec![tname.clone()],
                    format!("unreported exception {tname} in default constructor"),
                );
            } else if let Some(vsym) = exit.implicit_close_var {
                let vname = format_sym_name(ctx, vsym);
                ctx.log.error(
                    exit.pos,
                    "compiler.err.unreported.exception.implicit.close",
                    vec![tname.clone(), vname.clone()],
                    format!(
                        "unreported exception {tname}; must be caught or declared to be thrown\n  exception thrown from implicit call to close() on resource variable '{vname}'"
                    ),
                );
            } else {
                ctx.log.error(
                    exit.pos,
                    "compiler.err.unreported.exception.need.to.catch.or.throw",
                    vec![tname.clone()],
                    format!(
                        "unreported exception {tname}; must be caught or declared to be thrown"
                    ),
                );
            }
        }
    }

    fn catch_sub_clauses(
        ctx: &CompilerContext<'_>,
        catch_tree: TreeId,
    ) -> (Option<SymId>, Vec<TreeId>) {
        let TreeKind::Catch { param, .. } = ctx.trees[catch_tree].kind else {
            return (None, Vec::new());
        };
        let TreeKind::VarDecl {
            sym,
            vartype: Some(vt),
            ..
        } = ctx.trees[param].kind
        else {
            return (None, Vec::new());
        };
        let sub_clauses = match ctx.trees[vt].kind {
            TreeKind::TypeUnion { ref alternatives } if !alternatives.is_empty() => {
                alternatives.clone()
            }
            _ => vec![vt],
        };
        (sym, sub_clauses)
    }

    fn scan_initializers(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        class_tree: TreeId,
        is_static: bool,
    ) {
        let defs = match ctx.trees[class_tree].kind {
            TreeKind::ClassDecl { ref defs, .. } => defs.clone(),
            _ => return,
        };
        for def in defs {
            match ctx.trees[def].kind.clone() {
                TreeKind::VarDecl {
                    init: Some(init_expr),
                    sym: Some(vsym),
                    ..
                } if ctx.syms[vsym].is_static() == is_static => {
                    self.scan_expr(ctx, init_expr);
                    self.report_unreported(ctx);
                }
                TreeKind::Block { flags: bf, .. } if ((bf & flags::STATIC) != 0) == is_static => {
                    self.scan_stat(ctx, def);
                    self.report_unreported(ctx);
                }
                _ => {}
            }
        }
    }

    fn scan_def(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl {
                name, defs, sym, ..
            } => {
                if sym.is_none() {
                    return;
                }
                let prev_class_def = self.class_def;
                let prev_thrown = std::mem::take(&mut self.thrown);
                let prev_caught = self.caught.clone();
                let prev_exits = std::mem::take(&mut self.pending_exits);

                let is_anonymous = name == ctx.names.empty;
                if !is_anonymous {
                    self.caught.clear();
                }
                self.class_def = Some(tree);
                self.thrown.clear();

                // 1. Process all nested classes (`Flow.FlowAnalyzer.visitClassDef`).
                for &def in &defs {
                    if matches!(ctx.trees[def].kind, TreeKind::ClassDecl { .. }) {
                        self.scan_def(ctx, def);
                    }
                }

                // 2. Process all static initializers.
                self.scan_initializers(ctx, tree, true);

                // 3. Anonymous class constructor: propagate thrown types outward.
                let mut updated_prev_thrown = prev_thrown;
                if is_anonymous {
                    for &def in &defs {
                        if tree_info::is_constructor(&ctx.trees, def, &ctx.names) {
                            self.scan_def(ctx, def);
                            self.pending_exits.clear();
                        }
                    }
                    updated_prev_thrown = Self::chk_union(ctx, updated_prev_thrown, &self.thrown);
                }

                // 4. Process all methods (including non-anonymous constructors).
                for &def in &defs {
                    if is_anonymous && tree_info::is_constructor(&ctx.trees, def, &ctx.names) {
                        continue;
                    }
                    if matches!(ctx.trees[def].kind, TreeKind::MethodDecl { .. }) {
                        self.scan_def(ctx, def);
                        self.report_unreported(ctx);
                    }
                }

                self.thrown = updated_prev_thrown;
                self.caught = prev_caught;
                self.pending_exits = prev_exits;
                self.class_def = prev_class_def;
            }
            TreeKind::MethodDecl {
                name, body, sym, ..
            } => {
                let Some(body_tree) = body else { return };
                let prev_caught = self.caught.clone();
                let mthrown = sym
                    .map(|msym| types::thrown_types(ctx, ctx.syms[msym].ty))
                    .unwrap_or_default();

                let is_super_ctor = name == ctx.names.init
                    && matches!(&ctx.trees[body_tree].kind, TreeKind::Block { stats, .. } if stats.iter().any(|&s| tree_info::is_super_call(&ctx.trees, s, &ctx.names)));
                if is_super_ctor {
                    let cur = std::mem::take(&mut self.caught);
                    self.caught = Self::chk_union(ctx, cur, &mthrown);
                } else {
                    self.caught = mthrown;
                }

                self.scan_stat(ctx, body_tree);

                self.caught = prev_caught;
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
        match &ctx.trees[tree].kind {
            TreeKind::Skip => {}
            TreeKind::ClassDecl { .. } => self.scan_def(ctx, tree),
            TreeKind::VarDecl { init, .. } => {
                if let Some(e) = *init {
                    self.scan_expr(ctx, e);
                }
            }
            TreeKind::Block { stats, .. } => {
                let stats = stats.clone();
                self.scan_stats(ctx, &stats);
            }
            TreeKind::DoWhileLoop { body, cond } | TreeKind::WhileLoop { cond, body } => {
                let (cond, body) = (*cond, *body);
                self.scan_expr(ctx, cond);
                self.scan_stat(ctx, body);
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
                self.scan_stats(ctx, &init);
                if let Some(c) = cond {
                    self.scan_expr(ctx, c);
                }
                self.scan_stat(ctx, body);
                self.scan_stats(ctx, &step);
            }
            TreeKind::EnhancedForLoop { expr, body, .. } => {
                let (expr, body) = (*expr, *body);
                self.scan_expr(ctx, expr);
                self.scan_stat(ctx, body);
            }
            TreeKind::LabeledStatement { body, .. } => {
                let body = *body;
                self.scan_stat(ctx, body);
            }
            TreeKind::Switch {
                selector, cases, ..
            } => {
                let selector = *selector;
                let cases = cases.clone();
                self.scan_expr(ctx, selector);
                for c in cases {
                    if let TreeKind::Case {
                        labels,
                        guard,
                        stats,
                        ..
                    } = &ctx.trees[c].kind
                    {
                        let labels = labels.clone();
                        let guard = *guard;
                        let stats = stats.clone();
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
                let (lock, body) = (*lock, *body);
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
                let resources = resources.clone();
                let body = *body;
                let catchers = catchers.clone();
                let finalizer = *finalizer;
                let finally_can_complete_normally = *finally_can_complete_normally;
                let prev_caught = self.caught.clone();
                let prev_thrown = std::mem::take(&mut self.thrown);

                // Add all catch clause exception types to `self.caught`.
                let mut catch_clauses: Vec<(TreeId, Option<SymId>, Vec<TreeId>)> =
                    Vec::with_capacity(catchers.len());
                for &c in &catchers {
                    let (psym, sub_clauses) = Self::catch_sub_clauses(ctx, c);
                    for &ct in &sub_clauses {
                        if let Some(exc) = ctx.trees[ct].ty {
                            let cur = std::mem::take(&mut self.caught);
                            self.caught = Self::chk_incl(ctx, exc, cur);
                        }
                    }
                    catch_clauses.push((c, psym, sub_clauses));
                }

                let prev_exits = std::mem::take(&mut self.pending_exits);

                // Pass 1: scan all resource initializers/expressions (`Flow.FlowAnalyzer.visitTry`).
                for &r in &resources {
                    match ctx.trees[r].kind {
                        TreeKind::VarDecl { init, .. } => {
                            if let Some(e) = init {
                                self.scan_expr(ctx, e);
                            }
                        }
                        _ => {
                            self.scan_expr(ctx, r);
                        }
                    }
                }

                // Pass 2: mark implicit close() exceptions for all resources.
                for &r in &resources {
                    let (r_ty, close_var) = match ctx.trees[r].kind {
                        TreeKind::VarDecl { sym, .. } => {
                            (sym.map(|s| ctx.syms[s].ty).or(ctx.trees[r].ty), sym)
                        }
                        _ => (ctx.trees[r].ty, None),
                    };
                    if let Some(ty) = r_ty {
                        let close_throws = self.close_thrown_types(ctx, ty);
                        let rpos = ctx.trees[r].pos;
                        for exc in close_throws {
                            self.mark_thrown_inner(ctx, rpos, exc, close_var);
                        }
                    }
                }

                self.scan_stat(ctx, body);

                let try_thrown = std::mem::take(&mut self.thrown);
                let unchecked = [ctx.symtab.runtime_exception_type, ctx.symtab.error_type];
                let thrown_in_try = Self::chk_union(ctx, try_thrown, &unchecked);
                self.thrown = prev_thrown.clone();
                self.caught = prev_caught;

                // Validate each catch clause and analyze catch bodies.
                let mut caught_in_try: Vec<TypeId> = Vec::new();
                for (c, psym, sub_clauses) in catch_clauses {
                    let cpos = ctx.trees[c].pos;
                    let mut ctypes: Vec<TypeId> = Vec::new();
                    let rethrown_types = Self::chk_diff(ctx, thrown_in_try.clone(), &caught_in_try);
                    let is_multi = sub_clauses.len() > 1;
                    for &ct in &sub_clauses {
                        let Some(exc) = ctx.trees[ct].ty else {
                            continue;
                        };
                        if matches!(ctx.types[exc].tag, TypeTag::None | TypeTag::Error) {
                            continue;
                        }
                        ctypes.push(exc);
                        if types::is_same_type(ctx, exc, ctx.symtab.object_type) {
                            continue;
                        }
                        let pos = if is_multi { ctx.trees[ct].pos } else { cpos };
                        self.check_caught_type(ctx, pos, exc, &thrown_in_try, &caught_in_try);
                        caught_in_try = Self::chk_incl(ctx, exc, caught_in_try);
                    }

                    if let Some(sym) = psym {
                        let precise = Self::chk_intersect(ctx, &ctypes, &rethrown_types);
                        self.precise_rethrow.insert(sym, precise);
                    }

                    if let TreeKind::Catch { body: cbody, .. } = ctx.trees[c].kind {
                        self.scan_stat(ctx, cbody);
                    }

                    if let Some(sym) = psym {
                        self.precise_rethrow.remove(&sym);
                    }
                }

                // Handle `finally` (`Flow.FlowAnalyzer.visitTry`).
                if let Some(fin) = finalizer {
                    let saved_thrown = std::mem::take(&mut self.thrown);
                    let exits = std::mem::replace(&mut self.pending_exits, prev_exits);
                    self.scan_stat(ctx, fin);
                    if !finally_can_complete_normally {
                        let cur = std::mem::take(&mut self.thrown);
                        self.thrown = Self::chk_union(ctx, cur, &prev_thrown);
                    } else {
                        let uncaught = Self::chk_diff(ctx, thrown_in_try, &caught_in_try);
                        let cur = std::mem::take(&mut self.thrown);
                        let cur = Self::chk_union(ctx, cur, &uncaught);
                        self.thrown = Self::chk_union(ctx, cur, &saved_thrown);
                        self.pending_exits.extend(exits);
                    }
                } else {
                    let uncaught = Self::chk_diff(ctx, thrown_in_try, &caught_in_try);
                    let cur = std::mem::take(&mut self.thrown);
                    self.thrown = Self::chk_union(ctx, cur, &uncaught);
                    let exits = std::mem::replace(&mut self.pending_exits, prev_exits);
                    self.pending_exits.extend(exits);
                }
            }
            TreeKind::If { .. } => {
                let mut cur = tree;
                while let TreeKind::If {
                    cond,
                    thenpart,
                    elsepart,
                } = ctx.trees[cur].kind
                {
                    self.scan_expr(ctx, cond);
                    self.scan_stat(ctx, thenpart);
                    match elsepart {
                        Some(el) if matches!(ctx.trees[el].kind, TreeKind::If { .. }) => {
                            cur = el;
                        }
                        Some(el) => {
                            self.scan_stat(ctx, el);
                            break;
                        }
                        None => break,
                    }
                }
            }
            TreeKind::Exec { expr } => {
                let expr = *expr;
                self.scan_expr(ctx, expr);
            }
            TreeKind::Yield { value, .. } => {
                let value = *value;
                self.scan_expr(ctx, value);
            }
            TreeKind::Return { expr } => {
                if let Some(e) = *expr {
                    self.scan_expr(ctx, e);
                }
            }
            TreeKind::Throw { expr } => {
                let expr = *expr;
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
                let (cond, detail) = (*cond, *detail);
                self.scan_expr(ctx, cond);
                if let Some(d) = detail {
                    self.scan_expr(ctx, d);
                }
            }
            _ => self.scan_expr(ctx, tree),
        }
    }

    fn check_caught_type(
        &self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        exc: TypeId,
        thrown_in_try: &[TypeId],
        caught_in_try: &[TypeId],
    ) {
        if Self::chk_subset(ctx, exc, caught_in_try) {
            let tname = format_type_name(ctx, exc);
            ctx.log.error(
                pos,
                "compiler.err.except.already.caught",
                vec![tname.clone()],
                format!("exception {tname} has already been caught"),
            );
        } else if !Self::is_unchecked(ctx, exc)
            && !Self::is_exception_or_throwable(ctx, exc)
            && !Self::chk_intersects(ctx, exc, thrown_in_try)
        {
            let tname = format_type_name(ctx, exc);
            ctx.log.error(
                pos,
                "compiler.err.except.never.thrown.in.try",
                vec![tname.clone()],
                format!("exception {tname} is never thrown in body of corresponding try statement"),
            );
        } else {
            let catchable = Self::chk_intersect(ctx, &[exc], thrown_in_try);
            if Self::chk_diff(ctx, catchable.clone(), caught_in_try).is_empty()
                && !Self::is_exception_or_throwable(ctx, exc)
            {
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
                    pos,
                    key,
                    vec![names_str.clone()],
                    format!(
                        "unreachable catch clause; thrown type {names_str} has already been caught"
                    ),
                );
            }
        }
    }

    fn close_thrown_types(
        &self,
        ctx: &mut CompilerContext<'_>,
        resource_ty: TypeId,
    ) -> Vec<TypeId> {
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
        match &ctx.trees[tree].kind {
            TreeKind::Apply { .. }
            | TreeKind::Select { .. }
            | TreeKind::Binary { .. }
            | TreeKind::Indexed { .. } => {
                let mut steps = Vec::new();
                let mut cur = tree;
                let base = loop {
                    match ctx.trees[cur].kind {
                        TreeKind::Apply { meth, .. } => {
                            steps.push(cur);
                            cur = meth;
                        }
                        TreeKind::Select { selected, .. } => {
                            steps.push(cur);
                            cur = selected;
                        }
                        TreeKind::Binary { lhs, .. } => {
                            steps.push(cur);
                            cur = lhs;
                        }
                        TreeKind::Indexed { indexed, .. } => {
                            steps.push(cur);
                            cur = indexed;
                        }
                        _ => break cur,
                    }
                };
                self.scan_expr(ctx, base);
                for step in steps.into_iter().rev() {
                    match &ctx.trees[step].kind {
                        TreeKind::Apply { meth, args, .. } => {
                            let meth = *meth;
                            let args = args.clone();
                            for a in args {
                                self.scan_expr(ctx, a);
                            }
                            let pos = ctx.trees[step].pos;
                            if let Some(mty) = ctx.trees[meth].ty {
                                let thrown = self.effective_call_thrown(ctx, meth, mty);
                                for exc in thrown {
                                    self.mark_thrown(ctx, pos, exc);
                                }
                            }
                            if tree_name(ctx, meth) == Some(ctx.names._super)
                                && let Some(ctree) = self.class_def
                            {
                                self.scan_initializers(ctx, ctree, false);
                            }
                        }
                        TreeKind::Binary { rhs, .. } => {
                            let rhs = *rhs;
                            self.scan_expr(ctx, rhs);
                        }
                        TreeKind::Indexed { index, .. } => {
                            let index = *index;
                            self.scan_expr(ctx, index);
                        }
                        _ => {}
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
                let (encl, def, constructor, constructor_type) =
                    (*encl, *def, *constructor, *constructor_type);
                let args = args.clone();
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
                    let prev_caught = self.caught.clone();
                    if let Some(csym) = constructor {
                        for exc in types::thrown_types(ctx, ctx.syms[csym].ty) {
                            let cur = std::mem::take(&mut self.caught);
                            self.caught = Self::chk_incl(ctx, exc, cur);
                        }
                    }
                    self.scan_def(ctx, d);
                    self.caught = prev_caught;
                }
            }
            TreeKind::Lambda { body, targets, .. } => {
                let body = *body;
                let targets = targets.clone();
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
                let selector = *selector;
                let cases = cases.clone();
                self.scan_expr(ctx, selector);
                for c in cases {
                    if let TreeKind::Case {
                        labels,
                        guard,
                        stats,
                        ..
                    } = &ctx.trees[c].kind
                    {
                        let labels = labels.clone();
                        let guard = *guard;
                        let stats = stats.clone();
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
                let dims = dims.clone();
                let elems = elems.clone();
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
            | TreeKind::MemberReference { expr, .. } => {
                let expr = *expr;
                self.scan_expr(ctx, expr);
            }
            TreeKind::Assign { lhs, rhs } | TreeKind::AssignOp { lhs, rhs, .. } => {
                let (lhs, rhs) = (*lhs, *rhs);
                self.scan_expr(ctx, lhs);
                self.scan_expr(ctx, rhs);
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let (cond, truepart, falsepart) = (*cond, *truepart, *falsepart);
                self.scan_expr(ctx, cond);
                self.scan_expr(ctx, truepart);
                self.scan_expr(ctx, falsepart);
            }
            TreeKind::LetExpr { defs, expr } => {
                let defs = defs.clone();
                let expr = *expr;
                self.scan_stats(ctx, &defs);
                self.scan_expr(ctx, expr);
            }
            _ => {}
        }
    }

    fn effective_call_thrown(
        &self,
        ctx: &mut CompilerContext<'_>,
        meth: TreeId,
        mty: TypeId,
    ) -> Vec<TypeId> {
        let base_thrown = types::thrown_types(ctx, mty);
        if base_thrown.is_empty() {
            return base_thrown;
        }
        let Some(msym) = tree_info::symbol(&ctx.trees, meth) else {
            return base_thrown;
        };
        if ctx.syms[msym].kind != Kind::Mth
            || (ctx.syms[msym].flags & (flags::ABSTRACT | flags::STATIC)) != flags::ABSTRACT
        {
            return base_thrown;
        }
        let site_ty = match ctx.trees[meth].kind {
            TreeKind::Select { selected, .. } => ctx.trees[selected].ty,
            TreeKind::Ident { .. } => self.class_def.and_then(|c| match ctx.trees[c].kind {
                TreeKind::ClassDecl { sym: Some(cs), .. } => Some(ctx.syms[cs].ty),
                _ => None,
            }),
            _ => None,
        };
        let Some(site_ty) = site_ty else {
            return base_thrown;
        };
        let erased_site = types::erasure(ctx, site_ty);
        if ctx.types[erased_site].tag != TypeTag::Class {
            return base_thrown;
        }
        let mname = ctx.syms[msym].name;
        let closure = types::closure(ctx, site_ty);
        let mut all_thrown: Vec<Vec<TypeId>> = Vec::new();
        for sup_ty in closure {
            let Some(ssym) = ctx.types[sup_ty].tsym else {
                continue;
            };
            ctx.complete(ssym);
            let members = match &ctx.syms[ssym].detail {
                SymKind::Class(c) => c.members_field,
                _ => None,
            };
            let Some(sc) = members else { continue };
            for other in ctx.scopes.get_symbols_by_name(sc, mname) {
                if ctx.syms[other].kind != Kind::Mth
                    || (ctx.syms[other].flags & (flags::STATIC | flags::PRIVATE)) != 0
                {
                    continue;
                }
                let oty = types::member_type(ctx, site_ty, other);
                if !types::override_equivalent(ctx, mty, oty) {
                    continue;
                }
                if (ctx.syms[other].flags & flags::ABSTRACT) == 0 {
                    // Concrete method overrides abstract ones.
                    return base_thrown;
                }
                all_thrown.push(types::thrown_types(ctx, oty));
            }
        }
        if all_thrown.len() <= 1 {
            return base_thrown;
        }
        // JLS §15.12.2.5 / §8.4.8.4: intersection of checked exceptions across all
        // maximally specific inherited abstract methods.
        let mut result = Vec::new();
        for tl in &all_thrown {
            for &exc in tl {
                let allowed_by_all = all_thrown
                    .iter()
                    .all(|other_tl| other_tl.iter().any(|&oe| types::is_subtype(ctx, exc, oe)));
                if allowed_by_all && !result.iter().any(|&r| types::is_same_type(ctx, r, exc)) {
                    result.push(exc);
                }
            }
        }
        result
    }
}

// ============================================================================
// Switch & Pattern Validation (`Attr.handleSwitch` / `Flow.AliveAnalyzer`)
// ============================================================================

fn check_pattern_validity(ctx: &mut CompilerContext<'_>, tree: TreeId) {
    match ctx.trees[tree].kind.clone() {
        TreeKind::RecordPattern {
            deconstructor,
            nested,
            ..
        } => {
            let dty = ctx.trees[deconstructor].ty.or(ctx.trees[tree].ty);
            if let Some(ty) = dty
                && !types::is_erroneous(ctx, ty)
            {
                let erased = types::erasure(ctx, ty);
                let is_record = ctx.types[erased].tag == TypeTag::Class
                    && ctx.types[erased]
                        .tsym
                        .is_some_and(|s| ctx.syms[s].is_record());
                if !is_record {
                    let tname = format_type_name(ctx, ty);
                    ctx.log.error(
                        ctx.trees[deconstructor].pos,
                        "compiler.err.deconstruction.pattern.only.records",
                        vec![tname.clone()],
                        format!("{tname} cannot be deconstructed as it is not a record"),
                    );
                }
            }
            for sub in nested {
                check_pattern_validity(ctx, sub);
            }
        }
        TreeKind::BindingPattern { .. } | TreeKind::AnyPattern => {}
        _ => {}
    }
}

fn pattern_has_named_binding(ctx: &CompilerContext<'_>, pat: TreeId) -> bool {
    match &ctx.trees[pat].kind {
        TreeKind::BindingPattern { var } => match ctx.trees[*var].kind {
            TreeKind::VarDecl { name, .. } => name != ctx.names.empty,
            _ => false,
        },
        TreeKind::RecordPattern { nested, .. } => {
            nested.iter().any(|&p| pattern_has_named_binding(ctx, p))
        }
        _ => false,
    }
}

fn label_has_named_pattern(ctx: &CompilerContext<'_>, lbl: TreeId) -> bool {
    match ctx.trees[lbl].kind {
        TreeKind::PatternCaseLabel { pat } => pattern_has_named_binding(ctx, pat),
        _ => false,
    }
}

fn is_null_label_expr(ctx: &CompilerContext<'_>, expr: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, expr);
    matches!(
        ctx.trees[inner].kind,
        TreeKind::Literal {
            typetag: TypeTag::Bot,
            ..
        }
    )
}

#[derive(Clone)]
enum PatNode {
    Type(TypeId),
    Record(SymId, TypeId, Vec<PatNode>),
}

fn pattern_to_node(ctx: &mut CompilerContext<'_>, pat: TreeId, fallback_ty: TypeId) -> PatNode {
    match ctx.trees[pat].kind.clone() {
        TreeKind::AnyPattern => PatNode::Type(fallback_ty),
        TreeKind::BindingPattern { var } => {
            let ty = ctx.trees[var]
                .ty
                .or(ctx.trees[pat].ty)
                .unwrap_or(fallback_ty);
            PatNode::Type(ty)
        }
        TreeKind::RecordPattern {
            deconstructor,
            nested,
            ..
        } => {
            let rty = ctx.trees[pat]
                .ty
                .or(ctx.trees[deconstructor].ty)
                .unwrap_or(fallback_ty);
            let erased = types::erasure(ctx, rty);
            let Some(rsym) = ctx.types[erased].tsym else {
                return PatNode::Type(rty);
            };
            let comp_syms: Vec<SymId> = match &ctx.syms[rsym].detail {
                SymKind::Class(c) => c.record_components.clone(),
                _ => Vec::new(),
            };
            let subs = nested
                .into_iter()
                .enumerate()
                .map(|(i, sub)| {
                    let cty = comp_syms
                        .get(i)
                        .map(|&cs| ctx.syms[cs].ty)
                        .unwrap_or(ctx.symtab.object_type);
                    pattern_to_node(ctx, sub, cty)
                })
                .collect();
            PatNode::Record(rsym, rty, subs)
        }
        _ => PatNode::Type(ctx.trees[pat].ty.unwrap_or(fallback_ty)),
    }
}

fn type_covers(ctx: &mut CompilerContext<'_>, sub_ty: TypeId, pat_ty: TypeId) -> bool {
    if types::is_erroneous(ctx, sub_ty) || types::is_erroneous(ctx, pat_ty) {
        return false;
    }
    if types::is_primitive(ctx, sub_ty) && types::is_primitive(ctx, pat_ty) {
        return types::is_same_type(ctx, sub_ty, pat_ty);
    }
    if types::is_primitive(ctx, sub_ty) && !types::is_primitive(ctx, pat_ty) {
        let boxed_sym = types::boxed_class(ctx, sub_ty);
        let eb = types::erasure(ctx, ctx.syms[boxed_sym].ty);
        let ep = types::erasure(ctx, pat_ty);
        return types::is_subtype(ctx, eb, ep);
    }
    if !types::is_primitive(ctx, sub_ty) && types::is_primitive(ctx, pat_ty) {
        return false;
    }
    let es = types::erasure(ctx, sub_ty);
    let ep = types::erasure(ctx, pat_ty);
    types::is_subtype(ctx, es, ep)
}

fn pat_dominates(ctx: &mut CompilerContext<'_>, p1: &PatNode, p2: &PatNode) -> bool {
    match (p1, p2) {
        (PatNode::Type(t1), PatNode::Type(t2)) => type_covers(ctx, *t2, *t1),
        (PatNode::Type(t1), PatNode::Record(_, r2, _)) => type_covers(ctx, *r2, *t1),
        (PatNode::Record(s1, r1, sub1), PatNode::Record(s2, r2, sub2)) => {
            *s1 == *s2
                && type_covers(ctx, *r2, *r1)
                && sub1.len() == sub2.len()
                && sub1
                    .iter()
                    .zip(sub2.iter())
                    .all(|(a, b)| pat_dominates(ctx, a, b))
        }
        (PatNode::Record(..), PatNode::Type(_)) => false,
    }
}

fn pat_dominates_const_type(ctx: &mut CompilerContext<'_>, p: &PatNode, const_ty: TypeId) -> bool {
    match p {
        PatNode::Type(t1) => type_covers(ctx, const_ty, *t1),
        PatNode::Record(..) => false,
    }
}

#[derive(PartialEq, Eq, Hash)]
enum ConstKey {
    Null,
    Int(i32),
    Long(i64),
    Float(u32),
    Double(u64),
    Str(String),
    Utf16(Vec<u16>),
    Enum(SymId),
}

fn const_key_for_expr(ctx: &CompilerContext<'_>, expr: TreeId) -> Option<ConstKey> {
    let inner = tree_info::skip_parens(&ctx.trees, expr);
    if is_null_label_expr(ctx, inner) {
        return Some(ConstKey::Null);
    }
    if let Some(sym) = tree_info::symbol(&ctx.trees, inner)
        && ctx.syms[sym].kind == Kind::Var
        && ctx.syms[sym].is_enum()
    {
        return Some(ConstKey::Enum(sym));
    }
    let cv = ctx.trees[inner]
        .ty
        .and_then(|t| ctx.types[t].metadata.const_value.clone())
        .or_else(|| match &ctx.trees[inner].kind {
            TreeKind::Literal { value, .. } => value.clone(),
            _ => None,
        })?;
    Some(match cv {
        ConstValue::Int(v) => ConstKey::Int(v),
        ConstValue::Long(v) => ConstKey::Long(v),
        ConstValue::Float(v) => ConstKey::Float(crate::jvm::pool_writer::float_to_java_bits(v)),
        ConstValue::Double(v) => ConstKey::Double(crate::jvm::pool_writer::double_to_java_bits(v)),
        ConstValue::String(s) => ConstKey::Str(s),
        ConstValue::Utf16(u) => ConstKey::Utf16(u),
    })
}

fn check_switch_rules(
    ctx: &mut CompilerContext<'_>,
    switch_tree: TreeId,
    selector: TreeId,
    cases: &[TreeId],
    is_expr: bool,
) {
    let sel_ty = match ctx.trees[selector].ty {
        Some(t) if !types::is_erroneous(ctx, t) => t,
        _ => return,
    };
    let erased_sel = types::erasure(ctx, sel_ty);
    let sel_is_classic_prim_or_str =
        matches!(
            ctx.types[erased_sel].tag,
            TypeTag::Byte | TypeTag::Short | TypeTag::Char | TypeTag::Int
        ) || types::is_same_type(ctx, erased_sel, ctx.symtab.string_type)
            || types::is_same_type(ctx, erased_sel, ctx.symtab.boxed_byte_type)
            || types::is_same_type(ctx, erased_sel, ctx.symtab.boxed_short_type)
            || types::is_same_type(ctx, erased_sel, ctx.symtab.boxed_char_type)
            || types::is_same_type(ctx, erased_sel, ctx.symtab.boxed_int_type);
    let sel_is_enum = ctx.types[erased_sel]
        .tsym
        .is_some_and(|s| ctx.syms[s].is_enum());

    let mut seen_default = false;
    let mut default_pos: Option<Pos> = None;
    let mut seen_consts: HashSet<ConstKey> = HashSet::new();
    let mut covered_enums: HashSet<SymId> = HashSet::new();
    let mut unguarded_pats: Vec<PatNode> = Vec::new();
    let mut has_unconditional_pat = false;
    let mut unconditional_pat_pos: Option<Pos> = None;
    let mut is_enhanced_switch = is_expr || (!sel_is_classic_prim_or_str && !sel_is_enum);

    for &case_tree in cases {
        let (labels, guard) = match ctx.trees[case_tree].kind.clone() {
            TreeKind::Case { labels, guard, .. } => (labels, guard),
            _ => continue,
        };

        let guard_const_false = guard.is_some_and(|g| is_const_bool(ctx, g, false));
        let guard_const_true = guard.is_some_and(|g| is_const_bool(ctx, g, true));
        if let Some(g) = guard
            && guard_const_false
        {
            ctx.log.error(
                ctx.trees[g].pos,
                "compiler.err.guard.has.constant.expression.false",
                Vec::new(),
                "guard has constant expression false".to_owned(),
            );
        }
        let is_unguarded = guard.is_none() || guard_const_true;

        let mut case_has_pattern = false;
        let mut case_has_named_pattern = false;
        let mut case_has_non_null_const = false;
        let mut case_has_null = false;
        let mut case_has_default = false;
        let mut case_pats_so_far: Vec<PatNode> = Vec::new();

        for &lbl in &labels {
            let lpos = ctx.trees[lbl].pos;
            match ctx.trees[lbl].kind {
                TreeKind::DefaultCaseLabel => {
                    case_has_default = true;
                    if seen_default {
                        ctx.log.error(
                            lpos,
                            "compiler.err.duplicate.default.label",
                            Vec::new(),
                            "duplicate default label".to_owned(),
                        );
                    } else {
                        seen_default = true;
                        default_pos = Some(lpos);
                    }
                    if case_has_pattern || case_has_non_null_const {
                        ctx.log.error(
                            lpos,
                            "compiler.err.invalid.case.label.combination",
                            Vec::new(),
                            "invalid case label combination".to_owned(),
                        );
                    }
                }
                TreeKind::ConstantCaseLabel { expr } => {
                    let inner = tree_info::skip_parens(&ctx.trees, expr);
                    if is_null_label_expr(ctx, inner) {
                        is_enhanced_switch = true;
                        case_has_null = true;
                        if case_has_pattern || case_has_non_null_const {
                            ctx.log.error(
                                lpos,
                                "compiler.err.invalid.case.label.combination",
                                Vec::new(),
                                "invalid case label combination".to_owned(),
                            );
                        }
                        if !seen_consts.insert(ConstKey::Null) {
                            ctx.log.error(
                                lpos,
                                "compiler.err.duplicate.case.label",
                                Vec::new(),
                                "duplicate case label".to_owned(),
                            );
                        }
                    } else {
                        case_has_non_null_const = true;
                        if case_has_pattern || case_has_null || case_has_default {
                            ctx.log.error(
                                lpos,
                                "compiler.err.invalid.case.label.combination",
                                Vec::new(),
                                "invalid case label combination".to_owned(),
                            );
                        }
                        // Validate enum constant / non-enum selector compatibility.
                        let sym_opt = tree_info::symbol(&ctx.trees, inner);
                        let is_enum_const = sym_opt.is_some_and(|s| {
                            ctx.syms[s].kind == Kind::Var && ctx.syms[s].is_enum()
                        });
                        if !sel_is_classic_prim_or_str && !sel_is_enum && !is_enum_const {
                            ctx.log.error(
                                lpos,
                                "compiler.err.pattern.or.enum.req",
                                Vec::new(),
                                "constant expression, pattern or null is required".to_owned(),
                            );
                        } else if is_enum_const
                            && let Some(esym) = sym_opt
                            && let Some(eowner) = ctx.syms[esym].owner
                        {
                            let ety = types::erasure(ctx, ctx.syms[eowner].ty);
                            if !types::is_subtype(ctx, ety, erased_sel)
                                && !types::is_subtype(ctx, erased_sel, ety)
                            {
                                let found_s = format_type_name(ctx, ety);
                                let req_s = format_type_name(ctx, erased_sel);
                                ctx.log.error(
                                    lpos,
                                    "compiler.err.prob.found.req",
                                    vec![found_s.clone(), req_s.clone()],
                                    format!("incompatible types: {found_s} cannot be converted to {req_s}"),
                                );
                            }
                        }

                        // Check duplicate constant.
                        if let Some(key) = const_key_for_expr(ctx, inner) {
                            if let ConstKey::Enum(esym) = key
                                && is_unguarded
                            {
                                covered_enums.insert(esym);
                            }
                            if !seen_consts.insert(key) {
                                ctx.log.error(
                                    lpos,
                                    "compiler.err.duplicate.case.label",
                                    Vec::new(),
                                    "duplicate case label".to_owned(),
                                );
                            }
                        }

                        // Check dominance by earlier unguarded pattern.
                        if let Some(cty) = ctx.trees[inner].ty
                            && !types::is_erroneous(ctx, cty)
                            && unguarded_pats
                                .iter()
                                .any(|p| pat_dominates_const_type(ctx, p, cty))
                        {
                            ctx.log.error(
                                lpos,
                                "compiler.err.pattern.dominated",
                                Vec::new(),
                                "this case label is dominated by a preceding case label".to_owned(),
                            );
                        }
                    }
                }
                TreeKind::PatternCaseLabel { pat } => {
                    is_enhanced_switch = true;
                    let this_named = pattern_has_named_binding(ctx, pat);
                    if case_has_non_null_const || case_has_null || case_has_default {
                        ctx.log.error(
                            lpos,
                            "compiler.err.invalid.case.label.combination",
                            Vec::new(),
                            "invalid case label combination".to_owned(),
                        );
                    } else if case_has_pattern && (case_has_named_pattern || this_named) {
                        ctx.log.error(
                            lpos,
                            "compiler.err.flows.through.from.pattern",
                            Vec::new(),
                            "illegal fall-through from a pattern".to_owned(),
                        );
                    }
                    case_has_pattern = true;
                    if this_named {
                        case_has_named_pattern = true;
                    }

                    let node = pattern_to_node(ctx, pat, sel_ty);
                    let dominated_by_prev = seen_default
                        || unguarded_pats.iter().any(|p| pat_dominates(ctx, p, &node))
                        || case_pats_so_far
                            .iter()
                            .any(|p| pat_dominates(ctx, p, &node));
                    if dominated_by_prev {
                        ctx.log.error(
                            lpos,
                            "compiler.err.pattern.dominated",
                            Vec::new(),
                            "this case label is dominated by a preceding case label".to_owned(),
                        );
                    }
                    if is_unguarded {
                        if let PatNode::Type(pt) = &node
                            && type_covers(ctx, sel_ty, *pt)
                        {
                            has_unconditional_pat = true;
                            if unconditional_pat_pos.is_none() {
                                unconditional_pat_pos = Some(lpos);
                            }
                        }
                        unguarded_pats.push(node.clone());
                    }
                    case_pats_so_far.push(node);
                }
                _ => {}
            }
        }
    }

    // Check unconditional pattern + default combination.
    if seen_default && has_unconditional_pat {
        let pos = default_pos
            .or(unconditional_pat_pos)
            .unwrap_or(ctx.trees[switch_tree].pos);
        ctx.log.error(
            pos,
            "compiler.err.unconditional.pattern.and.default",
            Vec::new(),
            "switch has both an unconditional pattern and a default label".to_owned(),
        );
    }

    // Exhaustiveness check (`Flow.AliveAnalyzer.checkSwitchExhaustiveness`, JLS §14.11.1.1).
    if is_enhanced_switch
        && !seen_default
        && !covers_type(ctx, sel_ty, &unguarded_pats, &covered_enums, 0)
    {
        ctx.log.error(
            ctx.trees[switch_tree].pos,
            "compiler.err.not.exhaustive",
            Vec::new(),
            "the switch expression does not cover all possible input values".to_owned(),
        );
    }
}

fn covers_type(
    ctx: &mut CompilerContext<'_>,
    target_ty: TypeId,
    pats: &[PatNode],
    covered_enums: &HashSet<SymId>,
    depth: usize,
) -> bool {
    if depth > 16 || types::is_erroneous(ctx, target_ty) {
        return true;
    }
    // 1. Direct unconditional type pattern coverage.
    if pats.iter().any(|p| match p {
        PatNode::Type(pt) => type_covers(ctx, target_ty, *pt),
        PatNode::Record(..) => false,
    }) {
        return true;
    }
    let erased = types::erasure(ctx, target_ty);
    if ctx.types[erased].tag != TypeTag::Class {
        return false;
    }
    let Some(tsym) = ctx.types[erased].tsym else {
        return false;
    };
    ctx.complete(tsym);

    // 2. Enum exhaustiveness: every declared enum constant covered.
    if ctx.syms[tsym].is_enum() {
        let members = match &ctx.syms[tsym].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        };
        let Some(sc) = members else { return false };
        let consts: Vec<SymId> = ctx
            .scopes
            .local_symbols(sc)
            .into_iter()
            .filter(|&s| ctx.syms[s].kind == Kind::Var && ctx.syms[s].is_enum())
            .collect();
        return consts.iter().all(|c| covered_enums.contains(c));
    }

    // 3. Record deconstruction exhaustiveness.
    if ctx.syms[tsym].is_record() {
        let comp_syms: Vec<SymId> = match &ctx.syms[tsym].detail {
            SymKind::Class(c) => c.record_components.clone(),
            _ => Vec::new(),
        };
        let rows: Vec<Vec<PatNode>> = pats
            .iter()
            .filter_map(|p| match p {
                PatNode::Record(rsym, _, subs)
                    if *rsym == tsym && subs.len() == comp_syms.len() =>
                {
                    Some(subs.clone())
                }
                _ => None,
            })
            .collect();
        if rows.is_empty() {
            return false;
        }
        let comp_tys: Vec<TypeId> = comp_syms
            .iter()
            .map(|&cs| types::member_type(ctx, target_ty, cs))
            .collect();
        return covers_tuple(ctx, &comp_tys, &rows, covered_enums, depth + 1);
    }

    // 4. Sealed hierarchy exhaustiveness.
    if (ctx.syms[tsym].flags & flags::SEALED) != 0 {
        let permitted: Vec<SymId> = match &ctx.syms[tsym].detail {
            SymKind::Class(c) => c.permitted.clone(),
            _ => Vec::new(),
        };
        if permitted.is_empty() {
            return false;
        }
        for psym in permitted {
            if !permitted_subtype_applicable(ctx, psym, target_ty, tsym) {
                continue;
            }
            let pty = ctx.syms[psym].ty;
            if !covers_type(ctx, pty, pats, covered_enums, depth + 1) {
                return false;
            }
        }
        return true;
    }

    false
}

fn is_concrete_type_arg(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    match ctx.types[ty].tag {
        TypeTag::Class => match &ctx.types[ty].kind {
            crate::code::type_rep::TypeKind::Class(c) => c
                .typarams_field
                .iter()
                .all(|&a| is_concrete_type_arg(ctx, a)),
            _ => true,
        },
        TypeTag::Array => match &ctx.types[ty].kind {
            crate::code::type_rep::TypeKind::Array { elemtype } => {
                is_concrete_type_arg(ctx, *elemtype)
            }
            _ => true,
        },
        _ => false,
    }
}

fn permitted_subtype_applicable(
    ctx: &mut CompilerContext<'_>,
    psym: SymId,
    target_ty: TypeId,
    tsym: SymId,
) -> bool {
    let target_args: Vec<TypeId> = match &ctx.types[target_ty].kind {
        crate::code::type_rep::TypeKind::Class(c) => c.typarams_field.clone(),
        _ => return true,
    };
    if target_args.is_empty() {
        return true;
    }
    let pty = ctx.syms[psym].ty;
    let Some(sty) = types::as_super(ctx, pty, tsym) else {
        return true;
    };
    let super_args: Vec<TypeId> = match &ctx.types[sty].kind {
        crate::code::type_rep::TypeKind::Class(c) => c.typarams_field.clone(),
        _ => return true,
    };
    if super_args.len() != target_args.len() {
        return true;
    }
    for (sa, ta) in super_args.into_iter().zip(target_args) {
        if is_concrete_type_arg(ctx, sa)
            && is_concrete_type_arg(ctx, ta)
            && !types::is_same_type(ctx, sa, ta)
        {
            return false;
        }
    }
    true
}

fn covers_tuple(
    ctx: &mut CompilerContext<'_>,
    comp_tys: &[TypeId],
    rows: &[Vec<PatNode>],
    _covered_enums: &HashSet<SymId>,
    depth: usize,
) -> bool {
    if rows.is_empty() {
        return false;
    }
    if comp_tys.is_empty() {
        return true;
    }
    if depth > 16 {
        return true;
    }
    let t0 = comp_tys[0];
    let rest_tys = &comp_tys[1..];
    let erased0 = types::erasure(ctx, t0);
    let tsym0 = if ctx.types[erased0].tag == TypeTag::Class {
        ctx.types[erased0].tsym
    } else {
        None
    };

    // Fast path: rows whose col 0 unconditionally covers `t0`.
    let uncond_rest: Vec<Vec<PatNode>> = rows
        .iter()
        .filter(|r| matches!(r[0], PatNode::Type(pt) if type_covers(ctx, t0, pt)))
        .map(|r| r[1..].to_vec())
        .collect();
    if covers_tuple(ctx, rest_tys, &uncond_rest, _covered_enums, depth + 1) {
        return true;
    }

    let Some(tsym) = tsym0 else { return false };
    ctx.complete(tsym);

    // If `t0` is a record `R(A_1, ..., A_k)`, expand col 0 into `(A_1, ..., A_k, rest...)`.
    if ctx.syms[tsym].is_record() {
        let sub_syms: Vec<SymId> = match &ctx.syms[tsym].detail {
            SymKind::Class(c) => c.record_components.clone(),
            _ => Vec::new(),
        };
        let sub_tys: Vec<TypeId> = sub_syms
            .iter()
            .map(|&cs| types::member_type(ctx, t0, cs))
            .collect();
        let mut expanded_tys = sub_tys.clone();
        expanded_tys.extend_from_slice(rest_tys);
        let mut expanded_rows = Vec::new();
        for r in rows {
            match &r[0] {
                PatNode::Type(pt) if type_covers(ctx, t0, *pt) => {
                    let mut nr: Vec<PatNode> =
                        sub_tys.iter().map(|&st| PatNode::Type(st)).collect();
                    nr.extend_from_slice(&r[1..]);
                    expanded_rows.push(nr);
                }
                PatNode::Record(rsym, _, subs) if *rsym == tsym && subs.len() == sub_tys.len() => {
                    let mut nr = subs.clone();
                    nr.extend_from_slice(&r[1..]);
                    expanded_rows.push(nr);
                }
                _ => {}
            }
        }
        return covers_tuple(
            ctx,
            &expanded_tys,
            &expanded_rows,
            _covered_enums,
            depth + 1,
        );
    }

    // If `t0` is sealed, partition by every permitted direct subtype `P`.
    if (ctx.syms[tsym].flags & flags::SEALED) != 0 {
        let permitted: Vec<SymId> = match &ctx.syms[tsym].detail {
            SymKind::Class(c) => c.permitted.clone(),
            _ => Vec::new(),
        };
        if permitted.is_empty() {
            return false;
        }
        for psym in permitted {
            if !permitted_subtype_applicable(ctx, psym, t0, tsym) {
                continue;
            }
            let pty = ctx.syms[psym].ty;
            let mut next_tys = Vec::with_capacity(comp_tys.len());
            next_tys.push(pty);
            next_tys.extend_from_slice(rest_tys);
            let filtered_rows: Vec<Vec<PatNode>> = rows
                .iter()
                .filter(|r| match &r[0] {
                    PatNode::Type(pt) => type_covers(ctx, pty, *pt),
                    PatNode::Record(rsym, rty, _) => *rsym == psym || type_covers(ctx, *rty, pty),
                })
                .cloned()
                .collect();
            if !covers_tuple(ctx, &next_tys, &filtered_rows, _covered_enums, depth + 1) {
                return false;
            }
        }
        return true;
    }

    false
}
