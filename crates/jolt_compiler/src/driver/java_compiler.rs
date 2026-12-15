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

use crate::Source;
use crate::comp::env::EnvId;
use crate::context::CompilerContext;
use crate::tree::TreeId;

/// Exact `JavaCompiler.compile()` pipeline with `CompilePolicy::BY_TODO`:
/// 1. Parse all sources via Jolt's borrowed CST (`jolt_java_syntax`) into `JCTree` arena.
/// 2. `Modules.initModules` + `Enter.complete` (which drives `TypeEnter` + `MemberEnter` + `Annotate`).
/// 3. For each environment in `Todo`: `attribute` → `flow` → `desugar` (`TransTypes` → `TransPatterns` → `Lower` → `LambdaToMethod`) → `generate` (`Gen` → `ClassWriter`).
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
    while let Some(env) = ctx.todo.pop() {
        compile_env(ctx, env);
    }
}

fn compile_env(ctx: &mut CompilerContext<'_>, env: EnvId) {
    let toplevel = ctx.envs[env].toplevel;
    let src_idx = match ctx.trees[toplevel].kind {
        crate::tree::TreeKind::CompilationUnit { source_index, .. } => Some(source_index),
        _ => None,
    };
    let prev = ctx.log.use_source(src_idx);

    // 3a. Attribute
    crate::comp::attr::attrib(ctx, env);

    // 3b. Flow (only if no attribution errors so far)
    if ctx.log.nerrors() == 0 {
        crate::comp::flow::analyze_tree(ctx, env);
    }

    // 3c. Desugar + Generate (only if error-free, matching BY_TODO policy)
    if ctx.log.nerrors() == 0 {
        let mut results = Vec::new();
        desugar(ctx, env, &mut results);
        if ctx.log.nerrors() == 0 {
            for (cenv, cdef) in results {
                generate(ctx, cenv, cdef);
            }
        }
    }

    ctx.log.use_source(prev);
}

/// `JavaCompiler.desugar`: `TransTypes` -> `TransPatterns` -> `LambdaToMethod` -> `Lower`.
fn desugar(ctx: &mut CompilerContext<'_>, env: EnvId, results: &mut Vec<(EnvId, TreeId)>) {
    let tree = ctx.envs[env].tree;
    let tree = crate::comp::trans_types::translate_toplevel_class(ctx, tree, env);
    let tree = crate::comp::trans_patterns::translate_toplevel_class(ctx, tree, env);
    let tree = crate::comp::lambda_to_method::translate_toplevel_class(ctx, tree, env);
    let lowered = crate::comp::lower::translate_toplevel_class(ctx, tree, env);
    for cdef in lowered {
        results.push((env, cdef));
    }
}

/// `JavaCompiler.generate`: `Gen.genClass` -> `ClassWriter.writeClass`.
fn generate(ctx: &mut CompilerContext<'_>, env: EnvId, cdef: TreeId) {
    if crate::jvm::codegen::gen_class(ctx, env, cdef) {
        crate::jvm::class_writer::write_class(ctx, cdef);
    }
}
