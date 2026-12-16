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
//! Rust port of OpenJDK javac 25.0.3 `comp/TypeEnter.java`.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use hashbrown::HashSet;

use crate::code::{
    AnnotationTypeMeta, Completer, Kind, ScopeId, ScopeKind, SymData, SymId, SymKind, TypeId,
    TypeKind, TypeTag, VarSymData, flags, types,
};
use crate::comp::env::EnvId;
use crate::comp::{annotate, attr, check, enter, member_enter, modules};
use crate::context::CompilerContext;
use crate::jvm::class_reader;
use crate::tree::{TreeId, TreeKind, tree_info};
use crate::util::{NameId, Pos, convert};

const FIRSTPOS: Pos = 0;

thread_local! {
    /// Nesting depth of active `hierarchy_phase` calls. While `> 0`, re-entrant `complete_class`
    /// calls on supertypes stop after `hierarchy_phase` (deferring `header_phase`/`members_phase`)
    /// so no class enters `members_phase` while an ancestor's `supertype_field` is still `None`.
    static HIERARCHY_DEPTH: Cell<usize> = const { Cell::new(0) };
    /// Classes that have already finished `imports_phase` + `hierarchy_phase` while deferred.
    static HIERARCHY_DONE: RefCell<HashSet<SymId>> = RefCell::new(HashSet::new());
    /// Compilation units in the exact order their `ImportsPhase` ran (`TypeEnter.ImportsPhase`).
    static IMPORT_ORDER: RefCell<Vec<TreeId>> = const { RefCell::new(Vec::new()) };
}

// =========================================================================
// Entry points (`TypeEnter.complete`, `TypeEnter.ensureImportsChecked`)
// =========================================================================

/// Reset per-compilation hierarchy tracking state at the start of `enter::complete`.
pub(crate) fn reset_hierarchy_state() {
    HIERARCHY_DEPTH.with(|d| d.set(0));
    HIERARCHY_DONE.with(|s| s.borrow_mut().clear());
    IMPORT_ORDER.with(|v| v.borrow_mut().clear());
}

/// Return compilation units in the order `resolve_imports` processed them.
pub(crate) fn resolved_import_units() -> Vec<TreeId> {
    IMPORT_ORDER.with(|v| v.borrow().clone())
}

/// Complete entering a source class through the 4 `TypeEnter` phases:
/// `ImportsPhase` -> `HierarchyPhase` -> `HeaderPhase` -> `RecordPhase` + `MembersPhase`
/// (`TypeEnter.complete`).
pub(crate) fn complete_class(ctx: &mut CompilerContext<'_>, sym: SymId) {
    if !ctx.type_enter_enabled {
        ctx.syms[sym].completer = Completer::TypeEnter;
        return;
    }
    if ctx.type_enter_done.contains(&sym) {
        return;
    }
    let hierarchy_only = HIERARCHY_DEPTH.with(Cell::get) > 0;
    let already_hier = HIERARCHY_DONE.with(|s| s.borrow().contains(&sym));
    if hierarchy_only && already_hier {
        ctx.syms[sym].completer = Completer::TypeEnter;
        return;
    }
    if !ctx.type_enter_active.insert(sym) {
        if !ctx.type_enter_done.contains(&sym) {
            ctx.syms[sym].completer = Completer::TypeEnter;
        }
        return;
    }

    let Some(&env) = ctx.type_envs.get(&sym) else {
        ctx.type_enter_active.remove(&sym);
        return;
    };

    let toplevel = ctx.envs[env].toplevel;
    let src_idx = match ctx.trees[toplevel].kind {
        TreeKind::CompilationUnit { source_index, .. } => Some(source_index),
        _ => None,
    };
    let prev_src = ctx.log.use_source(src_idx);
    annotate::block_annotations();

    if !already_hier {
        ctx.syms[sym].flags |= flags::UNATTRIBUTED;

        // Phase 1 & 2: ImportsPhase + HierarchyPhase (prevent nested completions from jumping
        // to HeaderPhase/MembersPhase before `sym`'s own imports and supertypes are populated).
        HIERARCHY_DEPTH.with(|d| d.set(d.get() + 1));
        imports_phase(ctx, sym, env);
        hierarchy_phase(ctx, sym, env);
        HIERARCHY_DEPTH.with(|d| d.set(d.get() - 1));
        HIERARCHY_DONE.with(|s| s.borrow_mut().insert(sym));
    }

    if hierarchy_only {
        ctx.type_enter_active.remove(&sym);
        ctx.syms[sym].completer = Completer::TypeEnter;
        annotate::unblock_annotations(ctx);
        ctx.log.use_source(prev_src);
        return;
    }

    // Refresh inherited static type imports now that `hierarchy_phase` has populated supertypes
    // (so `<T extends InheritedStaticImport>` in `header_phase` sees inherited member types).
    refresh_static_type_imports_for_unit(ctx, toplevel);

    // Phase 3: HeaderPhase
    header_phase(ctx, sym, env);

    // Phase 4a: RecordPhase
    record_phase(ctx, sym, env);

    // Phase 4b: MembersPhase
    members_phase(ctx, sym, env);

    ctx.type_enter_active.remove(&sym);
    ctx.type_enter_done.insert(sym);
    HIERARCHY_DONE.with(|s| s.borrow_mut().remove(&sym));

    annotate::unblock_annotations(ctx);
    ctx.log.use_source(prev_src);
}

/// Process imports for any compilation units that had no top-level class declarations
/// (e.g., `package-info.java`, `module-info.java`, or empty files with imports)
/// (`TypeEnter.ensureImportsChecked`).
pub(crate) fn ensure_imports_checked(ctx: &mut CompilerContext<'_>, roots: &[TreeId]) {
    for &unit in roots {
        if is_star_import_filled(ctx, unit) {
            continue;
        }
        let src_idx = match ctx.trees[unit].kind {
            TreeKind::CompilationUnit { source_index, .. } => Some(source_index),
            _ => None,
        };
        let prev = ctx.log.use_source(src_idx);
        let top_env = enter::get_top_level_env(ctx, unit);
        resolve_imports(ctx, unit, top_env);
        ctx.log.use_source(prev);
    }
}

/// Refresh class-based on-demand and static imports after all source classes in `roots`
/// have completed `MembersPhase` (so `import static SameFileClass.*;` and inherited
/// static imports see all source members, matching javac's live `FilterImportScope`).
pub(crate) fn refresh_class_imports(ctx: &mut CompilerContext<'_>, roots: &[TreeId]) {
    for &unit in roots {
        let (src_idx, defs, packge, modle, named_scope, star_scope) = match &ctx.trees[unit].kind {
            TreeKind::CompilationUnit {
                source_index,
                defs,
                packge,
                modle,
                named_import_scope,
                star_import_scope,
                ..
            } => (
                *source_index,
                defs.clone(),
                packge.unwrap_or(ctx.symtab.unnamed_package),
                modle.unwrap_or(ctx.current_module),
                *named_import_scope,
                *star_import_scope,
            ),
            _ => continue,
        };
        let (Some(named_scope), Some(star_scope)) = (named_scope, star_scope) else {
            continue;
        };
        let prev = ctx.log.use_source(Some(src_idx));
        for &def in defs.iter().rev() {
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
            let pos = ctx.trees[def].pos;
            if name == ctx.names.asterisk {
                let Some(target) = resolve_import_qualifier(ctx, selected, modle) else {
                    continue;
                };
                if ctx.syms[target].kind != Kind::Typ {
                    continue;
                }
                let sub_scopes: Vec<ScopeId> = match &ctx.scopes[star_scope].kind {
                    ScopeKind::Compound { sub_scopes } => sub_scopes
                        .iter()
                        .copied()
                        .filter(|&s| ctx.scopes[s].owner == target)
                        .collect(),
                    _ => Vec::new(),
                };
                if sub_scopes.is_empty() {
                    if static_import {
                        import_static_all(ctx, target, packge, star_scope);
                    } else {
                        import_all_types(ctx, target, packge, star_scope);
                    }
                } else if static_import {
                    let target_ty = ctx.syms[target].ty;
                    let closure = types::closure(ctx, target_ty);
                    for sup_ty in closure {
                        let Some(ssym) = ctx.types[sup_ty].tsym else {
                            continue;
                        };
                        ctx.complete(ssym);
                        let members = match &ctx.syms[ssym].detail {
                            SymKind::Class(c) => c.members_field,
                            _ => None,
                        };
                        let Some(mscope) = members else { continue };
                        for s in ctx.scopes.local_symbols(mscope) {
                            let uninherited_intf_mth = ssym != target
                                && ctx.syms[ssym].is_interface()
                                && ctx.syms[s].kind == Kind::Mth;
                            if !uninherited_intf_mth
                                && ctx.syms[s].is_static()
                                && is_import_accessible(ctx, s, packge)
                            {
                                let sname = ctx.syms[s].name;
                                for &sub in &sub_scopes {
                                    ctx.scopes.enter_if_absent(sub, sname, s);
                                }
                            }
                        }
                    }
                } else {
                    // Non-static `import Type.*;` imports only directly declared accessible
                    // member types of `target` (`Scope.SymbolImporter(false)` / JLS §7.5.2).
                    ctx.complete(target);
                    let members = match &ctx.syms[target].detail {
                        SymKind::Class(c) => c.members_field,
                        _ => None,
                    };
                    if let Some(mscope) = members {
                        for s in ctx.scopes.local_symbols(mscope) {
                            if ctx.syms[s].kind == Kind::Typ && is_import_accessible(ctx, s, packge)
                            {
                                let sname = ctx.syms[s].name;
                                for &sub in &sub_scopes {
                                    ctx.scopes.enter_if_absent(sub, sname, s);
                                }
                            }
                        }
                    }
                }
            } else if static_import {
                let Some(target) = resolve_import_qualifier(ctx, selected, modle) else {
                    continue;
                };
                if ctx.syms[target].kind == Kind::Typ
                    && (ctx.syms[target].flags & flags::FROM_SOURCE) != 0
                {
                    import_named_static(ctx, pos, target, name, packge, named_scope, true);
                }
            }
        }
        ctx.log.use_source(prev);
    }
}

fn refresh_static_type_imports_for_unit(ctx: &mut CompilerContext<'_>, unit: TreeId) {
    let (defs, packge, modle, named_scope, star_scope) = match &ctx.trees[unit].kind {
        TreeKind::CompilationUnit {
            defs,
            packge,
            modle,
            named_import_scope,
            star_import_scope,
            ..
        } => (
            defs.clone(),
            packge.unwrap_or(ctx.symtab.unnamed_package),
            modle.unwrap_or(ctx.current_module),
            *named_import_scope,
            *star_import_scope,
        ),
        _ => return,
    };
    let (Some(named_scope), Some(star_scope)) = (named_scope, star_scope) else {
        return;
    };
    for &def in &defs {
        let TreeKind::Import {
            qualid,
            static_import: true,
            is_module: false,
        } = ctx.trees[def].kind
        else {
            continue;
        };
        let TreeKind::Select { selected, name, .. } = ctx.trees[qualid].kind else {
            continue;
        };
        let Some(target) = resolve_import_qualifier(ctx, selected, modle) else {
            continue;
        };
        if ctx.syms[target].kind != Kind::Typ {
            continue;
        }
        // Ensure `target` has at least completed `HierarchyPhase` so `types::closure` sees
        // its supertypes (e.g. `Symbol implements PoolConstant` -> `LoadableConstant`),
        // without jumping into `HeaderPhase`/`MembersPhase`.
        if (ctx.syms[target].flags & flags::FROM_SOURCE) != 0
            && !ctx.type_enter_done.contains(&target)
            && !HIERARCHY_DONE.with(|s| s.borrow().contains(&target))
        {
            HIERARCHY_DEPTH.with(|d| d.set(d.get() + 1));
            ctx.complete(target);
            HIERARCHY_DEPTH.with(|d| d.set(d.get() - 1));
        } else if (ctx.syms[target].flags & flags::FROM_SOURCE) == 0 {
            ctx.complete(target);
        }
        let target_ty = ctx.syms[target].ty;
        let closure = types::closure(ctx, target_ty);
        if name == ctx.names.asterisk {
            let sub_scopes: Vec<ScopeId> = match &ctx.scopes[star_scope].kind {
                ScopeKind::Compound { sub_scopes } => sub_scopes
                    .iter()
                    .copied()
                    .filter(|&s| ctx.scopes[s].owner == target)
                    .collect(),
                _ => Vec::new(),
            };
            if sub_scopes.is_empty() {
                continue;
            }
            for sup_ty in closure {
                let Some(ssym) = ctx.types[sup_ty].tsym else {
                    continue;
                };
                if (ctx.syms[ssym].flags & flags::FROM_SOURCE) == 0 {
                    ctx.complete(ssym);
                }
                let members = match &ctx.syms[ssym].detail {
                    SymKind::Class(c) => c.members_field,
                    _ => None,
                };
                let Some(mscope) = members else { continue };
                for s in ctx.scopes.local_symbols(mscope) {
                    if ctx.syms[s].kind == Kind::Typ
                        && ctx.syms[s].is_static()
                        && is_import_accessible(ctx, s, packge)
                    {
                        let sname = ctx.syms[s].name;
                        for &sub in &sub_scopes {
                            ctx.scopes.enter_if_absent(sub, sname, s);
                        }
                    }
                }
            }
            continue;
        }
        for sup_ty in closure {
            let Some(ssym) = ctx.types[sup_ty].tsym else {
                continue;
            };
            let members = match &ctx.syms[ssym].detail {
                SymKind::Class(c) => c.members_field,
                _ => None,
            };
            let Some(mscope) = members else { continue };
            for s in ctx.scopes.get_symbols_by_name(mscope, name) {
                if ctx.syms[s].kind == Kind::Typ
                    && ctx.syms[s].is_static()
                    && is_import_accessible(ctx, s, packge)
                {
                    enter_in_named_scope(ctx, named_scope, target, name, s);
                }
            }
        }
    }
}

fn is_star_import_filled(ctx: &CompilerContext<'_>, unit: TreeId) -> bool {
    let TreeKind::CompilationUnit {
        star_import_scope: Some(sis),
        ..
    } = ctx.trees[unit].kind
    else {
        return false;
    };
    match &ctx.scopes[sis].kind {
        ScopeKind::Compound { sub_scopes } => !sub_scopes.is_empty(),
        ScopeKind::Writeable { entries, .. } => !entries.is_empty(),
        ScopeKind::Error => false,
    }
}

// =========================================================================
// Phase 1: ImportsPhase
// =========================================================================

fn imports_phase(ctx: &mut CompilerContext<'_>, sym: SymId, env: EnvId) {
    let owner = ctx.syms[sym].owner;
    if let Some(o) = owner {
        match ctx.syms[o].kind {
            Kind::Pck => {
                let toplevel = ctx.envs[env].toplevel;
                let top_env = enclosing_top_level_env(ctx, env);
                resolve_imports(ctx, toplevel, top_env);
                // Top-level class envs are queued to `ctx.todo` for Attr/Flow/Desugar/Gen.
                ctx.todo.append(env);
            }
            Kind::Typ => {
                ctx.complete(o);
            }
            _ => {}
        }
    }
}

fn enclosing_top_level_env(ctx: &mut CompilerContext<'_>, mut env: EnvId) -> EnvId {
    for _ in 0..64 {
        if matches!(
            ctx.trees[ctx.envs[env].tree].kind,
            TreeKind::CompilationUnit { .. }
        ) {
            return env;
        }
        if let Some(outer) = ctx.envs[env].outer {
            env = outer;
        } else if let Some(next) = ctx.envs[env].next {
            env = next;
        } else {
            break;
        }
    }
    let toplevel = ctx.envs[env].toplevel;
    enter::get_top_level_env(ctx, toplevel)
}

fn resolve_imports(ctx: &mut CompilerContext<'_>, unit: TreeId, env: EnvId) {
    if is_star_import_filled(ctx, unit) {
        return;
    }
    IMPORT_ORDER.with(|v| v.borrow_mut().push(unit));

    let (defs, packge, modle, toplevel_scope, named_scope, star_scope, module_scope) =
        match &ctx.trees[unit].kind {
            TreeKind::CompilationUnit {
                defs,
                packge,
                modle,
                toplevel_scope,
                named_import_scope,
                star_import_scope,
                module_import_scope,
                ..
            } => (
                defs.clone(),
                packge.unwrap_or(ctx.symtab.unnamed_package),
                modle.unwrap_or(ctx.current_module),
                *toplevel_scope,
                *named_import_scope,
                *star_import_scope,
                *module_import_scope,
            ),
            _ => return,
        };

    let (Some(named_scope), Some(star_scope), Some(module_scope)) =
        (named_scope, star_scope, module_scope)
    else {
        return;
    };

    // 1. Implicit `import java.lang.*;`
    let jb = ctx.symtab.java_base;
    let jl_name = ctx.names.java_lang;
    let java_lang = ctx.symtab.enter_package(
        jb,
        jl_name,
        &mut ctx.names,
        &mut ctx.types,
        &mut ctx.syms,
        &mut ctx.scopes,
    );
    ctx.complete(java_lang);
    if let SymKind::Package(p) = &ctx.syms[java_lang].detail
        && let Some(jl_scope) = p.members_field
    {
        ctx.scopes.prepend_subscope(star_scope, jl_scope);
    }

    // 2. Implicit `import module java.base;` for compact source files (implicit classes, JEP 512).
    let is_implicit_class = defs.iter().any(|&d| {
        matches!(ctx.trees[d].kind, TreeKind::ClassDecl { mods, .. }
            if (tree_info::flags(&ctx.trees, mods) & flags::IMPLICIT_CLASS) != 0)
    });
    if is_implicit_class {
        import_module_by_name(
            ctx,
            ctx.names.java_base,
            ctx.trees[unit].pos,
            modle,
            module_scope,
        );
    }

    // 3. Process explicit import declarations in source order before evaluating
    //    module/package annotations so `@Tag` and static imports on `module-info.java` /
    //    `package-info.java` are in scope (`TypeEnter.ImportsPhase`).
    let mut imported_named_types: hashbrown::HashMap<NameId, (SymId, bool)> =
        hashbrown::HashMap::new();
    for &def in &defs {
        let TreeKind::Import {
            qualid,
            static_import,
            is_module,
        } = ctx.trees[def].kind
        else {
            continue;
        };
        let pos = ctx.trees[def].pos;
        if is_module {
            let mod_name = tree_info::full_name(&ctx.trees, qualid, &mut ctx.names);
            import_module_by_name(ctx, mod_name, pos, modle, module_scope);
        } else {
            do_import(
                ctx,
                pos,
                qualid,
                static_import,
                modle,
                packge,
                toplevel_scope,
                named_scope,
                star_scope,
                &mut imported_named_types,
            );
        }
    }

    // 4. Process package annotations & module annotations.
    let mut has_module_decl = false;
    for &def in &defs {
        match &ctx.trees[def].kind {
            TreeKind::ModuleDecl {
                mods,
                sym: Some(msym),
                ..
            } => {
                has_module_decl = true;
                let msym = *msym;
                let mods = *mods;
                if let TreeKind::Modifiers {
                    ref annotations, ..
                } = ctx.trees[mods].kind
                {
                    let anns = annotations.clone();
                    annotate::mark_deprecated(ctx, msym, &anns, env);
                    annotate::annotate_later(ctx, &anns, env, msym);
                }
            }
            TreeKind::PackageDecl {
                pid, annotations, ..
            } if !has_module_decl => {
                let pid = *pid;
                let anns = annotations.clone();
                let pkg_name = tree_info::full_name(&ctx.trees, pid, &mut ctx.names);
                let pkg_dot = ctx.names.as_str(pkg_name).to_owned();
                let pkg_slash = convert::internalize(&pkg_dot);
                if !pkg_slash.is_empty()
                    && ctx.classpath.exported_package(&pkg_slash).unwrap_or(false)
                {
                    ctx.log.error(
                        ctx.trees[def].pos,
                        "compiler.err.package.in.other.module",
                        vec![pkg_dot.clone()],
                        format!("package exists in another module: {pkg_dot}"),
                    );
                }
                if !anns.is_empty() {
                    annotate::annotate_later(ctx, &anns, env, packge);
                }
            }
            _ => {}
        }
    }
}

fn import_module_by_name(
    ctx: &mut CompilerContext<'_>,
    mod_name: NameId,
    pos: Pos,
    cur_modle: SymId,
    star_scope: ScopeId,
) {
    if mod_name == ctx.names.empty {
        return;
    }
    let cur_is_unnamed = match &ctx.syms[cur_modle].detail {
        SymKind::Module(m) => m.is_unnamed,
        _ => true,
    };
    let target_name = ctx.names.as_str(ctx.syms[cur_modle].name).to_owned();
    let msym = if cur_is_unnamed {
        let Some(m) = modules::load_default_module(ctx, mod_name) else {
            let req_str = ctx.names.as_str(mod_name).to_owned();
            ctx.log.error(
                pos,
                "compiler.err.import.module.does.not.read.unnamed",
                vec![req_str.clone()],
                format!("unnamed module does not read: {req_str}"),
            );
            return;
        };
        m
    } else {
        let m = if mod_name == ctx.syms[cur_modle].name {
            cur_modle
        } else {
            let Some(m) = modules::load_module(ctx, mod_name, &target_name) else {
                let mstr = ctx.names.as_str(mod_name).to_owned();
                ctx.log.error(
                    pos,
                    "compiler.err.module.not.found",
                    vec![mstr.clone()],
                    format!("module not found: {mstr}"),
                );
                return;
            };
            m
        };
        let reads = match &ctx.syms[cur_modle].detail {
            SymKind::Module(md) => md.read_modules.contains(&m),
            _ => false,
        };
        if !reads {
            let cur_str = ctx.names.as_str(ctx.syms[cur_modle].name).to_owned();
            let req_str = ctx.names.as_str(mod_name).to_owned();
            ctx.log.error(
                pos,
                "compiler.err.import.module.does.not.read",
                vec![cur_str.clone(), req_str.clone()],
                format!("module {cur_str} does not read: {req_str}"),
            );
            return;
        }
        m
    };

    // BFS across `msym`, its `requires transitive` closure, and automatic-module peers
    // (every automatic module implicitly `requires transitive` all other automatic modules).
    let mut queue = VecDeque::new();
    let mut seen = HashSet::new();
    let mut expanded_auto = false;
    queue.push_back(msym);

    while let Some(cur) = queue.pop_front() {
        if !seen.insert(cur) {
            continue;
        }
        ctx.complete(cur);
        let (exports, requires) = match &ctx.syms[cur].detail {
            SymKind::Module(m) => (m.exports.clone(), m.requires.clone()),
            _ => continue,
        };
        for exp in exports {
            if let Some(ref targets) = exp.modules
                && !targets.contains(&cur_modle)
            {
                continue;
            }
            let pkg = exp.package;
            ctx.complete(pkg);
            if let SymKind::Package(p) = &ctx.syms[pkg].detail
                && let Some(pscope) = p.members_field
            {
                ctx.scopes.prepend_subscope(star_scope, pscope);
            }
        }
        for req in requires {
            if (req.flags & modules::REQUIRES_TRANSITIVE) != 0 {
                let rname = ctx.syms[req.module].name;
                let loaded = if cur_is_unnamed {
                    modules::load_default_module(ctx, rname)
                } else {
                    modules::load_module(ctx, rname, &target_name)
                };
                if let Some(rm) = loaded {
                    queue.push_back(rm);
                }
            }
        }
        if !cur_is_unnamed && (ctx.syms[cur].flags & flags::AUTOMATIC_MODULE) != 0 && !expanded_auto
        {
            expanded_auto = true;
            let auto_names: Vec<String> = ctx.classpath.automatic_modules().to_vec();
            for auto_name in auto_names {
                let nid = ctx.names.from_str(&auto_name);
                if let Some(asym) = modules::load_module(ctx, nid, &target_name) {
                    queue.push_back(asym);
                }
            }
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "import resolution state")]
fn do_import(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    qualid: TreeId,
    static_import: bool,
    modle: SymId,
    packge: SymId,
    toplevel_scope: Option<ScopeId>,
    named_scope: ScopeId,
    star_scope: ScopeId,
    imported_named_types: &mut hashbrown::HashMap<NameId, (SymId, bool)>,
) {
    let TreeKind::Select { selected, name, .. } = ctx.trees[qualid].kind else {
        // Single-identifier import (invalid unless erroneous).
        return;
    };

    if name == ctx.names.asterisk {
        // Wildcard import (`import p.*;`, `import Outer.*;`, `import static Cls.*;`).
        let Some((target, is_canonical)) =
            resolve_import_qualifier_with_canonical(ctx, selected, modle)
        else {
            let qname = tree_info::full_name(&ctx.trees, selected, &mut ctx.names);
            let qstr = ctx.names.as_str(qname).to_owned();
            let pkg_slash = convert::internalize(&qstr);
            let is_hidden_pkg =
                !pkg_slash.is_empty() && ctx.classpath.is_package(&pkg_slash).unwrap_or(false);
            if is_hidden_pkg {
                ctx.log.error(
                    pos,
                    "compiler.err.package.not.visible",
                    vec![qstr.clone()],
                    format!("package {qstr} is not visible"),
                );
            } else {
                ctx.log.error(
                    pos,
                    "compiler.err.doesnt.exist",
                    vec![qstr.clone()],
                    format!("package {qstr} does not exist"),
                );
            }
            return;
        };
        if !is_canonical {
            report_import_requires_canonical(ctx, ctx.trees[selected].pos, target);
        }

        if static_import {
            if ctx.syms[target].kind != Kind::Typ {
                ctx.log.error(
                    pos,
                    "compiler.err.static.imp.only.classes.and.interfaces",
                    Vec::new(),
                    "static import only from classes and interfaces".to_owned(),
                );
                return;
            }
            import_static_all(ctx, target, packge, star_scope);
        } else {
            import_all_types(ctx, target, packge, star_scope);
        }
    } else if static_import {
        // Single static import (`import static Cls.member;`).
        let Some((target, is_canonical)) =
            resolve_import_qualifier_with_canonical(ctx, selected, modle)
        else {
            let qname = tree_info::full_name(&ctx.trees, selected, &mut ctx.names);
            let qstr = ctx.names.as_str(qname).to_owned();
            ctx.log.error(
                pos,
                "compiler.err.doesnt.exist",
                vec![qstr.clone()],
                format!("cannot find symbol: {qstr}"),
            );
            return;
        };
        if ctx.syms[target].kind != Kind::Typ {
            ctx.log.error(
                pos,
                "compiler.err.static.imp.only.classes.and.interfaces",
                Vec::new(),
                "static import only from classes and interfaces".to_owned(),
            );
            return;
        }
        let report_missing = (ctx.syms[target].flags & flags::FROM_SOURCE) == 0;
        let imported_typ =
            import_named_static(ctx, pos, target, name, packge, named_scope, report_missing);
        if !is_canonical {
            report_import_requires_canonical(ctx, ctx.trees[selected].pos, target);
        }
        if let Some(csym) = imported_typ {
            // JLS §7.5.3: two single-static-import declarations for different types with the
            // same simple name are allowed until referenced (ambiguity at use site). Only a
            // conflict with a non-static single-type-import is an error at the import site.
            if let Some(&(prev, prev_was_static)) = imported_named_types.get(&name)
                && prev != csym
                && !prev_was_static
            {
                let prev_q = crate::comp::resolve::format_qualified_sym_name(ctx, prev);
                ctx.log.error(
                    pos,
                    "compiler.err.already.defined.single.import",
                    vec![prev_q.clone()],
                    format!(
                        "a type with the same simple name {prev_q} is already defined by import"
                    ),
                );
                return;
            }
            imported_named_types.entry(name).or_insert((csym, true));
        }
    } else {
        // Single-type import (`import pkg.Foo;` or `import pkg.Outer.Inner;`).
        let Some((csym, is_canonical)) = resolve_import_type_with_canonical(ctx, qualid, modle)
        else {
            let sel_name = tree_info::full_name(&ctx.trees, selected, &mut ctx.names);
            let sel_str = ctx.names.as_str(sel_name).to_owned();
            let sel_slash = convert::internalize(&sel_str);
            let is_hidden_pkg = !sel_slash.is_empty()
                && !ctx.classpath.visible_package(&sel_slash).unwrap_or(false)
                && ctx.classpath.is_package(&sel_slash).unwrap_or(false);
            if is_hidden_pkg {
                ctx.log.error(
                    pos,
                    "compiler.err.package.not.visible",
                    vec![sel_str.clone()],
                    format!("package {sel_str} is not visible"),
                );
            } else {
                let full = tree_info::full_name(&ctx.trees, qualid, &mut ctx.names);
                let fstr = ctx.names.as_str(full).to_owned();
                ctx.log.error(
                    pos,
                    "compiler.err.cant.resolve.location",
                    vec![fstr.clone()],
                    format!("cannot find symbol: {fstr}"),
                );
            }
            return;
        };
        if !is_canonical {
            report_import_requires_canonical(ctx, ctx.trees[qualid].pos, csym);
        }
        if ctx.syms[csym].kind == Kind::Typ {
            if let Some(tls) = toplevel_scope
                && ctx
                    .scopes
                    .get_symbols_by_name(tls, name)
                    .into_iter()
                    .any(|s| ctx.syms[s].kind == Kind::Typ && s != csym)
            {
                let nstr = ctx.names.as_str(name).to_owned();
                ctx.log.error(
                    pos,
                    "compiler.err.already.defined.this.unit",
                    vec![nstr.clone()],
                    format!("{nstr} is already defined in this compilation unit"),
                );
                return;
            }
            if let Some(&(prev, prev_was_static)) = imported_named_types.get(&name)
                && prev != csym
            {
                let prev_q = crate::comp::resolve::format_qualified_sym_name(ctx, prev);
                let key = if prev_was_static {
                    "compiler.err.already.defined.static.single.import"
                } else {
                    "compiler.err.already.defined.single.import"
                };
                ctx.log.error(
                    pos,
                    key,
                    vec![prev_q.clone()],
                    format!("a type with the same simple name {prev_q} is already defined by the single-type-import"),
                );
                // Match OpenJDK `TypeEnter.importNamed` + `Check.checkImportsUnique`: the
                // clashing import is still entered into `namedImportScope` so downstream
                // references report `compiler.err.ref.ambiguous`.
            } else {
                imported_named_types.insert(name, (csym, false));
            }
            let origin = ctx.syms[csym].owner.unwrap_or(packge);
            enter_in_named_scope_append(ctx, named_scope, origin, name, csym);
        }
    }
}

fn import_all_types(
    ctx: &mut CompilerContext<'_>,
    target: SymId,
    packge: SymId,
    star_scope: ScopeId,
) {
    // Directly declared nested types of `FROM_SOURCE` classes are already in `members_field`
    // from `Enter`. Completing a source class here would re-enter `TypeEnter` mid-`ImportsPhase`
    // (breaking cyclic `import A.*;` / `import B.*;` between source classes).
    if ctx.syms[target].kind != Kind::Typ || (ctx.syms[target].flags & flags::FROM_SOURCE) == 0 {
        ctx.complete(target);
    }
    match &ctx.syms[target].detail {
        SymKind::Package(p) => {
            if let Some(pscope) = p.members_field {
                ctx.scopes.prepend_subscope(star_scope, pscope);
            }
        }
        SymKind::Class(_) => {
            // Non-static `import Type.*;` imports only directly declared accessible
            // member types of `target` (JLS §7.5.2), never inherited member types.
            let filtered = ctx.scopes.create_writeable(target, None);
            let members = match &ctx.syms[target].detail {
                SymKind::Class(c) => c.members_field,
                _ => None,
            };
            if let Some(mscope) = members {
                for s in ctx.scopes.local_symbols(mscope) {
                    if ctx.syms[s].kind == Kind::Typ && is_import_accessible(ctx, s, packge) {
                        let sname = ctx.syms[s].name;
                        ctx.scopes.enter_if_absent(filtered, sname, s);
                    }
                }
            }
            ctx.scopes.prepend_subscope(star_scope, filtered);
        }
        _ => {}
    }
}

fn import_static_all(
    ctx: &mut CompilerContext<'_>,
    target: SymId,
    packge: SymId,
    star_scope: ScopeId,
) {
    // Match javac `StarImportScope.importAll`: skip duplicate `import static T.*;`
    // so earlier import precedence is preserved.
    if let ScopeKind::Compound { ref sub_scopes } = ctx.scopes[star_scope].kind
        && sub_scopes.iter().any(|&s| ctx.scopes[s].owner == target)
    {
        return;
    }
    // During `ImportsPhase`, do not force-complete uncompleted `FROM_SOURCE` classes;
    // enter already-declared static nested types now, and `refresh_static_type_imports_for_unit`
    // / `refresh_class_imports` will populate inherited types and static members once
    // `HierarchyPhase` and `MembersPhase` finish.
    if (ctx.syms[target].flags & flags::FROM_SOURCE) != 0 && !ctx.type_enter_done.contains(&target)
    {
        // Match OpenJDK `TypeEnter.importStaticAll` calling `origin.members()` -> `origin.complete()`:
        // run `target`'s `imports_phase` + `hierarchy_phase` (bounded by `HIERARCHY_DEPTH > 0`)
        // so `ctx.todo` receives `target` before the importing class.
        ctx.complete(target);
        let filtered = ctx.scopes.create_writeable(target, None);
        if let SymKind::Class(c) = &ctx.syms[target].detail
            && let Some(mscope) = c.members_field
        {
            for s in ctx.scopes.local_symbols(mscope) {
                if ctx.syms[s].kind == Kind::Typ
                    && ctx.syms[s].is_static()
                    && is_import_accessible(ctx, s, packge)
                {
                    let sname = ctx.syms[s].name;
                    ctx.scopes.enter_if_absent(filtered, sname, s);
                }
            }
        }
        ctx.scopes.prepend_subscope(star_scope, filtered);
        return;
    }
    ctx.complete(target);
    let target_ty = ctx.syms[target].ty;
    let filtered = ctx.scopes.create_writeable(target, None);
    let closure = types::closure(ctx, target_ty);
    for sup_ty in closure {
        let Some(ssym) = ctx.types[sup_ty].tsym else {
            continue;
        };
        ctx.complete(ssym);
        let members = match &ctx.syms[ssym].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        };
        let Some(mscope) = members else { continue };
        for s in ctx.scopes.local_symbols(mscope) {
            let uninherited_intf_mth =
                ssym != target && ctx.syms[ssym].is_interface() && ctx.syms[s].kind == Kind::Mth;
            if !uninherited_intf_mth
                && ctx.syms[s].is_static()
                && is_import_accessible(ctx, s, packge)
            {
                let sname = ctx.syms[s].name;
                ctx.scopes.enter_if_absent(filtered, sname, s);
            }
        }
    }
    ctx.scopes.prepend_subscope(star_scope, filtered);
}

fn import_named_static(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    target: SymId,
    name: NameId,
    packge: SymId,
    named_scope: ScopeId,
    report_missing: bool,
) -> Option<SymId> {
    // During `ImportsPhase` (`!report_missing`), do NOT force-complete uncompleted `FROM_SOURCE`
    // targets (e.g. `ImmutableList` importing `RegularImmutableList.EMPTY`), because doing so
    // would complete the subclass before the importer's own `hierarchy_phase` sets its supertypes!
    // Only check already-entered nested types here; `refresh_class_imports` populates static
    // fields/methods once all source classes finish `MembersPhase` (matching javac's lazy
    // `FilterImportScope`).
    if !report_missing
        && (ctx.syms[target].flags & flags::FROM_SOURCE) != 0
        && !ctx.type_enter_done.contains(&target)
    {
        // Match OpenJDK `TypeEnter.importNamedStatic` calling `tsym.members()` -> `tsym.complete()`:
        // run `target`'s `imports_phase` + `hierarchy_phase` (bounded by `HIERARCHY_DEPTH > 0`)
        // so `ctx.todo` receives `target` before the importing class.
        ctx.complete(target);
        let mut found_typ = None;
        if let SymKind::Class(c) = &ctx.syms[target].detail
            && let Some(mscope) = c.members_field
        {
            for s in ctx.scopes.get_symbols_by_name(mscope, name) {
                if ctx.syms[s].kind == Kind::Typ
                    && ctx.syms[s].is_static()
                    && is_import_accessible(ctx, s, packge)
                {
                    enter_in_named_scope(ctx, named_scope, target, name, s);
                    found_typ = Some(s);
                }
            }
        }
        return found_typ;
    }

    ctx.complete(target);
    let target_ty = ctx.syms[target].ty;
    let closure = types::closure(ctx, target_ty);
    let mut found_any = false;
    let mut found_typ = None;
    for sup_ty in closure {
        let Some(ssym) = ctx.types[sup_ty].tsym else {
            continue;
        };
        ctx.complete(ssym);
        let members = match &ctx.syms[ssym].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        };
        let Some(mscope) = members else { continue };
        for s in ctx.scopes.get_symbols_by_name(mscope, name) {
            let uninherited_intf_mth =
                ssym != target && ctx.syms[ssym].is_interface() && ctx.syms[s].kind == Kind::Mth;
            if !uninherited_intf_mth
                && ctx.syms[s].is_static()
                && is_import_accessible(ctx, s, packge)
            {
                enter_in_named_scope(ctx, named_scope, target, name, s);
                found_any = true;
                if ctx.syms[s].kind == Kind::Typ {
                    found_typ = Some(s);
                }
            }
        }
    }
    if !found_any && report_missing {
        let nstr = ctx.names.as_str(name).to_owned();
        ctx.log.error(
            pos,
            "compiler.err.cant.resolve.location",
            vec![nstr.clone()],
            format!("cannot find static symbol {nstr}"),
        );
    }
    found_typ
}

fn enter_in_named_scope(
    ctx: &mut CompilerContext<'_>,
    named_scope: ScopeId,
    origin: SymId,
    name: NameId,
    sym: SymId,
) {
    let existing = match &ctx.scopes[named_scope].kind {
        ScopeKind::Compound { sub_scopes } => sub_scopes
            .iter()
            .copied()
            .find(|&s| ctx.scopes[s].owner == origin),
        _ => None,
    };
    let sub = if let Some(s) = existing {
        s
    } else {
        let s = ctx.scopes.create_writeable(origin, None);
        ctx.scopes.prepend_subscope(named_scope, s);
        s
    };
    ctx.scopes.enter_if_absent(sub, name, sym);
}

fn enter_in_named_scope_append(
    ctx: &mut CompilerContext<'_>,
    named_scope: ScopeId,
    origin: SymId,
    name: NameId,
    sym: SymId,
) {
    let sub = ctx.scopes.create_writeable(origin, None);
    ctx.scopes.enter_if_absent(sub, name, sym);
    ctx.scopes.append_subscope(named_scope, sub);
}

fn report_import_requires_canonical(ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) {
    let qname = crate::comp::resolve::format_qualified_sym_name(ctx, sym);
    ctx.log.error(
        pos,
        "compiler.err.import.requires.canonical",
        vec![qname.clone()],
        format!("import requires canonical name for {qname}"),
    );
}

fn is_import_accessible(ctx: &CompilerContext<'_>, sym: SymId, from_pkg: SymId) -> bool {
    let f = ctx.syms[sym].flags;
    if (f & flags::PUBLIC) != 0 {
        return true;
    }
    if (f & flags::PRIVATE) != 0 {
        return false;
    }
    // Protected or package-private: accessible if in the same package.
    let sym_pkg = check::packge(ctx, sym);
    match (sym_pkg, Some(from_pkg)) {
        (Some(p1), Some(p2)) => {
            if p1 == p2 {
                return true;
            }
            match (&ctx.syms[p1].detail, &ctx.syms[p2].detail) {
                (SymKind::Package(d1), SymKind::Package(d2)) => d1.fullname == d2.fullname,
                _ => false,
            }
        }
        _ => false,
    }
}

/// Resolve an import qualifier (`a.b.c`) to either a `PackageSymbol` or a `ClassSymbol`.
fn resolve_import_qualifier(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    modle: SymId,
) -> Option<SymId> {
    resolve_import_qualifier_with_canonical(ctx, tree, modle).map(|(sym, _)| sym)
}

fn resolve_import_qualifier_with_canonical(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    modle: SymId,
) -> Option<(SymId, bool)> {
    let parts = collect_qual_parts(ctx, tree);
    if parts.is_empty() {
        return None;
    }

    // Try resolving as a class (including nested and inherited nested class chains).
    if let Some(res) = resolve_parts_as_class_with_canonical(ctx, &parts, modle) {
        return Some(res);
    }

    // Otherwise resolve as a package.
    let pkg_full = join_parts(ctx, &parts, '.');
    resolve_package(ctx, pkg_full, modle).map(|p| (p, true))
}

/// Resolve an import single-type (`pkg.Foo` or `pkg.Outer.Inner`) to a `ClassSymbol`
/// along with whether the qualified name is canonical (`Check.isCanonical`, JLS §7.5.1).
fn resolve_import_type_with_canonical(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    modle: SymId,
) -> Option<(SymId, bool)> {
    let parts = collect_qual_parts(ctx, tree);
    if parts.is_empty() {
        return None;
    }
    resolve_parts_as_class_with_canonical(ctx, &parts, modle)
}

fn resolve_parts_as_class_with_canonical(
    ctx: &mut CompilerContext<'_>,
    parts: &[NameId],
    modle: SymId,
) -> Option<(SymId, bool)> {
    if let Some(csym) = resolve_parts_as_class(ctx, parts, modle) {
        return Some((csym, true));
    }
    // Fallback for non-canonical nested class imports (`import pkg.Sub.InheritedInner;`, JLS §7.5.1):
    // find the longest prefix that resolves as a class, then look up each remaining segment
    // through the class's supertype closure.
    for prefix_len in (1..parts.len()).rev() {
        let Some(mut cur_sym) = resolve_parts_as_class(ctx, &parts[..prefix_len], modle) else {
            continue;
        };
        let mut is_canonical = true;
        let mut ok = true;
        for &seg in &parts[prefix_len..] {
            ctx.complete(cur_sym);
            let mut found = None;
            let closure = types::closure(ctx, ctx.syms[cur_sym].ty);
            for sup_ty in closure {
                let Some(ssym) = ctx.types[sup_ty].tsym else {
                    continue;
                };
                ctx.complete(ssym);
                if let SymKind::Class(ref c) = ctx.syms[ssym].detail
                    && let Some(mscope) = c.members_field
                    && let Some(m) = ctx
                        .scopes
                        .find_by_name(mscope, seg, &mut |s| ctx.syms[s].kind == Kind::Typ)
                {
                    found = Some(m);
                    break;
                }
            }
            if let Some(m) = found {
                if ctx.syms[m].owner != Some(cur_sym) {
                    is_canonical = false;
                }
                cur_sym = m;
            } else {
                ok = false;
                break;
            }
        }
        if ok {
            return Some((cur_sym, is_canonical));
        }
    }
    None
}

fn collect_qual_parts(ctx: &CompilerContext<'_>, tree: TreeId) -> Vec<NameId> {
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
            _ => break,
        }
    }
    parts.reverse();
    parts
}

fn join_parts(ctx: &mut CompilerContext<'_>, parts: &[NameId], sep: char) -> NameId {
    let mut acc = ctx.names.empty;
    for &p in parts {
        acc = ctx.names.append_sep(acc, sep, p);
    }
    acc
}

fn resolve_package(ctx: &mut CompilerContext<'_>, fullname: NameId, modle: SymId) -> Option<SymId> {
    // 1. Check module's visible packages (exported by readable modules).
    if let SymKind::Module(m) = &ctx.syms[modle].detail
        && let Some(&pkg) = m.visible_packages.get(&fullname)
    {
        ctx.complete(pkg);
        return Some(pkg);
    }
    // 2. Check already-entered source/local package under `modle` itself.
    if let Some(&pkg) = ctx.symtab.packages.get(&(modle, fullname)) {
        ctx.complete(pkg);
        if (ctx.syms[pkg].flags & flags::EXISTS) != 0 {
            return Some(pkg);
        }
    }
    // 3. Probe classpath using visibility-aware `visible_package` (excludes non-exported
    //    JDK/module packages and resource-only packages).
    let pkg_slash = convert::internalize(ctx.names.as_str(fullname));
    if !pkg_slash.is_empty() && ctx.classpath.visible_package(&pkg_slash).unwrap_or(false) {
        let pkg = ctx.symtab.enter_package(
            modle,
            fullname,
            &mut ctx.names,
            &mut ctx.types,
            &mut ctx.syms,
            &mut ctx.scopes,
        );
        ctx.complete(pkg);
        return Some(pkg);
    }
    None
}

fn matches_canonical_parts(ctx: &CompilerContext<'_>, csym: SymId, parts: &[NameId]) -> bool {
    let Some(&last) = parts.last() else {
        return false;
    };
    if ctx.syms[csym].name != last {
        return false;
    }
    let mut cur = csym;
    for &seg in parts.iter().rev().skip(1) {
        let Some(owner) = ctx.syms[cur].owner else {
            break;
        };
        if ctx.syms[owner].kind == Kind::Typ {
            if ctx.syms[owner].name != seg {
                return false;
            }
            cur = owner;
        } else {
            break;
        }
    }
    true
}

fn resolve_parts_as_class(
    ctx: &mut CompilerContext<'_>,
    parts: &[NameId],
    modle: SymId,
) -> Option<SymId> {
    let cur_is_unnamed = matches!(&ctx.syms[modle].detail, SymKind::Module(m) if m.is_unnamed);

    // Try every split `parts[..split]` (package) + `parts[split..]` (Outer$Inner$...).
    for split in (0..parts.len()).rev() {
        // If any prefix of the package part is shadowed by a source class (e.g. `package java;
        // class util {}` shadowing `java.util`), `parts[..split]` cannot be treated as a package.
        let mut prefix_shadowed = false;
        for k in 1..=split {
            let prefix_name = join_parts(ctx, &parts[..k], '.');
            if ctx.compiled.contains_key(&prefix_name) {
                prefix_shadowed = true;
                break;
            }
        }
        if prefix_shadowed {
            continue;
        }

        let pkg_name = join_parts(ctx, &parts[..split], '.');
        let class_part = join_parts(ctx, &parts[split..], '$');
        let flatname = if pkg_name == ctx.names.empty {
            class_part
        } else {
            ctx.names.append_sep(pkg_name, '.', class_part)
        };

        // 1. Check source-compiled classes first.
        if let Some(&csym) = ctx.compiled.get(&flatname)
            && matches_canonical_parts(ctx, csym, parts)
        {
            return Some(csym);
        }

        // 2. Check class in the exporting module recorded in `modle.visible_packages`.
        let visible_mod = match &ctx.syms[modle].detail {
            SymKind::Module(m) => {
                m.visible_packages
                    .get(&pkg_name)
                    .and_then(|&psym| match &ctx.syms[psym].detail {
                        SymKind::Package(p) => p.modle,
                        _ => None,
                    })
            }
            _ => None,
        };
        if let Some(vmod) = visible_mod
            && let Some(&csym) = ctx.symtab.classes.get(&(vmod, flatname))
        {
            ctx.complete(csym);
            if (ctx.syms[csym].flags & (flags::CLASS_SEEN | flags::SOURCE_SEEN | flags::EXISTS))
                != 0
                && matches_canonical_parts(ctx, csym, parts)
            {
                return Some(csym);
            }
        }

        // 3. Check already-entered class under `modle` itself (for source classes, or
        //    classpath classes in unnamed compilations).
        if let Some(&csym) = ctx.symtab.classes.get(&(modle, flatname)) {
            let allow = cur_is_unnamed || (ctx.syms[csym].flags & flags::SOURCE_SEEN) != 0;
            if allow {
                ctx.complete(csym);
                if (ctx.syms[csym].flags & (flags::CLASS_SEEN | flags::SOURCE_SEEN | flags::EXISTS))
                    != 0
                    && matches_canonical_parts(ctx, csym, parts)
                {
                    return Some(csym);
                }
            }
        }

        // 4. Try loading binary class from classpath by flatname (visibility-checked).
        let flat_str = ctx.names.as_str(flatname).to_owned();
        if let Some(csym) = class_reader::load_class_by_flatname(ctx, &flat_str)
            && matches_canonical_parts(ctx, csym, parts)
        {
            return Some(csym);
        }
    }
    None
}

// =========================================================================
// Base environment helper (shared by HierarchyPhase and HeaderPhase)
// =========================================================================

fn base_env(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> EnvId {
    let (csym, typarams) = match &ctx.trees[tree].kind {
        TreeKind::ClassDecl {
            sym: Some(s),
            typarams,
            ..
        } => (*s, typarams.clone()),
        _ => return env,
    };

    let base_scope = ctx.scopes.create_writeable(csym, None);

    // Import already-entered local classes from outer scope.
    if let Some(outer) = ctx.envs[env].outer {
        let outer_scope = ctx.envs[outer].info.scope;
        for s in ctx.scopes.local_symbols(outer_scope) {
            if check::is_directly_or_indirectly_local(ctx, s) {
                let sname = ctx.syms[s].name;
                ctx.scopes.enter(base_scope, sname, s);
            }
        }
    }

    // Import this class's own type parameters into base_scope.
    for tp in typarams {
        if let Some(ty) = ctx.trees[tp].ty
            && let Some(tsym) = ctx.types[ty].tsym
        {
            let tname = ctx.syms[tsym].name;
            ctx.scopes.enter(base_scope, tname, tsym);
        }
    }

    let outer = ctx.envs[env].outer.unwrap_or(env);
    let mut info = ctx.envs[outer].info.clone();
    info.scope = base_scope;
    // Matches javac `TypeEnter.baseEnv`: base clause inherits `outer.enclClass` so it
    // cannot see nested member types declared inside `tree` itself (JLS §6.5.5).
    let local_env = ctx.envs.dup(outer, tree, info);
    ctx.envs[local_env].base_clause = true;
    ctx.envs[local_env].outer = Some(outer);
    local_env
}

fn strip_type_apply(ctx: &CompilerContext<'_>, tree: TreeId) -> TreeId {
    match ctx.trees[tree].kind {
        TreeKind::TypeApply { clazz, .. } => clazz,
        TreeKind::AnnotatedType {
            underlying_type, ..
        } => strip_type_apply(ctx, underlying_type),
        _ => tree,
    }
}

fn attrib_super_types(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    tree: TreeId,
    b_env: EnvId,
    strip_args: bool,
) {
    let (extending, implementing) = match &ctx.trees[tree].kind {
        TreeKind::ClassDecl {
            extending,
            implementing,
            ..
        } => (*extending, implementing.clone()),
        _ => return,
    };

    let cflags = ctx.syms[sym].flags;
    let cty = ctx.syms[sym].ty;
    let pos = ctx.trees[tree].pos;

    let is_anon = check::is_anonymous(ctx, sym);

    // 1. Determine superclass (`supertype_field`).
    let supertype = if let Some(ext) = extending {
        if is_anon
            && let Some(pre_ty) = ctx.trees[ext].ty
            && ctx.types[pre_ty].tag == TypeTag::Class
        {
            pre_ty
        } else {
            let target = if strip_args {
                strip_type_apply(ctx, ext)
            } else {
                ext
            };
            let st = attr::attrib_type(ctx, target, b_env);
            let mut st =
                check::check_class_type_no_bounds(ctx, ctx.trees[ext].pos, st, !strip_args);
            if !strip_args
                && ctx.types[st].tag == TypeTag::Class
                && let Some(ssym) = ctx.types[st].tsym
            {
                ctx.complete(ssym);
                let sflags = ctx.syms[ssym].flags;
                if (sflags & flags::INTERFACE) != 0 && (cflags & flags::INTERFACE) == 0 {
                    ctx.log.error(
                        ctx.trees[ext].pos,
                        "compiler.err.no.intf.expected.here",
                        Vec::new(),
                        "no interface expected here".to_owned(),
                    );
                    st = ctx.symtab.err_type;
                } else if (sflags & flags::FINAL) != 0 && (cflags & flags::ENUM) == 0 {
                    let sname = check::sym_display_name(ctx, ssym);
                    ctx.log.error(
                        ctx.trees[ext].pos,
                        "compiler.err.cant.inherit.from.final",
                        vec![sname.clone()],
                        format!("cannot inherit from final {sname}"),
                    );
                } else if ctx.types[st].tsym == ctx.types[ctx.symtab.record_type].tsym
                    && ctx.types[ctx.symtab.record_type].tsym.is_some()
                {
                    ctx.log.error(
                        pos,
                        "compiler.err.invalid.supertype.record",
                        Vec::new(),
                        "classes cannot directly extend java.lang.Record".to_owned(),
                    );
                }
            }
            st
        }
    } else if (cflags & flags::ENUM) != 0 {
        // Implicit `extends java.lang.Enum<E>`.
        if let Some(enum_tsym) = ctx.types[ctx.symtab.enum_type].tsym {
            ctx.complete(enum_tsym);
            ctx.types
                .alloc_class(ctx.symtab.no_type, vec![cty], enum_tsym)
        } else {
            ctx.symtab.enum_type
        }
    } else if types::flat_name(ctx, sym) == ctx.names.java_lang_object {
        ctx.symtab.no_type
    } else if (cflags & flags::RECORD) != 0 {
        if let Some(rec_tsym) = ctx.types[ctx.symtab.record_type].tsym {
            ctx.complete(rec_tsym);
        }
        ctx.symtab.record_type
    } else {
        if let Some(obj_tsym) = ctx.types[ctx.symtab.object_type].tsym {
            ctx.complete(obj_tsym);
        }
        ctx.symtab.object_type
    };

    // Store `supertype_field` immediately before attributing `implements` clauses so
    // re-entrant member-type lookup on this class sees its superclass (matching `TypeEnter.java:790`).
    if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
        ct.supertype_field = Some(supertype);
    }

    // 2. Determine superinterfaces (`interfaces_field`).
    let mut ifaces = Vec::with_capacity(implementing.len());
    let mut all_ifaces = Vec::with_capacity(implementing.len());

    if (cflags & flags::ANNOTATION) != 0 {
        if let Some(ann_tsym) = ctx.types[ctx.symtab.annotation_type].tsym {
            ctx.complete(ann_tsym);
        }
        ifaces.push(ctx.symtab.annotation_type);
        all_ifaces.push(ctx.symtab.annotation_type);
    } else {
        for iface in implementing {
            let it = if is_anon
                && let Some(pre_ty) = ctx.trees[iface].ty
                && ctx.types[pre_ty].tag == TypeTag::Class
            {
                pre_ty
            } else {
                let target = if strip_args {
                    strip_type_apply(ctx, iface)
                } else {
                    iface
                };
                let it = attr::attrib_type(ctx, target, b_env);
                if ctx.types[it].tag == TypeTag::Class
                    && let Some(isym) = ctx.types[it].tsym
                {
                    ctx.complete(isym);
                }
                let mut it =
                    check::check_class_type_no_bounds(ctx, ctx.trees[iface].pos, it, !strip_args);
                if !strip_args
                    && ctx.types[it].tag == TypeTag::Class
                    && let Some(isym) = ctx.types[it].tsym
                    && (ctx.syms[isym].flags & flags::INTERFACE) == 0
                {
                    ctx.log.error(
                        ctx.trees[iface].pos,
                        "compiler.err.intf.expected.here",
                        Vec::new(),
                        "interface expected here".to_owned(),
                    );
                    it = ctx.symtab.err_type;
                }
                it
            };
            if ctx.types[it].tag == TypeTag::Class {
                ifaces.push(it);
                all_ifaces.push(it);
            } else {
                all_ifaces.push(it);
            }
        }
    }

    if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
        ct.supertype_field = Some(supertype);
        ct.interfaces_field = Some(ifaces);
        ct.all_interfaces_field = Some(all_ifaces);
    }
}

// =========================================================================
// Phase 2: HierarchyPhase
// =========================================================================

fn hierarchy_phase(ctx: &mut CompilerContext<'_>, sym: SymId, env: EnvId) {
    let tree = ctx.envs[env].encl_class;
    let b_env = base_env(ctx, tree, env);

    attrib_super_types(ctx, sym, tree, b_env, true);

    // Special guard if compiling `java.lang.Object` itself.
    if types::flat_name(ctx, sym) == ctx.names.java_lang_object {
        let (extending, implementing) = match &ctx.trees[tree].kind {
            TreeKind::ClassDecl {
                extending,
                implementing,
                ..
            } => (*extending, implementing.clone()),
            _ => (None, Vec::new()),
        };
        let cty = ctx.syms[sym].ty;
        if let Some(ext) = extending {
            if let TypeKind::Class(c) = &ctx.types[cty].kind
                && let Some(st) = c.supertype_field
            {
                check::check_non_cyclic(ctx, ctx.trees[ext].pos, st);
            }
            if let TypeKind::Class(c) = &mut ctx.types[cty].kind {
                c.supertype_field = Some(ctx.symtab.no_type);
            }
        } else if let Some(&first_impl) = implementing.first() {
            if let TypeKind::Class(c) = &ctx.types[cty].kind
                && let Some(it) = c.interfaces_field.as_ref().and_then(|v| v.first().copied())
            {
                check::check_non_cyclic(ctx, ctx.trees[first_impl].pos, it);
            }
            if let TypeKind::Class(c) = &mut ctx.types[cty].kind {
                c.interfaces_field = Some(Vec::new());
            }
        }
    }

    // Early `@Deprecated` check.
    if let TreeKind::ClassDecl { mods, .. } = ctx.trees[tree].kind
        && let TreeKind::Modifiers {
            ref annotations, ..
        } = ctx.trees[mods].kind
    {
        let anns = annotations.clone();
        annotate::mark_deprecated(ctx, sym, &anns, b_env);
    }

    // Check inheritance cycles, walking qualified supertype AST qualifiers (`Check.CycleChecker`).
    check_non_cyclic_decl_ast(ctx, tree);
}

/// 1:1 port of javac `Check.checkNonCyclicDecl` / `Check.CycleChecker`, walking
/// `extends` and `implements` AST qualifiers (e.g. `implements Second.Tag`) as well
/// as enclosing class owners.
fn check_non_cyclic_decl_ast(ctx: &mut CompilerContext<'_>, cdef: TreeId) {
    struct CycleChecker {
        seen: HashSet<SymId>,
        error_found: bool,
        partial_check: bool,
    }

    impl CycleChecker {
        fn scan_type_expr(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
            match ctx.trees[tree].kind.clone() {
                TreeKind::Select { selected, sym, .. } => {
                    self.scan_type_expr(ctx, selected);
                    self.check_symbol(ctx, ctx.trees[tree].pos, sym);
                }
                TreeKind::Ident { sym, .. } => {
                    self.check_symbol(ctx, ctx.trees[tree].pos, sym);
                }
                TreeKind::TypeApply { clazz, .. } => {
                    self.scan_type_expr(ctx, clazz);
                }
                TreeKind::TypeArray { elemtype } => {
                    self.scan_type_expr(ctx, elemtype);
                }
                TreeKind::AnnotatedType {
                    underlying_type, ..
                } => {
                    self.scan_type_expr(ctx, underlying_type);
                }
                _ => {}
            }
        }

        fn check_symbol(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, sym: Option<SymId>) {
            let Some(sym) = sym else {
                self.partial_check = true;
                return;
            };
            if ctx.syms[sym].kind == Kind::Typ {
                if let Some(&class_env) = ctx.type_envs.get(&sym) {
                    let class_tree = ctx.envs[class_env].tree;
                    let toplevel = ctx.envs[class_env].toplevel;
                    let src_idx = match ctx.trees[toplevel].kind {
                        TreeKind::CompilationUnit { source_index, .. } => Some(source_index),
                        _ => None,
                    };
                    let prev_src = ctx.log.use_source(src_idx);
                    self.scan_class_decl(ctx, class_tree);
                    ctx.log.use_source(prev_src);
                } else {
                    self.check_class(ctx, pos, sym, &[]);
                }
            } else if ctx.syms[sym].kind != Kind::Pck {
                self.partial_check = true;
            }
        }

        fn scan_class_decl(&mut self, ctx: &mut CompilerContext<'_>, cdef: TreeId) {
            let (pos, csym, extending, implementing) = match &ctx.trees[cdef].kind {
                TreeKind::ClassDecl {
                    sym: Some(csym),
                    extending,
                    implementing,
                    ..
                } => (ctx.trees[cdef].pos, *csym, *extending, implementing.clone()),
                _ => return,
            };
            let mut supertypes = Vec::new();
            for &intf in implementing.iter().rev() {
                supertypes.push(intf);
            }
            if let Some(ext) = extending {
                supertypes.push(ext);
            }
            self.check_class(ctx, pos, csym, &supertypes);
        }

        fn check_class(
            &mut self,
            ctx: &mut CompilerContext<'_>,
            pos: Pos,
            c: SymId,
            supertypes: &[TreeId],
        ) {
            if (ctx.syms[c].flags & flags::ACYCLIC) != 0 {
                return;
            }
            if self.seen.contains(&c) {
                self.error_found = true;
                let name = check::sym_display_name(ctx, c);
                ctx.log.error(
                    pos,
                    "compiler.err.cyclic.inheritance",
                    vec![name.clone()],
                    format!("cyclic inheritance involving {name}"),
                );
                let to_break: Vec<SymId> = self.seen.iter().copied().collect();
                for s in to_break {
                    let sty = ctx.syms[s].ty;
                    if !types::is_erroneous(ctx, sty) && ctx.types[sty].tag == TypeTag::Class {
                        let err_ty = ctx.types.alloc_error(s, Some(sty));
                        if let TypeKind::Class(ct) = &mut ctx.types[sty].kind {
                            ct.supertype_field = Some(err_ty);
                            ct.interfaces_field = Some(Vec::new());
                            ct.all_interfaces_field = Some(Vec::new());
                        }
                        ctx.syms[s].ty = err_ty;
                    }
                }
                return;
            }
            let cty = ctx.syms[c].ty;
            if types::is_erroneous(ctx, cty) {
                return;
            }
            self.seen.insert(c);
            if ctx.types[cty].tag == TypeTag::Class {
                if !supertypes.is_empty() {
                    for &st_tree in supertypes {
                        self.scan_type_expr(ctx, st_tree);
                    }
                } else {
                    let (st, intfs) = match &ctx.types[cty].kind {
                        TypeKind::Class(cd) => (cd.supertype_field, cd.interfaces_field.clone()),
                        _ => (None, None),
                    };
                    if st.is_none() || intfs.is_none() {
                        self.partial_check = true;
                        self.seen.remove(&c);
                        return;
                    }
                    if let Some(super_ty) = st {
                        self.check_symbol(ctx, pos, ctx.types[super_ty].tsym);
                    }
                    if let Some(ifaces) = intfs {
                        for it in ifaces {
                            self.check_symbol(ctx, pos, ctx.types[it].tsym);
                        }
                    }
                }
                if let Some(owner) = ctx.syms[c].owner
                    && ctx.syms[owner].kind == Kind::Typ
                {
                    self.check_symbol(ctx, pos, Some(owner));
                }
            }
            self.seen.remove(&c);
        }
    }

    let mut checker = CycleChecker {
        seen: HashSet::new(),
        error_found: false,
        partial_check: false,
    };
    checker.scan_class_decl(ctx, cdef);
    if !checker.error_found
        && !checker.partial_check
        && let TreeKind::ClassDecl {
            sym: Some(csym), ..
        } = ctx.trees[cdef].kind
    {
        ctx.syms[csym].flags |= flags::ACYCLIC;
    }
}

// =========================================================================
// Phase 3: HeaderPhase
// =========================================================================

fn header_phase(ctx: &mut CompilerContext<'_>, sym: SymId, env: EnvId) {
    let tree = ctx.envs[env].encl_class;
    let b_env = base_env(ctx, tree, env);

    // Re-attribute supertypes with full type arguments.
    attrib_super_types(ctx, sym, tree, b_env, false);

    // Resolve explicit `permits` and infer implicit `permits` for same-unit subclasses.
    fill_permits(ctx, sym, tree, b_env);

    // Check repeated superinterfaces.
    let (mods_tree, typarams, implementing) = match &ctx.trees[tree].kind {
        TreeKind::ClassDecl {
            mods,
            typarams,
            implementing,
            ..
        } => (*mods, typarams.clone(), implementing.clone()),
        _ => return,
    };

    let mut seen_ifaces = HashSet::new();
    for iface in implementing {
        if let Some(it) = ctx.trees[iface].ty
            && ctx.types[it].tag == TypeTag::Class
        {
            let erased = types::erasure(ctx, it);
            check::check_not_repeated(ctx, ctx.trees[iface].pos, erased, &mut seen_ifaces);
        }
    }

    // Schedule declaration annotations.
    if let TreeKind::Modifiers {
        ref annotations, ..
    } = ctx.trees[mods_tree].kind
    {
        let anns = annotations.clone();
        annotate::annotate_later(ctx, &anns, b_env, sym);
    }

    // Attribute type parameter bounds and check for cyclic bounds.
    if !typarams.is_empty() {
        attr::attrib_type_variables(ctx, &typarams, b_env, false);
        for &tp in &typarams {
            if let Some(tv) = ctx.trees[tp].ty {
                check::check_non_cyclic_tvar(ctx, ctx.trees[tp].pos, tv);
            }
        }
    }

    // Mark auxiliary top-level non-public classes whose name doesn't match filename.
    if let Some(owner) = ctx.syms[sym].owner
        && ctx.syms[owner].kind == Kind::Pck
        && (ctx.syms[sym].flags & flags::PUBLIC) == 0
    {
        let toplevel = ctx.envs[env].toplevel;
        if let TreeKind::CompilationUnit { source_index, .. } = ctx.trees[toplevel].kind
            && let Some(stem) = ctx
                .log
                .sources
                .get(source_index)
                .and_then(|s| s.path.file_name())
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".java"))
            && stem != ctx.names.as_str(ctx.syms[sym].name)
        {
            ctx.syms[sym].flags |= flags::AUXILIARY;
        }
    }

    // Install `this` and `super` VarSymbols into class scope.
    enter_this_and_super(ctx, sym, env);
}

fn fill_permits(ctx: &mut CompilerContext<'_>, sym: SymId, tree: TreeId, b_env: EnvId) {
    let cflags = ctx.syms[sym].flags;
    let cty = ctx.syms[sym].ty;
    let cur_toplevel = ctx.envs[b_env].toplevel;

    // 1. Implicit permits: if a same-unit sealed supertype has no explicit `permits` clause,
    //    register `sym` as a permitted subclass of that supertype.
    if !check::is_anonymous(ctx, sym) || (cflags & flags::ENUM) != 0 {
        let direct_supers = types::direct_supertypes(ctx, cty);
        for st in direct_supers {
            let Some(sup_sym) = ctx.types[st].tsym else {
                continue;
            };
            if (ctx.syms[sup_sym].flags & flags::SEALED) == 0 {
                continue;
            }
            let sup_has_explicit =
                ctx.class_defs
                    .get(&sup_sym)
                    .is_some_and(|&sdef| match &ctx.trees[sdef].kind {
                        TreeKind::ClassDecl { permitting, .. } => !permitting.is_empty(),
                        _ => false,
                    });
            let same_unit = ctx
                .type_envs
                .get(&sup_sym)
                .is_some_and(|&senv| ctx.envs[senv].toplevel == cur_toplevel);
            if !sup_has_explicit
                && same_unit
                && let SymKind::Class(cd) = &mut ctx.syms[sup_sym].detail
                && !cd.permitted.contains(&sym)
            {
                cd.permitted.push(sym);
            }
        }
    }

    // 2. Explicit `permits` clause on `sym`.
    let permitting = match &ctx.trees[tree].kind {
        TreeKind::ClassDecl { permitting, .. } => permitting.clone(),
        _ => Vec::new(),
    };
    if !permitting.is_empty() {
        // Use `b_env`'s scope (excluding `sym`'s own member scope, JLS §8.1.6), while
        // setting `encl_class = tree` so qualified references to `sym`'s own `private`
        // nested classes (e.g. `permits Parent.C`) pass access checks.
        let permits_info = ctx.envs[b_env].info.clone();
        let permits_env = ctx.envs.dup(b_env, tree, permits_info);
        ctx.envs[permits_env].encl_class = tree;
        let mut permitted_syms = Vec::with_capacity(permitting.len());
        for perm_tree in permitting {
            let attr_env = if matches!(ctx.trees[perm_tree].kind, TreeKind::Ident { .. }) {
                b_env
            } else {
                permits_env
            };
            let pty = attr::attrib_type(ctx, perm_tree, attr_env);
            if let Some(psym) = ctx.types[pty].tsym
                && ctx.syms[psym].kind == Kind::Typ
            {
                let written_name = match ctx.trees[perm_tree].kind {
                    TreeKind::Ident { name, .. } | TreeKind::Select { name, .. } => Some(name),
                    _ => None,
                };
                if let Some(wname) = written_name
                    && ctx.syms[psym].name != wname
                {
                    let w_str = ctx.names.as_str(wname).to_owned();
                    ctx.log.error(
                        ctx.trees[perm_tree].pos,
                        "compiler.err.cant.resolve",
                        vec![w_str.clone()],
                        format!("cannot find symbol: class {w_str}"),
                    );
                    permitted_syms.push(ctx.symtab.err_symbol);
                    continue;
                }
                permitted_syms.push(psym);
            } else if types::is_erroneous(ctx, pty) {
                permitted_syms.push(ctx.symtab.err_symbol);
            }
        }
        if let SymKind::Class(cd) = &mut ctx.syms[sym].detail {
            cd.permitted = permitted_syms;
        }
    }
}

fn enter_this_and_super(ctx: &mut CompilerContext<'_>, sym: SymId, env: EnvId) {
    let scope = ctx.envs[env].info.scope;
    let this_name = ctx.names._this;
    let super_name = ctx.names._super;

    // Avoid duplicating if already entered.
    if ctx.scopes.find_first(scope, this_name).is_some() {
        return;
    }

    let cty = ctx.syms[sym].ty;
    let this_sym = ctx.syms.alloc(SymData {
        kind: Kind::Var,
        flags: flags::FINAL | flags::HASINIT,
        name: this_name,
        owner: Some(sym),
        ty: cty,
        erasure_field: None,
        completer: Completer::None,
        metadata: Default::default(),
        detail: SymKind::Var(VarSymData {
            pos: FIRSTPOS,
            ..Default::default()
        }),
    });
    ctx.scopes.enter(scope, this_name, this_sym);

    if (ctx.syms[sym].flags & flags::INTERFACE) == 0 {
        let super_ty = match &ctx.types[cty].kind {
            TypeKind::Class(c) => c.supertype_field,
            _ => None,
        };
        if let Some(st) = super_ty
            && ctx.types[st].tag == TypeTag::Class
        {
            let super_sym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::FINAL | flags::HASINIT,
                name: super_name,
                owner: Some(sym),
                ty: st,
                erasure_field: None,
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos: FIRSTPOS,
                    ..Default::default()
                }),
            });
            ctx.scopes.enter(scope, super_name, super_sym);
        }
    }
}

// =========================================================================
// Phase 4a: RecordPhase
// =========================================================================

fn record_phase(ctx: &mut CompilerContext<'_>, sym: SymId, env: EnvId) {
    if (ctx.syms[sym].flags & flags::RECORD) == 0 {
        return;
    }
    let tree = ctx.envs[env].encl_class;
    let defs = match &ctx.trees[tree].kind {
        TreeKind::ClassDecl { defs, .. } => defs.clone(),
        _ => return,
    };

    // 1. Enter record component backing fields and create `RecordComponent` symbols.
    let mut rec_comps = Vec::new();
    for &def in &defs {
        if !is_record_field(ctx, def) {
            continue;
        }
        member_enter::member_enter(ctx, def, env);
        if let TreeKind::VarDecl {
            mods,
            name,
            sym: Some(fsym),
            ..
        } = ctx.trees[def].kind
        {
            let fty = ctx.syms[fsym].ty;
            let fpos = ctx.trees[def].pos;
            let rc_sym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: ctx.syms[fsym].flags,
                name,
                owner: Some(sym),
                ty: fty,
                erasure_field: None,
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos: fpos,
                    is_record_component: true,
                    ..Default::default()
                }),
            });
            if let TreeKind::Modifiers {
                ref annotations, ..
            } = ctx.trees[mods].kind
            {
                let anns = annotations.clone();
                annotate::annotate_later(ctx, &anns, env, rc_sym);
            }
            rec_comps.push(rc_sym);
        }
    }
    if let SymKind::Class(cd) = &mut ctx.syms[sym].detail {
        cd.record_components = rec_comps;
    }

    // 2. Enter explicit constructors early so MembersPhase can detect canonical constructor.
    for &def in &defs {
        if tree_info::is_constructor(&ctx.trees, def, &ctx.names) {
            member_enter::member_enter(ctx, def, env);
        }
    }
}

fn is_record_field(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    if let TreeKind::VarDecl { mods, .. } = ctx.trees[tree].kind {
        (tree_info::flags(&ctx.trees, mods) & flags::RECORD) != 0
    } else {
        false
    }
}

// =========================================================================
// Phase 4b: MembersPhase (default constructor, enum members, record members)
// =========================================================================

fn members_phase(ctx: &mut CompilerContext<'_>, sym: SymId, env: EnvId) {
    let tree = ctx.envs[env].encl_class;
    let pos = ctx.trees[tree].pos;
    let cflags = ctx.syms[sym].flags;
    let is_record = (cflags & flags::RECORD) != 0;

    // 1. Synthesize default constructor (or canonical record constructor) if needed.
    let mut default_ctor: Option<TreeId> = None;
    let has_ctors = has_constructors(ctx, tree);

    if (cflags & flags::INTERFACE) == 0 && !is_record && !has_ctors {
        check::check_default_constructor(ctx, sym, pos);
        let ctor = build_default_constructor(ctx, sym, env, pos);
        if let Some(c) = ctor {
            if let TreeKind::ClassDecl { ref mut defs, .. } = ctx.trees[tree].kind {
                defs.insert(0, c);
            }
            default_ctor = Some(c);
        }
    } else if is_record {
        if let Some(canonical) = find_canonical_constructor(ctx, tree) {
            if let TreeKind::MethodDecl {
                sym: Some(csym), ..
            } = ctx.trees[canonical].kind
            {
                ctx.syms[csym].flags |= flags::RECORD;
            }
        } else {
            let ctor = build_record_canonical_constructor(ctx, sym, tree, pos);
            if let TreeKind::ClassDecl { ref mut defs, .. } = ctx.trees[tree].kind {
                defs.insert(0, ctor);
            }
            default_ctor = Some(ctor);
        }
    }

    // 2. For true enums, synthesize `values()` and `valueOf(String)` declarations.
    if (cflags & flags::ENUM) != 0 {
        let cty = ctx.syms[sym].ty;
        let super_is_enum = if types::is_erroneous(ctx, cty) {
            false
        } else {
            let st = types::supertype(ctx, cty);
            ctx.types[st]
                .tsym
                .is_some_and(|s| (ctx.syms[s].flags & flags::ENUM) != 0)
        };
        if !super_is_enum {
            add_enum_members(ctx, sym, env, pos);
        }
    }

    // 3. Enter class body members via `member_enter`.
    let defs = match &ctx.trees[tree].kind {
        TreeKind::ClassDecl { defs, .. } => defs.clone(),
        _ => Vec::new(),
    };
    if is_record {
        let mut to_enter = Vec::new();
        for def in defs {
            if is_record_field(ctx, def) {
                continue;
            }
            if tree_info::is_constructor(&ctx.trees, def, &ctx.names) && Some(def) != default_ctor {
                continue;
            }
            to_enter.push(def);
        }
        member_enter::member_enter_list(ctx, &to_enter, env);
        add_record_members_if_needed(ctx, sym, tree, env, pos);
    } else {
        member_enter::member_enter_list(ctx, &defs, env);
    }

    // 4. Initialize `AnnotationTypeMeta` for `@interface` declarations.
    if (cflags & flags::ANNOTATION) != 0
        && let SymKind::Class(cd) = &mut ctx.syms[sym].detail
        && cd.annotation_type_metadata.is_none()
    {
        cd.annotation_type_metadata = Some(AnnotationTypeMeta::default());
    }
}

fn has_constructors(ctx: &CompilerContext<'_>, cdef: TreeId) -> bool {
    let TreeKind::ClassDecl { ref defs, .. } = ctx.trees[cdef].kind else {
        return false;
    };
    defs.iter()
        .any(|&d| tree_info::is_constructor(&ctx.trees, d, &ctx.names))
}

fn build_default_constructor(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    env: EnvId,
    pos: Pos,
) -> Option<TreeId> {
    let cflags = ctx.syms[sym].flags;
    let cty = ctx.syms[sym].ty;

    let st = types::supertype(ctx, cty);
    let super_tsym = ctx.types[st].tsym;
    let enum_tsym = ctx.types[ctx.symtab.enum_type].tsym;

    let mut ctor_flags =
        if (cflags & flags::ENUM) != 0 && super_tsym == enum_tsym && enum_tsym.is_some() {
            flags::PRIVATE | flags::GENERATEDCONSTR
        } else if (cflags & flags::IMPLICIT_CLASS) != 0 {
            flags::GENERATEDCONSTR
        } else {
            (cflags & flags::ACCESS_FLAGS) | flags::GENERATEDCONSTR
        };

    // Anonymous class constructor mirrors the chosen superclass constructor if available.
    let mut param_trees = Vec::new();
    let mut thrown_trees = Vec::new();
    let mut super_arg_names = Vec::new();
    let mut encl_param_name: Option<NameId> = None;

    if check::is_anonymous(ctx, sym)
        && let Some(next_env) = ctx.envs[env].next
        && let TreeKind::NewClass {
            encl,
            constructor: Some(super_ctor),
            constructor_type,
            ..
        } = ctx.trees[ctx.envs[next_env].tree].kind
    {
        if ctx.syms[super_ctor].kind == Kind::Err {
            return None;
        }
        let is_va = (ctx.syms[super_ctor].flags & flags::VARARGS) != 0;
        ctor_flags |= flags::ANONCONSTR | (ctx.syms[super_ctor].flags & flags::VARARGS);
        let mut p_idx = 0usize;
        if let Some(encl_expr) = encl
            && let Some(encl_ty) = ctx.trees[encl_expr].ty
            && ctx.types[encl_ty].tag != TypeTag::None
        {
            ctor_flags |= flags::ANONCONSTR_BASED;
            let pname = ctx.names.from_str(&format!("x{p_idx}"));
            p_idx += 1;
            encl_param_name = Some(pname);
            param_trees.push(make_synthetic_param(
                ctx,
                pos,
                flags::PARAMETER,
                pname,
                encl_ty,
            ));
        }
        let mty = types::member_type(ctx, cty, super_ctor);
        let argtypes = types::param_types(ctx, mty);
        let last_idx = argtypes.len().saturating_sub(1);
        for (i, arg_ty) in argtypes.into_iter().enumerate() {
            let pname = ctx.names.from_str(&format!("x{p_idx}"));
            p_idx += 1;
            super_arg_names.push(pname);
            let pflags = if is_va && i == last_idx {
                flags::PARAMETER | flags::VARARGS
            } else {
                flags::PARAMETER
            };
            param_trees.push(make_synthetic_param(ctx, pos, pflags, pname, arg_ty));
        }
        let thrown_mty = constructor_type
            .filter(|&t| matches!(ctx.types[t].tag, TypeTag::Method | TypeTag::ForAll))
            .unwrap_or(mty);
        for thrown_ty in types::thrown_types(ctx, thrown_mty) {
            let erased_thrown = types::erasure(ctx, thrown_ty);
            let is_unchecked =
                types::is_subtype(ctx, erased_thrown, ctx.symtab.runtime_exception_type)
                    || types::is_subtype(ctx, erased_thrown, ctx.symtab.error_type);
            if !is_unchecked {
                thrown_trees.push(make_synthetic_type_tree(ctx, pos, erased_thrown));
            }
        }
    }

    // Build body `{ super(...); }` (empty `{}` for `java.lang.Object`).
    let mut stats = Vec::new();
    let is_object = types::flat_name(ctx, sym) == ctx.names.java_lang_object;
    if !is_object {
        ctx.make.at(pos);
        let super_name = ctx.names._super;
        let meth = if let Some(ep) = encl_param_name {
            let id = ctx.make.ident(&mut ctx.trees, ep);
            ctx.make.select(&mut ctx.trees, id, super_name)
        } else {
            ctx.make.ident(&mut ctx.trees, super_name)
        };
        let mut args = Vec::with_capacity(super_arg_names.len());
        for aname in super_arg_names {
            args.push(ctx.make.ident(&mut ctx.trees, aname));
        }
        let call = ctx.make.apply(&mut ctx.trees, Vec::new(), meth, args);
        let exec = ctx.make.exec(&mut ctx.trees, call);
        stats.push(exec);
    }

    ctx.make.at(pos);
    let body = ctx.make.block(&mut ctx.trees, 0, stats);
    let mods = ctx.make.modifiers(&mut ctx.trees, ctor_flags, Vec::new());
    let init_name = ctx.names.init;
    Some(ctx.make.make(
        &mut ctx.trees,
        TreeKind::MethodDecl {
            mods,
            name: init_name,
            restype: None,
            typarams: Vec::new(),
            recvparam: None,
            params: param_trees,
            thrown: thrown_trees,
            body: Some(body),
            default_value: None,
            sym: None,
        },
    ))
}

fn find_canonical_constructor(ctx: &mut CompilerContext<'_>, cdef: TreeId) -> Option<TreeId> {
    let defs = match &ctx.trees[cdef].kind {
        TreeKind::ClassDecl { defs, .. } => defs.clone(),
        _ => return None,
    };
    let mut comp_erased = Vec::new();
    for &def in &defs {
        if is_record_field(ctx, def)
            && let TreeKind::VarDecl {
                sym: Some(fsym), ..
            } = ctx.trees[def].kind
        {
            comp_erased.push(types::erasure(ctx, ctx.syms[fsym].ty));
        }
    }

    for &def in &defs {
        if !tree_info::is_constructor(&ctx.trees, def, &ctx.names) {
            continue;
        }
        if let TreeKind::MethodDecl { ref params, .. } = ctx.trees[def].kind {
            if params.len() != comp_erased.len() {
                continue;
            }
            let params_clone = params.clone();
            let mut param_erased = Vec::with_capacity(params_clone.len());
            for p in params_clone {
                let pty = match ctx.trees[p].kind {
                    TreeKind::VarDecl {
                        sym: Some(psym), ..
                    } => ctx.syms[psym].ty,
                    _ => ctx.symtab.err_type,
                };
                param_erased.push(types::erasure(ctx, pty));
            }
            if types::is_same_types(ctx, &param_erased, &comp_erased) {
                return Some(def);
            }
        }
    }
    None
}

fn build_record_canonical_constructor(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    cdef: TreeId,
    pos: Pos,
) -> TreeId {
    let defs = match &ctx.trees[cdef].kind {
        TreeKind::ClassDecl { defs, .. } => defs.clone(),
        _ => Vec::new(),
    };
    let record_fields: Vec<TreeId> = defs
        .into_iter()
        .filter(|&d| is_record_field(ctx, d))
        .collect();

    let mut param_trees = Vec::with_capacity(record_fields.len());
    let mut field_assigns = Vec::with_capacity(record_fields.len());
    let last_idx = record_fields.len().saturating_sub(1);

    for (idx, &fdecl) in record_fields.iter().enumerate() {
        let (fmods, fname, fsym_opt) = match ctx.trees[fdecl].kind {
            TreeKind::VarDecl {
                mods, name, sym, ..
            } => (mods, name, sym),
            _ => continue,
        };
        let fty = fsym_opt.map_or(ctx.symtab.err_type, |s| ctx.syms[s].ty);
        let is_varargs =
            idx == last_idx && (tree_info::flags(&ctx.trees, fmods) & flags::VARARGS) != 0;
        let orig_anns = match &ctx.trees[fmods].kind {
            TreeKind::Modifiers { annotations, .. } => annotations.clone(),
            _ => Vec::new(),
        };
        let pflags = flags::GENERATED_MEMBER
            | flags::PARAMETER
            | flags::RECORD
            | if is_varargs { flags::VARARGS } else { 0 };
        let param_tree = make_synthetic_param(ctx, pos, pflags, fname, fty);
        if !orig_anns.is_empty()
            && let TreeKind::VarDecl { mods: pmods, .. } = ctx.trees[param_tree].kind
            && let TreeKind::Modifiers {
                ref mut annotations,
                ..
            } = ctx.trees[pmods].kind
        {
            *annotations = orig_anns;
        }
        param_trees.push(param_tree);
        field_assigns.push(fname);
    }

    // Body: `{ super(); this.c1 = c1; ... }`
    ctx.make.at(pos);
    let mut stats = Vec::with_capacity(1 + field_assigns.len());
    let super_ident = ctx.make.ident(&mut ctx.trees, ctx.names._super);
    let super_call = ctx
        .make
        .apply(&mut ctx.trees, Vec::new(), super_ident, Vec::new());
    stats.push(ctx.make.exec(&mut ctx.trees, super_call));

    let this_name = ctx.names._this;
    for fname in field_assigns {
        let this_id = ctx.make.ident(&mut ctx.trees, this_name);
        let lhs = ctx.make.select(&mut ctx.trees, this_id, fname);
        let rhs = ctx.make.ident(&mut ctx.trees, fname);
        let asg = ctx.make.assign(&mut ctx.trees, lhs, rhs);
        stats.push(ctx.make.exec(&mut ctx.trees, asg));
    }

    let body = ctx.make.block(&mut ctx.trees, 0, stats);
    let ctor_flags =
        (ctx.syms[sym].flags & flags::ACCESS_FLAGS) | flags::GENERATEDCONSTR | flags::RECORD;
    let mods = ctx.make.modifiers(&mut ctx.trees, ctor_flags, Vec::new());
    let init_name = ctx.names.init;
    ctx.make.make(
        &mut ctx.trees,
        TreeKind::MethodDecl {
            mods,
            name: init_name,
            restype: None,
            typarams: Vec::new(),
            recvparam: None,
            params: param_trees,
            thrown: Vec::new(),
            body: Some(body),
            default_value: None,
            sym: None,
        },
    )
}

fn add_enum_members(ctx: &mut CompilerContext<'_>, sym: SymId, env: EnvId, pos: Pos) {
    let cty = ctx.syms[sym].ty;
    let arr_ty = types::make_array_type(ctx, cty);

    // `public static E[] values()`
    let values_ret = make_synthetic_type_tree(ctx, pos, arr_ty);
    ctx.make.at(pos);
    let values_mods = ctx
        .make
        .modifiers(&mut ctx.trees, flags::PUBLIC | flags::STATIC, Vec::new());
    let values_name = ctx.names.values;
    let values_decl = ctx.make.make(
        &mut ctx.trees,
        TreeKind::MethodDecl {
            mods: values_mods,
            name: values_name,
            restype: Some(values_ret),
            typarams: Vec::new(),
            recvparam: None,
            params: Vec::new(),
            thrown: Vec::new(),
            body: None,
            default_value: None,
            sym: None,
        },
    );
    member_enter::member_enter(ctx, values_decl, env);

    // `public static E valueOf(String name)`
    let value_of_ret = make_synthetic_type_tree(ctx, pos, cty);
    let param_name = ctx.names._name;
    let str_ty = ctx.symtab.string_type;
    let name_param = make_synthetic_param(
        ctx,
        pos,
        flags::PARAMETER | flags::MANDATED,
        param_name,
        str_ty,
    );
    ctx.make.at(pos);
    let value_of_mods =
        ctx.make
            .modifiers(&mut ctx.trees, flags::PUBLIC | flags::STATIC, Vec::new());
    let value_of_name = ctx.names.value_of;
    let value_of_decl = ctx.make.make(
        &mut ctx.trees,
        TreeKind::MethodDecl {
            mods: value_of_mods,
            name: value_of_name,
            restype: Some(value_of_ret),
            typarams: Vec::new(),
            recvparam: None,
            params: vec![name_param],
            thrown: Vec::new(),
            body: None,
            default_value: None,
            sym: None,
        },
    );
    member_enter::member_enter(ctx, value_of_decl, env);
}

fn add_record_members_if_needed(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    cdef: TreeId,
    env: EnvId,
    pos: Pos,
) {
    let rec_meth_flags = flags::PUBLIC | flags::RECORD | flags::FINAL | flags::GENERATED_MEMBER;

    // 1. `public final String toString()`
    let to_string_name = ctx.names.to_string;
    if lookup_method(ctx, sym, to_string_name, &[]).is_none() {
        let ret = make_synthetic_type_tree(ctx, pos, ctx.symtab.string_type);
        ctx.make.at(pos);
        let mods = ctx
            .make
            .modifiers(&mut ctx.trees, rec_meth_flags, Vec::new());
        let decl = ctx.make.make(
            &mut ctx.trees,
            TreeKind::MethodDecl {
                mods,
                name: to_string_name,
                restype: Some(ret),
                typarams: Vec::new(),
                recvparam: None,
                params: Vec::new(),
                thrown: Vec::new(),
                body: None,
                default_value: None,
                sym: None,
            },
        );
        member_enter::member_enter(ctx, decl, env);
    }

    // 2. `public final int hashCode()`
    let hash_code_name = ctx.names.hash_code;
    if lookup_method(ctx, sym, hash_code_name, &[]).is_none() {
        let ret = make_synthetic_type_tree(ctx, pos, ctx.symtab.int_type);
        ctx.make.at(pos);
        let mods = ctx
            .make
            .modifiers(&mut ctx.trees, rec_meth_flags, Vec::new());
        let decl = ctx.make.make(
            &mut ctx.trees,
            TreeKind::MethodDecl {
                mods,
                name: hash_code_name,
                restype: Some(ret),
                typarams: Vec::new(),
                recvparam: None,
                params: Vec::new(),
                thrown: Vec::new(),
                body: None,
                default_value: None,
                sym: None,
            },
        );
        member_enter::member_enter(ctx, decl, env);
    }

    // 3. `public final boolean equals(Object o)`
    let equals_name = ctx.names.equals;
    let obj_ty = ctx.symtab.object_type;
    if lookup_method(ctx, sym, equals_name, &[obj_ty]).is_none() {
        let ret = make_synthetic_type_tree(ctx, pos, ctx.symtab.boolean_type);
        let o_name = ctx.names.from_str("o");
        let o_param = make_synthetic_param(ctx, pos, flags::PARAMETER, o_name, obj_ty);
        ctx.make.at(pos);
        let mods = ctx
            .make
            .modifiers(&mut ctx.trees, rec_meth_flags, Vec::new());
        let decl = ctx.make.make(
            &mut ctx.trees,
            TreeKind::MethodDecl {
                mods,
                name: equals_name,
                restype: Some(ret),
                typarams: Vec::new(),
                recvparam: None,
                params: vec![o_param],
                thrown: Vec::new(),
                body: None,
                default_value: None,
                sym: None,
            },
        );
        member_enter::member_enter(ctx, decl, env);
    }

    // 4. Strip `VARARGS` from record backing fields and synthesize accessor methods.
    let defs = match &ctx.trees[cdef].kind {
        TreeKind::ClassDecl { defs, .. } => defs.clone(),
        _ => Vec::new(),
    };
    let rec_comps = match &ctx.syms[sym].detail {
        SymKind::Class(cd) => cd.record_components.clone(),
        _ => Vec::new(),
    };
    let obj_tsym = ctx.types[obj_ty].tsym;

    let record_field_decls: Vec<TreeId> = defs
        .into_iter()
        .filter(|&d| is_record_field(ctx, d))
        .collect();
    for (idx, &fdecl) in record_field_decls.iter().enumerate() {
        if let TreeKind::VarDecl {
            mods,
            name,
            sym: Some(fsym),
            ..
        } = ctx.trees[fdecl].kind
        {
            if let TreeKind::Modifiers { ref mut flags, .. } = ctx.trees[mods].kind {
                *flags &= !flags::VARARGS;
            }
            ctx.syms[fsym].flags &= !flags::VARARGS;

            // Skip accessor generation if name collides with a zero-arg Object method.
            if let Some(osym) = obj_tsym
                && lookup_method(ctx, osym, name, &[]).is_some()
            {
                continue;
            }

            let existing = lookup_method(ctx, sym, name, &[]);
            let accessor_sym = if let Some(impl_sym) = existing
                && (ctx.syms[impl_sym].flags & flags::GENERATED_MEMBER) == 0
            {
                impl_sym
            } else {
                let fpos = ctx.trees[fdecl].pos;
                // Match javac `TypeEnter.addAccessor`: copying `recordField.vartype`
                // (from the first record field with this name) sets `make.pos` to that
                // field's type position before creating the getter `MethodDecl`.
                let getter_pos = record_field_decls
                    .iter()
                    .find_map(|&rf| match ctx.trees[rf].kind {
                        TreeKind::VarDecl {
                            name: rname,
                            vartype: Some(vt),
                            ..
                        } if rname == name => Some(ctx.trees[vt].pos),
                        _ => None,
                    })
                    .unwrap_or(fpos);
                let fty = ctx.syms[fsym].ty;
                let ret = make_synthetic_type_tree(ctx, getter_pos, fty);
                let orig_anns = match &ctx.trees[mods].kind {
                    TreeKind::Modifiers { annotations, .. } => annotations.clone(),
                    _ => Vec::new(),
                };
                ctx.make.at(getter_pos);
                let gmods = ctx.make.modifiers(
                    &mut ctx.trees,
                    flags::PUBLIC | flags::GENERATED_MEMBER,
                    orig_anns,
                );
                let getter = ctx.make.make(
                    &mut ctx.trees,
                    TreeKind::MethodDecl {
                        mods: gmods,
                        name,
                        restype: Some(ret),
                        typarams: Vec::new(),
                        recvparam: None,
                        params: Vec::new(),
                        thrown: Vec::new(),
                        body: None,
                        default_value: None,
                        sym: None,
                    },
                );
                member_enter::member_enter(ctx, getter, env);
                match ctx.trees[getter].kind {
                    TreeKind::MethodDecl { sym: Some(gs), .. } => gs,
                    _ => continue,
                }
            };

            if let Some(&rc_sym) = rec_comps.get(idx)
                && let SymKind::Var(ref mut vd) = ctx.syms[rc_sym].detail
            {
                vd.accessor = Some(accessor_sym);
            }
        }
    }
}

fn lookup_method(
    ctx: &mut CompilerContext<'_>,
    csym: SymId,
    name: NameId,
    argtypes: &[TypeId],
) -> Option<SymId> {
    ctx.complete(csym);
    let scope = match &ctx.syms[csym].detail {
        SymKind::Class(c) => c.members_field?,
        _ => return None,
    };
    for s in ctx.scopes.get_symbols_by_name(scope, name) {
        if ctx.syms[s].kind == Kind::Mth {
            let ptypes = types::param_types(ctx, ctx.syms[s].ty);
            if types::is_same_types(ctx, &ptypes, argtypes) {
                return Some(s);
            }
        }
    }
    None
}

// =========================================================================
// Synthetic tree helpers
// =========================================================================

fn make_qual_ident(ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId, ty: TypeId) -> TreeId {
    ctx.make.at(pos);
    let name = ctx.syms[sym].name;
    if let Some(owner) = ctx.syms[sym].owner
        && owner != ctx.symtab.root_package
        && owner != ctx.symtab.unnamed_package
        && ctx.syms[owner].name != ctx.names.empty
        && matches!(ctx.syms[owner].kind, Kind::Pck | Kind::Typ)
    {
        let owner_ty = ctx.syms[owner].ty;
        let qual = make_qual_ident(ctx, pos, owner, owner_ty);
        ctx.make.at(pos);
        return ctx.make.make_typed(
            &mut ctx.trees,
            ty,
            TreeKind::Select {
                selected: qual,
                name,
                sym: Some(sym),
            },
        );
    }
    ctx.make.ident_sym(&mut ctx.trees, name, sym, ty)
}

fn make_synthetic_type_tree(ctx: &mut CompilerContext<'_>, pos: Pos, ty: TypeId) -> TreeId {
    ctx.make.at(pos);
    let tag = ctx.types[ty].tag;
    if tag.is_primitive() || tag == TypeTag::Void {
        return ctx
            .make
            .make_typed(&mut ctx.trees, ty, TreeKind::TypeIdent { typetag: tag });
    }
    if let TypeKind::Array { elemtype } = ctx.types[ty].kind {
        let elem_tree = make_synthetic_type_tree(ctx, pos, elemtype);
        return ctx.make.make_typed(
            &mut ctx.trees,
            ty,
            TreeKind::TypeArray {
                elemtype: elem_tree,
            },
        );
    }
    if let Some(tsym) = ctx.types[ty].tsym {
        return make_qual_ident(ctx, pos, tsym, ty);
    }
    let err = ctx.names.error;
    ctx.make.make_typed(
        &mut ctx.trees,
        ty,
        TreeKind::Ident {
            name: err,
            sym: None,
        },
    )
}

fn make_synthetic_param(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    pflags: u64,
    name: NameId,
    ty: TypeId,
) -> TreeId {
    let type_tree = make_synthetic_type_tree(ctx, pos, ty);
    ctx.make.at(pos);
    let mods = ctx.make.modifiers(&mut ctx.trees, pflags, Vec::new());
    let id = ctx.make.make(
        &mut ctx.trees,
        TreeKind::VarDecl {
            mods,
            name,
            nameexpr: None,
            vartype: Some(type_tree),
            init: None,
            sym: None,
        },
    );
    ctx.trees[id].ty = Some(ty);
    id
}
