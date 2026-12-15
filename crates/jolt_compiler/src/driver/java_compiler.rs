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
// Rust port of OpenJDK javac 25.0.3 main/JavaCompiler.java.

use hashbrown::{HashMap, HashSet};

use crate::Source;
use crate::code::{SymId, SymKind, types};
use crate::comp::env::EnvId;
use crate::context::CompilerContext;
use crate::tree::{TreeId, TreeKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CompileState {
    Init = 0,
    Attr = 1,
    Flow = 2,
    Desugar = 3,
}

#[derive(Default)]
struct PipelineState {
    states: HashMap<EnvId, CompileState>,
    desugared_envs: HashMap<EnvId, Vec<(EnvId, TreeId)>>,
    desugar_in_progress: HashSet<EnvId>,
}

impl PipelineState {
    fn state(&self, env: EnvId) -> CompileState {
        self.states.get(&env).copied().unwrap_or(CompileState::Init)
    }

    fn set_state(&mut self, env: EnvId, state: CompileState) {
        self.states.insert(env, state);
    }
}

/// Exact `JavaCompiler.compile()` pipeline with `CompilePolicy::BY_TODO`:
/// 1. Parse all sources via Jolt's borrowed CST (`jolt_java_syntax`) into `JCTree` arena.
/// 2. `Modules.initModules` + `Enter.complete` (which drives `TypeEnter` + `MemberEnter` + `Annotate`).
/// 3. For each environment in `Todo`: `attribute` → `flow` → `desugar` (`ScanNested` deps → `TransTypes` → `TransPatterns` → `LambdaToMethod` → `Lower`) → `generate` (`Gen` → `ClassWriter`).
pub(crate) fn compile(ctx: &mut CompilerContext<'_>, sources: &[Source]) {
    // 1. Parse all inputs into JCTree CompilationUnits
    let mut roots: Vec<TreeId> = Vec::with_capacity(sources.len());
    for source in sources {
        let src_idx = ctx.log.add_source(source.path.clone(), source.text.clone());
        let prev = ctx.log.use_source(Some(src_idx));
        let unit = crate::tree::cst_bridge::parse_unit(ctx, src_idx, &source.text);
        ctx.log.use_source(prev);
        roots.push(unit);
    }
    if ctx.log.nerrors() > 0 {
        return;
    }

    // 2. Modules + Enter (+ TypeEnter, MemberEnter, Annotate)
    crate::comp::modules::init_modules(ctx, &roots);
    crate::comp::enter::complete(ctx, &roots);

    // 3. BY_TODO loop: attribute -> flow -> desugar -> generate
    // Note: matching JavaCompiler.java BY_TODO, attribute() runs even when Enter
    // reported errors so Check/Attr report secondary diagnostics; flow/desugar/generate
    // are gated by error count.
    let mut pipeline = PipelineState::default();
    while let Some(env) = ctx.todo.pop() {
        compile_env(ctx, &mut pipeline, env);
    }
}

fn source_index_for(ctx: &CompilerContext<'_>, env: EnvId) -> Option<usize> {
    let toplevel = ctx.envs[env].toplevel;
    match ctx.trees[toplevel].kind {
        TreeKind::CompilationUnit { source_index, .. } => Some(source_index),
        _ => None,
    }
}

fn attribute_env(ctx: &mut CompilerContext<'_>, pipeline: &mut PipelineState, env: EnvId) {
    if pipeline.state(env) >= CompileState::Attr {
        return;
    }
    let prev = ctx.log.use_source(source_index_for(ctx, env));
    crate::comp::attr::attrib(ctx, env);
    pipeline.set_state(env, CompileState::Attr);
    ctx.log.use_source(prev);
}

fn flow_env(ctx: &mut CompilerContext<'_>, pipeline: &mut PipelineState, env: EnvId) {
    if pipeline.state(env) >= CompileState::Flow || ctx.log.nerrors() > 0 {
        return;
    }
    let prev = ctx.log.use_source(source_index_for(ctx, env));
    crate::comp::flow::analyze_tree(ctx, env);
    pipeline.set_state(env, CompileState::Flow);
    ctx.log.use_source(prev);
}

fn compile_env(ctx: &mut CompilerContext<'_>, pipeline: &mut PipelineState, env: EnvId) {
    attribute_env(ctx, pipeline, env);
    flow_env(ctx, pipeline, env);

    if ctx.log.nerrors() == 0 {
        let mut results = Vec::new();
        desugar_env(ctx, pipeline, env, &mut results);
        if ctx.log.nerrors() == 0 {
            let prev = ctx.log.use_source(source_index_for(ctx, env));
            for (cenv, cdef) in results {
                generate(ctx, cenv, cdef);
            }
            ctx.log.use_source(prev);
        }
    }
}

/// `JavaCompiler.desugar` (`JavaCompiler.java:1540-1635`):
/// Before running `TransTypes` on `env`, scan all nested/enclosing class declarations
/// in `env` for superclass/superinterface dependencies in other compilation units and
/// run `attribute` -> `flow` -> `desugar` on them first (caching their desugared output
/// in `pipeline.desugared_envs`) so `TransTypes` never erases an unattributed superclass.
fn desugar_env(
    ctx: &mut CompilerContext<'_>,
    pipeline: &mut PipelineState,
    env: EnvId,
    results: &mut Vec<(EnvId, TreeId)>,
) {
    if let Some(cached) = pipeline.desugared_envs.remove(&env) {
        results.extend(cached);
        return;
    }
    if pipeline.state(env) >= CompileState::Desugar || ctx.log.nerrors() > 0 {
        return;
    }
    if !pipeline.desugar_in_progress.insert(env) {
        return;
    }

    // Collect superclass/superinterface compilation-unit dependencies (`ScanNested`).
    let mut dep_envs = Vec::new();
    let mut seen_deps = HashSet::new();
    let root_tree = ctx.envs[env].tree;
    scan_nested_deps(ctx, env, root_tree, &mut seen_deps, &mut dep_envs);

    // Ensure every dependency is attributed & flow-analyzed before any TransTypes erasure,
    // then desugared and cached for when its own Todo turn arrives.
    for dep_env in dep_envs {
        if pipeline.state(dep_env) < CompileState::Desugar
            && !pipeline.desugar_in_progress.contains(&dep_env)
        {
            attribute_env(ctx, pipeline, dep_env);
            flow_env(ctx, pipeline, dep_env);
            if ctx.log.nerrors() == 0 {
                let mut dep_results = Vec::new();
                desugar_env(ctx, pipeline, dep_env, &mut dep_results);
                if ctx.log.nerrors() == 0 {
                    pipeline.desugared_envs.insert(dep_env, dep_results);
                }
            }
        }
    }

    if ctx.log.nerrors() == 0 {
        let prev = ctx.log.use_source(source_index_for(ctx, env));
        let tree = ctx.envs[env].tree;
        let tree = crate::comp::trans_types::translate_toplevel_class(ctx, tree, env);
        let tree = crate::comp::trans_patterns::translate_toplevel_class(ctx, tree, env);
        let tree = crate::comp::lambda_to_method::translate_toplevel_class(ctx, tree, env);
        let lowered = crate::comp::lower::translate_toplevel_class(ctx, tree, env);
        for cdef in lowered {
            results.push((env, cdef));
        }
        pipeline.set_state(env, CompileState::Desugar);
        ctx.log.use_source(prev);
    }

    pipeline.desugar_in_progress.remove(&env);
}

fn outermost_class_sym(ctx: &CompilerContext<'_>, mut sym: SymId) -> SymId {
    for _ in 0..64 {
        let Some(owner) = ctx.syms[sym].owner else {
            break;
        };
        if matches!(ctx.syms[owner].detail, SymKind::Class(_)) {
            sym = owner;
        } else {
            break;
        }
    }
    sym
}

fn collect_super_dep(
    ctx: &mut CompilerContext<'_>,
    current_env: EnvId,
    csym: SymId,
    seen_deps: &mut HashSet<EnvId>,
    dep_envs: &mut Vec<EnvId>,
) {
    let mut worklist = vec![csym];
    let mut visited = HashSet::new();
    while let Some(c) = worklist.pop() {
        if !visited.insert(c) {
            continue;
        }
        let cty = ctx.syms[c].ty;
        let st = types::supertype(ctx, cty);
        if let Some(st_sym) = ctx.types[st].tsym {
            let outer = outermost_class_sym(ctx, st_sym);
            if let Some(&dep_env) = ctx.type_envs.get(&outer)
                && dep_env != current_env
                && seen_deps.insert(dep_env)
            {
                dep_envs.push(dep_env);
            }
            worklist.push(st_sym);
        }
        for intf in types::interfaces(ctx, cty) {
            if let Some(isym) = ctx.types[intf].tsym {
                let outer = outermost_class_sym(ctx, isym);
                if let Some(&dep_env) = ctx.type_envs.get(&outer)
                    && dep_env != current_env
                    && seen_deps.insert(dep_env)
                {
                    dep_envs.push(dep_env);
                }
                worklist.push(isym);
            }
        }
    }
}

fn scan_nested_deps(
    ctx: &mut CompilerContext<'_>,
    current_env: EnvId,
    tree: TreeId,
    seen_deps: &mut HashSet<EnvId>,
    dep_envs: &mut Vec<EnvId>,
) {
    let kind = ctx.trees[tree].kind.clone();
    match kind {
        TreeKind::ClassDecl { sym, defs, .. } => {
            if let Some(csym) = sym {
                collect_super_dep(ctx, current_env, csym, seen_deps, dep_envs);
            }
            for def in defs {
                scan_nested_deps(ctx, current_env, def, seen_deps, dep_envs);
            }
        }
        TreeKind::MethodDecl { body, .. } => {
            if let Some(b) = body {
                scan_nested_deps(ctx, current_env, b, seen_deps, dep_envs);
            }
        }
        TreeKind::VarDecl { init, .. } => {
            if let Some(i) = init {
                scan_nested_deps(ctx, current_env, i, seen_deps, dep_envs);
            }
        }
        TreeKind::Block { stats, .. } => {
            for s in stats {
                scan_nested_deps(ctx, current_env, s, seen_deps, dep_envs);
            }
        }
        TreeKind::NewClass {
            encl, args, def, ..
        } => {
            if let Some(e) = encl {
                scan_nested_deps(ctx, current_env, e, seen_deps, dep_envs);
            }
            for a in args {
                scan_nested_deps(ctx, current_env, a, seen_deps, dep_envs);
            }
            if let Some(d) = def {
                scan_nested_deps(ctx, current_env, d, seen_deps, dep_envs);
            }
        }
        TreeKind::Lambda { body, .. } => {
            scan_nested_deps(ctx, current_env, body, seen_deps, dep_envs);
        }
        TreeKind::If {
            cond,
            thenpart,
            elsepart,
        } => {
            scan_nested_deps(ctx, current_env, cond, seen_deps, dep_envs);
            scan_nested_deps(ctx, current_env, thenpart, seen_deps, dep_envs);
            if let Some(e) = elsepart {
                scan_nested_deps(ctx, current_env, e, seen_deps, dep_envs);
            }
        }
        TreeKind::ForLoop {
            init,
            cond,
            step,
            body,
        } => {
            for s in init {
                scan_nested_deps(ctx, current_env, s, seen_deps, dep_envs);
            }
            if let Some(c) = cond {
                scan_nested_deps(ctx, current_env, c, seen_deps, dep_envs);
            }
            for s in step {
                scan_nested_deps(ctx, current_env, s, seen_deps, dep_envs);
            }
            scan_nested_deps(ctx, current_env, body, seen_deps, dep_envs);
        }
        TreeKind::EnhancedForLoop { expr, body, .. } => {
            scan_nested_deps(ctx, current_env, expr, seen_deps, dep_envs);
            scan_nested_deps(ctx, current_env, body, seen_deps, dep_envs);
        }
        TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
            scan_nested_deps(ctx, current_env, cond, seen_deps, dep_envs);
            scan_nested_deps(ctx, current_env, body, seen_deps, dep_envs);
        }
        TreeKind::Try {
            resources,
            body,
            catchers,
            finalizer,
            ..
        } => {
            for r in resources {
                scan_nested_deps(ctx, current_env, r, seen_deps, dep_envs);
            }
            scan_nested_deps(ctx, current_env, body, seen_deps, dep_envs);
            for c in catchers {
                scan_nested_deps(ctx, current_env, c, seen_deps, dep_envs);
            }
            if let Some(f) = finalizer {
                scan_nested_deps(ctx, current_env, f, seen_deps, dep_envs);
            }
        }
        TreeKind::Catch { body, .. } | TreeKind::Synchronized { body, .. } => {
            scan_nested_deps(ctx, current_env, body, seen_deps, dep_envs);
        }
        TreeKind::Switch {
            selector, cases, ..
        }
        | TreeKind::SwitchExpression {
            selector, cases, ..
        } => {
            scan_nested_deps(ctx, current_env, selector, seen_deps, dep_envs);
            for c in cases {
                scan_nested_deps(ctx, current_env, c, seen_deps, dep_envs);
            }
        }
        TreeKind::Case { guard, stats, .. } => {
            if let Some(g) = guard {
                scan_nested_deps(ctx, current_env, g, seen_deps, dep_envs);
            }
            for s in stats {
                scan_nested_deps(ctx, current_env, s, seen_deps, dep_envs);
            }
        }
        TreeKind::Exec { expr }
        | TreeKind::Throw { expr }
        | TreeKind::Yield { value: expr, .. }
        | TreeKind::Parens { expr }
        | TreeKind::Unary { arg: expr, .. }
        | TreeKind::TypeCast { expr, .. }
        | TreeKind::InstanceOf { expr, .. }
        | TreeKind::Select { selected: expr, .. } => {
            scan_nested_deps(ctx, current_env, expr, seen_deps, dep_envs);
        }
        TreeKind::Return { expr } => {
            if let Some(e) = expr {
                scan_nested_deps(ctx, current_env, e, seen_deps, dep_envs);
            }
        }
        TreeKind::LabeledStatement { body, .. } => {
            scan_nested_deps(ctx, current_env, body, seen_deps, dep_envs);
        }
        TreeKind::Apply { meth, args, .. } => {
            scan_nested_deps(ctx, current_env, meth, seen_deps, dep_envs);
            for a in args {
                scan_nested_deps(ctx, current_env, a, seen_deps, dep_envs);
            }
        }
        TreeKind::Binary { lhs, rhs, .. }
        | TreeKind::Assign { lhs, rhs }
        | TreeKind::AssignOp { lhs, rhs, .. }
        | TreeKind::Indexed {
            indexed: lhs,
            index: rhs,
        } => {
            scan_nested_deps(ctx, current_env, lhs, seen_deps, dep_envs);
            scan_nested_deps(ctx, current_env, rhs, seen_deps, dep_envs);
        }
        TreeKind::Conditional {
            cond,
            truepart,
            falsepart,
            ..
        } => {
            scan_nested_deps(ctx, current_env, cond, seen_deps, dep_envs);
            scan_nested_deps(ctx, current_env, truepart, seen_deps, dep_envs);
            scan_nested_deps(ctx, current_env, falsepart, seen_deps, dep_envs);
        }
        TreeKind::NewArray { dims, elems, .. } => {
            for d in dims {
                scan_nested_deps(ctx, current_env, d, seen_deps, dep_envs);
            }
            if let Some(es) = elems {
                for e in es {
                    scan_nested_deps(ctx, current_env, e, seen_deps, dep_envs);
                }
            }
        }
        TreeKind::Assert { cond, detail } => {
            scan_nested_deps(ctx, current_env, cond, seen_deps, dep_envs);
            if let Some(d) = detail {
                scan_nested_deps(ctx, current_env, d, seen_deps, dep_envs);
            }
        }
        _ => {}
    }
}

/// `JavaCompiler.generate`: `Gen.genClass` -> `ClassWriter.writeClass`.
fn generate(ctx: &mut CompilerContext<'_>, env: EnvId, cdef: TreeId) {
    if crate::jvm::codegen::gen_class(ctx, env, cdef) {
        crate::jvm::class_writer::write_class(ctx, cdef);
    }
}
