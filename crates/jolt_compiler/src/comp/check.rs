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

use std::cell::{Cell, RefCell};

use hashbrown::{HashMap, HashSet};

use crate::code::{
    Attribute, BoundKind, Compound, ConstValue, Kind, Lint, LintCategory, RetentionPolicy, ScopeId,
    SymId, SymKind, TypeId, TypeKind, TypeTag, flags, types,
};
use crate::comp::annotate;
use crate::comp::env::EnvId;
use crate::context::CompilerContext;
use crate::tree::{TreeId, TreeKind, tree_info};
use crate::util::{NameId, Pos};

// =========================================================================
// Deferred lint handler (`DeferredLintHandler` for `strictfp`, etc.)
// =========================================================================

struct DeferredStrictfp {
    source_index: Option<usize>,
    pos: Pos,
    sym: SymId,
}

struct ClassHeaderDiags {
    member_ranges: Vec<(Pos, Pos)>,
    /// `(diag_index_in_log_messages, member_idx)` for each member-header diagnostic emitted by
    /// `check_class_decl_members`, so diagnostics emitted later while attributing an earlier
    /// member's body can be placed before later members' header diagnostics (matching javac's
    /// single-pass `Attr.attribClassBody` declaration order).
    header_diags: Vec<(usize, usize)>,
}

thread_local! {
    static DEFERRED_STRICTFP: RefCell<Vec<DeferredStrictfp>> = const { RefCell::new(Vec::new()) };
    static CHECKED_IMPORT_UNITS: RefCell<HashSet<TreeId>> = RefCell::new(HashSet::new());
    static CHECKED_REF_IMPORT_UNITS: RefCell<HashSet<TreeId>> = RefCell::new(HashSet::new());
    static CHECKED_DECL_MEMBERS: RefCell<HashSet<SymId>> = RefCell::new(HashSet::new());
    static CHECKED_ANON_TREES: RefCell<HashSet<TreeId>> = RefCell::new(HashSet::new());
    static CURRENT_CLASS: RefCell<Option<SymId>> = const { RefCell::new(None) };
    static CLASS_HEADER_DIAGS: RefCell<HashMap<SymId, ClassHeaderDiags>> = RefCell::new(HashMap::new());
    static IN_CHECK_CLASS_MEMBERS: Cell<bool> = const { Cell::new(false) };
}

/// Clear any queued deferred lint items and per-compilation check state at the start of a compilation.
pub(crate) fn reset_deferred_lint() {
    DEFERRED_STRICTFP.with(|q| q.borrow_mut().clear());
    CHECKED_IMPORT_UNITS.with(|s| s.borrow_mut().clear());
    CHECKED_REF_IMPORT_UNITS.with(|s| s.borrow_mut().clear());
    CHECKED_DECL_MEMBERS.with(|s| s.borrow_mut().clear());
    CHECKED_ANON_TREES.with(|s| s.borrow_mut().clear());
    CURRENT_CLASS.with(|c| *c.borrow_mut() = None);
    CLASS_HEADER_DIAGS.with(|m| m.borrow_mut().clear());
    IN_CHECK_CLASS_MEMBERS.with(|f| f.set(false));
}

/// Place body diagnostics newly appended to `ctx.log.diagnostics.messages[before_len..]` before
/// any pre-emitted member-header diagnostics belonging to later members of the enclosing class.
fn reorder_member_body_diags(ctx: &mut CompilerContext<'_>, pos: Pos, before_len: usize) {
    if pos < 0 || IN_CHECK_CLASS_MEMBERS.with(Cell::get) {
        return;
    }
    let after_len = ctx.log.diagnostics.messages.len();
    if after_len <= before_len {
        return;
    }
    let Some(mut cur_sym) = CURRENT_CLASS.with(|c| *c.borrow()) else {
        return;
    };
    let added = after_len - before_len;
    CLASS_HEADER_DIAGS.with(|map| {
        let mut map = map.borrow_mut();
        for _ in 0..32 {
            if let Some(entry) = map.get_mut(&cur_sym)
                && let Some(m_idx) = entry.member_ranges.iter().position(|&(start, end)| {
                    start >= 0 && end >= start && pos >= start && pos <= end
                })
            {
                if let Some(&(insert_at, _)) = entry
                    .header_diags
                    .iter()
                    .find(|&&(diag_idx, hdr_m_idx)| hdr_m_idx > m_idx && diag_idx < before_len)
                {
                    ctx.log.diagnostics.messages[insert_at..after_len].rotate_right(added);
                    for (diag_idx, _) in &mut entry.header_diags {
                        if *diag_idx >= insert_at {
                            *diag_idx += added;
                        }
                    }
                }
                return;
            }
            let Some(owner) = ctx.syms[cur_sym].owner else {
                break;
            };
            let Some(parent_cls) = encl_class(ctx, owner) else {
                break;
            };
            if parent_cls == cur_sym {
                break;
            }
            cur_sym = parent_cls;
        }
    });
}

fn queue_deferred_strictfp(ctx: &CompilerContext<'_>, pos: Pos, sym: SymId) {
    let source_index = ctx.log.current_source;
    DEFERRED_STRICTFP.with(|q| {
        q.borrow_mut().push(DeferredStrictfp {
            source_index,
            pos,
            sym,
        });
    });
}

/// Flush deferred `strictfp` lint warnings for a single symbol in source order
/// (matching javac `DeferredLintHandler.flush(pos)` during `Attr`).
fn flush_deferred_strictfp_for_sym(ctx: &mut CompilerContext<'_>, sym: SymId) {
    let matching: Vec<DeferredStrictfp> = DEFERRED_STRICTFP.with(|q| {
        let mut guard = q.borrow_mut();
        let mut matched = Vec::new();
        let mut remaining = Vec::with_capacity(guard.len());
        for item in guard.drain(..) {
            if item.sym == sym {
                matched.push(item);
            } else {
                remaining.push(item);
            }
        }
        *guard = remaining;
        matched
    });
    for item in matching {
        let lint = effective_lint(ctx, item.sym);
        if !lint.is_suppressed(LintCategory::Strictfp) {
            let prev = ctx.log.use_source(item.source_index);
            ctx.log.warning(
                item.pos,
                "compiler.warn.strictfp",
                Vec::new(),
                "as of release 17, all floating-point expressions are evaluated strictly and 'strictfp' is not required".to_owned(),
            );
            ctx.log.use_source(prev);
        }
    }
}

/// Flush any remaining deferred lint warnings and check compilation-unit imports in
/// `TypeEnter`/`MemberEnter` completion order (before `Attr` runs on class bodies).
pub(crate) fn flush_deferred_lint(ctx: &mut CompilerContext<'_>) {
    // Fast path: once every compilation unit in the batch has had its imports and referenced
    // imports checked, subsequent `annotate::flush` calls (e.g. for local/anonymous classes)
    // have no new compilation units to inspect.
    let all_checked = CHECKED_IMPORT_UNITS.with(|ci| {
        CHECKED_REF_IMPORT_UNITS.with(|cr| {
            let n = ctx.log.sources.len();
            n > 0 && ci.borrow().len() >= n && cr.borrow().len() >= n
        })
    });
    if all_checked {
        return;
    }
    // First check compilation units in the exact order `TypeEnter.ImportsPhase` resolved them
    // (which captures superclass/on-demand completion order, e.g. `AbstractFutureState` before
    // later source files in `guava`).
    for tl in crate::comp::type_enter::resolved_import_units() {
        check_compilation_unit_imports(ctx, tl);
        check_unit_referenced_imports(ctx, tl);
    }
    let mut units: Vec<(usize, TreeId)> = Vec::new();
    let mut seen: HashSet<TreeId> = HashSet::new();
    for &cenv in ctx.type_envs.values() {
        let tl = ctx.envs[cenv].toplevel;
        if seen.insert(tl)
            && let TreeKind::CompilationUnit { source_index, .. } = ctx.trees[tl].kind
        {
            units.push((source_index, tl));
        }
    }
    units.sort_by_key(|&(src_idx, _)| src_idx);
    for (_, tl) in units {
        check_compilation_unit_imports(ctx, tl);
        check_unit_referenced_imports(ctx, tl);
    }
}

/// Trigger import checking on source compilation units referenced by member signatures of `tl`
/// (matching javac `MemberEnter` on-demand `TypeEnter.ImportsPhase` ordering).
fn check_unit_referenced_imports(ctx: &mut CompilerContext<'_>, tl: TreeId) {
    if !CHECKED_REF_IMPORT_UNITS.with(|s| s.borrow_mut().insert(tl)) {
        return;
    }
    let defs = match &ctx.trees[tl].kind {
        TreeKind::CompilationUnit { defs, .. } => defs.clone(),
        _ => return,
    };
    for def in defs {
        check_class_referenced_imports(ctx, def);
    }
}

fn check_class_referenced_imports(ctx: &mut CompilerContext<'_>, tree: TreeId) {
    let (extending, implementing, defs) = match &ctx.trees[tree].kind {
        TreeKind::ClassDecl {
            extending,
            implementing,
            defs,
            ..
        } => (*extending, implementing.clone(), defs.clone()),
        _ => return,
    };
    if let Some(ext) = extending {
        check_type_tree_referenced_imports(ctx, ext);
    }
    for itf in implementing {
        check_type_tree_referenced_imports(ctx, itf);
    }
    for def in defs {
        match &ctx.trees[def].kind {
            TreeKind::ClassDecl { .. } => check_class_referenced_imports(ctx, def),
            TreeKind::VarDecl {
                vartype: Some(vt), ..
            } => {
                let vt = *vt;
                check_type_tree_referenced_imports(ctx, vt);
            }
            TreeKind::MethodDecl {
                restype,
                params,
                thrown,
                ..
            } => {
                let restype = *restype;
                let params = params.clone();
                let thrown = thrown.clone();
                if let Some(rt) = restype {
                    check_type_tree_referenced_imports(ctx, rt);
                }
                for p in params {
                    if let TreeKind::VarDecl {
                        vartype: Some(vt), ..
                    } = ctx.trees[p].kind
                    {
                        check_type_tree_referenced_imports(ctx, vt);
                    }
                }
                for th in thrown {
                    check_type_tree_referenced_imports(ctx, th);
                }
            }
            _ => {}
        }
    }
}

fn check_type_tree_referenced_imports(ctx: &mut CompilerContext<'_>, tree: TreeId) {
    let sym_opt = match &ctx.trees[tree].kind {
        TreeKind::Ident { sym, .. } => {
            sym.or_else(|| ctx.trees[tree].ty.and_then(|t| ctx.types[t].tsym))
        }
        TreeKind::Select { selected, sym, .. } => {
            let (selected, sym) = (*selected, *sym);
            check_type_tree_referenced_imports(ctx, selected);
            sym.or_else(|| ctx.trees[tree].ty.and_then(|t| ctx.types[t].tsym))
        }
        TreeKind::TypeApply { clazz, arguments } => {
            let clazz = *clazz;
            let arguments = arguments.clone();
            check_type_tree_referenced_imports(ctx, clazz);
            for a in arguments {
                check_type_tree_referenced_imports(ctx, a);
            }
            None
        }
        TreeKind::TypeArray { elemtype } => {
            let elemtype = *elemtype;
            check_type_tree_referenced_imports(ctx, elemtype);
            None
        }
        TreeKind::AnnotatedType {
            underlying_type, ..
        } => {
            let underlying_type = *underlying_type;
            check_type_tree_referenced_imports(ctx, underlying_type);
            None
        }
        TreeKind::Wildcard { inner: Some(i), .. } => {
            let i = *i;
            check_type_tree_referenced_imports(ctx, i);
            None
        }
        _ => None,
    };
    if let Some(s) = sym_opt
        && ctx.syms[s].kind == Kind::Typ
        && let Some(&tenv) = ctx.type_envs.get(&s)
    {
        let ref_tl = ctx.envs[tenv].toplevel;
        check_compilation_unit_imports(ctx, ref_tl);
    }
}

/// Compute the active `Lint` suppression mask at source position `pos` inside the current class.
fn lint_at_pos(ctx: &CompilerContext<'_>, pos: Pos) -> Lint {
    if pos < 0 {
        return Lint::default();
    }
    let Some(mut csym) = CURRENT_CLASS.with(|c| *c.borrow()) else {
        return Lint::default();
    };
    // If `CURRENT_CLASS` is a nested/anonymous class that already finished attributing
    // and `pos` lies outside its AST span, walk up to the enclosing class containing `pos`.
    for _ in 0..32 {
        if let Some(&cenv) = ctx.type_envs.get(&csym) {
            let cdef = ctx.envs[cenv].tree;
            let node = &ctx.trees[cdef];
            if node.pos >= 0 && node.end_pos >= node.pos && pos >= node.pos && pos <= node.end_pos {
                if let Some(member_sym) = find_innermost_member_sym(ctx, cdef, pos) {
                    return effective_lint(ctx, member_sym);
                }
                return effective_lint(ctx, csym);
            }
        }
        let Some(encl) = encl_class(ctx, csym) else {
            return Lint::default();
        };
        csym = encl;
    }
    Lint::default()
}

fn tree_contains_pos(ctx: &CompilerContext<'_>, tree: TreeId, pos: Pos) -> bool {
    let node = &ctx.trees[tree];
    node.pos >= 0 && node.end_pos >= node.pos && pos >= node.pos && pos <= node.end_pos
}

fn find_innermost_member_sym(ctx: &CompilerContext<'_>, tree: TreeId, pos: Pos) -> Option<SymId> {
    if !tree_contains_pos(ctx, tree, pos) {
        return None;
    }
    match &ctx.trees[tree].kind {
        TreeKind::ClassDecl { defs, sym, .. } => {
            for &def in defs {
                if let Some(inner) = find_innermost_member_sym(ctx, def, pos) {
                    return Some(inner);
                }
            }
            *sym
        }
        TreeKind::MethodDecl {
            params, body, sym, ..
        } => {
            for &p in params {
                if let Some(inner) = find_innermost_member_sym(ctx, p, pos) {
                    return Some(inner);
                }
            }
            if let Some(b) = *body
                && let Some(inner) = find_innermost_member_sym(ctx, b, pos)
            {
                return Some(inner);
            }
            *sym
        }
        TreeKind::VarDecl { init, sym, .. } => {
            if let Some(e) = *init
                && let Some(inner) = find_innermost_member_sym(ctx, e, pos)
            {
                return Some(inner);
            }
            *sym
        }
        TreeKind::Block { stats, .. } => {
            for &st in stats {
                if let Some(inner) = find_innermost_member_sym(ctx, st, pos) {
                    return Some(inner);
                }
            }
            None
        }
        TreeKind::NewClass {
            encl, args, def, ..
        } => {
            if let Some(e) = *encl
                && let Some(inner) = find_innermost_member_sym(ctx, e, pos)
            {
                return Some(inner);
            }
            for &a in args {
                if let Some(inner) = find_innermost_member_sym(ctx, a, pos) {
                    return Some(inner);
                }
            }
            if let Some(d) = *def
                && let Some(inner) = find_innermost_member_sym(ctx, d, pos)
            {
                return Some(inner);
            }
            None
        }
        TreeKind::Exec { expr }
        | TreeKind::Parens { expr }
        | TreeKind::TypeCast { expr, .. }
        | TreeKind::InstanceOf { expr, .. }
        | TreeKind::Throw { expr }
        | TreeKind::Yield { value: expr, .. }
        | TreeKind::Synchronized { body: expr, .. }
        | TreeKind::LabeledStatement { body: expr, .. }
        | TreeKind::Unary { arg: expr, .. }
        | TreeKind::Select { selected: expr, .. }
        | TreeKind::MemberReference { expr, .. } => find_innermost_member_sym(ctx, *expr, pos),
        TreeKind::Return { expr: Some(e) } => find_innermost_member_sym(ctx, *e, pos),
        TreeKind::If {
            cond,
            thenpart,
            elsepart,
        } => find_innermost_member_sym(ctx, *cond, pos)
            .or_else(|| find_innermost_member_sym(ctx, *thenpart, pos))
            .or_else(|| elsepart.and_then(|e| find_innermost_member_sym(ctx, e, pos))),
        TreeKind::Conditional {
            cond,
            truepart,
            falsepart,
            ..
        } => find_innermost_member_sym(ctx, *cond, pos)
            .or_else(|| find_innermost_member_sym(ctx, *truepart, pos))
            .or_else(|| find_innermost_member_sym(ctx, *falsepart, pos)),
        TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
            find_innermost_member_sym(ctx, *cond, pos)
                .or_else(|| find_innermost_member_sym(ctx, *body, pos))
        }
        TreeKind::ForLoop {
            init,
            cond,
            step,
            body,
        } => {
            for &s in init {
                if let Some(inner) = find_innermost_member_sym(ctx, s, pos) {
                    return Some(inner);
                }
            }
            if let Some(c) = *cond
                && let Some(inner) = find_innermost_member_sym(ctx, c, pos)
            {
                return Some(inner);
            }
            for &s in step {
                if let Some(inner) = find_innermost_member_sym(ctx, s, pos) {
                    return Some(inner);
                }
            }
            find_innermost_member_sym(ctx, *body, pos)
        }
        TreeKind::EnhancedForLoop { var, expr, body } => find_innermost_member_sym(ctx, *var, pos)
            .or_else(|| find_innermost_member_sym(ctx, *expr, pos))
            .or_else(|| find_innermost_member_sym(ctx, *body, pos)),
        TreeKind::Try {
            resources,
            body,
            catchers,
            finalizer,
            ..
        } => {
            for &r in resources {
                if let Some(inner) = find_innermost_member_sym(ctx, r, pos) {
                    return Some(inner);
                }
            }
            if let Some(inner) = find_innermost_member_sym(ctx, *body, pos) {
                return Some(inner);
            }
            for &c in catchers {
                if let Some(inner) = find_innermost_member_sym(ctx, c, pos) {
                    return Some(inner);
                }
            }
            finalizer.and_then(|f| find_innermost_member_sym(ctx, f, pos))
        }
        TreeKind::Catch { param, body } => find_innermost_member_sym(ctx, *param, pos)
            .or_else(|| find_innermost_member_sym(ctx, *body, pos)),
        TreeKind::Switch {
            selector, cases, ..
        }
        | TreeKind::SwitchExpression {
            selector, cases, ..
        } => {
            if let Some(inner) = find_innermost_member_sym(ctx, *selector, pos) {
                return Some(inner);
            }
            for &c in cases {
                if let Some(inner) = find_innermost_member_sym(ctx, c, pos) {
                    return Some(inner);
                }
            }
            None
        }
        TreeKind::Case { guard, stats, .. } => {
            if let Some(g) = *guard
                && let Some(inner) = find_innermost_member_sym(ctx, g, pos)
            {
                return Some(inner);
            }
            for &s in stats {
                if let Some(inner) = find_innermost_member_sym(ctx, s, pos) {
                    return Some(inner);
                }
            }
            None
        }
        TreeKind::Lambda { params, body, .. } => {
            for &p in params {
                if let Some(inner) = find_innermost_member_sym(ctx, p, pos) {
                    return Some(inner);
                }
            }
            find_innermost_member_sym(ctx, *body, pos)
        }
        TreeKind::Apply { meth, args, .. } => {
            if let Some(inner) = find_innermost_member_sym(ctx, *meth, pos) {
                return Some(inner);
            }
            for &a in args {
                if let Some(inner) = find_innermost_member_sym(ctx, a, pos) {
                    return Some(inner);
                }
            }
            None
        }
        TreeKind::Assign { lhs, rhs }
        | TreeKind::AssignOp { lhs, rhs, .. }
        | TreeKind::Binary { lhs, rhs, .. } => find_innermost_member_sym(ctx, *lhs, pos)
            .or_else(|| find_innermost_member_sym(ctx, *rhs, pos)),
        TreeKind::Indexed { indexed, index } => find_innermost_member_sym(ctx, *indexed, pos)
            .or_else(|| find_innermost_member_sym(ctx, *index, pos)),
        TreeKind::NewArray { dims, elems, .. } => {
            for &d in dims {
                if let Some(inner) = find_innermost_member_sym(ctx, d, pos) {
                    return Some(inner);
                }
            }
            if let Some(es) = elems {
                for &e in es {
                    if let Some(inner) = find_innermost_member_sym(ctx, e, pos) {
                        return Some(inner);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// Compute the effective `Lint` suppression mask for `sym`, walking up its enclosing
/// symbol chain and inspecting `@SuppressWarnings` and `@Deprecated` annotations
/// (`Lint.augment(Symbol)`).
pub(crate) fn effective_lint(ctx: &CompilerContext<'_>, mut sym: SymId) -> Lint {
    let mut lint = Lint::default();
    let sw_tsym = ctx.types[ctx.symtab.suppress_warnings_type].tsym;

    for _ in 0..64 {
        // Apply `@SuppressWarnings` on `sym`.
        for compound in &ctx.syms[sym].metadata.attributes {
            if sw_tsym.is_some() && ctx.types[compound.ty].tsym == sw_tsym {
                for &(msym, ref val) in &compound.values {
                    if ctx.syms[msym].name == ctx.names.value {
                        apply_suppress_lint(val, &mut lint);
                    }
                }
            }
        }
        // Deprecated entity implicitly suppresses `deprecation` (but NOT `removal`).
        if (ctx.syms[sym].flags & flags::DEPRECATED) != 0
            && is_deprecatable_via_annotation(ctx, sym)
        {
            lint.suppress(LintCategory::Deprecation);
        }
        let Some(owner) = ctx.syms[sym].owner else {
            break;
        };
        if matches!(ctx.syms[owner].kind, Kind::Pck | Kind::Nil) {
            break;
        }
        sym = owner;
    }
    lint
}

fn apply_suppress_lint(val: &Attribute, lint: &mut Lint) {
    match val {
        Attribute::Constant {
            value: ConstValue::String(s),
            ..
        } => {
            if s == "all" {
                lint.suppress_all();
            } else if let Some(cat) = LintCategory::from_option(s) {
                lint.suppress(cat);
            }
        }
        Attribute::Array { values, .. } => {
            for item in values {
                apply_suppress_lint(item, lint);
            }
        }
        _ => {}
    }
}

/// Return whether `sym` can be deprecated via `@Deprecated` (`Symbol.isDeprecatableViaAnnotation`).
fn is_deprecatable_via_annotation(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
    match ctx.syms[sym].kind {
        Kind::Typ => !is_anonymous(ctx, sym) && ctx.types[ctx.syms[sym].ty].tag != TypeTag::TypeVar,
        Kind::Mth | Kind::Mdl => true,
        Kind::Var => ctx.syms[sym]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Typ),
        _ => false,
    }
}

/// Return the outermost enclosing `ClassSymbol` of `sym` (`Symbol.outermostClass`).
fn outermost_class(ctx: &CompilerContext<'_>, mut sym: SymId) -> Option<SymId> {
    let mut last_class = None;
    for _ in 0..64 {
        if matches!(ctx.syms[sym].detail, SymKind::Class(_)) {
            last_class = Some(sym);
        }
        let Some(owner) = ctx.syms[sym].owner else {
            break;
        };
        if ctx.syms[owner].kind == Kind::Pck || ctx.syms[owner].kind == Kind::Mdl {
            break;
        }
        sym = owner;
    }
    last_class
}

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

/// Format a modifier flag bitmask in javac `Flags.Flag` order joined with `,`
/// (matching `Flags.asFlagSet` under `-XDrawDiagnostics`).
pub(crate) fn format_flags(f: u64) -> String {
    const NAMES: &[(u64, &str)] = &[
        (flags::PUBLIC, "public"),
        (flags::PRIVATE, "private"),
        (flags::PROTECTED, "protected"),
        (flags::STATIC, "static"),
        (flags::FINAL, "final"),
        (flags::SYNCHRONIZED, "synchronized"),
        (flags::VOLATILE, "volatile"),
        (flags::TRANSIENT, "transient"),
        (flags::NATIVE, "native"),
        (flags::INTERFACE, "interface"),
        (flags::ABSTRACT, "abstract"),
        (flags::DEFAULT, "default"),
        (flags::STRICTFP, "strictfp"),
        (flags::SEALED, "sealed"),
        (flags::NON_SEALED, "non-sealed"),
    ];
    let mut parts = Vec::new();
    for &(bit, name) in NAMES {
        if (f & bit) != 0 {
            parts.push(name);
        }
    }
    parts.join(",")
}

/// Lowest set modifier flag bit (`TreeInfo.firstFlag`).
fn first_flag(f: u64) -> u64 {
    if f == 0 {
        0
    } else {
        1u64 << f.trailing_zeros()
    }
}

/// Format a symbol's display name for diagnostics.
pub(crate) fn sym_display_name(ctx: &CompilerContext<'_>, sym: SymId) -> String {
    match &ctx.syms[sym].detail {
        SymKind::Class(c) => {
            let full = ctx.names.as_str(c.fullname);
            if full.is_empty() {
                let flat = ctx.names.as_str(c.flatname);
                if flat.is_empty() {
                    "<anonymous>".to_owned()
                } else {
                    format!("<anonymous {flat}>")
                }
            } else {
                full.to_owned()
            }
        }
        SymKind::Package(p) => {
            let s = ctx.names.as_str(p.fullname);
            if s.is_empty() {
                "compiler.misc.unnamed.package".to_owned()
            } else {
                s.to_owned()
            }
        }
        _ => ctx.names.as_str(ctx.syms[sym].name).to_owned(),
    }
}

/// Format a type's display name for diagnostics (matching javac `Type.toString()`).
pub(crate) fn type_display_name(ctx: &CompilerContext<'_>, ty: TypeId) -> String {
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
        TypeTag::Wildcard => match &ctx.types[ty].kind {
            TypeKind::Wildcard {
                ty: wty,
                kind,
                bound: _,
            } => match kind {
                BoundKind::Unbound => "?".to_owned(),
                BoundKind::Extends => format!("? extends {}", type_display_name(ctx, *wty)),
                BoundKind::Super => format!("? super {}", type_display_name(ctx, *wty)),
            },
            _ => "?".to_owned(),
        },
        TypeTag::TypeVar => ctx.types[ty].tsym.map_or_else(
            || "<tvar>".to_owned(),
            |s| ctx.names.as_str(ctx.syms[s].name).to_owned(),
        ),
        TypeTag::Class => {
            let base = ctx.types[ty]
                .tsym
                .map_or_else(|| "<none>".to_owned(), |s| sym_display_name(ctx, s));
            let args = match &ctx.types[ty].kind {
                TypeKind::Class(c) => &c.typarams_field,
                _ => return base,
            };
            if args.is_empty() {
                base
            } else {
                let formatted: Vec<String> =
                    args.iter().map(|&a| type_display_name(ctx, a)).collect();
                format!("{base}<{}>", formatted.join(","))
            }
        }
        _ => ctx.types[ty]
            .tsym
            .map_or_else(|| "<none>".to_owned(), |s| sym_display_name(ctx, s)),
    }
}

/// Format a method or constructor signature (`MethodSymbol.toString()`): e.g.
/// `read()`, `<T>g(T)`, `p.Entry(int,java.lang.Object)`, `test(java.lang.String...)`.
pub(crate) fn method_display_name(ctx: &CompilerContext<'_>, msym: SymId) -> String {
    let mty = ctx.syms[msym].ty;
    let is_varargs = (ctx.syms[msym].flags & flags::VARARGS) != 0;
    let mut out = String::new();

    if let TypeKind::ForAll { tvars, .. } = &ctx.types[mty].kind
        && !tvars.is_empty()
    {
        let tv_names: Vec<String> = tvars.iter().map(|&tv| type_display_name(ctx, tv)).collect();
        out.push('<');
        out.push_str(&tv_names.join(","));
        out.push('>');
    }

    if ctx.syms[msym].name == ctx.names.init {
        if let Some(owner) = ctx.syms[msym].owner {
            out.push_str(&sym_display_name(ctx, owner));
        } else {
            out.push_str("<init>");
        }
    } else {
        out.push_str(ctx.names.as_str(ctx.syms[msym].name));
    }

    let params = types::param_types(ctx, mty);
    out.push('(');
    for (idx, &pty) in params.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        if is_varargs
            && idx + 1 == params.len()
            && ctx.types[pty].tag == TypeTag::Array
            && let Some(elem) = types::elemtype(ctx, pty)
        {
            out.push_str(&type_display_name(ctx, elem));
            out.push_str("...");
        } else {
            out.push_str(&type_display_name(ctx, pty));
        }
    }
    out.push(')');
    out
}

/// Javac `Kinds.kindName(Symbol)` diagnostic fragment key.
fn kind_name(ctx: &CompilerContext<'_>, sym: SymId) -> &'static str {
    match ctx.syms[sym].kind {
        Kind::Var => {
            if matches!(
                ctx.syms[sym].detail,
                SymKind::Var(ref v) if v.is_record_component
            ) {
                "kindname.record.component"
            } else {
                "kindname.variable"
            }
        }
        Kind::Mth => {
            if ctx.syms[sym].name == ctx.names.init {
                "kindname.constructor"
            } else {
                "kindname.method"
            }
        }
        Kind::Typ => {
            if ctx.types[ctx.syms[sym].ty].tag == TypeTag::TypeVar {
                "kindname.type.variable"
            } else if (ctx.syms[sym].flags & flags::ENUM) != 0 {
                "kindname.enum"
            } else if (ctx.syms[sym].flags & flags::RECORD) != 0 {
                "kindname.record"
            } else if (ctx.syms[sym].flags & flags::INTERFACE) != 0 {
                "kindname.interface"
            } else {
                "kindname.class"
            }
        }
        Kind::Pck => "kindname.package",
        Kind::Mdl => "kindname.module",
        _ => "kindname.class",
    }
}

/// Format a symbol's location (`Symbol.location()`).
fn sym_location_name(ctx: &CompilerContext<'_>, sym: SymId) -> String {
    let Some(owner) = ctx.syms[sym].owner else {
        return String::new();
    };
    owner_display_name(ctx, owner)
}

fn owner_display_name(ctx: &CompilerContext<'_>, owner: SymId) -> String {
    match ctx.syms[owner].kind {
        Kind::Mth => {
            if ctx.syms[owner].name == ctx.names.init {
                ctx.syms[owner]
                    .owner
                    .map_or_else(|| "<init>".to_owned(), |c| sym_display_name(ctx, c))
            } else if ctx.syms[owner].ty == ctx.symtab.no_type {
                ctx.names.as_str(ctx.syms[owner].name).to_owned()
            } else {
                method_display_name(ctx, owner)
            }
        }
        _ => sym_display_name(ctx, owner),
    }
}

fn sym_member_display_name(ctx: &CompilerContext<'_>, sym: SymId) -> String {
    if ctx.syms[sym].kind == Kind::Mth {
        method_display_name(ctx, sym)
    } else {
        sym_display_name(ctx, sym)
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
        let m1 = format_flags(first_flag(f & set1));
        let m2 = format_flags(first_flag(f & set2));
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
            if (f & flags::STRICTFP) != 0 {
                queue_deferred_strictfp(ctx, pos, sym);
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

            if (f & flags::STRICTFP) != 0 {
                queue_deferred_strictfp(ctx, pos, sym);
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
            let sname = method_display_name(ctx, sym);
            let oname = method_display_name(ctx, other);
            let loc = sym_location_name(ctx, sym);
            ctx.log.error(
                pos,
                "compiler.err.array.and.varargs",
                vec![sname.clone(), oname.clone(), loc.clone()],
                format!("cannot declare both {sname} and {oname} in {loc}"),
            );
            return true;
        } else if sym_kind == Kind::Mth
            && !types::has_same_args_strict(ctx, sym_ty, other_ty, false)
        {
            if !types::is_erroneous(ctx, sym_ty) && !types::is_erroneous(ctx, other_ty) {
                let sname = method_display_name(ctx, sym);
                let oname = method_display_name(ctx, other);
                ctx.log.error(
                    pos,
                    "compiler.err.name.clash.same.erasure",
                    vec![sname.clone(), oname.clone()],
                    format!("name clash: {sname} and {oname} have the same erasure"),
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
    let mut out = Vec::new();
    ctx.scopes
        .for_each_local_by_name(scope, name, &mut |sym| out.push(sym));
    out
}

fn report_duplicate(ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) {
    let kind_str = kind_name(ctx, sym);
    let name = sym_member_display_name(ctx, sym);
    if let Some(owner) = ctx.syms[sym].owner {
        let okind = kind_name(ctx, owner);
        let oname = owner_display_name(ctx, owner);
        ctx.log.error(
            pos,
            "compiler.err.already.defined",
            vec![
                kind_str.to_owned(),
                name.clone(),
                okind.to_owned(),
                oname.clone(),
            ],
            format!("{kind_str} {name} is already defined in {okind} {oname}"),
        );
    } else {
        ctx.log.error(
            pos,
            "compiler.err.already.defined",
            vec![kind_str.to_owned(), name.clone()],
            format!("{kind_str} {name} is already defined"),
        );
    }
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
        // Match `Check.checkNonCyclicInternal`: break the cycle on the cyclic class `csym`
        // only, leaving other classes in the cycle with their `ClassType` intact so their
        // constructors do not spuriously fail `<init>` lookup on `no_type`.
        if !types::is_erroneous(ctx, ctx.syms[csym].ty) {
            handle_cyclic(ctx, csym);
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
    let mut unchecked = false;
    if types::is_assignable(ctx, found, req, &mut unchecked) {
        if unchecked {
            let lint = lint_at_pos(ctx, pos);
            let found_str = type_display_name(ctx, found);
            let req_str = type_display_name(ctx, req);
            warn_unchecked(
                ctx,
                pos,
                lint,
                "compiler.warn.unchecked.assign",
                vec![found_str.clone(), req_str.clone()],
                format!("unchecked conversion: required {req_str}, found {found_str}"),
            );
        }
        return found;
    }
    let found_str = type_display_name(ctx, found);
    let req_str = type_display_name(ctx, req);
    let both_numeric = ctx.types[found].tag.is_numeric() && ctx.types[req].tag.is_numeric();
    let frag = if both_numeric {
        format!("(compiler.misc.possible.loss.of.precision: {found_str}, {req_str})")
    } else {
        format!("(compiler.misc.inconvertible.types: {found_str}, {req_str})")
    };
    ctx.log.error(
        pos,
        "compiler.err.prob.found.req",
        vec![frag],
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
    let mut unchecked = false;
    if types::is_castable(ctx, found, req, &mut unchecked) {
        if unchecked {
            let lint = lint_at_pos(ctx, pos);
            let found_str = type_display_name(ctx, found);
            let req_str = type_display_name(ctx, req);
            warn_unchecked(
                ctx,
                pos,
                lint,
                "compiler.warn.unchecked.cast.to.type",
                vec![found_str.clone(), req_str.clone()],
                format!("unchecked cast: {found_str} cannot be cast to {req_str}"),
            );
        }
        return req;
    }
    let found_str = type_display_name(ctx, found);
    let req_str = type_display_name(ctx, req);
    ctx.log.error(
        pos,
        "compiler.err.prob.found.req",
        vec![format!(
            "(compiler.misc.inconvertible.types: {found_str}, {req_str})"
        )],
        format!("incompatible types: {found_str} cannot be converted to {req_str}"),
    );
    ctx.symtab.err_type
}

// =========================================================================
// Class validation (`Check.checkClass`)
// =========================================================================

/// Perform post-attribution class checks (`Check.checkClass` / `checkImplementations`
/// / `checkOverride` / `checkSealed` / erasure clashes / `@SafeVarargs` /
/// annotation cycles / Javadoc `@deprecated` / type annotations).
pub(crate) fn check_class(ctx: &mut CompilerContext<'_>, pos: Pos, csym: SymId) {
    ctx.complete(csym);
    let cty = ctx.syms[csym].ty;
    if types::is_erroneous(ctx, cty) {
        return;
    }
    CURRENT_CLASS.with(|c| *c.borrow_mut() = Some(csym));
    let cflags = ctx.syms[csym].flags;

    let cenv_opt = ctx.type_envs.get(&csym).copied();
    let cdef_opt = cenv_opt.map(|e| ctx.envs[e].tree);

    // 0. Check imports of this compilation unit once (for `sun.proprietary` and
    //    deprecated-for-removal import qualifiers).
    if let Some(cenv) = cenv_opt {
        let toplevel = ctx.envs[cenv].toplevel;
        check_compilation_unit_imports(ctx, toplevel);
    }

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
    check_sealed_class(ctx, pos, csym, cdef_opt);

    // 2b. Check generic class cannot extend `java.lang.Throwable` (`Attr.java:5652`, JLS §8.1.2).
    if !types::all_params(ctx, cty).is_empty()
        && types::is_subtype(ctx, cty, ctx.symtab.throwable_type)
    {
        let err_pos = cdef_opt
            .and_then(|cdef| match ctx.trees[cdef].kind {
                TreeKind::ClassDecl { extending, .. } => extending.map(|e| ctx.trees[e].pos),
                _ => None,
            })
            .unwrap_or(pos);
        ctx.log.error(
            err_pos,
            "compiler.err.generic.throwable",
            Vec::new(),
            "a generic class may not extend java.lang.Throwable".to_owned(),
        );
    }

    // 2c. Check class bounds: cannot inherit the same parameterized interface with different args
    //     (`Check.checkClassBounds`).
    check_class_bounds(ctx, pos, cty);

    // 2d. Check compatible supertypes and default method clashes (`Check.checkCompatibleSupertypes`
    //     / `Check.checkDefaultMethodClashes`).
    if (cflags & flags::ANNOTATION) == 0 {
        check_compatible_supertypes(ctx, pos, cty);
        check_default_method_clashes(ctx, pos, cty);
    }

    // Collect method declaration positions and run AST-level class checks when `cdef` is available.
    let mut method_positions: HashMap<SymId, Pos> = HashMap::new();
    let mut method_trees: HashMap<SymId, TreeId> = HashMap::new();
    if let Some(cdef) = cdef_opt
        && let TreeKind::ClassDecl { ref defs, .. } = ctx.trees[cdef].kind
    {
        for &def in defs {
            if let TreeKind::MethodDecl {
                sym: Some(msym), ..
            } = ctx.trees[def].kind
            {
                method_positions.insert(msym, ctx.trees[def].pos);
                method_trees.insert(msym, def);
            }
        }
    }

    // 3. Check all concrete methods overriding supertype methods (final, static/instance,
    //    return type, access, unchecked return/throws, deprecated override, override clashes).
    check_member_overrides(ctx, pos, csym, &method_positions, &method_trees);

    // 3b. Check inherited implementations against abstract superinterface methods
    //     (`Check.checkImplementations`).
    check_implementations(ctx, pos, csym);

    // 4. Mark enums with specialized constants and unimplemented abstract methods as implicitly
    //    `ABSTRACT` (`Symbol.ClassSymbol.markAbstractIfNeeded`, `Attr.java:5604`), then check that
    //    non-abstract classes implement all abstract methods (`Check.checkAllDefined`).
    if cenv_opt.is_some()
        && (cflags & flags::ENUM) != 0
        && (cflags & (flags::FINAL | flags::ABSTRACT)) == 0
    {
        let st = types::supertype(ctx, cty);
        if ctx.types[st].tsym == ctx.types[ctx.symtab.enum_type].tsym
            && types::first_unimplemented_abstract(ctx, csym).is_some()
        {
            ctx.syms[csym].flags |= flags::ABSTRACT;
            if let Some(cdef) = cdef_opt
                && let TreeKind::ClassDecl { ref defs, .. } = ctx.trees[cdef].kind
            {
                let defs = defs.clone();
                for d in defs {
                    if let TreeKind::VarDecl {
                        mods,
                        init: Some(init_tree),
                        ..
                    } = ctx.trees[d].kind
                        && (tree_info::flags(&ctx.trees, mods) & flags::ENUM) != 0
                        && matches!(
                            ctx.trees[init_tree].kind,
                            TreeKind::NewClass { def: None, .. }
                        )
                    {
                        let cname = sym_display_name(ctx, csym);
                        ctx.log.error(
                            ctx.trees[d].pos,
                            "compiler.err.abstract.cant.be.instantiated",
                            vec![cname.clone()],
                            format!("{cname} is abstract; cannot be instantiated"),
                        );
                    }
                }
            }
        }
    }
    let cflags = ctx.syms[csym].flags;
    if (cflags & (flags::ABSTRACT | flags::INTERFACE)) == 0
        && let Some(unimpl) = types::first_unimplemented_abstract(ctx, csym)
    {
        let cname = sym_display_name(ctx, csym);
        let mname = method_display_name(ctx, unimpl);
        let oname = ctx.syms[unimpl]
            .owner
            .map_or_else(String::new, |o| sym_display_name(ctx, o));
        ctx.log.error(
            pos,
            "compiler.err.does.not.override.abstract",
            vec![cname.clone(), mname.clone(), oname.clone()],
            format!(
                "{cname} is not abstract and does not override abstract method {mname} in {oname}"
            ),
        );
    }

    // 4b. Check `@FunctionalInterface` validity (`Check.checkFunctionalInterface`).
    check_functional_interface(ctx, pos, csym, cdef_opt);

    // 5. Check inherited method erasure clashes across closure.
    check_inherited_clashes(ctx, pos, csym, &method_positions);

    // 6. AST-based class checks: cyclic annotation elements, method bodies, `@SafeVarargs`,
    //    Javadoc `@deprecated`, deprecated type references, and type annotations.
    if let (Some(cenv), Some(cdef)) = (cenv_opt, cdef_opt) {
        if (cflags & flags::ANNOTATION) != 0 {
            check_non_cyclic_elements(ctx, cdef, csym);
        }
        check_class_decl_members(ctx, cdef, cenv, csym);
        annotate::organize_type_annotations_signatures_class(ctx, cdef, cenv, csym);
    }
}

fn check_sealed_class(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    csym: SymId,
    cdef_opt: Option<TreeId>,
) {
    let cflags = ctx.syms[csym].flags;
    let cty = ctx.syms[csym].ty;

    // A non-sealed class/interface must not declare a `permits` clause (`Attr.java:5445`).
    if (cflags & flags::SEALED) == 0 {
        let has_permits = cdef_opt.is_some_and(|cdef| {
            matches!(
                &ctx.trees[cdef].kind,
                TreeKind::ClassDecl { permitting, .. } if !permitting.is_empty()
            )
        });
        if has_permits {
            let cname = sym_display_name(ctx, csym);
            ctx.log.error(
                pos,
                "compiler.err.invalid.permits.clause",
                vec![format!("(compiler.misc.must.be.sealed: {cname})")],
                format!("invalid permits clause: {cname} must be sealed"),
            );
        }
    }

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
    // permitted subclass must directly extend/implement csym (and be in the same package
    // when in the unnamed module, JLS §8.1.6).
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
        let c_pkg = packge(ctx, csym);
        let in_unnamed_module = c_pkg.is_some_and(|p| {
            matches!(
                &ctx.syms[p].detail,
                SymKind::Package(pd)
                    if pd.modle.is_none() || pd.modle == Some(ctx.symtab.unnamed_module)
            )
        });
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
            if in_unnamed_module && packge(ctx, psub) != c_pkg {
                let pname = sym_display_name(ctx, psub);
                let cname = sym_display_name(ctx, csym);
                ctx.log.error(
                    pos,
                    "compiler.err.class.in.unnamed.module.cant.extend.sealed.in.diff.package",
                    vec![pname.clone(), cname.clone()],
                    format!(
                        "class {pname} in unnamed module cannot extend sealed class {cname} in a different package"
                    ),
                );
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

/// Check that `ty` does not inherit the same parameterized interface with different type arguments
/// (`Check.checkClassBounds`).
fn check_class_bounds(ctx: &mut CompilerContext<'_>, pos: Pos, ty: TypeId) {
    let mut seen: HashMap<SymId, TypeId> = HashMap::new();
    let mut visited: HashSet<SymId> = HashSet::new();
    check_class_bounds_rec(ctx, pos, ty, &mut seen, &mut visited, 0);
}

fn check_class_bounds_rec(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    ty: TypeId,
    seen: &mut HashMap<SymId, TypeId>,
    visited: &mut HashSet<SymId>,
    depth: usize,
) {
    if depth >= 64 || types::is_erroneous(ctx, ty) {
        return;
    }
    if let Some(tsym) = ctx.types[ty].tsym
        && !visited.insert(tsym)
    {
        return;
    }
    let ty_is_class = ctx.types[ty].tag == TypeTag::Class;
    for it in types::interfaces(ctx, ty) {
        if ty_is_class && ctx.types[it].tag != TypeTag::Class {
            continue;
        }
        let Some(isym) = ctx.types[it].tsym else {
            continue;
        };
        if let Some(oldit) = seen.insert(isym, it) {
            let oldparams = types::all_params(ctx, oldit);
            let newparams = types::all_params(ctx, it);
            let equiv = oldparams.len() == newparams.len()
                && types::contains_type_equivalents(ctx, &oldparams, &newparams);
            if !equiv {
                let iname = sym_display_name(ctx, isym);
                let old_s = oldparams
                    .iter()
                    .map(|&t| type_display_name(ctx, t))
                    .collect::<Vec<_>>()
                    .join(",");
                let new_s = newparams
                    .iter()
                    .map(|&t| type_display_name(ctx, t))
                    .collect::<Vec<_>>()
                    .join(",");
                ctx.log.error(
                    pos,
                    "compiler.err.cant.inherit.diff.arg",
                    vec![iname.clone(), old_s.clone(), new_s.clone()],
                    format!(
                        "{iname} cannot be inherited with different arguments: <{old_s}> and <{new_s}>"
                    ),
                );
            }
        } else {
            check_class_bounds_rec(ctx, pos, it, seen, visited, depth + 1);
        }
    }
    let st = types::supertype(ctx, ty);
    if ty_is_class && ctx.types[st].tag != TypeTag::Class {
        return;
    }
    if st != ctx.symtab.no_type && st != ty {
        check_class_bounds_rec(ctx, pos, st, seen, visited, depth + 1);
    }
}

/// Check that all abstract methods inherited from supertypes have mutually compatible return types
/// (`Check.checkCompatibleSupertypes` / `firstIncompatibility`).
fn check_compatible_supertypes(ctx: &mut CompilerContext<'_>, pos: Pos, site: TypeId) {
    let Some(site_sym) = ctx.types[site].tsym else {
        return;
    };
    let mut supertypes = types::interfaces(ctx, site);
    let st = types::supertype(ctx, site);
    if ctx.types[st].tag == TypeTag::Class
        && ctx.types[st]
            .tsym
            .is_some_and(|s| (ctx.syms[s].flags & flags::ABSTRACT) != 0)
    {
        supertypes.insert(0, st);
    }
    for i in 0..supertypes.len() {
        for j in 0..i {
            if !check_compatible_abstracts(ctx, pos, supertypes[i], supertypes[j], site, site_sym) {
                return;
            }
        }
    }
}

fn collect_supertype_map(
    ctx: &mut CompilerContext<'_>,
    ty: TypeId,
    skip: Option<&HashMap<SymId, TypeId>>,
    out: &mut HashMap<SymId, TypeId>,
    depth: usize,
) {
    if depth >= 64 || ctx.types[ty].tag != TypeTag::Class {
        return;
    }
    let Some(tsym) = ctx.types[ty].tsym else {
        return;
    };
    if skip.is_some_and(|sk| sk.contains_key(&tsym)) || out.contains_key(&tsym) {
        return;
    }
    out.insert(tsym, ty);
    let st = types::supertype(ctx, ty);
    if st != ctx.symtab.no_type && st != ty {
        collect_supertype_map(ctx, st, skip, out, depth + 1);
    }
    for itf in types::interfaces(ctx, ty) {
        collect_supertype_map(ctx, itf, skip, out, depth + 1);
    }
}

fn check_compatible_abstracts(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    t1: TypeId,
    t2: TypeId,
    site: TypeId,
    site_sym: SymId,
) -> bool {
    let mut map1: HashMap<SymId, TypeId> = HashMap::new();
    collect_supertype_map(ctx, t1, None, &mut map1, 0);
    let mut map2: HashMap<SymId, TypeId> = HashMap::new();
    collect_supertype_map(ctx, t2, Some(&map1), &mut map2, 0);

    for (&sym3, &t3) in &map1 {
        ctx.complete(sym3);
        let scope3 = match &ctx.syms[sym3].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        };
        let Some(sc3) = scope3 else { continue };
        let members3 = ctx.scopes.local_symbols(sc3);
        for s1 in members3 {
            if ctx.syms[s1].kind != Kind::Mth
                || ctx.syms[s1].name == ctx.names.init
                || ctx.syms[s1].name == ctx.names.clinit
                || (ctx.syms[s1].flags
                    & (flags::SYNTHETIC | flags::BRIDGE | flags::PRIVATE | flags::STATIC))
                    != 0
                || !types::is_inherited_in(ctx, s1, site_sym)
            {
                continue;
            }
            if let Some(impl_m) = types::implementation(ctx, s1, site_sym, false)
                && (ctx.syms[impl_m].flags & flags::ABSTRACT) == 0
            {
                continue;
            }
            let s1_name = ctx.syms[s1].name;
            let mut st1_opt: Option<TypeId> = None;
            for (&sym4, &t4) in &map2 {
                ctx.complete(sym4);
                let scope4 = match &ctx.syms[sym4].detail {
                    SymKind::Class(c) => c.members_field,
                    _ => None,
                };
                let Some(sc4) = scope4 else { continue };
                for s2 in ctx.scopes.get_symbols_by_name(sc4, s1_name) {
                    if s1 == s2
                        || ctx.syms[s2].kind != Kind::Mth
                        || (ctx.syms[s2].flags
                            & (flags::SYNTHETIC | flags::BRIDGE | flags::PRIVATE | flags::STATIC))
                            != 0
                        || !types::is_inherited_in(ctx, s2, site_sym)
                    {
                        continue;
                    }
                    let st1 = *st1_opt.get_or_insert_with(|| types::member_type(ctx, t3, s1));
                    let st2 = types::member_type(ctx, t4, s2);
                    if types::override_equivalent(ctx, st1, st2) {
                        let tv1 = types::type_args(ctx, st1);
                        let tv2 = types::type_args(ctx, st2);
                        let rt1 = types::return_type(ctx, st1);
                        let rt2 = if tv1.len() == tv2.len() && !tv1.is_empty() {
                            types::subst(ctx, types::return_type(ctx, st2), &tv2, &tv1)
                        } else {
                            types::return_type(ctx, st2)
                        };
                        let mut ignored1 = false;
                        let mut ignored2 = false;
                        let compat = types::is_same_type(ctx, rt1, rt2)
                            || (!types::is_primitive_or_void(ctx, rt1)
                                && !types::is_primitive_or_void(ctx, rt2)
                                && (types::covariant_return_type(ctx, rt1, rt2, &mut ignored1)
                                    || types::covariant_return_type(ctx, rt2, rt1, &mut ignored2)))
                            || has_common_overrider_in(ctx, s1, s2, site);
                        if !compat {
                            let t3_s = type_display_name(ctx, t3);
                            let t4_s = type_display_name(ctx, t4);
                            let mname = ctx.names.as_str(s1_name).to_owned();
                            let params_s = types::param_types(ctx, st2)
                                .into_iter()
                                .map(|p| type_display_name(ctx, p))
                                .collect::<Vec<_>>()
                                .join(",");
                            ctx.log.error(
                                pos,
                                "compiler.err.types.incompatible",
                                vec![
                                    t3_s.clone(),
                                    t4_s.clone(),
                                    format!(
                                        "(compiler.misc.incompatible.diff.ret: {mname}, {params_s})"
                                    ),
                                ],
                                format!(
                                    "types {t3_s} and {t4_s} are incompatible; both define {mname}({params_s}), but with unrelated return types"
                                ),
                            );
                            return false;
                        }
                    }
                }
            }
        }
    }
    true
}

fn has_common_overrider_in(
    ctx: &mut CompilerContext<'_>,
    s1: SymId,
    s2: SymId,
    site: TypeId,
) -> bool {
    let st1 = types::member_type(ctx, site, s1);
    let st2 = types::member_type(ctx, site, s2);
    let name = ctx.syms[s1].name;
    let mut sups: HashMap<SymId, TypeId> = HashMap::new();
    collect_supertype_map(ctx, site, None, &mut sups, 0);
    for &sup_sym in sups.keys() {
        let scope = match &ctx.syms[sup_sym].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        };
        let Some(sc) = scope else { continue };
        for s3 in ctx.scopes.get_symbols_by_name(sc, name) {
            if s3 == s1
                || s3 == s2
                || ctx.syms[s3].kind != Kind::Mth
                || (ctx.syms[s3].flags & (flags::BRIDGE | flags::SYNTHETIC)) != 0
            {
                continue;
            }
            let st3 = types::member_type(ctx, site, s3);
            let mut w1 = false;
            let mut w2 = false;
            if types::override_equivalent(ctx, st3, st1)
                && types::override_equivalent(ctx, st3, st2)
                && types::return_type_substitutable(ctx, st3, st1, &mut w1)
                && types::return_type_substitutable(ctx, st3, st2, &mut w2)
            {
                return true;
            }
        }
    }
    false
}

/// Check for unrelated default/abstract interface method clashes (`Check.checkDefaultMethodClashes`).
fn check_default_method_clashes(ctx: &mut CompilerContext<'_>, pos: Pos, site: TypeId) {
    let Some(site_sym) = ctx.types[site].tsym else {
        return;
    };
    let all_syms = types::members_closure_symbols(ctx, site, false);
    let mut reported_names: HashSet<NameId> = HashSet::new();
    for m in all_syms {
        if ctx.syms[m].kind != Kind::Mth
            || (ctx.syms[m].flags & flags::DEFAULT) == 0
            || ctx.syms[m].name == ctx.names.init
            || !types::is_inherited_in(ctx, m, site_sym)
        {
            continue;
        }
        let prov = types::interface_candidates(ctx, site, m);
        if prov.len() > 1 {
            let mut defaults = Vec::new();
            let mut abstracts = Vec::new();
            for p in prov {
                let pf = ctx.syms[p].flags;
                if (pf & flags::DEFAULT) != 0 {
                    defaults.push(p);
                } else if (pf & flags::ABSTRACT) != 0 {
                    abstracts.push(p);
                }
            }
            if !defaults.is_empty() && defaults.len() + abstracts.len() >= 2 {
                let mname_id = ctx.syms[m].name;
                if !reported_names.insert(mname_id) {
                    continue;
                }
                let s1 = defaults[0];
                let s2 = if defaults.len() > 1 {
                    defaults[1]
                } else {
                    abstracts[0]
                };
                let loc1 = sym_location_name(ctx, s1);
                let loc2 = sym_location_name(ctx, s2);
                let mname = ctx.names.as_str(mname_id).to_owned();
                let m_member_ty = types::member_type(ctx, site, m);
                let params_s = types::param_types(ctx, m_member_ty)
                    .into_iter()
                    .map(|p| type_display_name(ctx, p))
                    .collect::<Vec<_>>()
                    .join(",");
                let frag_key = if defaults.len() > 1 {
                    "compiler.misc.incompatible.unrelated.defaults"
                } else {
                    "compiler.misc.incompatible.abstract.default"
                };
                ctx.log.error(
                    pos,
                    "compiler.err.types.incompatible",
                    vec![
                        loc1.clone(),
                        loc2.clone(),
                        format!(
                            "({frag_key}: {}, {}, {mname}, {params_s}, {loc1}, {loc2})",
                            kind_name(ctx, site_sym),
                            type_display_name(ctx, site)
                        ),
                    ],
                    format!(
                        "{} inherits unrelated defaults for {mname}({params_s}) from types {loc1} and {loc2}",
                        sym_display_name(ctx, site_sym)
                    ),
                );
            }
        }
    }
}

/// Check that inherited methods implementing abstract superinterface methods conform to them
/// (`Check.checkImplementations`).
fn check_implementations(ctx: &mut CompilerContext<'_>, pos: Pos, csym: SymId) {
    let cty = ctx.syms[csym].ty;
    let c_is_intf = (ctx.syms[csym].flags & flags::INTERFACE) != 0;
    let closure = types::closure(ctx, cty);
    for sup_ty in closure {
        let Some(lc) = ctx.types[sup_ty].tsym else {
            continue;
        };
        if (ctx.syms[lc].flags & flags::ABSTRACT) == 0 {
            continue;
        }
        ctx.complete(lc);
        let scope = match &ctx.syms[lc].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        };
        let Some(sc) = scope else { continue };
        for sym in ctx.scopes.local_symbols(sc) {
            if ctx.syms[sym].kind != Kind::Mth
                || (ctx.syms[sym].flags & (flags::STATIC | flags::ABSTRACT)) != flags::ABSTRACT
            {
                continue;
            }
            let Some(impl_m) = types::implementation(ctx, sym, csym, false) else {
                continue;
            };
            if impl_m == sym || ctx.syms[impl_m].owner == Some(csym) {
                continue;
            }
            let impl_owner_is_intf = ctx.syms[impl_m]
                .owner
                .is_some_and(|o| (ctx.syms[o].flags & flags::INTERFACE) != 0);
            if impl_owner_is_intf != c_is_intf {
                continue;
            }
            let m_flags = ctx.syms[impl_m].flags;
            let o_flags = ctx.syms[sym].flags;
            if (m_flags & (flags::SYNTHETIC | flags::BRIDGE)) != 0
                || (o_flags & flags::SYNTHETIC) != 0
            {
                continue;
            }
            if (m_flags & flags::STATIC) != 0 && (o_flags & flags::STATIC) == 0 {
                let frag = cannot_override_frag(ctx, impl_m, sym);
                ctx.log.error(
                    pos,
                    "compiler.err.override.static",
                    vec![frag],
                    format!(
                        "static method {} cannot hide instance method from {}",
                        ctx.names.as_str(ctx.syms[impl_m].name),
                        sym_display_name(ctx, lc)
                    ),
                );
                continue;
            }
            if access_rank(m_flags) < access_rank(o_flags) {
                let frag = cannot_override_frag(ctx, impl_m, sym);
                let req_acc = if (o_flags & flags::ACCESS_FLAGS) == 0 {
                    "package".to_owned()
                } else {
                    format_flags(o_flags & flags::ACCESS_FLAGS)
                };
                ctx.log.error(
                    pos,
                    "compiler.err.override.weaker.access",
                    vec![frag, req_acc],
                    format!(
                        "{} cannot implement {} in {}: attempting to assign weaker access privileges",
                        ctx.names.as_str(ctx.syms[impl_m].name),
                        ctx.names.as_str(ctx.syms[sym].name),
                        sym_display_name(ctx, lc)
                    ),
                );
            }
        }
    }
}

/// Check `@FunctionalInterface` annotated interfaces have a valid single abstract method and are
/// not `sealed` (`Check.checkFunctionalInterface`).
fn check_functional_interface(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    csym: SymId,
    cdef_opt: Option<TreeId>,
) {
    let fi_tsym = ctx.types[ctx.symtab.functional_interface_type].tsym;
    if fi_tsym.is_none() {
        return;
    }
    let has_fi = ctx.syms[csym]
        .metadata
        .attributes
        .iter()
        .any(|c| ctx.types[c.ty].tsym == fi_tsym);
    if !has_fi {
        return;
    }
    let cflags = ctx.syms[csym].flags;
    if (cflags & flags::INTERFACE) == 0 || (cflags & flags::ANNOTATION) != 0 {
        return;
    }
    let is_sealed = (cflags & flags::SEALED) != 0;
    let has_sam = !is_sealed && types::find_descriptor_symbol(ctx, csym).is_some();
    if !has_sam {
        let ann_pos = cdef_opt
            .and_then(|cdef| {
                let TreeKind::ClassDecl { mods, .. } = ctx.trees[cdef].kind else {
                    return None;
                };
                let TreeKind::Modifiers {
                    ref annotations, ..
                } = ctx.trees[mods].kind
                else {
                    return None;
                };
                annotations.iter().find_map(|&a| {
                    ctx.trees[a]
                        .ty
                        .and_then(|t| ctx.types[t].tsym)
                        .filter(|&s| Some(s) == fi_tsym)
                        .map(|_| ctx.trees[a].pos)
                })
            })
            .unwrap_or(pos);
        let cname = sym_display_name(ctx, csym);
        ctx.log.error(
            ann_pos,
            "compiler.err.bad.functional.intf.anno.1",
            vec![format!("(compiler.misc.not.a.functional.intf: {cname})")],
            format!(
                "Unexpected @FunctionalInterface annotation: {cname} is not a functional interface"
            ),
        );
    }
}

fn check_member_overrides(
    ctx: &mut CompilerContext<'_>,
    class_pos: Pos,
    csym: SymId,
    method_positions: &HashMap<SymId, Pos>,
    method_trees: &HashMap<SymId, TreeId>,
) {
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

    let class_lint = effective_lint(ctx, csym);
    let closure = types::closure(ctx, cty);
    let override_tsym = ctx.types[ctx.symtab.override_type].tsym;
    let has_erroneous_super = closure.iter().any(|&st| types::is_erroneous(ctx, st));
    let record_accessors: HashSet<SymId> = if (ctx.syms[csym].flags & flags::RECORD) != 0 {
        match &ctx.syms[csym].detail {
            SymKind::Class(cd) => cd
                .record_components
                .iter()
                .filter_map(|&rc| match &ctx.syms[rc].detail {
                    SymKind::Var(vd) => vd.accessor,
                    _ => None,
                })
                .collect(),
            _ => HashSet::new(),
        }
    } else {
        HashSet::new()
    };

    for m in methods {
        let m_flags = ctx.syms[m].flags;
        let m_name = ctx.syms[m].name;
        let pos = method_positions.get(&m).copied().unwrap_or(class_pos);
        let explicit_override = override_tsym.is_some()
            && ctx.syms[m]
                .metadata
                .attributes
                .iter()
                .any(|c| ctx.types[c.ty].tsym == override_tsym);

        if (m_flags & flags::PRIVATE) != 0 && (m_flags & flags::STATIC) != 0 {
            if explicit_override && !has_erroneous_super {
                let err_pos =
                    override_annotation_pos(ctx, method_trees.get(&m).copied(), override_tsym)
                        .unwrap_or(pos);
                ctx.log.error(
                    err_pos,
                    "compiler.err.static.methods.cannot.be.annotated.with.override",
                    Vec::new(),
                    "static methods cannot be annotated with @Override".to_owned(),
                );
            }
            continue;
        }
        let m_lint = effective_lint(ctx, m);
        let mut overrode_any = false;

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
            let sup_is_intf = (ctx.syms[sup_sym].flags & flags::INTERFACE) != 0;
            for other in sup_methods {
                if ctx.syms[other].kind != Kind::Mth {
                    continue;
                }
                let other_flags = ctx.syms[other].flags;
                if (other_flags & flags::PRIVATE) != 0
                    || (sup_is_intf && (other_flags & flags::STATIC) != 0)
                {
                    continue;
                }
                let m_ty = types::member_type(ctx, cty, m);
                let o_ty = types::member_type(ctx, cty, other);
                if !types::is_subsignature(ctx, m_ty, o_ty) {
                    // Check override erasure clash (`Check.checkOverrideClashes`, JLS §8.4.8.3):
                    // `m` does not override `other`, yet both have the same erased parameter types!
                    if (other_flags & (flags::SYNTHETIC | flags::BRIDGE)) == 0
                        && types::is_inherited_in(ctx, other, csym)
                        && (ctx.syms[m].flags & flags::CLASH) == 0
                    {
                        let e_m = types::erasure(ctx, m_ty);
                        let e_o = types::erasure(ctx, o_ty);
                        if types::has_same_args(ctx, e_m, e_o) {
                            ctx.syms[m].flags |= flags::CLASH;
                            let m_params: Vec<String> = types::param_types(ctx, m_ty)
                                .into_iter()
                                .map(|p| type_display_name(ctx, p))
                                .collect();
                            let o_params: Vec<String> = types::param_types(ctx, o_ty)
                                .into_iter()
                                .map(|p| type_display_name(ctx, p))
                                .collect();
                            let mname = ctx.names.as_str(m_name).to_owned();
                            let m_loc = sym_location_name(ctx, m);
                            let o_loc = sym_location_name(ctx, other);
                            let m_params_str = m_params.join(",");
                            let o_params_str = o_params.join(",");
                            ctx.log.error(
                                pos,
                                "compiler.err.name.clash.same.erasure.no.override",
                                vec![
                                    mname.clone(),
                                    m_params_str.clone(),
                                    m_loc.clone(),
                                    mname.clone(),
                                    o_params_str.clone(),
                                    o_loc.clone(),
                                ],
                                format!(
                                    "name clash: {mname}({m_params_str}) in {m_loc} and {mname}({o_params_str}) in {o_loc} have the same erasure, yet neither overrides the other"
                                ),
                            );
                        }
                    }
                    continue;
                }
                if !types::overrides_ex(ctx, m, other, csym, false, true) {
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
                if !m_static {
                    overrode_any = true;
                }
                // Check final override
                if (other_flags & flags::FINAL) != 0 {
                    let mname = ctx.names.as_str(m_name).to_owned();
                    let oname = sym_display_name(ctx, sup_sym);
                    ctx.log.error(
                        pos,
                        "compiler.err.override.meth",
                        vec![mname.clone(), oname.clone()],
                        format!("{mname} cannot override final method in {oname}"),
                    );
                    continue;
                }
                // Check weaker access privileges
                if access_rank(m_flags) < access_rank(other_flags) {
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
                    continue;
                }
                // Check return type substitutability (including unchecked return type warning)
                let mut warn_ret = false;
                if !types::return_type_substitutable(ctx, m_ty, o_ty, &mut warn_ret) {
                    let mtvars = match &ctx.types[m_ty].kind {
                        TypeKind::ForAll { tvars, .. } => tvars.clone(),
                        _ => Vec::new(),
                    };
                    let otvars = match &ctx.types[o_ty].kind {
                        TypeKind::ForAll { tvars, .. } => tvars.clone(),
                        _ => Vec::new(),
                    };
                    let mtres_ty = types::return_type(ctx, m_ty);
                    let otres_raw = types::return_type(ctx, o_ty);
                    let otres_ty = if !otvars.is_empty() && otvars.len() == mtvars.len() {
                        types::subst(ctx, otres_raw, &otvars, &mtvars)
                    } else {
                        otres_raw
                    };
                    let mtres = type_display_name(ctx, mtres_ty);
                    let otres = type_display_name(ctx, otres_ty);
                    let frag = if m_static && o_static {
                        cant_hide_frag(ctx, m, other)
                    } else {
                        cannot_override_frag(ctx, m, other)
                    };
                    ctx.log.error(
                        pos,
                        "compiler.err.override.incompatible.ret",
                        vec![frag, mtres.clone(), otres.clone()],
                        format!("return type {mtres} is not compatible with {otres}"),
                    );
                    continue;
                }
                // Match javac: `Check.checkImplementations` checks overriding of `ABSTRACT`
                // methods under the enclosing class's lint context (so `@SuppressWarnings("unchecked")`
                // on the implementing method alone does not suppress `override.unchecked.ret`),
                // whereas `Check.checkOverride(env, tree, m)` checks non-abstract overrides under
                // `m`'s lint context (`Check.java:1844, 2170, 2534`).
                let override_lint = if (other_flags & flags::ABSTRACT) != 0 {
                    class_lint
                } else {
                    m_lint
                };
                if warn_ret {
                    let mtres = type_display_name(ctx, types::return_type(ctx, m_ty));
                    let otres = type_display_name(ctx, types::return_type(ctx, o_ty));
                    let frag = unchecked_overrides_frag(ctx, m, other);
                    warn_unchecked(
                        ctx,
                        pos,
                        override_lint,
                        "compiler.warn.override.unchecked.ret",
                        vec![frag, mtres.clone(), otres.clone()],
                        format!(
                            "return type requires unchecked conversion from {mtres} to {otres}"
                        ),
                    );
                }

                // Check unchecked throws conversion when overriding generic method (`Check.java:1850-1863`).
                check_override_throws(ctx, pos, m, other, m_ty, o_ty, override_lint);

                // Warn if a deprecated method is overridden by a non-deprecated one (`Check.java:1880-1887`).
                if !is_deprecated_override_ignorable(ctx, other, csym) {
                    check_deprecated(ctx, pos, m, other, m_lint);
                }
            }
        }

        // Validate `@Override` annotation (`Check.java:2146-2163`).
        if explicit_override
            && !overrode_any
            && !has_erroneous_super
            && !record_accessors.contains(&m)
            && !types::overrides_object_method(ctx, csym, m)
        {
            let err_pos =
                override_annotation_pos(ctx, method_trees.get(&m).copied(), override_tsym)
                    .unwrap_or(pos);
            if (m_flags & flags::STATIC) != 0 {
                ctx.log.error(
                    err_pos,
                    "compiler.err.static.methods.cannot.be.annotated.with.override",
                    Vec::new(),
                    "static methods cannot be annotated with @Override".to_owned(),
                );
            } else {
                ctx.log.error(
                    err_pos,
                    "compiler.err.method.does.not.override.superclass",
                    Vec::new(),
                    "method does not override or implement a method from a supertype".to_owned(),
                );
            }
        }
    }
}

fn override_annotation_pos(
    ctx: &CompilerContext<'_>,
    mtree: Option<TreeId>,
    override_tsym: Option<SymId>,
) -> Option<Pos> {
    let mtree = mtree?;
    let override_tsym = override_tsym?;
    let TreeKind::MethodDecl { mods, .. } = ctx.trees[mtree].kind else {
        return None;
    };
    let TreeKind::Modifiers {
        ref annotations, ..
    } = ctx.trees[mods].kind
    else {
        return None;
    };
    annotations.iter().find_map(|&a| {
        ctx.trees[a]
            .ty
            .and_then(|t| ctx.types[t].tsym)
            .filter(|&s| s == override_tsym)
            .map(|_| ctx.trees[a].pos)
    })
}

/// Check throws compatibility / unchecked throws warning on method overrides
/// (`Check.checkOverride` lines 1850-1863).
fn check_override_throws(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    m: SymId,
    other: SymId,
    m_ty: TypeId,
    o_ty: TypeId,
    lint: Lint,
) {
    let o_thrown = types::thrown_types(ctx, o_ty);
    let m_thrown = types::thrown_types(ctx, m_ty);
    if m_thrown.is_empty() && o_thrown.is_empty() {
        return;
    }

    // Substitute `other`'s type variables with `m`'s type variables when both are generic.
    let m_tvars = match &ctx.types[m_ty].kind {
        TypeKind::ForAll { tvars, .. } => tvars.clone(),
        _ => Vec::new(),
    };
    let o_tvars = match &ctx.types[o_ty].kind {
        TypeKind::ForAll { tvars, .. } => tvars.clone(),
        _ => Vec::new(),
    };
    let subst_o_thrown: Vec<TypeId> = if !o_tvars.is_empty() && o_tvars.len() == m_tvars.len() {
        o_thrown
            .iter()
            .map(|&t| types::subst(ctx, t, &o_tvars, &m_tvars))
            .collect()
    } else {
        o_thrown.clone()
    };

    // Unchecked throws when overriding a generic method with a non-generic raw-like signature
    // whose overridden throws clause contains a type variable from `other`.
    if m_tvars.is_empty() && !o_tvars.is_empty() {
        let has_tvar_throw = o_thrown
            .iter()
            .any(|&t| ctx.types[t].tag == TypeTag::TypeVar);
        if has_tvar_throw && m_thrown.is_empty() {
            // Check return type or throws unchecked (e.g. `abstract <T extends Exception> T make() throws T;`
            // overridden by `RuntimeException make()`).
            let m_ret = types::return_type(ctx, m_ty);
            let o_ret = types::return_type(ctx, o_ty);
            if ctx.types[o_ret].tag == TypeTag::TypeVar && !types::is_same_type(ctx, m_ret, o_ret) {
                let m_ret_s = type_display_name(ctx, m_ret);
                let o_ret_s = type_display_name(ctx, o_ret);
                warn_unchecked(
                    ctx,
                    pos,
                    lint,
                    "compiler.warn.override.unchecked.ret",
                    vec![method_display_name(ctx, m), m_ret_s, o_ret_s],
                    "return type requires unchecked conversion".to_owned(),
                );
            }
        }
    }

    // Check if any checked exception in `m_thrown` is unhandled by `subst_o_thrown` (unerased)
    // or by `erasure(subst_o_thrown)` (`Check.java:1850-1863`).
    let erased_o: Vec<TypeId> = subst_o_thrown
        .iter()
        .map(|&t| types::erasure(ctx, t))
        .collect();
    let mut first_unhandled_unerased: Option<TypeId> = None;
    let mut first_unhandled_erased: Option<TypeId> = None;
    for &exc in &m_thrown {
        if is_unchecked_exception(ctx, exc) {
            continue;
        }
        let handled_unerased = subst_o_thrown
            .iter()
            .any(|&ot| types::is_subtype(ctx, exc, ot));
        if !handled_unerased {
            if first_unhandled_unerased.is_none() {
                first_unhandled_unerased = Some(exc);
            }
            let handled_erased = erased_o.iter().any(|&ot| types::is_subtype(ctx, exc, ot));
            if !handled_erased && first_unhandled_erased.is_none() {
                first_unhandled_erased = Some(exc);
            }
        }
    }
    if let Some(exc) = first_unhandled_erased {
        let exc_s = type_display_name(ctx, first_unhandled_unerased.unwrap_or(exc));
        let frag = cannot_override_frag(ctx, m, other);
        ctx.log.error(
            pos,
            "compiler.err.override.meth.doesnt.throw",
            vec![frag, exc_s.clone()],
            format!("overridden method does not throw {exc_s}"),
        );
    } else if let Some(exc) = first_unhandled_unerased {
        let exc_s = type_display_name(ctx, exc);
        let frag = cannot_override_frag(ctx, m, other);
        warn_unchecked(
            ctx,
            pos,
            lint,
            "compiler.warn.override.unchecked.thrown",
            vec![frag, exc_s.clone()],
            format!("overridden method does not throw {exc_s}"),
        );
    }
}

/// Port of `Check.cannotOverride` (`Check.java:1698-1708`).
fn cannot_override_frag(ctx: &CompilerContext<'_>, m: SymId, other: SymId) -> String {
    let m_disp = method_display_name(ctx, m);
    let m_owner = ctx.syms[m]
        .owner
        .map_or_else(String::new, |o| sym_display_name(ctx, o));
    let o_disp = method_display_name(ctx, other);
    let o_owner = ctx.syms[other]
        .owner
        .map_or_else(String::new, |o| sym_display_name(ctx, o));
    let other_is_intf = ctx.syms[other]
        .owner
        .is_some_and(|o| (ctx.syms[o].flags & flags::INTERFACE) != 0);
    let m_is_intf = ctx.syms[m]
        .owner
        .is_some_and(|o| (ctx.syms[o].flags & flags::INTERFACE) != 0);
    let key = if !other_is_intf {
        "compiler.misc.cant.override"
    } else if !m_is_intf {
        "compiler.misc.cant.implement"
    } else {
        "compiler.misc.clashes.with"
    };
    format!("({key}: {m_disp}, {m_owner}, {o_disp}, {o_owner})")
}

/// Port of `Fragments.CantHide(m, m.location(), other, other.location())` (`Check.java:1834`).
fn cant_hide_frag(ctx: &CompilerContext<'_>, m: SymId, other: SymId) -> String {
    let m_disp = method_display_name(ctx, m);
    let m_owner = ctx.syms[m]
        .owner
        .map_or_else(String::new, |o| sym_display_name(ctx, o));
    let o_disp = method_display_name(ctx, other);
    let o_owner = ctx.syms[other]
        .owner
        .map_or_else(String::new, |o| sym_display_name(ctx, o));
    format!("(compiler.misc.cant.hide: {m_disp}, {m_owner}, {o_disp}, {o_owner})")
}

/// Port of `Check.uncheckedOverrides` (`Check.java:1715-1725`).
fn unchecked_overrides_frag(ctx: &CompilerContext<'_>, m: SymId, other: SymId) -> String {
    let m_disp = method_display_name(ctx, m);
    let m_owner = ctx.syms[m]
        .owner
        .map_or_else(String::new, |o| sym_display_name(ctx, o));
    let o_disp = method_display_name(ctx, other);
    let o_owner = ctx.syms[other]
        .owner
        .map_or_else(String::new, |o| sym_display_name(ctx, o));
    let other_is_intf = ctx.syms[other]
        .owner
        .is_some_and(|o| (ctx.syms[o].flags & flags::INTERFACE) != 0);
    let m_is_intf = ctx.syms[m]
        .owner
        .is_some_and(|o| (ctx.syms[o].flags & flags::INTERFACE) != 0);
    let key = if !other_is_intf {
        "compiler.misc.unchecked.override"
    } else if !m_is_intf {
        "compiler.misc.unchecked.implement"
    } else {
        "compiler.misc.unchecked.clash.with"
    };
    format!("({key}: {m_disp}, {m_owner}, {o_disp}, {o_owner})")
}

fn is_unchecked_exception(ctx: &mut CompilerContext<'_>, exc: TypeId) -> bool {
    let rt = ctx.symtab.runtime_exception_type;
    let err = ctx.symtab.error_type;
    types::is_subtype(ctx, exc, rt) || types::is_subtype(ctx, exc, err)
}

/// Port of `Check.isDeprecatedOverrideIgnorable` (lines 1908-1928).
fn is_deprecated_override_ignorable(
    ctx: &mut CompilerContext<'_>,
    other: SymId,
    origin: SymId,
) -> bool {
    let Some(mc) = other_encl_class(ctx, other) else {
        return true;
    };
    let origin_ty = ctx.syms[origin].ty;
    let st = types::supertype(ctx, origin_ty);
    if ctx.types[st].tag != TypeTag::Class {
        return true;
    }
    let Some(st_sym) = ctx.types[st].tsym else {
        return true;
    };
    let stimpl = types::implementation(ctx, other, st_sym, false);
    if (ctx.syms[mc].flags & flags::INTERFACE) != 0 {
        let intfs = types::interfaces(ctx, origin_ty);
        let direct_intf = intfs.iter().any(|&it| ctx.types[it].tsym == Some(mc));
        if direct_intf { false } else { stimpl.is_some() }
    } else {
        stimpl != Some(other)
    }
}

fn other_encl_class(ctx: &CompilerContext<'_>, sym: SymId) -> Option<SymId> {
    encl_class(ctx, sym)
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

fn check_inherited_clashes(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    csym: SymId,
    method_positions: &HashMap<SymId, Pos>,
) {
    let cty = ctx.syms[csym].ty;
    let all_syms = types::members_closure_symbols(ctx, cty, false);
    let mut by_name: HashMap<NameId, Vec<SymId>> = HashMap::new();
    for s in all_syms {
        let sflags = ctx.syms[s].flags;
        let is_intf_static = (sflags & flags::STATIC) != 0
            && ctx.syms[s]
                .owner
                .is_some_and(|o| o != csym && (ctx.syms[o].flags & flags::INTERFACE) != 0);
        if ctx.syms[s].kind == Kind::Mth
            && ctx.syms[s].name != ctx.names.init
            && ctx.syms[s].name != ctx.names.clinit
            && (sflags & (flags::PRIVATE | flags::SYNTHETIC | flags::BRIDGE)) == 0
            && !is_intf_static
        {
            by_name.entry(ctx.syms[s].name).or_default().push(s);
        }
    }
    for (name, list) in by_name {
        if list.len() < 2 {
            continue;
        }
        // Check bridge-method erasure clashes (`Check.checkOverrideClashes`,
        // `compiler.err.name.clash.same.erasure.no.override.1`): when `m` in `csym` overrides
        // `sup_m` with a different erased parameter signature, the bridge for `sup_m` cannot
        // clash with another unrelated method `other` in `csym`'s closure.
        for &m in &list {
            if ctx.syms[m].owner != Some(csym) || (ctx.syms[m].flags & flags::STATIC) != 0 {
                continue;
            }
            let m_erased = types::erasure(ctx, ctx.syms[m].ty);
            let mut reported_bridge = false;
            for &sup_m in &list {
                if sup_m == m
                    || ctx.syms[sup_m].owner == Some(csym)
                    || (ctx.syms[sup_m].flags & flags::STATIC) != 0
                {
                    continue;
                }
                if !types::overrides_ex(ctx, m, sup_m, csym, false, false) {
                    continue;
                }
                let sup_erased = types::erasure(ctx, ctx.syms[sup_m].ty);
                if types::has_same_args(ctx, m_erased, sup_erased) {
                    continue;
                }
                for &other in &list {
                    if other == m || other == sup_m || (ctx.syms[other].flags & flags::STATIC) != 0
                    {
                        continue;
                    }
                    let other_erased = types::erasure(ctx, ctx.syms[other].ty);
                    if !types::has_same_args(ctx, other_erased, sup_erased) {
                        continue;
                    }
                    if types::overrides_ex(ctx, m, other, csym, false, false)
                        || types::overrides_ex(ctx, other, sup_m, csym, false, false)
                        || types::overrides_ex(ctx, sup_m, other, csym, false, false)
                    {
                        continue;
                    }
                    let err_pos = method_positions.get(&m).copied().unwrap_or(pos);
                    let mname = ctx.names.as_str(name).to_owned();
                    let l_m = sym_location_name(ctx, m);
                    let l_o = sym_location_name(ctx, other);
                    ctx.log.error(
                        err_pos,
                        "compiler.err.name.clash.same.erasure.no.override.1",
                        vec![mname.clone(), l_m.clone(), mname.clone(), l_o.clone()],
                        format!(
                            "name clash: {mname} in {l_m} clashes with {mname} in {l_o}; both methods have the same erasure, yet neither overrides the other"
                        ),
                    );
                    reported_bridge = true;
                    break;
                }
                if reported_bridge {
                    break;
                }
            }
        }

        let mut reported_concrete_conflict = false;
        for i in 0..list.len() {
            for j in (i + 1)..list.len() {
                let m1 = list[i];
                let m2 = list[j];
                if m1 == m2 {
                    continue;
                }
                if (ctx.syms[m1].flags & flags::CLASH) != 0
                    || (ctx.syms[m2].flags & flags::CLASH) != 0
                {
                    continue;
                }
                let t1 = types::member_type(ctx, cty, m1);
                let t2 = types::member_type(ctx, cty, m2);
                let o1 = ctx.syms[m1].owner;
                let o2 = ctx.syms[m2].owner;

                // Check concrete inheritance conflict (`Check.checkCompatibleConcretes`, JLS §8.4.8.4):
                // two distinct inherited methods that collapse to override-equivalent signatures in
                // `csym` without one overriding the other in its declaring class.
                if !reported_concrete_conflict
                    && o1 != Some(csym)
                    && o2 != Some(csym)
                    && (ctx.syms[m1].flags & flags::STATIC) == 0
                    && (ctx.syms[m2].flags & flags::STATIC) == 0
                    && types::override_equivalent(ctx, t1, t2)
                {
                    let f1_abs = (ctx.syms[m1].flags & flags::ABSTRACT) != 0;
                    let f2_abs = (ctx.syms[m2].flags & flags::ABSTRACT) != 0;
                    let same_owner = o1 == o2;
                    let both_class_concrete = !f1_abs
                        && !f2_abs
                        && o1.is_some_and(|s| (ctx.syms[s].flags & flags::INTERFACE) == 0)
                        && o2.is_some_and(|s| (ctx.syms[s].flags & flags::INTERFACE) == 0);
                    let one_concrete_same_owner = same_owner && (!f1_abs || !f2_abs) && {
                        if !f1_abs && !f2_abs {
                            true
                        } else {
                            // If one is concrete and one is abstract in the same generic class
                            // (e.g. `abstract String apply(T)` and `String apply(String)` in `Base<T>`),
                            // the concrete method implements the abstract one if its return type is
                            // return-type-substitutable for the abstract method's return type.
                            let (conc_ty, abs_ty) = if !f1_abs { (t1, t2) } else { (t2, t1) };
                            let r_conc = types::return_type(ctx, conc_ty);
                            let r_abs = types::return_type(ctx, abs_ty);
                            let ret_sub = if types::is_primitive(ctx, r_conc)
                                || types::is_primitive(ctx, r_abs)
                                || ctx.types[r_conc].tag == TypeTag::Void
                                || ctx.types[r_abs].tag == TypeTag::Void
                            {
                                types::is_same_type(ctx, r_conc, r_abs)
                            } else {
                                types::is_subtype(ctx, r_conc, r_abs)
                            };
                            !ret_sub
                        }
                    };
                    if both_class_concrete || one_concrete_same_owner {
                        let resolved_in_csym = list.iter().any(|&own_m| {
                            ctx.syms[own_m].owner == Some(csym)
                                && (ctx.syms[own_m].flags & flags::STATIC) == 0
                                && {
                                    let ot = types::member_type(ctx, cty, own_m);
                                    types::override_equivalent(ctx, ot, t1)
                                }
                        });
                        if resolved_in_csym {
                            continue;
                        }
                        let o1_overrides_o2 = !same_owner
                            && o1.is_some_and(|s1| {
                                types::overrides_ex(ctx, m1, m2, s1, false, false)
                            });
                        let o2_overrides_o1 = !same_owner
                            && o2.is_some_and(|s2| {
                                types::overrides_ex(ctx, m2, m1, s2, false, false)
                            });
                        if !o1_overrides_o2 && !o2_overrides_o1 {
                            let mname = ctx.names.as_str(name).to_owned();
                            let l1 = sym_location_name(ctx, m1);
                            let l2 = sym_location_name(ctx, m2);
                            ctx.log.error(
                                pos,
                                "compiler.err.concrete.inheritance.conflict",
                                vec![mname.clone(), l1.clone(), l2.clone()],
                                format!(
                                    "methods {mname} from {l1} and {mname} from {l2} are inherited with the same signature"
                                ),
                            );
                            reported_concrete_conflict = true;
                            continue;
                        }
                    }
                }

                if o1 == o2 {
                    continue;
                }
                if types::is_subsignature(ctx, t1, t2) || types::is_subsignature(ctx, t2, t1) {
                    continue;
                }
                let e1 = types::erasure(ctx, t1);
                let e2 = types::erasure(ctx, t2);
                if types::has_same_args(ctx, e1, e2) {
                    // Match OpenJDK `Check.checkCommonOverriderIn` (`Check.java:2094-2112`):
                    // if any method `s3` in `csym`'s closure (declared on `csym` or inherited
                    // from a supertype, e.g. `interface ABC extends A, B, C` where `B` has raw
                    // `getOldest(List)`) is override-equivalent with and return-type substitutable
                    // for both `m1` and `m2`, it resolves the clash.
                    let resolved_by_common_overrider = list.iter().any(|&s3| {
                        s3 != m1 && s3 != m2 && (ctx.syms[s3].flags & flags::STATIC) == 0 && {
                            let st3 = types::member_type(ctx, cty, s3);
                            let mut w1 = false;
                            let mut w2 = false;
                            types::override_equivalent(ctx, st3, t1)
                                && types::override_equivalent(ctx, st3, t2)
                                && types::return_type_substitutable(ctx, st3, t1, &mut w1)
                                && types::return_type_substitutable(ctx, st3, t2, &mut w2)
                        }
                    });
                    if resolved_by_common_overrider {
                        continue;
                    }
                    let err_pos = method_positions
                        .get(&m1)
                        .or_else(|| method_positions.get(&m2))
                        .copied()
                        .unwrap_or(pos);
                    let mname = ctx.names.as_str(name).to_owned();
                    let p1: String = types::param_types(ctx, t1)
                        .into_iter()
                        .map(|p| type_display_name(ctx, p))
                        .collect::<Vec<_>>()
                        .join(",");
                    let p2: String = types::param_types(ctx, t2)
                        .into_iter()
                        .map(|p| type_display_name(ctx, p))
                        .collect::<Vec<_>>()
                        .join(",");
                    let l1 = sym_location_name(ctx, m1);
                    let l2 = sym_location_name(ctx, m2);
                    ctx.log.error(
                        err_pos,
                        "compiler.err.name.clash.same.erasure.no.override",
                        vec![
                            mname.clone(),
                            p1.clone(),
                            l1.clone(),
                            mname.clone(),
                            p2.clone(),
                            l2.clone(),
                        ],
                        format!(
                            "name clash: {mname}({p1}) in {l1} and {mname}({p2}) in {l2} have the same erasure, yet neither overrides the other"
                        ),
                    );
                    break;
                }
            }
        }
    }
}

// =========================================================================
// Class member declaration checks (method bodies, `@SafeVarargs`, Javadoc
// `@deprecated`, deprecated type references, cyclic annotation elements)
// =========================================================================

fn check_class_decl_members(ctx: &mut CompilerContext<'_>, cdef: TreeId, cenv: EnvId, csym: SymId) {
    let already_checked = CHECKED_DECL_MEMBERS.with(|s| !s.borrow_mut().insert(csym));
    if already_checked {
        return;
    }
    let anon_prechecked = CHECKED_ANON_TREES.with(|s| s.borrow().contains(&cdef));

    let (cdef_pos, class_typarams, extending, implementing, defs) = match &ctx.trees[cdef].kind {
        TreeKind::ClassDecl {
            typarams,
            extending,
            implementing,
            defs,
            ..
        } => (
            ctx.trees[cdef].pos,
            typarams.clone(),
            *extending,
            implementing.clone(),
            defs.clone(),
        ),
        _ => return,
    };

    for &tp in &class_typarams {
        if let TreeKind::TypeParameter { ref bounds, .. } = ctx.trees[tp].kind
            && bounds.len() >= 2
        {
            let bounds = bounds.clone();
            check_intersection_bounds(ctx, ctx.trees[tp].pos, &bounds);
        }
    }

    let cflags = ctx.syms[csym].flags;
    let is_intf = (cflags & flags::INTERFACE) != 0;
    let is_annot = (cflags & flags::ANNOTATION) != 0;
    let is_record = (cflags & flags::RECORD) != 0;
    let class_lint = effective_lint(ctx, csym);
    let record_components: Vec<SymId> = if is_record {
        match &ctx.syms[csym].detail {
            SymKind::Class(cd) => cd.record_components.clone(),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };

    let prev_in_check = IN_CHECK_CLASS_MEMBERS.with(|f| f.replace(true));
    let member_ranges: Vec<(Pos, Pos)> = defs
        .iter()
        .map(|&d| (ctx.trees[d].pos, ctx.trees[d].end_pos))
        .collect();
    let mut header_diags: Vec<(usize, usize)> = Vec::new();

    // Flush deferred `strictfp` on the class itself BEFORE visiting members
    // (matching javac `Attr.attribClass` line 5532).
    flush_deferred_strictfp_for_sym(ctx, csym);

    // Check deprecated / proprietary supertypes and validate type argument bounds.
    if let Some(ext) = extending {
        validate_type_tree_bounds(ctx, ext);
        check_deprecated_type_tree(ctx, ext, csym, class_lint);
    }
    for itf in implementing {
        if let Some(itf_ty) = ctx.trees[itf].ty
            && !types::is_erroneous(ctx, itf_ty)
            && ctx.types[itf_ty].tag == TypeTag::Class
            && let Some(isym) = ctx.types[itf_ty].tsym
        {
            ctx.complete(isym);
            if (ctx.syms[isym].flags & flags::INTERFACE) == 0 {
                ctx.log.error(
                    ctx.trees[itf].pos,
                    "compiler.err.intf.expected.here",
                    Vec::new(),
                    "interface expected here".to_owned(),
                );
            }
        }
        validate_type_tree_bounds(ctx, itf);
        check_deprecated_type_tree(ctx, itf, csym, class_lint);
    }

    for (member_idx, def) in defs.into_iter().enumerate() {
        let before_member = ctx.log.diagnostics.messages.len();
        let mut track_member_diags = false;
        match ctx.trees[def].kind.clone() {
            TreeKind::ClassDecl {
                sym: Some(nested_sym),
                ..
            } => {
                // Check nested classes in declaration order (matching javac `Attr.visitClassDef`).
                ctx.complete(nested_sym);
                let nested_env = ctx.type_envs.get(&nested_sym).copied().unwrap_or(cenv);
                check_class_decl_members(ctx, def, nested_env, nested_sym);
            }
            TreeKind::MethodDecl {
                typarams,
                restype,
                recvparam,
                params,
                thrown,
                body,
                sym: Some(msym),
                ..
            } => {
                track_member_diags = true;
                let mpos = ctx.trees[def].pos;
                let mflags = ctx.syms[msym].flags;
                let mlint = effective_lint(ctx, msym);
                let is_ctor = ctx.syms[msym].name == ctx.names.init;

                for &tp in &typarams {
                    if let Some(tv) = ctx.trees[tp].ty {
                        check_non_cyclic_tvar(ctx, ctx.trees[tp].pos, tv);
                    }
                    if let TreeKind::TypeParameter { ref bounds, .. } = ctx.trees[tp].kind
                        && bounds.len() >= 2
                    {
                        let bounds = bounds.clone();
                        check_intersection_bounds(ctx, ctx.trees[tp].pos, &bounds);
                    }
                }

                // Validate explicit receiver parameter (`Check.validateReceiver`, JLS §8.4.1 / §8.8.1).
                if let Some(rp) = recvparam
                    && let TreeKind::VarDecl {
                        vartype: Some(rp_vt),
                        ..
                    } = ctx.trees[rp].kind
                    && let Some(rp_ty) = ctx.trees[rp_vt].ty
                    && !types::is_erroneous(ctx, rp_ty)
                {
                    let expected_ty = if is_ctor {
                        let encl = types::enclosing_type(ctx, ctx.syms[csym].ty);
                        if ctx.types[encl].tag == TypeTag::Class
                            && (ctx.syms[csym].flags & flags::STATIC) == 0
                        {
                            Some(encl)
                        } else if (ctx.syms[csym].flags & flags::STATIC) == 0
                            && let Some(owner) = ctx.syms[csym].owner
                            && ctx.syms[owner].kind == Kind::Mth
                            && (ctx.syms[owner].flags & flags::STATIC) == 0
                            && let Some(ec) = encl_class(ctx, owner)
                        {
                            Some(ctx.syms[ec].ty)
                        } else {
                            None
                        }
                    } else if (mflags & flags::STATIC) != 0 {
                        None
                    } else {
                        Some(ctx.syms[csym].ty)
                    };
                    match expected_ty {
                        Some(exp) if types::is_same_type(ctx, rp_ty, exp) => {}
                        Some(exp) => {
                            let found_s = type_display_name(ctx, rp_ty);
                            let exp_s = type_display_name(ctx, exp);
                            ctx.log.error(
                                ctx.trees[rp_vt].pos,
                                "compiler.err.incorrect.receiver.type",
                                vec![exp_s.clone(), found_s.clone()],
                                format!(
                                    "the receiver type does not match the enclosing class type; required: {exp_s}, found: {found_s}"
                                ),
                            );
                        }
                        None => {
                            ctx.log.error(
                                ctx.trees[rp].pos,
                                "compiler.err.receiver.parameter.not.applicable.constructor.toplevel.class",
                                Vec::new(),
                                "receiver parameter not applicable for static method or top-level constructor".to_owned(),
                            );
                        }
                    }
                }

                // Method body checks (`modifiers-interface-methods`, `modifiers-annotation-method`,
                // `Attr.java:1188-1199`).
                if is_intf {
                    if let Some(b) = body
                        && (is_annot
                            || (mflags & (flags::DEFAULT | flags::STATIC | flags::PRIVATE)) == 0)
                    {
                        ctx.log.error(
                            ctx.trees[b].pos,
                            "compiler.err.intf.meth.cant.have.body",
                            Vec::new(),
                            "interface abstract methods cannot have body".to_owned(),
                        );
                    } else if body.is_none()
                        && ((mflags & flags::DEFAULT) != 0
                            || (mflags & (flags::ABSTRACT | flags::NATIVE)) == 0)
                    {
                        ctx.log.error(
                            mpos,
                            "compiler.err.missing.meth.body.or.decl.abstract",
                            Vec::new(),
                            "missing method body, or declare abstract".to_owned(),
                        );
                    }
                } else if body.is_none()
                    && (mflags & (flags::ABSTRACT | flags::NATIVE | flags::GENERATED_MEMBER)) == 0
                    && !is_ctor
                {
                    ctx.log.error(
                        mpos,
                        "compiler.err.missing.meth.body.or.decl.abstract",
                        Vec::new(),
                        "missing method body, or declare abstract".to_owned(),
                    );
                } else if body.is_some() {
                    if (mflags & (flags::ABSTRACT | flags::DEFAULT | flags::PRIVATE))
                        == flags::ABSTRACT
                    {
                        ctx.log.error(
                            mpos,
                            "compiler.err.abstract.meth.cant.have.body",
                            Vec::new(),
                            "abstract methods cannot have a body".to_owned(),
                        );
                    } else if (mflags & flags::NATIVE) != 0 {
                        ctx.log.error(
                            mpos,
                            "compiler.err.native.meth.cant.have.body",
                            Vec::new(),
                            "native methods cannot have a body".to_owned(),
                        );
                    }
                }

                // Default interface method cannot override a member of `java.lang.Object`
                // (`Attr.java:1022-1024`).
                if (mflags & flags::DEFAULT) != 0 && types::overrides_object_method(ctx, csym, msym)
                {
                    let mname = ctx.names.as_str(ctx.syms[msym].name).to_owned();
                    let loc = sym_display_name(ctx, csym);
                    let kname = kind_name(ctx, csym);
                    ctx.log.error(
                        mpos,
                        "compiler.err.default.overrides.object.member",
                        vec![mname.clone(), kname.to_owned(), loc.clone()],
                        format!(
                            "default method {mname} in {loc} overrides a member of java.lang.Object"
                        ),
                    );
                }

                // Record explicit accessor and constructor validation (`Attr.java:1068-1156`).
                if is_record && (mflags & flags::GENERATED_MEMBER) == 0 {
                    check_record_method(
                        ctx,
                        csym,
                        def,
                        msym,
                        &typarams,
                        &params,
                        &thrown,
                        body,
                        &record_components,
                    );
                }

                // Annotation interface member validation (`Attr.java:1159-1174`, `Check.java:3100-3131`).
                if is_annot && !is_ctor {
                    check_annotation_interface_method(
                        ctx, mpos, msym, &typarams, restype, &params, &thrown,
                    );
                }

                // Flush deferred `strictfp` lint right before `checkDeprecatedAnnotation`
                // on the same method (matching javac `Attr.visitMethodDef` order).
                flush_deferred_strictfp_for_sym(ctx, msym);

                // `@SafeVarargs` & non-reifiable varargs checks (`Check.checkVarargsMethodDecl`).
                check_varargs_method_decl(ctx, mpos, msym, &params, mlint);

                // Javadoc `@deprecated` without `@Deprecated` (`Check.checkDeprecatedAnnotation`).
                if !anon_prechecked
                    && (mflags
                        & (flags::GENERATEDCONSTR | flags::GENERATED_MEMBER | flags::SYNTHETIC))
                        == 0
                {
                    check_deprecated_annotation(ctx, mpos, msym, mlint);
                }

                // Deprecated / proprietary type references and type argument bounds in signature.
                if let Some(rt) = restype {
                    validate_type_tree_bounds(ctx, rt);
                    check_deprecated_type_tree(ctx, rt, msym, mlint);
                }
                for p in params {
                    if let TreeKind::VarDecl {
                        vartype: Some(vt), ..
                    } = ctx.trees[p].kind
                    {
                        validate_type_tree_bounds(ctx, vt);
                        check_deprecated_type_tree(ctx, vt, msym, mlint);
                    }
                }
                for th in thrown {
                    if let Some(th_ty) = ctx.trees[th].ty {
                        let _ =
                            check_type(ctx, ctx.trees[th].pos, th_ty, ctx.symtab.throwable_type);
                    }
                    validate_type_tree_bounds(ctx, th);
                    check_deprecated_type_tree(ctx, th, msym, mlint);
                }
            }
            TreeKind::VarDecl {
                vartype,
                init,
                sym: Some(vsym),
                ..
            } => {
                track_member_diags = true;
                let fpos = ctx.trees[def].pos;
                let vflags = ctx.syms[vsym].flags;
                let vlint = effective_lint(ctx, vsym);
                if is_record
                    && (vflags
                        & (flags::STATIC
                            | flags::RECORD
                            | flags::SYNTHETIC
                            | flags::GENERATED_MEMBER))
                        == 0
                {
                    ctx.log.error(
                        fpos,
                        "compiler.err.record.cannot.declare.instance.fields",
                        Vec::new(),
                        "field declaration must be static\n(consider replacing field with record component)".to_owned(),
                    );
                }
                if !anon_prechecked && (vflags & (flags::GENERATED_MEMBER | flags::SYNTHETIC)) == 0
                {
                    check_deprecated_annotation(ctx, fpos, vsym, vlint);
                }
                if let Some(vt) = vartype
                    && (vflags & flags::ENUM) == 0
                {
                    validate_type_tree_bounds(ctx, vt);
                    check_deprecated_type_tree(ctx, vt, vsym, vlint);
                }
                if let Some(init_expr) = init {
                    check_anon_dep_ann_in_expr(ctx, init_expr, vlint);
                }
            }
            _ => {}
        }
        if track_member_diags {
            let after_member = ctx.log.diagnostics.messages.len();
            for diag_idx in before_member..after_member {
                header_diags.push((diag_idx, member_idx));
            }
        }
    }

    // Check Javadoc `@deprecated` on the class itself AFTER members
    // (matching javac `Attr.visitClassDef` order).
    let before_class_dep = ctx.log.diagnostics.messages.len();
    if (cflags & (flags::SYNTHETIC | flags::IMPLICIT_CLASS)) == 0 {
        check_deprecated_annotation(ctx, cdef_pos, csym, class_lint);
    }
    let after_class_dep = ctx.log.diagnostics.messages.len();
    for diag_idx in before_class_dep..after_class_dep {
        header_diags.push((diag_idx, member_ranges.len()));
    }

    if !header_diags.is_empty() {
        CLASS_HEADER_DIAGS.with(|map| {
            map.borrow_mut().insert(
                csym,
                ClassHeaderDiags {
                    member_ranges,
                    header_diags,
                },
            );
        });
    }
    IN_CHECK_CLASS_MEMBERS.with(|f| f.set(prev_in_check));
}

/// Validate explicit record component accessors and canonical/non-canonical record constructors
/// (`Attr.java:1068-1156`, JLS §8.10.3 & §8.10.4).
#[expect(
    clippy::too_many_arguments,
    reason = "matches Attr.visitMethodDef record checks"
)]
fn check_record_method(
    ctx: &mut CompilerContext<'_>,
    csym: SymId,
    mtree: TreeId,
    msym: SymId,
    typarams: &[TreeId],
    params: &[TreeId],
    thrown: &[TreeId],
    body: Option<TreeId>,
    record_components: &[SymId],
) {
    let mpos = ctx.trees[mtree].pos;
    let mflags = ctx.syms[msym].flags;
    let cname = sym_display_name(ctx, csym);
    let simple_cname = ctx.names.as_str(ctx.syms[csym].name).to_owned();

    // 1. Check explicit record component accessor method (`Attr.java:1069-1093`).
    let matched_rc = record_components.iter().copied().find(|&rc| {
        if let SymKind::Var(ref vd) = ctx.syms[rc].detail
            && vd.accessor == Some(msym)
        {
            return true;
        }
        ctx.syms[msym].name == ctx.syms[rc].name && params.is_empty()
    });
    if let Some(rc_sym) = matched_rc {
        if (mflags & flags::PUBLIC) == 0 {
            ctx.log.error(
                mpos,
                "compiler.err.invalid.accessor.method.in.record",
                vec![
                    cname.clone(),
                    "(compiler.misc.method.must.be.public)".to_owned(),
                ],
                format!(
                    "invalid accessor method in record {cname}: accessor method must be public"
                ),
            );
        }
        let m_ret = types::return_type(ctx, ctx.syms[msym].ty);
        let rc_ty = ctx.syms[rc_sym].ty;
        if !types::is_erroneous(ctx, m_ret)
            && !types::is_erroneous(ctx, rc_ty)
            && !types::is_same_type(ctx, m_ret, rc_ty)
        {
            let m_disp = method_display_name(ctx, msym);
            let rc_name = ctx.names.as_str(ctx.syms[rc_sym].name).to_owned();
            ctx.log.error(
                mpos,
                "compiler.err.invalid.accessor.method.in.record",
                vec![
                    cname.clone(),
                    format!("(compiler.misc.accessor.return.type.doesnt.match: {m_disp}, {rc_name})"),
                ],
                format!("invalid accessor method in record {cname}: return type of {m_disp} must match type of record component {rc_name}"),
            );
        }
        if !thrown.is_empty() {
            ctx.log.error(
                mpos,
                "compiler.err.invalid.accessor.method.in.record",
                vec![
                    cname.clone(),
                    "(compiler.misc.accessor.method.cant.throw.exception)".to_owned(),
                ],
                format!("invalid accessor method in record {cname}: accessor method cannot have a throws clause"),
            );
        }
        if !typarams.is_empty() {
            ctx.log.error(
                mpos,
                "compiler.err.invalid.accessor.method.in.record",
                vec![
                    cname.clone(),
                    "(compiler.misc.accessor.method.must.not.be.generic)".to_owned(),
                ],
                format!(
                    "invalid accessor method in record {cname}: accessor method cannot be generic"
                ),
            );
        }
        if (mflags & flags::STATIC) != 0 {
            ctx.log.error(
                mpos,
                "compiler.err.invalid.accessor.method.in.record",
                vec![
                    cname.clone(),
                    "(compiler.misc.accessor.method.must.not.be.static)".to_owned(),
                ],
                format!(
                    "invalid accessor method in record {cname}: accessor method cannot be static"
                ),
            );
        }
    }

    // 2. Check user-defined record constructors (`Attr.java:1095-1155`).
    if ctx.syms[msym].name == ctx.names.init && (mflags & flags::GENERATEDCONSTR) == 0 {
        let is_canonical = (mflags & flags::RECORD) != 0;
        let is_compact = (mflags & flags::COMPACT_RECORD_CONSTRUCTOR) != 0;
        let body_stats: &[TreeId] = match body.map(|b| &ctx.trees[b].kind) {
            Some(TreeKind::Block { stats, .. }) => stats.as_slice(),
            _ => &[],
        };
        let has_this_call = body_stats
            .iter()
            .any(|&st| tree_info::is_self_call(&ctx.trees, st, &ctx.names));
        let has_any_ctor_call = body_stats.iter().any(|&st| {
            tree_info::is_self_call(&ctx.trees, st, &ctx.names)
                || tree_info::is_super_call(&ctx.trees, st, &ctx.names)
        });

        if !is_canonical {
            if !has_this_call {
                ctx.log.error(
                    mpos,
                    "compiler.err.non.canonical.constructor.invoke.another.constructor",
                    vec![cname],
                    format!("constructor is not canonical, so its first statement must invoke another constructor of class {simple_cname}"),
                );
            }
        } else {
            let cflags = ctx.syms[csym].flags;
            if access_rank(mflags) < access_rank(cflags) {
                ctx.log.error(
                    mpos,
                    "compiler.err.invalid.canonical.constructor.in.record",
                    vec![
                        "(compiler.misc.canonical)".to_owned(),
                        simple_cname.clone(),
                        "(compiler.misc.canonical.must.not.have.stronger.access)".to_owned(),
                    ],
                    format!("invalid canonical constructor in record {simple_cname}: attempting to assign weaker access privileges"),
                );
            }
            if has_any_ctor_call {
                ctx.log.error(
                    mpos,
                    "compiler.err.invalid.canonical.constructor.in.record",
                    vec![
                        "(compiler.misc.canonical)".to_owned(),
                        simple_cname.clone(),
                        "(compiler.misc.canonical.must.not.contain.explicit.constructor.invocation)".to_owned(),
                    ],
                    format!("invalid canonical constructor in record {simple_cname}: canonical constructor cannot contain explicit constructor invocation"),
                );
            }
            if !typarams.is_empty() {
                let tp_pos = ctx.trees[typarams[0]].pos;
                ctx.log.error(
                    tp_pos,
                    "compiler.err.invalid.canonical.constructor.in.record",
                    vec![
                        "(compiler.misc.canonical)".to_owned(),
                        simple_cname.clone(),
                        "(compiler.misc.canonical.must.not.declare.type.variables)".to_owned(),
                    ],
                    format!("invalid canonical constructor in record {simple_cname}: canonical constructor cannot declare type variables"),
                );
            }
            if !thrown.is_empty() {
                ctx.log.error(
                    mpos,
                    "compiler.err.invalid.canonical.constructor.in.record",
                    vec![
                        "(compiler.misc.canonical)".to_owned(),
                        simple_cname.clone(),
                        "(compiler.misc.canonical.cant.have.throws.clause)".to_owned(),
                    ],
                    format!("invalid canonical constructor in record {simple_cname}: canonical constructor cannot have a throws clause"),
                );
            }
            if !is_compact && params.len() == record_components.len() {
                for (&p_tree, &rc_sym) in params.iter().zip(record_components.iter()) {
                    let TreeKind::VarDecl {
                        name: pname,
                        sym: Some(psym),
                        ..
                    } = ctx.trees[p_tree].kind
                    else {
                        continue;
                    };
                    let ppos = ctx.trees[p_tree].pos;
                    let rc_name = ctx.syms[rc_sym].name;
                    if pname != rc_name {
                        ctx.log.error(
                            mpos,
                            "compiler.err.invalid.canonical.constructor.in.record",
                            vec![
                                "(compiler.misc.canonical)".to_owned(),
                                simple_cname.clone(),
                                "(compiler.misc.invalid.parameter.names)".to_owned(),
                            ],
                            format!("invalid canonical constructor in record {simple_cname}: invalid parameter names"),
                        );
                        break;
                    }
                    let pty = ctx.syms[psym].ty;
                    let rty = ctx.syms[rc_sym].ty;
                    let p_varargs = (ctx.syms[psym].flags & flags::VARARGS) != 0;
                    let r_varargs = (ctx.syms[rc_sym].flags & flags::VARARGS) != 0;
                    if (!types::is_erroneous(ctx, pty)
                        && !types::is_erroneous(ctx, rty)
                        && !types::is_same_type(ctx, pty, rty))
                        || p_varargs != r_varargs
                    {
                        ctx.log.error(
                            ppos,
                            "compiler.err.invalid.canonical.constructor.in.record",
                            vec![
                                "(compiler.misc.canonical)".to_owned(),
                                simple_cname.clone(),
                                "(compiler.misc.type.must.be.identical.to.corresponding.record.component.type)".to_owned(),
                            ],
                            format!("invalid canonical constructor in record {simple_cname}: parameter type must be identical to corresponding record component type"),
                        );
                    }
                }
            }
        }
    }
}

/// Validate annotation interface method constraints (`Attr.java:1159-1174`, `Check.java:3100-3131`).
fn check_annotation_interface_method(
    ctx: &mut CompilerContext<'_>,
    mpos: Pos,
    msym: SymId,
    typarams: &[TreeId],
    restype: Option<TreeId>,
    params: &[TreeId],
    thrown: &[TreeId],
) {
    if !params.is_empty() {
        ctx.log.error(
            ctx.trees[params[0]].pos,
            "compiler.err.intf.annotation.members.cant.have.params",
            Vec::new(),
            "@interface members may not have parameters".to_owned(),
        );
    }
    if !thrown.is_empty() {
        ctx.log.error(
            ctx.trees[thrown[0]].pos,
            "compiler.err.throws.not.allowed.in.intf.annotation",
            Vec::new(),
            "throws clause not allowed in @interface members".to_owned(),
        );
    }
    if !typarams.is_empty() {
        ctx.log.error(
            ctx.trees[typarams[0]].pos,
            "compiler.err.intf.annotation.members.cant.have.type.params",
            Vec::new(),
            "@interface members may not have type parameters".to_owned(),
        );
    }
    if let Some(rt) = restype {
        let rty = ctx.trees[rt]
            .ty
            .unwrap_or_else(|| types::return_type(ctx, ctx.syms[msym].ty));
        if !types::is_erroneous(ctx, rty) && !is_valid_annotation_member_type(ctx, rty) {
            ctx.log.error(
                ctx.trees[rt].pos,
                "compiler.err.invalid.annotation.member.type",
                Vec::new(),
                "invalid type for annotation member".to_owned(),
            );
        }
    }
    // Check clash with `public`/`protected` methods of `java.lang.annotation.Annotation` or `java.lang.Object`.
    let mname = ctx.syms[msym].name;
    let mty = ctx.syms[msym].ty;
    let mut sup = ctx.symtab.annotation_type;
    for _ in 0..8 {
        if ctx.types[sup].tag != TypeTag::Class {
            break;
        }
        let Some(sup_sym) = ctx.types[sup].tsym else {
            break;
        };
        ctx.complete(sup_sym);
        if let SymKind::Class(ref cd) = ctx.syms[sup_sym].detail
            && let Some(sc) = cd.members_field
        {
            for other in ctx.scopes.get_symbols_by_name(sc, mname) {
                if ctx.syms[other].kind == Kind::Mth
                    && (ctx.syms[other].flags & (flags::PUBLIC | flags::PROTECTED)) != 0
                    && types::override_equivalent(ctx, mty, ctx.syms[other].ty)
                {
                    let odisp = method_display_name(ctx, other);
                    let sup_s = type_display_name(ctx, sup);
                    ctx.log.error(
                        mpos,
                        "compiler.err.intf.annotation.member.clash",
                        vec![odisp.clone(), sup_s.clone()],
                        format!("@interface member clashes with '{odisp}' in {sup_s}"),
                    );
                }
            }
        }
        let next = types::supertype(ctx, sup);
        if next == sup || next == ctx.symtab.no_type {
            break;
        }
        sup = next;
    }
}

fn is_valid_annotation_member_type(ctx: &mut CompilerContext<'_>, ty: TypeId) -> bool {
    if types::is_primitive(ctx, ty) {
        return true;
    }
    if types::is_same_type(ctx, ty, ctx.symtab.string_type) {
        return true;
    }
    if let Some(tsym) = ctx.types[ty].tsym {
        ctx.complete(tsym);
        if (ctx.syms[tsym].flags & (flags::ENUM | flags::ANNOTATION)) != 0 {
            return true;
        }
        if Some(tsym) == ctx.types[ctx.symtab.class_type].tsym {
            return true;
        }
    }
    if ctx.types[ty].tag == TypeTag::Array
        && let Some(elem) = types::elemtype(ctx, ty)
        && ctx.types[elem].tag != TypeTag::Array
    {
        return is_valid_annotation_member_type(ctx, elem);
    }
    false
}

/// Validate type arguments in a type expression against declared type parameter bounds
/// (`Check.Validator.visitTypeApply` / `Check.firstIncompatibleTypeArg`).
fn validate_type_tree_bounds(ctx: &mut CompilerContext<'_>, tree: TreeId) {
    match ctx.trees[tree].kind.clone() {
        TreeKind::TypeApply { clazz, arguments } => {
            if let Some(ty) = ctx.trees[tree].ty
                && ctx.types[ty].tag == TypeTag::Class
                && let Some(tsym) = ctx.types[ty].tsym
            {
                let decl_ty = ctx.syms[tsym].ty;
                let formals = types::all_params(ctx, decl_ty);
                let cap_ty = types::capture(ctx, ty);
                let actuals = types::all_params(ctx, cap_ty);
                let forms = types::type_args(ctx, decl_ty);
                let args_ty = types::type_args(ctx, ty);

                if !forms.is_empty()
                    && forms.len() == args_ty.len()
                    && formals.len() == actuals.len()
                {
                    for (idx, (&actual, &formal)) in args_ty.iter().zip(forms.iter()).enumerate() {
                        if is_type_arg_erroneous(ctx, actual) {
                            continue;
                        }
                        let raw_bound = types::upper_bound(ctx, formal);
                        let subst_bound = types::subst(ctx, raw_bound, &formals, &actuals);
                        if types::is_erroneous(ctx, subst_bound) {
                            continue;
                        }
                        if !check_extends_bound(ctx, actual, subst_bound) {
                            let arg_pos = arguments
                                .get(idx)
                                .map_or(ctx.trees[tree].pos, |&a| ctx.trees[a].pos);
                            let arg_str = type_display_name(ctx, actual);
                            let form_str = type_display_name(ctx, formal);
                            ctx.log.error(
                                arg_pos,
                                "compiler.err.not.within.bounds",
                                vec![arg_str.clone(), form_str.clone()],
                                format!(
                                    "type argument {arg_str} is not within bounds of type-variable {form_str}"
                                ),
                            );
                            break;
                        }
                    }
                }
            }
            for a in arguments {
                validate_type_tree_bounds(ctx, a);
            }
            if let TreeKind::Select { selected, .. } = ctx.trees[clazz].kind {
                validate_type_tree_bounds(ctx, selected);
            }
        }
        TreeKind::TypeArray { elemtype } => validate_type_tree_bounds(ctx, elemtype),
        TreeKind::Wildcard {
            inner: Some(inner), ..
        } => validate_type_tree_bounds(ctx, inner),
        TreeKind::AnnotatedType {
            underlying_type, ..
        } => {
            validate_type_tree_bounds(ctx, underlying_type);
        }
        TreeKind::Select { selected, .. } => validate_type_tree_bounds(ctx, selected),
        _ => {}
    }
}

fn is_type_arg_erroneous(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    if types::is_erroneous(ctx, ty) {
        return true;
    }
    if let TypeKind::Wildcard {
        ty: inner, kind, ..
    } = ctx.types[ty].kind
    {
        return kind != crate::code::BoundKind::Unbound && types::is_erroneous(ctx, inner);
    }
    false
}

/// Check whether type argument `a` satisfies upper bound `bound` (`Check.checkExtends`).
fn check_extends_bound(ctx: &mut CompilerContext<'_>, a: TypeId, bound: TypeId) -> bool {
    match ctx.types[a].kind {
        TypeKind::Wildcard {
            kind: crate::code::BoundKind::Unbound,
            ..
        } => true,
        TypeKind::Wildcard {
            kind: crate::code::BoundKind::Extends,
            ty: inner,
            ..
        } => {
            let mut warn = false;
            if !types::is_castable(ctx, bound, inner, &mut warn) {
                return false;
            }
            // JLS §4.5 / §5.1.10 / §4.9: the captured intersection `glb(inner, bound)` is
            // ill-formed if a non-interface component of `inner` and a non-interface component
            // of `bound` (e.g. a class `Item` and a captured/type variable `CAP#1`) are not
            // subtypes of one another.
            glb_components_compatible(ctx, inner, bound)
        }
        TypeKind::Wildcard {
            kind: crate::code::BoundKind::Super,
            ty: inner,
            ..
        } => {
            if matches!(ctx.types[bound].tag, TypeTag::Class | TypeTag::TypeVar) {
                types::is_subtype(ctx, inner, bound)
            } else {
                true
            }
        }
        _ => {
            let upper = types::cvar_upper_bound(ctx, a);
            types::is_subtype(ctx, upper, bound)
        }
    }
}

fn non_interface_components(ctx: &mut CompilerContext<'_>, ty: TypeId) -> Vec<TypeId> {
    if types::is_compound(ctx, ty) {
        types::direct_supertypes(ctx, ty)
            .into_iter()
            .filter(|&c| {
                ctx.types[c].tag == TypeTag::TypeVar
                    || ctx.types[c].tag == TypeTag::Array
                    || (ctx.types[c].tag == TypeTag::Class
                        && !ctx.types[c]
                            .tsym
                            .is_some_and(|s| ctx.syms[s].is_interface()))
            })
            .collect()
    } else if ctx.types[ty].tag == TypeTag::TypeVar
        || ctx.types[ty].tag == TypeTag::Array
        || (ctx.types[ty].tag == TypeTag::Class
            && !ctx.types[ty]
                .tsym
                .is_some_and(|s| ctx.syms[s].is_interface()))
    {
        vec![ty]
    } else {
        Vec::new()
    }
}

fn glb_components_compatible(ctx: &mut CompilerContext<'_>, t1: TypeId, t2: TypeId) -> bool {
    let c1s = non_interface_components(ctx, t1);
    let c2s = non_interface_components(ctx, t2);
    for &c1 in &c1s {
        for &c2 in &c2s {
            if !types::is_subtype(ctx, c1, c2) && !types::is_subtype(ctx, c2, c1) {
                return false;
            }
        }
    }
    true
}

/// Pre-check Javadoc `@deprecated` without `@Deprecated` on members of anonymous classes
/// inside field initializers so warnings emit in source order (matching `Attr.visitVarDef`).
fn check_anon_dep_ann_in_expr(ctx: &mut CompilerContext<'_>, expr: TreeId, outer_lint: Lint) {
    match ctx.trees[expr].kind.clone() {
        TreeKind::NewClass {
            def: Some(anon_cdef),
            args,
            ..
        } => {
            for a in args {
                check_anon_dep_ann_in_expr(ctx, a, outer_lint);
            }
            let inserted = CHECKED_ANON_TREES.with(|s| s.borrow_mut().insert(anon_cdef));
            if inserted && let TreeKind::ClassDecl { defs, .. } = ctx.trees[anon_cdef].kind.clone()
            {
                for def in defs {
                    let (mpos, mods) = match ctx.trees[def].kind {
                        TreeKind::MethodDecl { mods, .. } | TreeKind::VarDecl { mods, .. } => {
                            (ctx.trees[def].pos, mods)
                        }
                        _ => continue,
                    };
                    if let TreeKind::Modifiers {
                        flags: mflags,
                        ref annotations,
                    } = ctx.trees[mods].kind
                        && (mflags & flags::DEPRECATED) != 0
                        && !outer_lint.is_suppressed(LintCategory::DepAnn)
                        && !has_raw_annotation_named(ctx, annotations, "Deprecated")
                        && !has_raw_suppress_dep_ann(ctx, annotations)
                    {
                        ctx.log.warning(
                            mpos,
                            "compiler.warn.missing.deprecated.annotation",
                            Vec::new(),
                            "deprecated item is not annotated with @Deprecated".to_owned(),
                        );
                    }
                }
            }
        }
        TreeKind::Parens { expr: inner } => check_anon_dep_ann_in_expr(ctx, inner, outer_lint),
        TreeKind::TypeCast { expr: inner, .. } => {
            check_anon_dep_ann_in_expr(ctx, inner, outer_lint);
        }
        _ => {}
    }
}

fn has_raw_annotation_named(
    ctx: &CompilerContext<'_>,
    annotations: &[TreeId],
    simple: &str,
) -> bool {
    annotations.iter().any(|&ann| {
        if let TreeKind::Annotation {
            annotation_type, ..
        } = ctx.trees[ann].kind
        {
            match ctx.trees[annotation_type].kind {
                TreeKind::Ident { name, .. } | TreeKind::Select { name, .. } => {
                    ctx.names.as_str(name) == simple
                }
                _ => false,
            }
        } else {
            false
        }
    })
}

fn has_raw_suppress_dep_ann(ctx: &CompilerContext<'_>, annotations: &[TreeId]) -> bool {
    annotations.iter().any(|&ann| {
        if let TreeKind::Annotation {
            annotation_type,
            ref args,
            ..
        } = ctx.trees[ann].kind
        {
            let is_sw = match ctx.trees[annotation_type].kind {
                TreeKind::Ident { name, .. } | TreeKind::Select { name, .. } => {
                    ctx.names.as_str(name) == "SuppressWarnings"
                }
                _ => false,
            };
            is_sw
                && args
                    .iter()
                    .any(|&a| expr_contains_string_lit(ctx, a, "dep-ann"))
        } else {
            false
        }
    })
}

fn expr_contains_string_lit(ctx: &CompilerContext<'_>, tree: TreeId, needle: &str) -> bool {
    match &ctx.trees[tree].kind {
        TreeKind::Literal {
            value: Some(ConstValue::String(s)),
            ..
        } => s == needle || s == "all",
        TreeKind::Assign { rhs, .. } => expr_contains_string_lit(ctx, *rhs, needle),
        TreeKind::NewArray {
            elems: Some(elems), ..
        } => elems
            .iter()
            .any(|&e| expr_contains_string_lit(ctx, e, needle)),
        _ => false,
    }
}

/// Check `@SafeVarargs` validity and unchecked non-reifiable varargs parameters
/// (`Check.checkVarargsMethodDecl`, lines 932-969).
fn check_varargs_method_decl(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    msym: SymId,
    params: &[TreeId],
    lint: Lint,
) {
    let safe_varargs_tsym = ctx.types[ctx.symtab.safe_varargs_type].tsym;
    let has_trust_me = safe_varargs_tsym.is_some()
        && ctx.syms[msym]
            .metadata
            .attributes
            .iter()
            .any(|c| ctx.types[c.ty].tsym == safe_varargs_tsym);

    let mflags = ctx.syms[msym].flags;
    let is_varargs = (mflags & flags::VARARGS) != 0;
    let is_ctor = ctx.syms[msym].name == ctx.names.init;
    let is_allowed =
        is_varargs && (is_ctor || (mflags & (flags::STATIC | flags::FINAL | flags::PRIVATE)) != 0);

    let vararg_elem_ty = if is_varargs {
        let ptypes = types::param_types(ctx, ctx.syms[msym].ty);
        ptypes
            .last()
            .and_then(|&last_ty| types::elemtype(ctx, last_ty))
    } else {
        None
    };

    if has_trust_me && !is_allowed {
        let m_disp = method_display_name(ctx, msym);
        let ann_name = safe_varargs_tsym.map_or_else(
            || "java.lang.SafeVarargs".to_owned(),
            |s| sym_display_name(ctx, s),
        );
        if vararg_elem_ty.is_some() {
            ctx.log.error(
                pos,
                "compiler.err.varargs.invalid.trustme.anno",
                vec![
                    ann_name,
                    format!("(compiler.misc.varargs.trustme.on.virtual.varargs: {m_disp})"),
                ],
                format!("Invalid SafeVarargs annotation. Instance method {m_disp} is neither final nor private."),
            );
        } else {
            ctx.log.error(
                pos,
                "compiler.err.varargs.invalid.trustme.anno",
                vec![
                    ann_name,
                    format!("(compiler.misc.varargs.trustme.on.non.varargs.meth: {m_disp})"),
                ],
                format!("Invalid SafeVarargs annotation. Method {m_disp} is not a varargs method."),
            );
        }
    } else if !has_trust_me
        && let Some(elem_ty) = vararg_elem_ty
        && !types::is_erroneous(ctx, elem_ty)
        && !types::is_reifiable(ctx, elem_ty)
    {
        let warn_pos = params.first().map_or(pos, |&p| ctx.trees[p].pos);
        let elem_s = type_display_name(ctx, elem_ty);
        warn_unchecked(
            ctx,
            warn_pos,
            lint,
            "compiler.warn.unchecked.varargs.non.reifiable.type",
            vec![elem_s.clone()],
            format!("Possible heap pollution from parameterized vararg type {elem_s}"),
        );
    }
}

/// Check for cycles in annotation element return types (`Check.checkNonCyclicElements`).
pub(crate) fn check_non_cyclic_elements(ctx: &mut CompilerContext<'_>, cdef: TreeId, csym: SymId) {
    if (ctx.syms[csym].flags & flags::ANNOTATION) == 0 {
        return;
    }
    if (ctx.syms[csym].flags & flags::ACYCLIC_ANN) != 0 {
        return;
    }
    let defs = match &ctx.trees[cdef].kind {
        TreeKind::ClassDecl { defs, .. } => defs.clone(),
        _ => return,
    };
    ctx.syms[csym].flags |= flags::LOCKED;
    for def in defs {
        if let TreeKind::MethodDecl {
            restype: Some(rt),
            sym,
            ..
        } = ctx.trees[def].kind
        {
            let mpos = ctx.trees[def].pos;
            let rty = ctx.trees[rt]
                .ty
                .or_else(|| sym.map(|s| types::return_type(ctx, ctx.syms[s].ty)));
            if let Some(ty) = rty {
                check_annotation_res_type(ctx, mpos, ty);
            }
        }
    }
    ctx.syms[csym].flags &= !flags::LOCKED;
    ctx.syms[csym].flags |= flags::ACYCLIC_ANN;
}

fn check_non_cyclic_elements_internal(ctx: &mut CompilerContext<'_>, pos: Pos, tsym: SymId) {
    if (ctx.syms[tsym].flags & flags::ACYCLIC_ANN) != 0 {
        return;
    }
    if (ctx.syms[tsym].flags & flags::LOCKED) != 0 {
        let name = sym_display_name(ctx, tsym);
        ctx.log.error(
            pos,
            "compiler.err.cyclic.annotation.element",
            vec![name.clone()],
            format!("cyclic annotation element type {name}"),
        );
        return;
    }
    ctx.complete(tsym);
    ctx.syms[tsym].flags |= flags::LOCKED;
    let scope = match &ctx.syms[tsym].detail {
        SymKind::Class(c) => c.members_field,
        _ => None,
    };
    if let Some(sc) = scope {
        let syms = ctx.scopes.local_symbols(sc);
        for s in syms {
            if ctx.syms[s].kind == Kind::Mth {
                let rty = types::return_type(ctx, ctx.syms[s].ty);
                check_annotation_res_type(ctx, pos, rty);
            }
        }
    }
    ctx.syms[tsym].flags &= !flags::LOCKED;
    ctx.syms[tsym].flags |= flags::ACYCLIC_ANN;
}

fn check_annotation_res_type(ctx: &mut CompilerContext<'_>, pos: Pos, ty: TypeId) {
    match ctx.types[ty].tag {
        TypeTag::Class => {
            if let Some(tsym) = ctx.types[ty].tsym
                && (ctx.syms[tsym].flags & flags::ANNOTATION) != 0
            {
                check_non_cyclic_elements_internal(ctx, pos, tsym);
            }
        }
        TypeTag::Array => {
            if let Some(elem) = types::elemtype(ctx, ty) {
                check_annotation_res_type(ctx, pos, elem);
            }
        }
        _ => {}
    }
}

// =========================================================================
// Deprecation & Unchecked warnings (`Check.checkDeprecated*`, `warnUnchecked`)
// =========================================================================

/// Warn when a declaration has Javadoc `@deprecated` without `@Deprecated`
/// (`Check.checkDeprecatedAnnotation`).
pub(crate) fn check_deprecated_annotation(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    sym: SymId,
    lint: Lint,
) {
    if !lint.is_suppressed(LintCategory::DepAnn)
        && is_deprecatable_via_annotation(ctx, sym)
        && (ctx.syms[sym].flags & flags::DEPRECATED) != 0
        && (ctx.syms[sym].flags & flags::DEPRECATED_ANNOTATION) == 0
    {
        ctx.log.warning(
            pos,
            "compiler.warn.missing.deprecated.annotation",
            Vec::new(),
            "deprecated item is not annotated with @Deprecated".to_owned(),
        );
    }
}

/// Check whether a reference to `target` from inside `site_sym` should produce a
/// deprecation or removal warning (`Check.checkDeprecated`).
pub(crate) fn check_deprecated(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    site_sym: SymId,
    target: SymId,
    lint: Lint,
) {
    let target_flags = ctx.syms[target].flags;
    let is_removal = (target_flags & flags::DEPRECATED_REMOVAL) != 0;
    let is_deprecated = (target_flags & flags::DEPRECATED) != 0;
    let site_deprecated = (ctx.syms[site_sym].flags & flags::DEPRECATED) != 0;
    if !(is_removal || (is_deprecated && !site_deprecated)) {
        return;
    }
    if ctx.syms[target].kind == Kind::Pck {
        return;
    }
    let t_outer = outermost_class(ctx, target);
    let s_outer = outermost_class(ctx, site_sym);
    if t_outer.is_some() && t_outer == s_outer {
        return;
    }
    warn_deprecated(ctx, pos, target, lint);
}

/// Emit a deprecation or deprecation-for-removal warning respecting `lint`
/// (`Check.warnDeprecated`).
pub(crate) fn warn_deprecated(ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId, lint: Lint) {
    let before_len = ctx.log.diagnostics.messages.len();
    let is_removal = (ctx.syms[sym].flags & flags::DEPRECATED_REMOVAL) != 0;
    let sname = sym_member_display_name(ctx, sym);
    let loc = sym_location_name(ctx, sym);
    if is_removal {
        if !lint.is_suppressed(LintCategory::Removal) {
            if ctx.syms[sym].kind == Kind::Mdl {
                ctx.log.report_removal_warning(
                    pos,
                    "compiler.warn.has.been.deprecated.for.removal.module",
                    vec![sname.clone()],
                    format!("module {sname} has been deprecated and marked for removal"),
                );
            } else {
                ctx.log.report_removal_warning(
                    pos,
                    "compiler.warn.has.been.deprecated.for.removal",
                    vec![sname.clone(), loc.clone()],
                    format!("{sname} in {loc} has been deprecated and marked for removal"),
                );
            }
        }
    } else if !lint.is_suppressed(LintCategory::Deprecation) {
        if ctx.syms[sym].kind == Kind::Mdl {
            ctx.log.report_deprecation_warning(
                pos,
                "compiler.warn.has.been.deprecated.module",
                vec![sname.clone()],
                format!("module {sname} has been deprecated"),
            );
        } else {
            ctx.log.report_deprecation_warning(
                pos,
                "compiler.warn.has.been.deprecated",
                vec![sname.clone(), loc.clone()],
                format!("{sname} in {loc} has been deprecated"),
            );
        }
    }
    reorder_member_body_diags(ctx, pos, before_len);
}

/// Emit an unchecked warning respecting `lint` (`Check.warnUnchecked`).
pub(crate) fn warn_unchecked(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    lint: Lint,
    key: &str,
    args: Vec<String>,
    message: String,
) {
    let before_len = ctx.log.diagnostics.messages.len();
    let is_override_check = matches!(
        key,
        "compiler.warn.override.unchecked.ret" | "compiler.warn.override.unchecked.thrown"
    );
    let suppressed = lint.is_suppressed(LintCategory::Unchecked)
        || (!is_override_check && lint_at_pos(ctx, pos).is_suppressed(LintCategory::Unchecked));
    if !suppressed {
        ctx.log.report_unchecked_warning(pos, key, args, message);
    }
    reorder_member_body_diags(ctx, pos, before_len);
}

/// Emit `compiler.warn.sun.proprietary` when referencing an internal proprietary API class
/// (`Check.checkSunAPI`, lines 3796-3802).
pub(crate) fn check_sun_api(ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) {
    let before_len = ctx.log.diagnostics.messages.len();
    if (ctx.syms[sym].flags & flags::PROPRIETARY) != 0 {
        let sname = sym_display_name(ctx, sym);
        ctx.log.warning(
            pos,
            "compiler.warn.sun.proprietary",
            vec![sname.clone()],
            format!("{sname} is internal proprietary API and may be removed in a future release"),
        );
    }
    reorder_member_body_diags(ctx, pos, before_len);
}

/// Emit `compiler.warn.inexact.non-varargs.call` for non-varargs invocations of a varargs method
/// where the last argument is a subtype of the varargs element type with a different erasure
/// (`Check.checkMethod`, lines 1032-1040).
pub(crate) fn check_inexact_non_varargs_call(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    var_param: TypeId,
    last_arg: TypeId,
) {
    let Some(elem_ty) = types::elemtype(ctx, var_param) else {
        return;
    };
    let mut warn = false;
    if types::is_subtype_unchecked(ctx, last_arg, elem_ty, &mut warn) {
        let erased_param = types::erasure(ctx, var_param);
        let erased_arg = types::erasure(ctx, last_arg);
        if !types::is_same_type(ctx, erased_param, erased_arg) {
            let elem_s = type_display_name(ctx, elem_ty);
            let param_s = type_display_name(ctx, var_param);
            ctx.log.warning(
                pos,
                "compiler.warn.inexact.non-varargs.call",
                vec![elem_s.clone(), param_s.clone()],
                format!(
                    "non-varargs call of varargs method with inexact argument type for last parameter;\ncast to {elem_s} for a varargs call\ncast to {param_s} for a non-varargs call and to suppress this warning"
                ),
            );
        }
    }
}

/// Check `import` statements of a compilation unit for `sun.proprietary` and
/// deprecated-for-removal import qualifiers (matching `TypeEnter.ImportsPhase.doImport`).
fn check_compilation_unit_imports(ctx: &mut CompilerContext<'_>, toplevel: TreeId) {
    let first_time = CHECKED_IMPORT_UNITS.with(|s| s.borrow_mut().insert(toplevel));
    if !first_time {
        return;
    }
    let (source_index, defs, packge, modle) = match &ctx.trees[toplevel].kind {
        TreeKind::CompilationUnit {
            source_index,
            defs,
            packge,
            modle,
            ..
        } => (*source_index, defs.clone(), *packge, *modle),
        _ => return,
    };
    let prev = ctx.log.use_source(Some(source_index));
    let site_sym = packge.unwrap_or(ctx.symtab.unnamed_package);
    let modle_sym = modle.unwrap_or(ctx.symtab.unnamed_module);

    for def in defs {
        let TreeKind::Import {
            qualid,
            static_import,
            is_module: false,
        } = ctx.trees[def].kind
        else {
            continue;
        };
        let TreeKind::Select { selected, name, .. } = ctx.trees[qualid].kind else {
            continue;
        };
        let is_star = name == ctx.names.asterisk;
        // For `import a.b.C.*`, `import static a.b.C.m`, `import static a.b.C.*`:
        // `selected` is attributed WITHOUT `importSuppression`, so check both deprecated and sun API.
        // For `import a.b.C` (single-type import):
        // `selected` (if a class, e.g. `Outer` in `import p.Outer.Inner`) is checked for both,
        // while `qualid` (`C`) has `importSuppression = true` so only `check_sun_api` fires.
        check_import_qualifier_chain(ctx, selected, site_sym, modle_sym, true);
        if !static_import
            && !is_star
            && let Some(csym) = lookup_imported_class(ctx, qualid, modle_sym)
        {
            check_sun_api(ctx, ctx.trees[qualid].pos, csym);
        }
    }
    ctx.log.use_source(prev);
}

fn check_import_qualifier_chain(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    site_sym: SymId,
    modle_sym: SymId,
    check_dep: bool,
) {
    if let TreeKind::Select { selected, .. } = ctx.trees[tree].kind {
        check_import_qualifier_chain(ctx, selected, site_sym, modle_sym, check_dep);
    }
    if let Some(csym) = lookup_imported_class(ctx, tree, modle_sym) {
        let pos = ctx.trees[tree].pos;
        if check_dep {
            check_deprecated(ctx, pos, site_sym, csym, Lint::default());
        }
        check_sun_api(ctx, pos, csym);
    }
}

fn lookup_imported_class(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    modle_sym: SymId,
) -> Option<SymId> {
    let mut parts = Vec::new();
    let mut cur = tree;
    loop {
        match ctx.trees[cur].kind {
            TreeKind::Ident { name, .. } => {
                parts.push(name);
                break;
            }
            TreeKind::Select { selected, name, .. } => {
                parts.push(name);
                cur = selected;
            }
            _ => return None,
        }
    }
    parts.reverse();
    if parts.is_empty() {
        return None;
    }

    // Try every package/class split (`pkg.Outer$Inner`).
    for split in 0..parts.len() {
        let mut flat = ctx.names.empty;
        for (i, &p) in parts.iter().enumerate() {
            if i == 0 {
                flat = p;
            } else {
                let sep = if i <= split { '.' } else { '$' };
                flat = ctx.names.append_sep(flat, sep, p);
            }
        }
        for cand_mod in [modle_sym, ctx.symtab.unnamed_module, ctx.symtab.java_base] {
            if let Some(&csym) = ctx.symtab.classes.get(&(cand_mod, flat)) {
                ctx.complete(csym);
                if (ctx.syms[csym].flags & flags::EXISTS) != 0 {
                    return Some(csym);
                }
            }
        }
        // Check other loaded modules in `ctx.symtab.modules` (e.g. `jdk.unsupported` for `sun.misc.Unsafe`).
        let found = ctx
            .symtab
            .modules
            .values()
            .copied()
            .filter(|&m| {
                m != modle_sym && m != ctx.symtab.unnamed_module && m != ctx.symtab.java_base
            })
            .find_map(|m| ctx.symtab.classes.get(&(m, flat)).copied());
        if let Some(csym) = found {
            ctx.complete(csym);
            if (ctx.syms[csym].flags & flags::EXISTS) != 0 {
                return Some(csym);
            }
        }
    }
    None
}

/// Inspect a type AST tree for references to deprecated / deprecated-for-removal / proprietary classes.
fn check_deprecated_type_tree(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    site_sym: SymId,
    lint: Lint,
) {
    let pos = ctx.trees[tree].pos;
    match ctx.trees[tree].kind.clone() {
        TreeKind::Ident { sym: Some(s), .. } => {
            if ctx.syms[s].kind == Kind::Typ {
                if let Some(&tenv) = ctx.type_envs.get(&s) {
                    let tl = ctx.envs[tenv].toplevel;
                    check_compilation_unit_imports(ctx, tl);
                }
                check_deprecated(ctx, pos, site_sym, s, lint);
                check_sun_api(ctx, pos, s);
            }
        }
        TreeKind::Select {
            selected,
            sym: Some(s),
            ..
        } => {
            check_deprecated_type_tree(ctx, selected, site_sym, lint);
            if ctx.syms[s].kind == Kind::Typ {
                if let Some(&tenv) = ctx.type_envs.get(&s) {
                    let tl = ctx.envs[tenv].toplevel;
                    check_compilation_unit_imports(ctx, tl);
                }
                check_deprecated(ctx, pos, site_sym, s, lint);
                check_sun_api(ctx, pos, s);
            }
        }
        TreeKind::Select { selected, .. } => {
            check_deprecated_type_tree(ctx, selected, site_sym, lint);
            if let Some(ty) = ctx.trees[tree].ty
                && let Some(tsym) = ctx.types[ty].tsym
            {
                if let Some(&tenv) = ctx.type_envs.get(&tsym) {
                    let tl = ctx.envs[tenv].toplevel;
                    check_compilation_unit_imports(ctx, tl);
                }
                check_deprecated(ctx, pos, site_sym, tsym, lint);
                check_sun_api(ctx, pos, tsym);
            }
        }
        TreeKind::Ident { sym: None, .. } => {
            if let Some(ty) = ctx.trees[tree].ty
                && let Some(tsym) = ctx.types[ty].tsym
            {
                if let Some(&tenv) = ctx.type_envs.get(&tsym) {
                    let tl = ctx.envs[tenv].toplevel;
                    check_compilation_unit_imports(ctx, tl);
                }
                check_deprecated(ctx, pos, site_sym, tsym, lint);
                check_sun_api(ctx, pos, tsym);
            }
        }
        TreeKind::TypeApply { clazz, arguments } => {
            check_deprecated_type_tree(ctx, clazz, site_sym, lint);
            for a in arguments {
                check_deprecated_type_tree(ctx, a, site_sym, lint);
            }
        }
        TreeKind::TypeArray { elemtype } => {
            check_deprecated_type_tree(ctx, elemtype, site_sym, lint);
        }
        TreeKind::AnnotatedType {
            underlying_type, ..
        } => {
            check_deprecated_type_tree(ctx, underlying_type, site_sym, lint);
        }
        TreeKind::Wildcard { inner: Some(i), .. } => {
            check_deprecated_type_tree(ctx, i, site_sym, lint);
        }
        _ => {}
    }
}

// =========================================================================
// Annotation validation (`Check.validateAnnotation*`, `validateRepeatable`)
// =========================================================================

/// Validate all declaration annotations on `sym` (`Check.validateAnnotations`).
pub(crate) fn validate_annotations(
    ctx: &mut CompilerContext<'_>,
    annotations: &[TreeId],
    env: EnvId,
    sym: SymId,
) {
    for &ann in annotations {
        validate_annotation(ctx, ann, env, sym);
    }
}

/// Recursively validate nested annotation trees (`Check.validateAnnotationTree`).
pub(crate) fn validate_annotation_tree(ctx: &mut CompilerContext<'_>, tree: TreeId) {
    match ctx.trees[tree].kind.clone() {
        TreeKind::Annotation { args, .. } => {
            let Some(ty) = ctx.trees[tree].ty else {
                return;
            };
            if !types::is_erroneous(ctx, ty)
                && ctx.types[ty]
                    .tsym
                    .is_some_and(|s| (ctx.syms[s].flags & flags::ANNOTATION) != 0)
            {
                for arg in args {
                    validate_annotation_tree(ctx, arg);
                }
                let _ = validate_annotation_members(ctx, tree);
            }
        }
        TreeKind::Assign { rhs, .. } => validate_annotation_tree(ctx, rhs),
        TreeKind::NewArray {
            elems: Some(elems), ..
        } => {
            for e in elems {
                validate_annotation_tree(ctx, e);
            }
        }
        _ => {}
    }
}

fn is_receiver_param_sym(ctx: &CompilerContext<'_>, env: EnvId, sym: SymId) -> bool {
    if ctx.syms[sym].kind != Kind::Var || (ctx.syms[sym].flags & flags::PARAMETER) == 0 {
        return false;
    }
    if ctx.syms[sym].name == ctx.names._this {
        return true;
    }
    if let TreeKind::MethodDecl {
        recvparam: Some(rp),
        ..
    } = ctx.trees[ctx.envs[env].tree].kind
        && let TreeKind::VarDecl { sym: Some(rs), .. } = ctx.trees[rp].kind
    {
        return rs == sym;
    }
    false
}

/// Validate one declaration annotation against its target symbol (`Check.validateAnnotation`).
fn validate_annotation(ctx: &mut CompilerContext<'_>, ann_tree: TreeId, env: EnvId, sym: SymId) {
    validate_annotation_tree(ctx, ann_tree);

    let Some(ann_ty) = ctx.trees[ann_tree].ty else {
        return;
    };
    if types::is_erroneous(ctx, ann_ty) {
        return;
    }
    let Some(ann_tsym) = ctx.types[ann_ty].tsym else {
        return;
    };
    ctx.complete(ann_tsym);
    if (ctx.syms[ann_tsym].flags & flags::ANNOTATION) == 0 {
        return;
    }

    let ann_pos = ctx.trees[ann_tree].pos;

    // Receiver parameter annotations: must be applicable as `TYPE_USE`.
    // Matches `Check.validateAnnotation` + `Attr.checkForDeclarationAnnotations`:
    // - If not applicable to `PARAMETER` or `TYPE_USE` -> `annotation.type.not.applicable`
    // - If applicable only as declaration (`PARAMETER`, not `TYPE_USE`) -> `annotation.type.not.applicable.to.type`
    if is_receiver_param_sym(ctx, env, sym) {
        if let Some(applicable) = get_applicable_targets(ctx, ann_tsym, sym, ann_pos) {
            if applicable.is_empty() {
                ctx.log.error(
                    ann_pos,
                    "compiler.err.annotation.type.not.applicable",
                    Vec::new(),
                    "annotation interface not applicable to this kind of declaration".to_owned(),
                );
            } else if !applicable.contains(&ctx.names.elem_type_use) {
                let name = type_display_name(ctx, ann_ty);
                ctx.log.error(
                    ann_pos,
                    "compiler.err.annotation.type.not.applicable.to.type",
                    vec![name.clone()],
                    format!("annotation @{name} not applicable in this type context"),
                );
            }
        }
        return;
    }

    // Record component / generated record member target checks (`Check.java:3154-3302`).
    let is_rc_sym = is_record_component_sym(ctx, sym);
    if is_rc_sym {
        // RecordComponent symbol (`ClassSymData.record_components`): applicability diagnostics
        // are reported once on the backing record field (`Check.java:3156-3212`). Retain only
        // declaration annotations whose `@Target` includes `ElementType.RECORD_COMPONENT`.
        let elem_rc = ctx.names.elem_record_component;
        let attrs = std::mem::take(&mut ctx.syms[sym].metadata.attributes);
        let mut keep = Vec::with_capacity(attrs.len());
        for attr in attrs {
            let keep_attr = if let Some(tsym) = ctx.types[attr.ty].tsym {
                ctx.complete(tsym);
                get_target_names(ctx, tsym).contains(&elem_rc)
            } else {
                false
            };
            if keep_attr {
                keep.push(attr);
            }
        }
        ctx.syms[sym].metadata.attributes = keep;
        return;
    }

    let is_record_member = (ctx.syms[sym].flags & flags::RECORD) != 0
        || encl_class(ctx, sym).is_some_and(|c| (ctx.syms[c].flags & flags::RECORD) != 0);
    let is_record_field = (ctx.syms[sym].flags & flags::RECORD) != 0
        && ctx.syms[sym].kind == Kind::Var
        && ctx.syms[sym]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Typ);
    let is_comp_generated_record =
        is_record_member && (ctx.syms[sym].flags & flags::GENERATED_MEMBER) != 0;

    if is_record_field {
        let targets = get_target_names(ctx, ann_tsym);
        let applies = targets.iter().any(|&t| {
            t == ctx.names.elem_field
                || t == ctx.names.elem_parameter
                || t == ctx.names.elem_method
                || t == ctx.names.elem_type_use
                || t == ctx.names.elem_record_component
        });
        if !applies {
            ctx.log.error(
                ann_pos,
                "compiler.err.annotation.type.not.applicable",
                Vec::new(),
                "annotation interface not applicable to this kind of declaration".to_owned(),
            );
        }
    }

    if let Some(applicable) = get_applicable_targets(ctx, ann_tsym, sym, ann_pos) {
        let not_applicable_or_type_use_only = applicable.is_empty()
            || (applicable.len() == 1 && applicable.contains(&ctx.names.elem_type_use));
        let is_comp_record_non_applicable_decl =
            is_comp_generated_record && not_applicable_or_type_use_only;
        if applicable.is_empty() || is_comp_record_non_applicable_decl {
            if is_comp_record_non_applicable_decl {
                // Strip declaration annotations propagated from the record component header
                // that are not applicable to this generated record member (`Check.java:3269-3290`).
                remove_declaration_metadata(ctx, sym, ann_tsym);
            } else {
                ctx.log.error(
                    ann_pos,
                    "compiler.err.annotation.type.not.applicable",
                    Vec::new(),
                    "annotation interface not applicable to this kind of declaration".to_owned(),
                );
            }
        }
    }

    // `@SafeVarargs` on a compiler-generated record accessor is always invalid (`Check.java:3298`).
    if is_comp_generated_record
        && !is_record_field
        && ctx.syms[sym].kind == Kind::Mth
        && Some(ann_tsym) == ctx.types[ctx.symtab.safe_varargs_type].tsym
    {
        let ann_name = sym_display_name(ctx, ann_tsym);
        let m_disp = method_display_name(ctx, sym);
        ctx.log.error(
            ann_pos,
            "compiler.err.varargs.invalid.trustme.anno",
            vec![
                ann_name,
                format!("(compiler.misc.varargs.trustme.on.non.varargs.accessor: {m_disp})"),
            ],
            format!("Invalid SafeVarargs annotation. Method {m_disp} is not a varargs method."),
        );
    }

    // `@FunctionalInterface` validation (`Check.java:3304-3310`).
    if Some(ann_tsym) == ctx.types[ctx.symtab.functional_interface_type].tsym {
        let is_synthetic_info = ctx.syms[sym].kind == Kind::Typ
            && (ctx.syms[sym].name == ctx.names.package_info
                || ctx.syms[sym].name == ctx.names.module_info
                || (ctx.syms[sym].flags & flags::MODULE) != 0);
        if ctx.syms[sym].kind != Kind::Typ || is_synthetic_info {
            ctx.log.error(
                ann_pos,
                "compiler.err.bad.functional.intf.anno",
                Vec::new(),
                "Unexpected @FunctionalInterface annotation".to_owned(),
            );
        } else if (ctx.syms[sym].flags & flags::INTERFACE) == 0
            || (ctx.syms[sym].flags & flags::ANNOTATION) != 0
        {
            let name = sym_display_name(ctx, sym);
            ctx.log.error(
                ann_pos,
                "compiler.err.bad.functional.intf.anno.1",
                vec![format!("(compiler.misc.not.a.functional.intf: {name})")],
                format!("Unexpected @FunctionalInterface annotation: {name} is not a functional interface"),
            );
        }
    }
}

/// Return whether `sym` is a `RecordComponent` symbol in its owning record class's
/// `record_components` list (distinct from the backing record field `VarSymbol`).
fn is_record_component_sym(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
    ctx.syms[sym].owner.is_some_and(|owner| {
        matches!(
            ctx.syms[owner].detail,
            SymKind::Class(ref cd) if cd.record_components.contains(&sym)
        )
    })
}

/// Remove declaration metadata for `ann_tsym` (including a synthesized `@Repeatable`
/// container holding `ann_tsym`) from `sym` (`SymbolMetadata.removeDeclarationMetadata`).
fn remove_declaration_metadata(ctx: &mut CompilerContext<'_>, sym: SymId, ann_tsym: SymId) {
    let val_name = ctx.names.value;
    let attrs = std::mem::take(&mut ctx.syms[sym].metadata.attributes);
    let mut keep = Vec::with_capacity(attrs.len());
    for attr in attrs {
        if ctx.types[attr.ty].tsym == Some(ann_tsym) {
            continue;
        }
        let is_container_for_ann = attr.synthesized
            && attr.values.first().is_some_and(|&(msym, ref val)| {
                ctx.syms[msym].name == val_name
                    && matches!(
                        val,
                        Attribute::Array { values, .. }
                            if matches!(
                                values.first(),
                                Some(Attribute::Compound(inner))
                                    if ctx.types[inner.ty].tsym == Some(ann_tsym)
                            )
                    )
            });
        if !is_container_for_ann {
            keep.push(attr);
        }
    }
    ctx.syms[sym].metadata.attributes = keep;
}

/// Validate a type-use or type-parameter annotation (`Check.validateTypeAnnotation`).
pub(crate) fn validate_type_annotation(
    ctx: &mut CompilerContext<'_>,
    ann_tree: TreeId,
    sym: Option<SymId>,
    is_type_param: bool,
) {
    validate_annotation_tree(ctx, ann_tree);

    let Some(ann_ty) = ctx.trees[ann_tree].ty else {
        return;
    };
    if types::is_erroneous(ctx, ann_ty) {
        return;
    }
    let Some(ann_tsym) = ctx.types[ann_ty].tsym else {
        return;
    };
    ctx.complete(ann_tsym);
    if (ctx.syms[ann_tsym].flags & flags::ANNOTATION) == 0 {
        return;
    }

    let ann_pos = ctx.trees[ann_tree].pos;
    if let Some(s) = sym {
        let _ = get_applicable_targets(ctx, ann_tsym, s, ann_pos);
    }

    if !is_type_annotation_sym(ctx, ann_tsym, is_type_param) {
        let name = type_display_name(ctx, ann_ty);
        ctx.log.error(
            ann_pos,
            "compiler.err.annotation.type.not.applicable.to.type",
            vec![name.clone()],
            format!("annotation @{name} not applicable in this type context"),
        );
    }
}

/// Validate duplicate member values, missing non-default elements, and `@Target` duplicates
/// on a single `JCAnnotation` (`Check.validateAnnotation(JCAnnotation)` lines 3699-3765).
fn validate_annotation_members(ctx: &mut CompilerContext<'_>, ann_tree: TreeId) -> bool {
    let (ann_pos, args) = match &ctx.trees[ann_tree].kind {
        TreeKind::Annotation { args, .. } => (ctx.trees[ann_tree].pos, args.clone()),
        _ => return true,
    };
    let Some(ann_ty) = ctx.trees[ann_tree].ty else {
        return true;
    };
    if types::is_erroneous(ctx, ann_ty) {
        return true;
    }
    let Some(ann_tsym) = ctx.types[ann_ty].tsym else {
        return true;
    };
    ctx.complete(ann_tsym);

    // Collect annotation elements in declaration order.
    let scope = match &ctx.syms[ann_tsym].detail {
        SymKind::Class(c) => c.members_field,
        _ => None,
    };
    let mut elements_ordered: Vec<SymId> = Vec::new();
    let mut remaining: HashSet<SymId> = HashSet::new();
    if let Some(sc) = scope {
        for s in ctx.scopes.local_symbols(sc) {
            if ctx.syms[s].kind == Kind::Mth
                && (ctx.syms[s].flags & flags::SYNTHETIC) == 0
                && types::param_types(ctx, ctx.syms[s].ty).is_empty()
            {
                elements_ordered.push(s);
                remaining.insert(s);
            }
        }
    }

    let mut is_valid = true;
    let ann_disp = type_display_name(ctx, ann_ty);

    for arg in &args {
        let TreeKind::Assign { lhs, .. } = ctx.trees[*arg].kind else {
            continue;
        };
        let Some(msym) = tree_info::symbol(&ctx.trees, lhs) else {
            continue;
        };
        if types::is_erroneous(ctx, ctx.syms[msym].ty) {
            continue;
        }
        if !remaining.remove(&msym) {
            is_valid = false;
            let mname = ctx.names.as_str(ctx.syms[msym].name).to_owned();
            ctx.log.error(
                ctx.trees[lhs].pos,
                "compiler.err.duplicate.annotation.member.value",
                vec![mname.clone(), ann_disp.clone()],
                format!("duplicate element '{mname}' in annotation @{ann_disp}"),
            );
        }
    }

    // Collect missing non-default elements in declaration order.
    let mut missing: Vec<String> = Vec::new();
    for m in elements_ordered {
        if !remaining.contains(&m) || types::is_erroneous(ctx, ctx.syms[m].ty) {
            continue;
        }
        let has_default = matches!(
            ctx.syms[m].detail,
            SymKind::Method(ref md) if md.default_value.is_some()
        );
        if !has_default {
            missing.push(ctx.names.as_str(ctx.syms[m].name).to_owned());
        }
    }

    if !missing.is_empty() {
        is_valid = false;
        let missing_joined = missing.join(",");
        let key = if missing.len() > 1 {
            "compiler.err.annotation.missing.default.value.1"
        } else {
            "compiler.err.annotation.missing.default.value"
        };
        ctx.log.error(
            ann_pos,
            key,
            vec![ann_disp.clone(), missing_joined.clone()],
            format!(
                "annotation @{ann_disp} is missing default values for elements {missing_joined}"
            ),
        );
    }

    // Special case: `@Target({...})` must not have repeated `ElementType` values.
    if Some(ann_tsym) == ctx.types[ctx.symtab.target_type].tsym
        && let Some(&first_arg) = args.first()
        && let TreeKind::Assign { lhs, rhs } = ctx.trees[first_arg].kind
        && let Some(msym) = tree_info::symbol(&ctx.trees, lhs)
        && ctx.syms[msym].name == ctx.names.value
        && let TreeKind::NewArray {
            elems: Some(ref elems),
            ..
        } = ctx.trees[rhs].kind
    {
        let elems_clone = elems.clone();
        let mut seen_targets: HashSet<SymId> = HashSet::new();
        for elem in elems_clone {
            if let Some(esym) = tree_info::symbol(&ctx.trees, elem)
                && !seen_targets.insert(esym)
            {
                is_valid = false;
                ctx.log.error(
                    ctx.trees[elem].pos,
                    "compiler.err.repeated.annotation.target",
                    Vec::new(),
                    "repeated annotation target".to_owned(),
                );
            }
        }
    }

    is_valid
}

/// Check whether a synthesized `@Container(value = { ... })` annotation would pass
/// `validateAnnotationDeferErrors` (i.e. all elements other than `value` have defaults).
pub(crate) fn validate_container_annotation_defer(
    ctx: &mut CompilerContext<'_>,
    container_sym: SymId,
) -> bool {
    ctx.complete(container_sym);
    let scope = match &ctx.syms[container_sym].detail {
        SymKind::Class(c) => c.members_field,
        _ => return true,
    };
    let Some(sc) = scope else {
        return true;
    };
    for s in ctx.scopes.local_symbols(sc) {
        if ctx.syms[s].kind == Kind::Mth
            && ctx.syms[s].name != ctx.names.value
            && (ctx.syms[s].flags & flags::SYNTHETIC) == 0
            && types::param_types(ctx, ctx.syms[s].ty).is_empty()
            && !types::is_erroneous(ctx, ctx.syms[s].ty)
        {
            let has_default = matches!(
                ctx.syms[s].detail,
                SymKind::Method(ref md) if md.default_value.is_some()
            );
            if !has_default {
                return false;
            }
        }
    }
    true
}

/// Validate `@Repeatable(Container.class)` on an annotation interface declaration
/// (`Check.validateRepeatable`, lines 3335-3508).
pub(crate) fn validate_repeatable(
    ctx: &mut CompilerContext<'_>,
    contained_sym: SymId,
    repeatable: &Compound,
    pos: Pos,
) {
    let container_ty = match repeatable.values.first() {
        Some((msym, Attribute::Class { class_type, .. }))
            if ctx.syms[*msym].name == ctx.names.value =>
        {
            *class_type
        }
        _ => return,
    };
    if types::is_erroneous(ctx, container_ty) {
        return;
    }
    let Some(container_sym) = ctx.types[container_ty].tsym else {
        return;
    };
    ctx.complete(container_sym);
    ctx.complete(contained_sym);

    validate_repeatable_value(ctx, container_sym, contained_sym, pos);
    validate_repeatable_retention(ctx, container_sym, contained_sym, pos);
    validate_repeatable_documented(ctx, container_sym, contained_sym, pos);
    validate_repeatable_inherited(ctx, container_sym, contained_sym, pos);
    validate_repeatable_target(ctx, container_sym, contained_sym, pos);
    validate_repeatable_default(ctx, container_sym, pos);
}

fn validate_repeatable_value(
    ctx: &mut CompilerContext<'_>,
    container: SymId,
    contained: SymId,
    pos: Pos,
) {
    let container_name = sym_display_name(ctx, container);
    let scope = match &ctx.syms[container].detail {
        SymKind::Class(c) => c.members_field,
        _ => None,
    };
    let val_sym = scope.and_then(|sc| {
        ctx.scopes
            .get_symbols_by_name(sc, ctx.names.value)
            .into_iter()
            .find(|&s| ctx.syms[s].kind == Kind::Mth)
    });
    if let Some(m) = val_sym {
        let ret = types::return_type(ctx, ctx.syms[m].ty);
        let contained_ty = ctx.syms[contained].ty;
        let expected = types::make_array_type(ctx, contained_ty);
        let ok = ctx.types[ret].tag == TypeTag::Array
            && types::elemtype(ctx, ret).is_some_and(|e| types::is_same_type(ctx, e, contained_ty));
        if !ok {
            let ret_s = type_display_name(ctx, ret);
            let exp_s = type_display_name(ctx, expected);
            ctx.log.error(
                pos,
                "compiler.err.invalid.repeatable.annotation.value.return",
                vec![container_name.clone(), ret_s.clone(), exp_s.clone()],
                format!(
                    "containing annotation interface ({container_name}) must declare an element named 'value' of type {exp_s}, found {ret_s}"
                ),
            );
        }
    } else {
        ctx.log.error(
            pos,
            "compiler.err.invalid.repeatable.annotation.no.value",
            vec![container_name.clone()],
            format!("{container_name} is not a valid Repeatable: no value element declared"),
        );
    }
}

fn get_retention_policy(ctx: &CompilerContext<'_>, sym: SymId) -> RetentionPolicy {
    if let SymKind::Class(c) = &ctx.syms[sym].detail
        && let Some(ref meta) = c.annotation_type_metadata
        && let Some(ret) = meta.retention
    {
        return ret;
    }
    RetentionPolicy::Class
}

fn retention_name(r: RetentionPolicy) -> &'static str {
    match r {
        RetentionPolicy::Source => "SOURCE",
        RetentionPolicy::Class => "CLASS",
        RetentionPolicy::Runtime => "RUNTIME",
    }
}

fn validate_repeatable_retention(
    ctx: &mut CompilerContext<'_>,
    container: SymId,
    contained: SymId,
    pos: Pos,
) {
    let c_ret = get_retention_policy(ctx, container);
    let e_ret = get_retention_policy(ctx, contained);
    let bad = match e_ret {
        RetentionPolicy::Runtime => c_ret != RetentionPolicy::Runtime,
        RetentionPolicy::Class => c_ret == RetentionPolicy::Source,
        RetentionPolicy::Source => false,
    };
    if bad {
        let cname = sym_display_name(ctx, container);
        let ename = sym_display_name(ctx, contained);
        ctx.log.error(
            pos,
            "compiler.err.invalid.repeatable.annotation.retention",
            vec![
                cname.clone(),
                retention_name(c_ret).to_owned(),
                ename.clone(),
                retention_name(e_ret).to_owned(),
            ],
            format!(
                "retention of containing annotation interface ({cname}) is shorter than the retention of repeatable annotation interface ({ename})"
            ),
        );
    }
}

fn has_meta_annotation(ctx: &CompilerContext<'_>, sym: SymId, meta_ty: TypeId) -> bool {
    let Some(meta_tsym) = ctx.types[meta_ty].tsym else {
        return false;
    };
    ctx.syms[sym]
        .metadata
        .attributes
        .iter()
        .any(|c| ctx.types[c.ty].tsym == Some(meta_tsym))
}

fn validate_repeatable_documented(
    ctx: &mut CompilerContext<'_>,
    container: SymId,
    contained: SymId,
    pos: Pos,
) {
    if has_meta_annotation(ctx, contained, ctx.symtab.documented_type)
        && !has_meta_annotation(ctx, container, ctx.symtab.documented_type)
    {
        let cname = sym_display_name(ctx, container);
        let ename = sym_display_name(ctx, contained);
        ctx.log.error(
            pos,
            "compiler.err.invalid.repeatable.annotation.not.documented",
            vec![cname.clone(), ename.clone()],
            format!(
                "repeatable annotation interface ({ename}) is @Documented while containing annotation interface ({cname}) is not"
            ),
        );
    }
}

fn validate_repeatable_inherited(
    ctx: &mut CompilerContext<'_>,
    container: SymId,
    contained: SymId,
    pos: Pos,
) {
    if has_meta_annotation(ctx, contained, ctx.symtab.inherited_type)
        && !has_meta_annotation(ctx, container, ctx.symtab.inherited_type)
    {
        let cname = sym_display_name(ctx, container);
        let ename = sym_display_name(ctx, contained);
        ctx.log.error(
            pos,
            "compiler.err.invalid.repeatable.annotation.not.inherited",
            vec![cname.clone(), ename.clone()],
            format!(
                "repeatable annotation interface ({ename}) is @Inherited while containing annotation interface ({cname}) is not"
            ),
        );
    }
}

fn validate_repeatable_target(
    ctx: &mut CompilerContext<'_>,
    container: SymId,
    contained: SymId,
    pos: Pos,
) {
    let container_targets: HashSet<NameId> = get_target_names(ctx, container).into_iter().collect();
    let contained_targets: HashSet<NameId> = get_target_names(ctx, contained).into_iter().collect();

    if !is_target_subset_of(ctx, &container_targets, &contained_targets) {
        let cname = sym_display_name(ctx, container);
        let ename = sym_display_name(ctx, contained);
        ctx.log.error(
            pos,
            "compiler.err.invalid.repeatable.annotation.incompatible.target",
            vec![cname.clone(), ename.clone()],
            format!(
                "target of containing annotation interface ({cname}) is not a subset of target of repeatable annotation interface ({ename})"
            ),
        );
    }
}

fn is_target_subset_of(
    ctx: &CompilerContext<'_>,
    s: &HashSet<NameId>,
    t: &HashSet<NameId>,
) -> bool {
    for &n2 in s {
        let mut ok = false;
        for &n1 in t {
            if n1 == n2
                || (n1 == ctx.names.elem_type && n2 == ctx.names.elem_annotation_type)
                || (n1 == ctx.names.elem_type_use
                    && (n2 == ctx.names.elem_type
                        || n2 == ctx.names.elem_annotation_type
                        || n2 == ctx.names.elem_type_parameter))
            {
                ok = true;
                break;
            }
        }
        if !ok {
            return false;
        }
    }
    true
}

fn validate_repeatable_default(ctx: &mut CompilerContext<'_>, container: SymId, pos: Pos) {
    let scope = match &ctx.syms[container].detail {
        SymKind::Class(c) => c.members_field,
        _ => return,
    };
    let Some(sc) = scope else {
        return;
    };
    let cname = sym_display_name(ctx, container);
    let syms = ctx.scopes.local_symbols(sc);
    for elm in syms {
        if ctx.syms[elm].kind == Kind::Mth
            && ctx.syms[elm].name != ctx.names.value
            && matches!(ctx.syms[elm].detail, SymKind::Method(ref md) if md.default_value.is_none())
        {
            let ename = method_display_name(ctx, elm);
            ctx.log.error(
                pos,
                "compiler.err.invalid.repeatable.annotation.elem.nondefault",
                vec![cname.clone(), ename.clone()],
                format!(
                    "containing annotation interface ({cname}) does not have a default value for element {ename}"
                ),
            );
        }
    }
}

/// Extract explicit `@Target` element names, or `None` if `@Target` is absent on `ann_sym`.
pub(crate) fn get_explicit_target_names(
    ctx: &CompilerContext<'_>,
    ann_sym: SymId,
) -> Option<Vec<NameId>> {
    let target_tsym = ctx.types[ctx.symtab.target_type].tsym?;
    let compound = ctx.syms[ann_sym]
        .metadata
        .attributes
        .iter()
        .find(|c| ctx.types[c.ty].tsym == Some(target_tsym))?;
    let mut out = Vec::new();
    for &(msym, ref val) in &compound.values {
        if ctx.syms[msym].name == ctx.names.value {
            collect_enum_names(ctx, val, &mut out);
        }
    }
    Some(out)
}

fn collect_enum_names(ctx: &CompilerContext<'_>, val: &Attribute, out: &mut Vec<NameId>) {
    match val {
        Attribute::Enum { value, .. } => out.push(ctx.syms[*value].name),
        Attribute::Array { values, .. } => {
            for item in values {
                collect_enum_names(ctx, item, out);
            }
        }
        _ => {}
    }
}

fn default_target_names(ctx: &CompilerContext<'_>) -> Vec<NameId> {
    vec![
        ctx.names.elem_package,
        ctx.names.elem_type,
        ctx.names.elem_field,
        ctx.names.elem_method,
        ctx.names.elem_constructor,
        ctx.names.elem_annotation_type,
        ctx.names.elem_local_variable,
        ctx.names.elem_parameter,
        ctx.names.elem_record_component,
        ctx.names.elem_module,
    ]
}

fn get_target_names(ctx: &CompilerContext<'_>, ann_sym: SymId) -> Vec<NameId> {
    get_explicit_target_names(ctx, ann_sym).unwrap_or_else(|| default_target_names(ctx))
}

/// Return whether `ann_sym` is applicable as a type annotation (`Check.isTypeAnnotation`).
pub(crate) fn is_type_annotation_sym(
    ctx: &mut CompilerContext<'_>,
    ann_sym: SymId,
    is_type_param: bool,
) -> bool {
    ctx.complete(ann_sym);
    match get_explicit_target_names(ctx, ann_sym) {
        None => is_type_param,
        Some(targets) => targets.iter().any(|&t| {
            t == ctx.names.elem_type_use || (is_type_param && t == ctx.names.elem_type_parameter)
        }),
    }
}

/// Return whether `ann_sym` is applicable to declaration symbol `sym` (`Check.annotationApplicable`).
pub(crate) fn is_annotation_applicable_to_sym(
    ctx: &mut CompilerContext<'_>,
    ann_sym: SymId,
    sym: SymId,
) -> bool {
    ctx.complete(ann_sym);
    match get_applicable_targets(ctx, ann_sym, sym, crate::util::NOPOS) {
        None => true,
        Some(set) => !set.is_empty(),
    }
}

/// Compute the subset of `ann_sym`'s `@Target` values applicable to `sym`
/// (`Check.getApplicableTargets`, lines 3576-3651).
fn get_applicable_targets(
    ctx: &mut CompilerContext<'_>,
    ann_sym: SymId,
    sym: SymId,
    _pos: Pos,
) -> Option<HashSet<NameId>> {
    let targets = get_target_names(ctx, ann_sym);
    let mut applicable = HashSet::new();
    let skind = ctx.syms[sym].kind;
    let sflags = ctx.syms[sym].flags;
    let sname = ctx.syms[sym].name;
    let sty = ctx.syms[sym].ty;
    let sowner_kind = ctx.syms[sym].owner.map_or(Kind::Nil, |o| ctx.syms[o].kind);
    let is_ctor = skind == Kind::Mth && sname == ctx.names.init;
    let is_record_comp = is_record_component_sym(ctx, sym);
    let is_pkg_info = skind == Kind::Pck || (skind == Kind::Typ && sname == ctx.names.package_info);
    let is_mod_info = skind == Kind::Mdl
        || (skind == Kind::Typ
            && (sname == ctx.names.module_info || (sflags & flags::MODULE) != 0));
    let is_normal_type = skind == Kind::Typ && !is_pkg_info && !is_mod_info;

    for target in targets {
        if target == ctx.names.elem_type {
            if is_normal_type {
                applicable.insert(target);
            }
        } else if target == ctx.names.elem_field {
            if skind == Kind::Var
                && sowner_kind != Kind::Mth
                && (sflags & flags::PARAMETER) == 0
                && !is_record_comp
            {
                applicable.insert(target);
            }
        } else if target == ctx.names.elem_record_component {
            if is_record_comp {
                applicable.insert(target);
            }
        } else if target == ctx.names.elem_method {
            if skind == Kind::Mth && !is_ctor {
                applicable.insert(target);
            }
        } else if target == ctx.names.elem_parameter {
            if skind == Kind::Var && (sflags & flags::PARAMETER) != 0 {
                applicable.insert(target);
            }
        } else if target == ctx.names.elem_constructor {
            if is_ctor {
                applicable.insert(target);
            }
        } else if target == ctx.names.elem_local_variable {
            if skind == Kind::Var && sowner_kind == Kind::Mth && (sflags & flags::PARAMETER) == 0 {
                applicable.insert(target);
            }
        } else if target == ctx.names.elem_annotation_type {
            if is_normal_type && (sflags & flags::ANNOTATION) != 0 {
                applicable.insert(target);
            }
        } else if target == ctx.names.elem_package {
            if is_pkg_info {
                applicable.insert(target);
            }
        } else if target == ctx.names.elem_type_use {
            if skind == Kind::Var && sowner_kind == Kind::Mth && ctx.types[sty].tag == TypeTag::None
            {
                continue;
            }
            if is_normal_type
                || skind == Kind::Var
                || is_ctor
                || (skind == Kind::Mth
                    && ctx.types[types::return_type(ctx, sty)].tag != TypeTag::Void)
            {
                applicable.insert(target);
            }
        } else if target == ctx.names.elem_type_parameter {
            if is_normal_type && ctx.types[sty].tag == TypeTag::TypeVar {
                applicable.insert(target);
            }
        } else if target == ctx.names.elem_module && is_mod_info {
            applicable.insert(target);
        }
    }

    Some(applicable)
}

// =========================================================================
// Type annotation AST walker for a class body
// =========================================================================

fn validate_class_type_annotations(ctx: &mut CompilerContext<'_>, cdef: TreeId, cenv: EnvId) {
    let (typarams, extending, implementing, defs) = match &ctx.trees[cdef].kind {
        TreeKind::ClassDecl {
            typarams,
            extending,
            implementing,
            defs,
            ..
        } => (
            typarams.clone(),
            *extending,
            implementing.clone(),
            defs.clone(),
        ),
        _ => return,
    };

    for tp in typarams {
        scan_type_annotations(ctx, tp, cenv, false);
    }
    if let Some(ext) = extending {
        scan_type_annotations(ctx, ext, cenv, false);
    }
    for itf in implementing {
        scan_type_annotations(ctx, itf, cenv, false);
    }
    for def in defs {
        // Do not descend into named nested classes (each gets its own `check_class`).
        if matches!(ctx.trees[def].kind, TreeKind::ClassDecl { .. }) {
            continue;
        }
        scan_type_annotations(ctx, def, cenv, false);
    }
}

fn scan_type_annotations(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    inside_body: bool,
) {
    match ctx.trees[tree].kind.clone() {
        TreeKind::AnnotatedType {
            annotations,
            underlying_type,
        } => {
            annotate::enter_type_annotations(ctx, &annotations, env, None, false);
            scan_type_annotations(ctx, underlying_type, env, inside_body);
        }
        TreeKind::TypeParameter {
            annotations,
            bounds,
            ..
        } => {
            if !annotations.is_empty() {
                annotate::enter_type_annotations(ctx, &annotations, env, None, true);
            }
            for b in bounds {
                scan_type_annotations(ctx, b, env, inside_body);
            }
        }
        TreeKind::TypeArray { elemtype } => {
            scan_type_annotations(ctx, elemtype, env, inside_body);
        }
        TreeKind::TypeApply { clazz, arguments } => {
            scan_type_annotations(ctx, clazz, env, inside_body);
            for a in arguments {
                scan_type_annotations(ctx, a, env, inside_body);
            }
        }
        TreeKind::Select { selected, sym, .. } => {
            // Check JLS §9.7.4: a scoping construct (package or enclosing class of a `static`
            // nested type) cannot be annotated with a type-use annotation.
            let sel_is_static_type = sym.is_some_and(|s| {
                ctx.syms[s].kind == Kind::Typ && (ctx.syms[s].flags & flags::STATIC) != 0
            });
            let qual_is_pkg = tree_info::symbol(&ctx.trees, selected)
                .is_some_and(|s| ctx.syms[s].kind == Kind::Pck);
            if sel_is_static_type || qual_is_pkg {
                let mut q = selected;
                loop {
                    match ctx.trees[q].kind.clone() {
                        TreeKind::TypeApply { clazz, .. } => q = clazz,
                        TreeKind::AnnotatedType { annotations, .. } => {
                            let apos = annotations
                                .first()
                                .map_or(ctx.trees[q].pos, |&a| ctx.trees[a].pos);
                            ctx.log.error(
                                apos,
                                "compiler.err.type.annotation.inadmissible",
                                Vec::new(),
                                "scoping construct cannot be annotated with type-use annotation"
                                    .to_owned(),
                            );
                            break;
                        }
                        TreeKind::Select {
                            selected: inner, ..
                        } => q = inner,
                        _ => break,
                    }
                }
            }
            scan_type_annotations(ctx, selected, env, inside_body);
        }
        TreeKind::Wildcard { inner: Some(i), .. } => {
            scan_type_annotations(ctx, i, env, inside_body);
        }
        TreeKind::TypeIntersection { bounds } => {
            for b in bounds {
                scan_type_annotations(ctx, b, env, inside_body);
            }
        }
        TreeKind::TypeUnion { alternatives } => {
            for a in alternatives {
                scan_type_annotations(ctx, a, env, inside_body);
            }
        }
        TreeKind::VarDecl {
            mods,
            vartype,
            init,
            sym,
            ..
        } => {
            // For local variables inside bodies (not fields/params already processed by MemberEnter),
            // validate their declaration annotations if any.
            if inside_body
                && let TreeKind::Modifiers {
                    ref annotations, ..
                } = ctx.trees[mods].kind
                && !annotations.is_empty()
                && let Some(vsym) = sym
            {
                let anns = annotations.clone();
                annotate::enter_annotations(ctx, &anns, env, vsym);
            }
            if let Some(vt) = vartype {
                scan_type_annotations(ctx, vt, env, inside_body);
            }
            if let Some(init_e) = init {
                scan_type_annotations(ctx, init_e, env, true);
            }
        }
        TreeKind::MethodDecl {
            typarams,
            restype,
            recvparam,
            params,
            thrown,
            body,
            ..
        } => {
            for tp in typarams {
                scan_type_annotations(ctx, tp, env, false);
            }
            if let Some(rt) = restype {
                scan_type_annotations(ctx, rt, env, false);
            }
            if let Some(rp) = recvparam {
                scan_type_annotations(ctx, rp, env, false);
            }
            for p in params {
                scan_type_annotations(ctx, p, env, false);
            }
            for th in thrown {
                scan_type_annotations(ctx, th, env, false);
            }
            if let Some(b) = body {
                scan_type_annotations(ctx, b, env, true);
            }
        }
        TreeKind::Block { stats, .. } => {
            for st in stats {
                scan_type_annotations(ctx, st, env, true);
            }
        }
        TreeKind::NewArray {
            elemtype,
            dims,
            annotations,
            dim_annotations,
            elems,
        } => {
            if !annotations.is_empty() {
                annotate::enter_type_annotations(ctx, &annotations, env, None, false);
            }
            for da in dim_annotations {
                if !da.is_empty() {
                    annotate::enter_type_annotations(ctx, &da, env, None, false);
                }
            }
            if let Some(et) = elemtype {
                scan_type_annotations(ctx, et, env, inside_body);
            }
            for d in dims {
                scan_type_annotations(ctx, d, env, inside_body);
            }
            if let Some(el) = elems {
                for e in el {
                    scan_type_annotations(ctx, e, env, inside_body);
                }
            }
        }
        TreeKind::NewClass {
            encl,
            typeargs,
            clazz,
            args,
            ..
        } => {
            if let Some(e) = encl {
                scan_type_annotations(ctx, e, env, inside_body);
            }
            for ta in typeargs {
                scan_type_annotations(ctx, ta, env, inside_body);
            }
            scan_type_annotations(ctx, clazz, env, inside_body);
            for a in args {
                scan_type_annotations(ctx, a, env, inside_body);
            }
        }
        TreeKind::TypeCast { clazz, expr } => {
            scan_type_annotations(ctx, clazz, env, inside_body);
            scan_type_annotations(ctx, expr, env, inside_body);
        }
        TreeKind::InstanceOf { expr, pattern } => {
            scan_type_annotations(ctx, expr, env, inside_body);
            scan_type_annotations(ctx, pattern, env, inside_body);
        }
        TreeKind::Exec { expr } | TreeKind::Throw { expr } | TreeKind::Parens { expr } => {
            scan_type_annotations(ctx, expr, env, inside_body);
        }
        TreeKind::Return { expr: Some(e) } => {
            scan_type_annotations(ctx, e, env, inside_body);
        }
        TreeKind::If {
            cond,
            thenpart,
            elsepart,
        } => {
            scan_type_annotations(ctx, cond, env, inside_body);
            scan_type_annotations(ctx, thenpart, env, inside_body);
            if let Some(el) = elsepart {
                scan_type_annotations(ctx, el, env, inside_body);
            }
        }
        TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
            scan_type_annotations(ctx, cond, env, inside_body);
            scan_type_annotations(ctx, body, env, inside_body);
        }
        TreeKind::ForLoop {
            init,
            cond,
            step,
            body,
        } => {
            for s in init {
                scan_type_annotations(ctx, s, env, inside_body);
            }
            if let Some(c) = cond {
                scan_type_annotations(ctx, c, env, inside_body);
            }
            for s in step {
                scan_type_annotations(ctx, s, env, inside_body);
            }
            scan_type_annotations(ctx, body, env, inside_body);
        }
        TreeKind::EnhancedForLoop { var, expr, body } => {
            scan_type_annotations(ctx, var, env, inside_body);
            scan_type_annotations(ctx, expr, env, inside_body);
            scan_type_annotations(ctx, body, env, inside_body);
        }
        TreeKind::Try {
            resources,
            body,
            catchers,
            finalizer,
            ..
        } => {
            for r in resources {
                scan_type_annotations(ctx, r, env, inside_body);
            }
            scan_type_annotations(ctx, body, env, inside_body);
            for c in catchers {
                scan_type_annotations(ctx, c, env, inside_body);
            }
            if let Some(f) = finalizer {
                scan_type_annotations(ctx, f, env, inside_body);
            }
        }
        TreeKind::Catch { param, body } => {
            scan_type_annotations(ctx, param, env, inside_body);
            scan_type_annotations(ctx, body, env, inside_body);
        }
        TreeKind::Apply {
            typeargs,
            meth,
            args,
            ..
        } => {
            for ta in typeargs {
                scan_type_annotations(ctx, ta, env, inside_body);
            }
            scan_type_annotations(ctx, meth, env, inside_body);
            for a in args {
                scan_type_annotations(ctx, a, env, inside_body);
            }
        }
        TreeKind::Assign { lhs, rhs } | TreeKind::AssignOp { lhs, rhs, .. } => {
            scan_type_annotations(ctx, lhs, env, inside_body);
            scan_type_annotations(ctx, rhs, env, inside_body);
        }
        TreeKind::Binary { lhs, rhs, .. } => {
            scan_type_annotations(ctx, lhs, env, inside_body);
            scan_type_annotations(ctx, rhs, env, inside_body);
        }
        TreeKind::Unary { arg, .. } => {
            scan_type_annotations(ctx, arg, env, inside_body);
        }
        TreeKind::Conditional {
            cond,
            truepart,
            falsepart,
            ..
        } => {
            scan_type_annotations(ctx, cond, env, inside_body);
            scan_type_annotations(ctx, truepart, env, inside_body);
            scan_type_annotations(ctx, falsepart, env, inside_body);
        }
        TreeKind::Lambda { params, body, .. } => {
            for p in params {
                scan_type_annotations(ctx, p, env, inside_body);
            }
            scan_type_annotations(ctx, body, env, inside_body);
        }
        TreeKind::MemberReference { expr, typeargs, .. } => {
            scan_type_annotations(ctx, expr, env, inside_body);
            if let Some(tas) = typeargs {
                for ta in tas {
                    scan_type_annotations(ctx, ta, env, inside_body);
                }
            }
        }
        TreeKind::Indexed { indexed, index } => {
            scan_type_annotations(ctx, indexed, env, inside_body);
            scan_type_annotations(ctx, index, env, inside_body);
        }
        _ => {}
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

// =========================================================================
// Intersection bounds & body AST rules (`Check.checkIntersection`, JLS §8.9.2,
// §15.9.2, §15.12.1, §15.27.3)
// =========================================================================

fn check_intersection_bounds(ctx: &mut CompilerContext<'_>, err_pos: Pos, bound_trees: &[TreeId]) {
    let mut seen_erased: HashSet<SymId> = HashSet::new();
    let mut bound_tys: Vec<TypeId> = Vec::with_capacity(bound_trees.len());
    for (idx, &bt) in bound_trees.iter().enumerate() {
        let Some(bty) = ctx.trees[bt].ty else {
            return;
        };
        if types::is_erroneous(ctx, bty) {
            return;
        }
        let erased = types::erasure(ctx, bty);
        if idx >= 1 {
            let is_intf = ctx.types[erased].tag == TypeTag::Class
                && ctx.types[erased]
                    .tsym
                    .is_some_and(|s| (ctx.syms[s].flags & flags::INTERFACE) != 0);
            if !is_intf {
                ctx.log.error(
                    ctx.trees[bt].pos,
                    "compiler.err.intf.expected.here",
                    Vec::new(),
                    "interface expected here".to_owned(),
                );
                return;
            }
        }
        let prev_len = seen_erased.len();
        check_not_repeated(ctx, ctx.trees[bt].pos, erased, &mut seen_erased);
        if seen_erased.len() == prev_len && ctx.types[erased].tsym.is_some() {
            return;
        }
        bound_tys.push(bty);
    }

    if bound_tys.len() < 2 {
        return;
    }

    // 1. Check compatible generic supertype parameterizations across all bounds
    // (`Check.checkCompatibleSupertypes`, e.g. `String & Comparable<Bad>`).
    let mut seen_supers: HashMap<SymId, TypeId> = HashMap::new();
    for &bty in &bound_tys {
        for sup_ty in types::closure(ctx, bty) {
            let Some(ssym) = ctx.types[sup_ty].tsym else {
                continue;
            };
            if let Some(&prev_ty) = seen_supers.get(&ssym) {
                if !types::is_raw(ctx, prev_ty)
                    && !types::is_raw(ctx, sup_ty)
                    && !types::is_same_type(ctx, prev_ty, sup_ty)
                {
                    let sname = sym_display_name(ctx, ssym);
                    let a1 = type_display_name(ctx, prev_ty);
                    let a2 = type_display_name(ctx, sup_ty);
                    ctx.log.error(
                        err_pos,
                        "compiler.err.cant.inherit.diff.arg",
                        vec![sname.clone(), a1.clone(), a2.clone()],
                        format!("{sname} cannot be inherited with different arguments: <{a1}> and <{a2}>"),
                    );
                    return;
                }
            } else {
                seen_supers.insert(ssym, sup_ty);
            }
        }
    }

    // 2. Check method compatibility across all bounds (`Check.checkCompatibleAbstracts`,
    // `Check.checkOverrideClashes`, `Check.checkDefaultMethodClashes`).
    let mut methods_by_name: HashMap<NameId, Vec<(SymId, TypeId, SymId)>> = HashMap::new();
    for &bty in &bound_tys {
        let cap_ty = if ctx.types[bty].tag == TypeTag::Class {
            types::capture(ctx, bty)
        } else {
            bty
        };
        for sup_ty in types::closure(ctx, cap_ty) {
            let Some(ssym) = ctx.types[sup_ty].tsym else {
                continue;
            };
            if ssym
                == ctx.types[ctx.symtab.object_type]
                    .tsym
                    .unwrap_or(ctx.symtab.no_symbol)
            {
                continue;
            }
            ctx.complete(ssym);
            let members = match &ctx.syms[ssym].detail {
                SymKind::Class(c) => c.members_field,
                _ => None,
            };
            let Some(sc) = members else { continue };
            for m in ctx.scopes.local_symbols(sc) {
                let mflags = ctx.syms[m].flags;
                if ctx.syms[m].kind != Kind::Mth
                    || ctx.syms[m].name == ctx.names.init
                    || ctx.syms[m].name == ctx.names.clinit
                    || (mflags
                        & (flags::STATIC | flags::PRIVATE | flags::SYNTHETIC | flags::BRIDGE))
                        != 0
                {
                    continue;
                }
                let mt = types::member_type(ctx, cap_ty, m);
                let list = methods_by_name.entry(ctx.syms[m].name).or_default();
                if !list.iter().any(|&(em, _, _)| em == m) {
                    list.push((m, mt, ssym));
                }
            }
        }
    }

    for (name, list) in methods_by_name {
        if list.len() < 2 {
            continue;
        }
        for i in 0..list.len() {
            for j in (i + 1)..list.len() {
                let (m1, t1, o1) = list[i];
                let (m2, t2, o2) = list[j];
                if m1 == m2 || o1 == o2 {
                    continue;
                }
                let o1_sub_o2 = types::as_super(ctx, ctx.syms[o1].ty, o2).is_some();
                let o2_sub_o1 = types::as_super(ctx, ctx.syms[o2].ty, o1).is_some();
                if (o1_sub_o2 && types::overrides_ex(ctx, m1, m2, o1, false, false))
                    || (o2_sub_o1 && types::overrides_ex(ctx, m2, m1, o2, false, false))
                {
                    continue;
                }
                let subsig =
                    types::is_subsignature(ctx, t1, t2) || types::is_subsignature(ctx, t2, t1);
                if !subsig {
                    let e1 = types::erasure(ctx, t1);
                    let e2 = types::erasure(ctx, t2);
                    if types::has_same_args(ctx, e1, e2) {
                        let mname = ctx.names.as_str(name).to_owned();
                        let l1 = sym_display_name(ctx, o1);
                        let l2 = sym_display_name(ctx, o2);
                        ctx.log.error(
                            err_pos,
                            "compiler.err.name.clash.same.erasure.no.override",
                            vec![mname.clone(), l1.clone(), mname.clone(), l2.clone()],
                            format!(
                                "name clash: {mname} in {l1} and {mname} in {l2} have the same erasure, yet neither overrides the other"
                            ),
                        );
                        return;
                    }
                    continue;
                }
                // Override-equivalent methods from unrelated bounds:
                let f1_abs = (ctx.syms[m1].flags & flags::ABSTRACT) != 0;
                let f2_abs = (ctx.syms[m2].flags & flags::ABSTRACT) != 0;
                let o1_intf = (ctx.syms[o1].flags & flags::INTERFACE) != 0;
                let o2_intf = (ctx.syms[o2].flags & flags::INTERFACE) != 0;
                if !f1_abs && !f2_abs && o1_intf && o2_intf {
                    let mname = ctx.names.as_str(name).to_owned();
                    let l1 = sym_display_name(ctx, o1);
                    let l2 = sym_display_name(ctx, o2);
                    ctx.log.error(
                        err_pos,
                        "compiler.err.types.incompatible",
                        vec![l1.clone(), l2.clone(), mname.clone()],
                        format!("types {l1} and {l2} are incompatible; both define {mname}, but with unrelated defaults"),
                    );
                    return;
                }
                // Return-type-substitutability check.
                let r1 = types::return_type(ctx, t1);
                let r2 = types::return_type(ctx, t2);
                let ret_ok = if types::is_primitive(ctx, r1)
                    || types::is_primitive(ctx, r2)
                    || ctx.types[r1].tag == TypeTag::Void
                    || ctx.types[r2].tag == TypeTag::Void
                {
                    types::is_same_type(ctx, r1, r2)
                } else {
                    types::is_subtype(ctx, r1, r2) || types::is_subtype(ctx, r2, r1)
                };
                if !ret_ok {
                    let mname = ctx.names.as_str(name).to_owned();
                    let l1 = sym_display_name(ctx, o1);
                    let l2 = sym_display_name(ctx, o2);
                    ctx.log.error(
                        err_pos,
                        "compiler.err.types.incompatible",
                        vec![l1.clone(), l2.clone(), mname.clone()],
                        format!("types {l1} and {l2} are incompatible; incompatible return types for {mname}"),
                    );
                    return;
                }
            }
        }
    }
}

struct BodyRuleCtx {
    csym: SymId,
    in_static: bool,
    forbid_enum_static_ref: Option<SymId>,
    forbid_self_enum_const: Option<SymId>,
}

/// Post-attribution body validation pass called from `JavaCompiler::attribute_env`
/// after `Attr` has attributed all expressions and nested/local/anonymous classes in `env`.
pub(crate) fn check_attributed_env(ctx: &mut CompilerContext<'_>, env: EnvId) {
    let root = ctx.envs[env].tree;
    let mut classes = Vec::new();
    collect_attributed_classes(ctx, root, &mut classes);
    for (cdef, csym) in classes {
        check_class_body_rules(ctx, cdef, csym);
    }
}

fn collect_attributed_classes(
    ctx: &CompilerContext<'_>,
    tree: TreeId,
    out: &mut Vec<(TreeId, SymId)>,
) {
    let mut stack = vec![tree];
    while let Some(cur) = stack.pop() {
        match &ctx.trees[cur].kind {
            TreeKind::ClassDecl { sym, defs, .. } => {
                if let Some(csym) = *sym {
                    out.push((cur, csym));
                }
                for &d in defs.iter().rev() {
                    stack.push(d);
                }
            }
            TreeKind::CompilationUnit { defs, .. } => {
                for &d in defs.iter().rev() {
                    stack.push(d);
                }
            }
            TreeKind::MethodDecl { body: Some(b), .. } => stack.push(*b),
            TreeKind::Block { stats, .. } => {
                for &s in stats.iter().rev() {
                    stack.push(s);
                }
            }
            TreeKind::VarDecl { init: Some(e), .. } => stack.push(*e),
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                if let Some(d) = *def {
                    stack.push(d);
                }
                for &a in args.iter().rev() {
                    stack.push(a);
                }
                if let Some(e) = *encl {
                    stack.push(e);
                }
            }
            TreeKind::Apply { meth, args, .. } => {
                for &a in args.iter().rev() {
                    stack.push(a);
                }
                stack.push(*meth);
            }
            TreeKind::Select { selected, .. }
            | TreeKind::Exec { expr: selected }
            | TreeKind::Throw { expr: selected }
            | TreeKind::Parens { expr: selected }
            | TreeKind::Yield {
                value: selected, ..
            }
            | TreeKind::Unary { arg: selected, .. }
            | TreeKind::TypeCast { expr: selected, .. }
            | TreeKind::InstanceOf { expr: selected, .. }
            | TreeKind::MemberReference { expr: selected, .. }
            | TreeKind::LabeledStatement { body: selected, .. } => stack.push(*selected),
            TreeKind::Return { expr: Some(e) } => stack.push(*e),
            TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Binary { lhs, rhs, .. }
            | TreeKind::Indexed {
                indexed: lhs,
                index: rhs,
            } => {
                stack.push(*rhs);
                stack.push(*lhs);
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                stack.push(*falsepart);
                stack.push(*truepart);
                stack.push(*cond);
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                if let Some(el) = *elsepart {
                    stack.push(el);
                }
                stack.push(*thenpart);
                stack.push(*cond);
            }
            TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
                stack.push(*body);
                stack.push(*cond);
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                stack.push(*body);
                for &s in step.iter().rev() {
                    stack.push(s);
                }
                if let Some(c) = *cond {
                    stack.push(c);
                }
                for &i in init.iter().rev() {
                    stack.push(i);
                }
            }
            TreeKind::EnhancedForLoop { expr, body, .. } => {
                stack.push(*body);
                stack.push(*expr);
            }
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                for &c in cases.iter().rev() {
                    if let TreeKind::Case { guard, stats, .. } = &ctx.trees[c].kind {
                        for &s in stats.iter().rev() {
                            stack.push(s);
                        }
                        if let Some(g) = *guard {
                            stack.push(g);
                        }
                    }
                }
                stack.push(*selector);
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                if let Some(f) = *finalizer {
                    stack.push(f);
                }
                for &c in catchers.iter().rev() {
                    if let TreeKind::Catch { body: cb, .. } = ctx.trees[c].kind {
                        stack.push(cb);
                    }
                }
                stack.push(*body);
                for &r in resources.iter().rev() {
                    stack.push(r);
                }
            }
            TreeKind::Synchronized { lock, body } => {
                stack.push(*body);
                stack.push(*lock);
            }
            TreeKind::Assert { cond, detail } => {
                if let Some(d) = *detail {
                    stack.push(d);
                }
                stack.push(*cond);
            }
            TreeKind::NewArray { dims, elems, .. } => {
                if let Some(el) = elems {
                    for &e in el.iter().rev() {
                        stack.push(e);
                    }
                }
                for &d in dims.iter().rev() {
                    stack.push(d);
                }
            }
            TreeKind::Lambda { body, .. } => stack.push(*body),
            _ => {}
        }
    }
}

fn check_class_body_rules(ctx: &mut CompilerContext<'_>, cdef: TreeId, csym: SymId) {
    let defs = match &ctx.trees[cdef].kind {
        TreeKind::ClassDecl { defs, .. } => defs.clone(),
        _ => return,
    };
    let cflags = ctx.syms[csym].flags;
    let is_enum = (cflags & flags::ENUM) != 0;
    let anon_enum_parent = if is_anonymous(ctx, csym) {
        let st = types::supertype(ctx, ctx.syms[csym].ty);
        ctx.types[st]
            .tsym
            .filter(|&s| (ctx.syms[s].flags & flags::ENUM) != 0)
    } else {
        None
    };

    for def in defs {
        match ctx.trees[def].kind.clone() {
            TreeKind::ClassDecl { .. } => {
                // Nested classes are checked by their own `check_class_decl_members`.
            }
            TreeKind::Block {
                flags: bflags,
                stats,
                ..
            } => {
                let is_static = (bflags & flags::STATIC) != 0;
                let mut rctx = BodyRuleCtx {
                    csym,
                    in_static: is_static,
                    forbid_enum_static_ref: if !is_static {
                        anon_enum_parent.or_else(|| is_enum.then_some(csym))
                    } else {
                        None
                    },
                    forbid_self_enum_const: None,
                };
                for st in stats {
                    scan_body_rules(ctx, st, &mut rctx);
                }
            }
            TreeKind::MethodDecl {
                body: Some(b),
                sym: Some(msym),
                ..
            } => {
                let mflags = ctx.syms[msym].flags;
                let is_ctor = ctx.syms[msym].name == ctx.names.init;
                let is_static = (mflags & flags::STATIC) != 0;
                let mut rctx = BodyRuleCtx {
                    csym,
                    in_static: is_static,
                    forbid_enum_static_ref: if is_ctor && is_enum { Some(csym) } else { None },
                    forbid_self_enum_const: None,
                };
                scan_body_rules(ctx, b, &mut rctx);
            }
            TreeKind::VarDecl {
                init: Some(init_expr),
                sym: Some(vsym),
                ..
            } => {
                let vflags = ctx.syms[vsym].flags;
                let is_enum_const = (vflags & flags::ENUM) != 0;
                let is_static = (vflags & flags::STATIC) != 0;
                if is_enum_const {
                    if let TreeKind::NewClass { args, .. } = ctx.trees[init_expr].kind.clone() {
                        let mut rctx = BodyRuleCtx {
                            csym,
                            in_static: true,
                            forbid_enum_static_ref: None,
                            forbid_self_enum_const: Some(vsym),
                        };
                        for a in args {
                            scan_body_rules(ctx, a, &mut rctx);
                        }
                    }
                } else {
                    let mut rctx = BodyRuleCtx {
                        csym,
                        in_static: is_static,
                        forbid_enum_static_ref: if !is_static {
                            anon_enum_parent.or_else(|| is_enum.then_some(csym))
                        } else {
                            None
                        },
                        forbid_self_enum_const: None,
                    };
                    scan_body_rules(ctx, init_expr, &mut rctx);
                }
            }
            _ => {}
        }
    }
}

fn is_super_expr(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    match ctx.trees[tree].kind {
        TreeKind::Ident { name, .. } | TreeKind::Select { name, .. } => name == ctx.names._super,
        _ => false,
    }
}

fn check_lambda_object_override(ctx: &mut CompilerContext<'_>, pos: Pos, fi_ty: TypeId) {
    let erased = types::erasure(ctx, fi_ty);
    if ctx.types[erased].tag != TypeTag::Class {
        return;
    }
    let Some(obj_sym) = ctx.types[ctx.symtab.object_type].tsym else {
        return;
    };
    ctx.complete(obj_sym);
    let obj_scope = match &ctx.syms[obj_sym].detail {
        SymKind::Class(c) => c.members_field,
        _ => None,
    };
    let Some(obj_sc) = obj_scope else { return };
    for sup_ty in types::closure(ctx, fi_ty) {
        let Some(ssym) = ctx.types[sup_ty].tsym else {
            continue;
        };
        if (ctx.syms[ssym].flags & flags::INTERFACE) == 0 {
            continue;
        }
        ctx.complete(ssym);
        let members = match &ctx.syms[ssym].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        };
        let Some(sc) = members else { continue };
        for m in ctx.scopes.local_symbols(sc) {
            let mflags = ctx.syms[m].flags;
            if ctx.syms[m].kind != Kind::Mth
                || (mflags & flags::DEFAULT) == 0
                || (mflags & (flags::STATIC | flags::PRIVATE | flags::SYNTHETIC | flags::BRIDGE))
                    != 0
            {
                continue;
            }
            let mname = ctx.syms[m].name;
            let me = types::erasure(ctx, ctx.syms[m].ty);
            for obj_m in ctx.scopes.get_symbols_by_name(obj_sc, mname) {
                if ctx.syms[obj_m].kind != Kind::Mth {
                    continue;
                }
                let oflags = ctx.syms[obj_m].flags;
                if (oflags & (flags::STATIC | flags::PRIVATE)) != 0 {
                    continue;
                }
                let oe = types::erasure(ctx, ctx.syms[obj_m].ty);
                if types::has_same_args(ctx, me, oe)
                    && access_rank(oflags) < access_rank(mflags | flags::PUBLIC)
                {
                    let frag = cannot_override_frag(ctx, obj_m, m);
                    ctx.log.error(
                        pos,
                        "compiler.err.override.weaker.access",
                        vec![frag, "public".to_owned()],
                        format!(
                            "{} in java.lang.Object cannot implement {} in {}: attempting to assign weaker access privileges",
                            ctx.names.as_str(mname),
                            ctx.names.as_str(mname),
                            sym_display_name(ctx, ssym)
                        ),
                    );
                    return;
                }
            }
        }
    }
}

fn check_super_call_rules(
    ctx: &mut CompilerContext<'_>,
    apply_tree: TreeId,
    meth: TreeId,
    selected: TreeId,
    msym: SymId,
    csym: SymId,
) {
    let mflags = ctx.syms[msym].flags;
    // Check if `selected` is `T.super` where `T` is an interface.
    let qual_intf_sym =
        match ctx.trees[selected].kind {
            TreeKind::Select {
                selected: qual,
                name,
                ..
            } if name == ctx.names._super => ctx.trees[qual]
                .ty
                .and_then(|t| ctx.types[t].tsym)
                .filter(|&s| {
                    ctx.syms[s].kind == Kind::Typ && (ctx.syms[s].flags & flags::INTERFACE) != 0
                }),
            _ => None,
        };

    if let Some(tsym) = qual_intf_sym {
        if (mflags & flags::STATIC) != 0 {
            ctx.log.error(
                ctx.trees[apply_tree].pos,
                "compiler.err.illegal.static.intf.meth.call",
                Vec::new(),
                "illegal static interface method call".to_owned(),
            );
            return;
        }
        if (mflags & (flags::ABSTRACT | flags::DEFAULT)) == flags::ABSTRACT {
            let mname = method_display_name(ctx, msym);
            let oname = ctx.syms[msym]
                .owner
                .map_or_else(String::new, |o| sym_display_name(ctx, o));
            ctx.log.error(
                ctx.trees[meth].pos,
                "compiler.err.abstract.cant.be.accessed.directly",
                vec![mname.clone(), oname.clone()],
                format!("abstract method {mname} in {oname} cannot be accessed directly"),
            );
            return;
        }
        // Find nearest enclosing class/interface implementing `tsym` directly.
        let mut encl = Some(csym);
        let mut direct_encl = None;
        while let Some(cur) = encl {
            if ctx.syms[cur].kind == Kind::Typ {
                let itfs = types::interfaces(ctx, ctx.syms[cur].ty);
                if itfs.iter().any(|&it| ctx.types[it].tsym == Some(tsym)) {
                    direct_encl = Some(cur);
                    break;
                }
            }
            encl = ctx.syms[cur].owner;
        }
        if let Some(ec) = direct_encl {
            let direct_supers = types::direct_supertypes(ctx, ctx.syms[ec].ty);
            // 1. Redundant superinterface check (JLS §15.12.1): another direct supertype
            //    of `ec` is a subtype of `tsym`.
            for &sup_ty in &direct_supers {
                let Some(sup_sym) = ctx.types[sup_ty].tsym else {
                    continue;
                };
                if sup_sym != tsym && types::as_super(ctx, sup_ty, tsym).is_some() {
                    ctx.log.error(
                        ctx.trees[selected].pos,
                        "compiler.err.illegal.default.super.call",
                        vec![sym_display_name(ctx, tsym)],
                        format!(
                            "bad type qualifier {}; redundant interface",
                            sym_display_name(ctx, tsym)
                        ),
                    );
                    return;
                }
            }
            // 2. Overridden default method check (JLS §15.12.1): another direct supertype
            //    has a more specific method overriding `msym`.
            let t_closure: HashSet<SymId> = types::closure(ctx, ctx.syms[tsym].ty)
                .into_iter()
                .filter_map(|t| ctx.types[t].tsym)
                .collect();
            let mname = ctx.syms[msym].name;
            for &sup_ty in &direct_supers {
                let Some(sup_sym) = ctx.types[sup_ty].tsym else {
                    continue;
                };
                if sup_sym == tsym || t_closure.contains(&sup_sym) {
                    continue;
                }
                for s_ty in types::closure(ctx, sup_ty) {
                    let Some(osym) = ctx.types[s_ty].tsym else {
                        continue;
                    };
                    if t_closure.contains(&osym) {
                        continue;
                    }
                    ctx.complete(osym);
                    let members = match &ctx.syms[osym].detail {
                        SymKind::Class(c) => c.members_field,
                        _ => None,
                    };
                    let Some(sc) = members else { continue };
                    for other_m in ctx.scopes.get_symbols_by_name(sc, mname) {
                        if other_m == msym
                            || ctx.syms[other_m].kind != Kind::Mth
                            || (ctx.syms[other_m].flags
                                & (flags::STATIC | flags::PRIVATE | flags::ABSTRACT))
                                != 0
                        {
                            continue;
                        }
                        if types::overrides_ex(ctx, other_m, msym, osym, false, false) {
                            ctx.log.error(
                                ctx.trees[apply_tree].pos,
                                "compiler.err.illegal.default.super.call",
                                vec![sym_display_name(ctx, tsym)],
                                format!(
                                    "bad type qualifier {}; overridden method",
                                    sym_display_name(ctx, tsym)
                                ),
                            );
                            return;
                        }
                    }
                }
            }
        }
    } else if (mflags & (flags::ABSTRACT | flags::DEFAULT)) == flags::ABSTRACT {
        let mname = method_display_name(ctx, msym);
        let oname = ctx.syms[msym]
            .owner
            .map_or_else(String::new, |o| sym_display_name(ctx, o));
        ctx.log.error(
            ctx.trees[meth].pos,
            "compiler.err.abstract.cant.be.accessed.directly",
            vec![mname.clone(), oname.clone()],
            format!("abstract method {mname} in {oname} cannot be accessed directly"),
        );
    }
}

fn scan_body_rules(ctx: &mut CompilerContext<'_>, root: TreeId, rctx: &mut BodyRuleCtx) {
    enum Step {
        Visit(TreeId),
        RestoreEnum(Option<SymId>),
    }
    let mut stack = vec![Step::Visit(root)];
    while let Some(step) = stack.pop() {
        let tree = match step {
            Step::RestoreEnum(prev) => {
                rctx.forbid_enum_static_ref = prev;
                continue;
            }
            Step::Visit(t) => t,
        };
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl { .. } => {
                // Checked in its own `check_class_decl_members`.
            }
            TreeKind::Ident { sym: Some(s), .. } => {
                check_var_ref_rules(ctx, ctx.trees[tree].pos, s, rctx);
            }
            TreeKind::Select { selected, sym, .. } => {
                if let Some(s) = sym {
                    check_var_ref_rules(ctx, ctx.trees[tree].pos, s, rctx);
                }
                stack.push(Step::Visit(selected));
            }
            TreeKind::TypeCast { clazz, expr } => {
                if let TreeKind::TypeIntersection { ref bounds } = ctx.trees[clazz].kind {
                    let bounds = bounds.clone();
                    check_intersection_bounds(ctx, ctx.trees[tree].pos, &bounds);
                }
                stack.push(Step::Visit(expr));
            }
            TreeKind::Lambda { body, .. } => {
                if let Some(ty) = ctx.trees[tree].ty {
                    check_lambda_object_override(ctx, ctx.trees[tree].pos, ty);
                }
                let prev_enum = rctx.forbid_enum_static_ref.take();
                stack.push(Step::RestoreEnum(prev_enum));
                stack.push(Step::Visit(body));
            }
            TreeKind::MemberReference { expr, .. } => {
                if let Some(ty) = ctx.trees[tree].ty {
                    check_lambda_object_override(ctx, ctx.trees[tree].pos, ty);
                }
                stack.push(Step::Visit(expr));
            }
            TreeKind::NewClass {
                encl,
                clazz,
                args,
                def,
                ..
            } => {
                if let Some(cty) = ctx.trees[clazz].ty
                    && !types::is_erroneous(ctx, cty)
                    && ctx.types[cty].tag == TypeTag::Class
                    && let Some(target_sym) = ctx.types[cty].tsym
                {
                    let tflags = ctx.syms[target_sym].flags;
                    if def.is_none() && (tflags & (flags::ABSTRACT | flags::INTERFACE)) != 0 {
                        let cname = sym_display_name(ctx, target_sym);
                        ctx.log.error(
                            ctx.trees[tree].pos,
                            "compiler.err.abstract.cant.be.instantiated",
                            vec![cname.clone()],
                            format!("{cname} is abstract; cannot be instantiated"),
                        );
                    }
                    // JLS §15.9.2 (`local.cant.be.inst.static`): a non-static local class cannot be
                    // instantiated from a static context inside itself (or a nested static class).
                    if rctx.in_static
                        && (tflags
                            & (flags::STATIC | flags::INTERFACE | flags::ENUM | flags::RECORD))
                            == 0
                        && ctx.syms[target_sym]
                            .owner
                            .is_some_and(|o| ctx.syms[o].kind == Kind::Mth)
                    {
                        let mut cur = Some(rctx.csym);
                        let mut inside_local = false;
                        while let Some(c) = cur {
                            if c == target_sym {
                                inside_local = true;
                                break;
                            }
                            cur = ctx.syms[c].owner;
                        }
                        if inside_local {
                            let cname = sym_display_name(ctx, target_sym);
                            ctx.log.error(
                                ctx.trees[tree].pos,
                                "compiler.err.local.cant.be.inst.static",
                                vec![cname.clone()],
                                format!(
                                    "local class {cname} cannot be instantiated from a static context"
                                ),
                            );
                        }
                    }
                }
                for a in args.into_iter().rev() {
                    stack.push(Step::Visit(a));
                }
                if let Some(e) = encl {
                    stack.push(Step::Visit(e));
                }
            }
            TreeKind::Apply { meth, args, .. } => {
                if let TreeKind::Select {
                    selected,
                    sym: Some(msym),
                    ..
                } = ctx.trees[meth].kind
                    && ctx.syms[msym].kind == Kind::Mth
                    && is_super_expr(ctx, selected)
                {
                    check_super_call_rules(ctx, tree, meth, selected, msym, rctx.csym);
                }
                for a in args.into_iter().rev() {
                    stack.push(Step::Visit(a));
                }
                stack.push(Step::Visit(meth));
            }
            TreeKind::Block { stats, .. } => {
                for s in stats.into_iter().rev() {
                    stack.push(Step::Visit(s));
                }
            }
            TreeKind::VarDecl { init: Some(e), .. } => {
                stack.push(Step::Visit(e));
            }
            TreeKind::Exec { expr }
            | TreeKind::Throw { expr }
            | TreeKind::Parens { expr }
            | TreeKind::Yield { value: expr, .. }
            | TreeKind::Unary { arg: expr, .. }
            | TreeKind::InstanceOf { expr, .. }
            | TreeKind::Return { expr: Some(expr) }
            | TreeKind::LabeledStatement { body: expr, .. } => {
                stack.push(Step::Visit(expr));
            }
            TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Binary { lhs, rhs, .. }
            | TreeKind::Indexed {
                indexed: lhs,
                index: rhs,
            } => {
                stack.push(Step::Visit(rhs));
                stack.push(Step::Visit(lhs));
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                stack.push(Step::Visit(falsepart));
                stack.push(Step::Visit(truepart));
                stack.push(Step::Visit(cond));
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                if let Some(el) = elsepart {
                    stack.push(Step::Visit(el));
                }
                stack.push(Step::Visit(thenpart));
                stack.push(Step::Visit(cond));
            }
            TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
                stack.push(Step::Visit(body));
                stack.push(Step::Visit(cond));
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                stack.push(Step::Visit(body));
                for s in step.into_iter().rev() {
                    stack.push(Step::Visit(s));
                }
                if let Some(c) = cond {
                    stack.push(Step::Visit(c));
                }
                for i in init.into_iter().rev() {
                    stack.push(Step::Visit(i));
                }
            }
            TreeKind::EnhancedForLoop { expr, body, .. } => {
                stack.push(Step::Visit(body));
                stack.push(Step::Visit(expr));
            }
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                for c in cases.into_iter().rev() {
                    if let TreeKind::Case { guard, stats, .. } = ctx.trees[c].kind.clone() {
                        for s in stats.into_iter().rev() {
                            stack.push(Step::Visit(s));
                        }
                        if let Some(g) = guard {
                            stack.push(Step::Visit(g));
                        }
                    }
                }
                stack.push(Step::Visit(selector));
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                if let Some(f) = finalizer {
                    stack.push(Step::Visit(f));
                }
                for c in catchers.into_iter().rev() {
                    if let TreeKind::Catch { body: cb, .. } = ctx.trees[c].kind {
                        stack.push(Step::Visit(cb));
                    }
                }
                stack.push(Step::Visit(body));
                for r in resources.into_iter().rev() {
                    stack.push(Step::Visit(r));
                }
            }
            TreeKind::Synchronized { lock, body } => {
                stack.push(Step::Visit(body));
                stack.push(Step::Visit(lock));
            }
            TreeKind::Assert { cond, detail } => {
                if let Some(d) = detail {
                    stack.push(Step::Visit(d));
                }
                stack.push(Step::Visit(cond));
            }
            TreeKind::NewArray { dims, elems, .. } => {
                if let Some(el) = elems {
                    for e in el.into_iter().rev() {
                        stack.push(Step::Visit(e));
                    }
                }
                for d in dims.into_iter().rev() {
                    stack.push(Step::Visit(d));
                }
            }
            _ => {}
        }
    }
}

fn check_var_ref_rules(ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId, rctx: &BodyRuleCtx) {
    if ctx.syms[sym].kind != Kind::Var {
        return;
    }
    if let Some(self_const) = rctx.forbid_self_enum_const
        && sym == self_const
    {
        ctx.log.error(
            pos,
            "compiler.err.illegal.self.ref",
            Vec::new(),
            "self-reference in initializer".to_owned(),
        );
        return;
    }
    if let Some(enum_sym) = rctx.forbid_enum_static_ref
        && ctx.syms[sym].owner == Some(enum_sym)
        && (ctx.syms[sym].flags & flags::STATIC) != 0
    {
        let is_const = matches!(
            &ctx.syms[sym].detail,
            SymKind::Var(v) if v.const_value.is_some()
        );
        if !is_const {
            ctx.log.error(
                pos,
                "compiler.err.illegal.enum.static.ref",
                Vec::new(),
                "illegal reference to static field from initializer".to_owned(),
            );
        }
    }
}
