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
//! Rust port of OpenJDK javac 25.0.3 `comp/Enter.java`.

use std::cell::RefCell;

use crate::code::{
    ClassSymData, Completer, Kind, ScopeId, SymData, SymId, SymKind, TypeData, TypeId, TypeKind,
    TypeMetadata, TypeTag, flags, types,
};
use crate::comp::env::{AttrContext, EnvData, EnvId};
use crate::comp::{annotate, check, type_enter};
use crate::context::CompilerContext;
use crate::tree::{TreeId, TreeKind, tree_info};
use crate::util::{NOPOS, NameId};

thread_local! {
    /// Classes entered during the current batch `enter::complete` whose `Completer::TypeEnter`
    /// is installed only after all class symbols across all roots are discovered.
    static PENDING_COMPLETER: RefCell<Option<Vec<SymId>>> = const { RefCell::new(None) };
}

/// Main entry point: enter all classes across `roots`, install `Completer::TypeEnter`,
/// drain `ctx.uncompleted`, verify imports, and flush annotations (`Enter.complete`).
pub(crate) fn complete(ctx: &mut CompilerContext<'_>, roots: &[TreeId]) {
    annotate::reset();
    type_enter::reset_hierarchy_state();
    annotate::block_annotations();

    ensure_predef_class_def(ctx);

    let prev_pending = PENDING_COMPLETER.with(|p| p.borrow_mut().replace(Vec::new()));

    // Phase 1: enter all top-level and nested classes across all compilation units.
    for &root in roots {
        let _ = class_enter(ctx, root, None);
    }

    // Install Completer::TypeEnter on all newly discovered source classes.
    let pending = PENDING_COMPLETER.with(|p| std::mem::replace(&mut *p.borrow_mut(), prev_pending));
    if let Some(classes) = pending {
        for csym in classes {
            ctx.syms[csym].completer = Completer::TypeEnter;
        }
    }

    // Phase 1b: check clashes between entered source top-level classes and packages of the same name.
    check_class_package_clashes(ctx, roots);

    // Phase 2: complete all uncompleted source classes via TypeEnter.
    if ctx.type_enter_enabled {
        while let Some(csym) = ctx.uncompleted.pop_front() {
            ctx.complete(csym);
        }
        type_enter::ensure_imports_checked(ctx, roots);
        type_enter::refresh_class_imports(ctx, roots);
    }

    // Flush deferred declaration annotations & default values before validating module directives
    // so `@SuppressWarnings("module")` on `module-info.java` is attached to the `ModuleSymbol`.
    annotate::unblock_annotations(ctx);

    if ctx.type_enter_enabled {
        crate::comp::modules::check_source_modules(ctx);
    }
}

fn check_class_package_clashes(ctx: &mut CompilerContext<'_>, roots: &[TreeId]) {
    for &unit in roots {
        let (src_idx, defs, modle) = match &ctx.trees[unit].kind {
            TreeKind::CompilationUnit {
                source_index,
                defs,
                modle,
                ..
            } => (
                *source_index,
                defs.clone(),
                modle.unwrap_or(ctx.current_module),
            ),
            _ => continue,
        };
        let prev = ctx.log.use_source(Some(src_idx));
        for def in defs {
            if let TreeKind::ClassDecl {
                sym: Some(csym), ..
            } = ctx.trees[def].kind
                && let SymKind::Class(ref cd) = ctx.syms[csym].detail
            {
                let full = cd.fullname;
                // JLS §7.1 / `Enter`: top-level classes in the unnamed package do not clash
                // with a same-named package (e.g. `p.java` + `p/package-info.java`).
                if full != ctx.names.empty
                    && ctx.names.as_str(full).contains('.')
                    && let Some(&psym) = ctx.symtab.packages.get(&(modle, full))
                    && (ctx.syms[psym].flags & flags::EXISTS) != 0
                {
                    let cname = ctx.names.as_str(full).to_owned();
                    ctx.log.error(
                        ctx.trees[def].pos,
                        "compiler.err.clash.with.pkg.of.same.name",
                        vec![cname.clone()],
                        format!("class {cname} clashes with package of same name"),
                    );
                }
            }
        }
        ctx.log.use_source(prev);
    }
}

/// Ensure `ctx.predef_class_def` is allocated (`Enter.predefClassDef`).
pub(crate) fn ensure_predef_class_def(ctx: &mut CompilerContext<'_>) -> TreeId {
    if let Some(id) = ctx.predef_class_def {
        return id;
    }
    let predef_sym = ctx.symtab.predef_class;
    let predef_name = ctx.syms[predef_sym].name;
    ctx.make.at(NOPOS);
    let mods = ctx
        .make
        .modifiers(&mut ctx.trees, flags::PUBLIC, Vec::new());
    let id = ctx.make.make(
        &mut ctx.trees,
        TreeKind::ClassDecl {
            mods,
            name: predef_name,
            typarams: Vec::new(),
            extending: None,
            implementing: Vec::new(),
            permitting: Vec::new(),
            defs: Vec::new(),
            sym: Some(predef_sym),
        },
    );
    ctx.predef_class_def = Some(id);
    id
}

/// Enter all classes in `tree` under `env`, returning the entered tree's type (`Enter.classEnter`).
pub(crate) fn class_enter(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: Option<EnvId>,
) -> Option<TypeId> {
    annotate::block_annotations();
    let res = match ctx.trees[tree].kind {
        TreeKind::CompilationUnit { .. } => {
            visit_top_level(ctx, tree);
            None
        }
        TreeKind::ClassDecl { .. } => {
            let e = env?;
            visit_class_def(ctx, tree, e)
        }
        TreeKind::TypeParameter { .. } => {
            let e = env?;
            visit_type_parameter(ctx, tree, e)
        }
        TreeKind::ModuleDecl { .. } => {
            let e = env?;
            visit_module_def(ctx, tree, e);
            None
        }
        _ => None,
    };
    annotate::unblock_annotations(ctx);
    res
}

/// Enter a list of trees, collecting all non-`None` types (`Enter.classEnter(List)`).
pub(crate) fn class_enter_list(
    ctx: &mut CompilerContext<'_>,
    trees: &[TreeId],
    env: Option<EnvId>,
) -> Vec<TypeId> {
    let mut out = Vec::new();
    for &t in trees {
        if let Some(ty) = class_enter(ctx, t, env) {
            out.push(ty);
        }
    }
    out
}

/// Create a fresh environment for a class body (`Enter.classEnv`).
///
/// Its `info.scope` holds local symbols of the class (type parameters, `this`, `super`),
/// distinct from `ClassSymData.members_field`.
pub(crate) fn class_env(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> EnvId {
    let owner = match ctx.trees[tree].kind {
        TreeKind::ClassDecl { sym: Some(s), .. } => s,
        _ => ctx.symtab.no_symbol,
    };
    let class_scope = ctx.scopes.create_writeable(owner, None);
    let mut info = ctx.envs[env].info.clone();
    info.scope = class_scope;
    info.is_ctor_prologue = false;
    let local_env = ctx.envs.dup(env, tree, info);
    ctx.envs[local_env].encl_class = tree;
    ctx.envs[local_env].outer = Some(env);
    local_env
}

/// Return the scope in which a member definition in `env` should be entered (`Enter.enterScope`).
///
/// For class environments, members go into `ClassSymData.members_field`; otherwise `env.info.scope`.
pub(crate) fn enter_scope(ctx: &CompilerContext<'_>, env: EnvId) -> ScopeId {
    let tree = ctx.envs[env].tree;
    if let TreeKind::ClassDecl {
        sym: Some(csym), ..
    } = ctx.trees[tree].kind
        && let SymKind::Class(c) = &ctx.syms[csym].detail
        && let Some(members) = c.members_field
    {
        return members;
    }
    ctx.envs[env].info.scope
}

/// Create a fresh environment for a compilation unit, initializing its `toplevel_scope`,
/// `named_import_scope`, and `star_import_scope` (`Enter.topLevelEnv`).
pub(crate) fn top_level_env(ctx: &mut CompilerContext<'_>, tree: TreeId) -> EnvId {
    let predef = ensure_predef_class_def(ctx);
    let packge = match ctx.trees[tree].kind {
        TreeKind::CompilationUnit { packge, .. } => packge.unwrap_or(ctx.symtab.unnamed_package),
        _ => ctx.symtab.unnamed_package,
    };

    let toplevel_scope = ctx.scopes.create_writeable(packge, None);
    let named_import_scope = ctx.scopes.create_compound(packge);
    let star_import_scope = ctx.scopes.create_compound(packge);
    let module_import_scope = ctx.scopes.create_compound(packge);

    if let TreeKind::CompilationUnit {
        toplevel_scope: ref mut tls,
        named_import_scope: ref mut nis,
        star_import_scope: ref mut sis,
        module_import_scope: ref mut mis,
        ..
    } = ctx.trees[tree].kind
    {
        *tls = Some(toplevel_scope);
        *nis = Some(named_import_scope);
        *sis = Some(star_import_scope);
        *mis = Some(module_import_scope);
    }

    ctx.envs.alloc(EnvData {
        next: None,
        outer: None,
        tree,
        toplevel: tree,
        encl_class: predef,
        encl_method: None,
        info: AttrContext::new(toplevel_scope),
        base_clause: false,
    })
}

/// Build an environment pointing to an already-initialized compilation unit's scopes
/// (`Enter.getTopLevelEnv`).
pub(crate) fn get_top_level_env(ctx: &mut CompilerContext<'_>, tree: TreeId) -> EnvId {
    let existing = match ctx.trees[tree].kind {
        TreeKind::CompilationUnit { toplevel_scope, .. } => toplevel_scope,
        _ => None,
    };
    let Some(scope) = existing else {
        return top_level_env(ctx, tree);
    };
    let predef = ensure_predef_class_def(ctx);
    ctx.envs.alloc(EnvData {
        next: None,
        outer: None,
        tree,
        toplevel: tree,
        encl_class: predef,
        encl_method: None,
        info: AttrContext::new(scope),
        base_clause: false,
    })
}

/// Create a fresh environment for a module declaration (`Enter.moduleEnv`).
pub(crate) fn module_env(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> EnvId {
    let predef = ensure_predef_class_def(ctx);
    let owner = match ctx.trees[tree].kind {
        TreeKind::ModuleDecl { sym: Some(s), .. } => s,
        _ => ctx.current_module,
    };
    let mscope = ctx.scopes.create_writeable(owner, None);
    let mut info = ctx.envs[env].info.clone();
    info.scope = mscope;
    let local_env = ctx.envs.dup(env, tree, info);
    ctx.envs[local_env].encl_class = predef;
    ctx.envs[local_env].outer = Some(env);
    local_env
}

// =========================================================================
// Visitor implementations
// =========================================================================

fn visit_top_level(ctx: &mut CompilerContext<'_>, unit_tree: TreeId) {
    let (src_idx, defs, modle) = match &ctx.trees[unit_tree].kind {
        TreeKind::CompilationUnit {
            source_index,
            defs,
            modle,
            ..
        } => (
            *source_index,
            defs.clone(),
            modle.unwrap_or(ctx.current_module),
        ),
        _ => return,
    };

    let prev_src = ctx.log.use_source(Some(src_idx));

    let is_pkg_info = source_file_stem(ctx, src_idx).is_some_and(|s| s == "package-info");
    let pkg_decl = defs
        .iter()
        .copied()
        .find(|&d| matches!(ctx.trees[d].kind, TreeKind::PackageDecl { .. }));
    let is_module_info = defs
        .iter()
        .any(|&d| matches!(ctx.trees[d].kind, TreeKind::ModuleDecl { .. }));

    if is_module_info {
        if let Some(pd) = pkg_decl {
            ctx.log.error(
                ctx.trees[pd].pos,
                "compiler.err.no.pkg.in.module-info.java",
                Vec::new(),
                "package declaration not allowed in module-info.java".to_owned(),
            );
        }
        let root_pkg = ctx.symtab.root_package;
        if let TreeKind::CompilationUnit { ref mut packge, .. } = ctx.trees[unit_tree].kind {
            *packge = Some(root_pkg);
        }
        let top_env = top_level_env(ctx, unit_tree);
        let _ = class_enter_list(ctx, &defs, Some(top_env));
    } else {
        let mut add_pkg_env = false;
        let mut pkg_annotations: Vec<TreeId> = Vec::new();
        let pkg_sym = if let Some(pd) = pkg_decl {
            let (pid, annotations) = match &ctx.trees[pd].kind {
                TreeKind::PackageDecl {
                    pid, annotations, ..
                } => (*pid, annotations.clone()),
                _ => unreachable!(),
            };
            let pkg_fullname = tree_info::full_name(&ctx.trees, pid, &mut ctx.names);
            // JLS §7.1: a package cannot have the same name as an accessible type (nor have a
            // prefix that names an accessible type, e.g. `package java.lang.String.sub;`).
            {
                let full_str = ctx.names.as_str(pkg_fullname).to_owned();
                let mut prefix = full_str.as_str();
                loop {
                    let slash = crate::util::convert::internalize(prefix);
                    let clash = !slash.is_empty()
                        && prefix.contains('.')
                        && (ctx.compiled.contains_key(&ctx.names.from_str(prefix))
                            || crate::jvm::class_reader::load_class_by_flatname(ctx, prefix)
                                .is_some());
                    if clash {
                        ctx.log.error(
                            ctx.trees[pd].pos,
                            "compiler.err.pkg.clashes.with.class.of.same.name",
                            vec![prefix.to_owned()],
                            format!("package {prefix} clashes with class of same name"),
                        );
                        break;
                    }
                    match prefix.rfind('.') {
                        Some(dot) => prefix = &prefix[..dot],
                        None => break,
                    }
                }
            }
            let psym = ctx.symtab.enter_package(
                modle,
                pkg_fullname,
                &mut ctx.names,
                &mut ctx.types,
                &mut ctx.syms,
                &mut ctx.scopes,
            );
            if let TreeKind::PackageDecl { ref mut packge, .. } = ctx.trees[pd].kind {
                *packge = Some(psym);
            }
            set_package_symbols(ctx, pid, psym);

            if !annotations.is_empty() {
                if is_pkg_info {
                    add_pkg_env = true;
                    pkg_annotations = annotations;
                } else {
                    let apos = ctx.trees[annotations[0]].pos;
                    ctx.log.error(
                        apos,
                        "compiler.err.pkg.annotations.sb.in.package-info.java",
                        Vec::new(),
                        "package annotations should be in file package-info.java".to_owned(),
                    );
                }
            }
            psym
        } else {
            ctx.symtab.unnamed_package
        };

        if let TreeKind::CompilationUnit { ref mut packge, .. } = ctx.trees[unit_tree].kind {
            *packge = Some(pkg_sym);
        }

        // Complete package to discover binary sibling classes.
        ctx.complete(pkg_sym);

        let top_env = top_level_env(ctx, unit_tree);
        let mut package_env: Option<EnvId> = None;

        if is_pkg_info {
            let pi_pos = pkg_decl.map_or(ctx.trees[unit_tree].pos, |pd| ctx.trees[pd].pos);
            let already_has_pkg_info = match &ctx.syms[pkg_sym].detail {
                SymKind::Package(p) => p.package_info.is_some(),
                _ => false,
            };
            if already_has_pkg_info && !pkg_annotations.is_empty() {
                let pname = match &ctx.syms[pkg_sym].detail {
                    SymKind::Package(p) => ctx.names.as_str(p.fullname).to_owned(),
                    _ => String::new(),
                };
                ctx.log.error(
                    pi_pos,
                    "compiler.err.already.annotated",
                    vec![pname.clone()],
                    format!("package {pname} has already been annotated"),
                );
            }
            mark_package_exists(ctx, pkg_sym);

            // Create synthetic `package-info` ClassSymbol (`Enter.visitTopLevel`).
            let pi_name = ctx.names.package_info;
            let pkg_full = match &ctx.syms[pkg_sym].detail {
                SymKind::Package(p) => p.fullname,
                _ => ctx.names.empty,
            };
            let pi_flat = if pkg_full == ctx.names.empty {
                pi_name
            } else {
                ctx.names.append_sep(pkg_full, '.', pi_name)
            };
            let sourcefile = source_file_name(ctx, src_idx);
            let pi_flags = flags::ABSTRACT
                | flags::INTERFACE
                | flags::SYNTHETIC
                | flags::FROM_SOURCE
                | flags::SOURCE_SEEN;
            let pi_sym = ctx.syms.alloc(SymData {
                kind: Kind::Typ,
                flags: pi_flags,
                name: pi_name,
                owner: Some(pkg_sym),
                ty: ctx.symtab.no_type,
                erasure_field: None,
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Class(ClassSymData {
                    members_field: None,
                    fullname: pi_flat,
                    flatname: pi_flat,
                    sourcefile,
                    is_binary: false,
                    trans_local: None,
                    record_components: Vec::new(),
                    permitted: Vec::new(),
                    nest_host: None,
                    nest_members: Vec::new(),
                    enclosing_method: None,
                    annotation_type_metadata: None,
                }),
            });
            let pi_ty = ctx
                .types
                .alloc_class(ctx.symtab.no_type, Vec::new(), pi_sym);
            if let TypeKind::Class(ref mut ct) = ctx.types[pi_ty].kind {
                ct.supertype_field = Some(ctx.symtab.object_type);
                ct.interfaces_field = Some(Vec::new());
            }
            ctx.syms[pi_sym].ty = pi_ty;
            let pi_scope = ctx.scopes.create_writeable(pi_sym, None);
            if let SymKind::Class(c) = &mut ctx.syms[pi_sym].detail {
                c.members_field = Some(pi_scope);
            }
            if let SymKind::Package(p) = &mut ctx.syms[pkg_sym].detail {
                p.package_info = Some(pi_sym);
            }
            ctx.symtab.classes.insert((modle, pi_flat), pi_sym);

            // Build synthetic `ClassDecl` for `package-info` so `JavaCompiler` BY_TODO
            // emits `package-info.class` when the package declaration is annotated.
            // Keep `pi_mods` annotation list empty: annotations are attributed on `pkg_sym`
            // and mirrored onto `pi_sym` by `annotate.rs` without setting `DEPRECATED` flag.
            ctx.make.at(pi_pos);
            let pi_mods = ctx.make.modifiers(
                &mut ctx.trees,
                flags::ABSTRACT | flags::INTERFACE | flags::SYNTHETIC,
                Vec::new(),
            );
            let pi_decl = ctx.make.make(
                &mut ctx.trees,
                TreeKind::ClassDecl {
                    mods: pi_mods,
                    name: pi_name,
                    typarams: Vec::new(),
                    extending: None,
                    implementing: Vec::new(),
                    permitting: Vec::new(),
                    defs: Vec::new(),
                    sym: Some(pi_sym),
                },
            );
            ctx.trees[pi_decl].ty = Some(pi_ty);

            let penv_info = ctx.envs[top_env].info.clone();
            let penv = ctx.envs.dup(top_env, pi_decl, penv_info);
            ctx.envs[penv].encl_class = pi_decl;
            ctx.type_envs.insert(pkg_sym, penv);
            ctx.type_envs.insert(pi_sym, penv);
            ctx.class_defs.insert(pi_sym, pi_decl);
            package_env = Some(penv);

            if !pkg_annotations.is_empty() {
                annotate::annotate_later(ctx, &pkg_annotations, penv, pkg_sym);
            }
        }

        let _ = class_enter_list(ctx, &defs, Some(top_env));

        if add_pkg_env && let Some(penv) = package_env {
            ctx.todo.append(penv);
        }
    }

    ctx.log.use_source(prev_src);
}

fn set_package_symbols(ctx: &mut CompilerContext<'_>, tree: TreeId, pkg_sym: SymId) {
    let pkg_ty = ctx.syms[pkg_sym].ty;
    match ctx.trees[tree].kind {
        TreeKind::Ident { ref mut sym, .. } => {
            *sym = Some(pkg_sym);
            ctx.trees[tree].ty = Some(pkg_ty);
        }
        TreeKind::Select {
            selected,
            ref mut sym,
            ..
        } => {
            *sym = Some(pkg_sym);
            ctx.trees[tree].ty = Some(pkg_ty);
            if let Some(parent_pkg) = ctx.syms[pkg_sym].owner {
                set_package_symbols(ctx, selected, parent_pkg);
            }
        }
        _ => {}
    }
}

fn mark_package_exists(ctx: &mut CompilerContext<'_>, mut pkg_sym: SymId) {
    for _ in 0..64 {
        if ctx.syms[pkg_sym].kind != Kind::Pck {
            break;
        }
        ctx.syms[pkg_sym].flags |= flags::EXISTS;
        let Some(owner) = ctx.syms[pkg_sym].owner else {
            break;
        };
        pkg_sym = owner;
    }
}

fn visit_class_def(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> Option<TypeId> {
    let pos = ctx.trees[tree].pos;
    let (mods_tree, name, typarams, defs) = match &ctx.trees[tree].kind {
        TreeKind::ClassDecl {
            mods,
            name,
            typarams,
            defs,
            ..
        } => (*mods, *name, typarams.clone(), defs.clone()),
        _ => return None,
    };

    let owner = ctx.scopes[ctx.envs[env].info.scope].owner;
    let owner_kind = ctx.syms[owner].kind;
    let encl_scope = enter_scope(ctx, env);

    let toplevel = ctx.envs[env].toplevel;
    let (src_idx, modle) = match ctx.trees[toplevel].kind {
        TreeKind::CompilationUnit {
            source_index,
            modle,
            ..
        } => (source_index, modle.unwrap_or(ctx.current_module)),
        _ => (0, ctx.current_module),
    };

    let mut mods_flags = tree_info::flags(&ctx.trees, mods_tree);

    let csym = if owner_kind == Kind::Pck {
        // Top-level class.
        mark_package_exists(ctx, owner);
        let pkg_full = match &ctx.syms[owner].detail {
            SymKind::Package(p) => p.fullname,
            _ => ctx.names.empty,
        };
        let fullname = if pkg_full == ctx.names.empty {
            name
        } else {
            ctx.names.append_sep(pkg_full, '.', name)
        };
        let c = enter_or_create_source_class(ctx, modle, name, fullname, fullname, owner);
        if let SymKind::Package(p) = &ctx.syms[owner].detail
            && let Some(pscope) = p.members_field
        {
            ctx.scopes.enter_if_absent(pscope, name, c);
        }

        // Public top-level class name must match source filename.
        if (mods_flags & flags::PUBLIC) != 0 && !class_name_matches_file(ctx, name, src_idx) {
            let kind_str = if (mods_flags & flags::ENUM) != 0 {
                "enum"
            } else if (mods_flags & flags::INTERFACE) != 0 {
                "interface"
            } else {
                "class"
            };
            let cname = ctx.names.as_str(name).to_owned();
            ctx.log.error(
                pos,
                "compiler.err.class.public.should.be.in.file",
                vec![kind_str.to_owned(), cname.clone()],
                format!(
                    "{kind_str} {cname} is public, should be declared in a file named {cname}.java"
                ),
            );
        }

        // Compact source file (implicit class): remove from symtab.classes so other files can't see it.
        if (mods_flags & flags::IMPLICIT_CLASS) != 0 {
            ctx.symtab.classes.remove(&(modle, fullname));
        }

        c
    } else {
        if name != ctx.names.empty && !check::check_unique_class_name(ctx, pos, name, encl_scope) {
            return None;
        }
        if owner_kind == Kind::Typ && name != ctx.names.empty {
            // Member class (`Outer$Inner`).
            let (owner_full, owner_flat) = match &ctx.syms[owner].detail {
                SymKind::Class(c) => (c.fullname, c.flatname),
                _ => (ctx.syms[owner].name, ctx.syms[owner].name),
            };
            let fullname = ctx.names.append_sep(owner_full, '.', name);
            let flatname = ctx.names.append_sep(owner_flat, '$', name);
            let c = enter_or_create_source_class(ctx, modle, name, fullname, flatname, owner);

            if (ctx.syms[owner].flags & flags::INTERFACE) != 0 {
                mods_flags |= flags::PUBLIC | flags::STATIC;
                if let TreeKind::Modifiers {
                    flags: ref mut mf, ..
                } = ctx.trees[mods_tree].kind
                {
                    *mf = mods_flags;
                }
            }
            c
        } else {
            // Local or anonymous class (`Outer$1Local`, `Outer$1`).
            let c = alloc_fresh_class(ctx, name, owner);
            let flatname = check::local_class_name(ctx, c);
            if let SymKind::Class(cd) = &mut ctx.syms[c].detail {
                cd.flatname = flatname;
            }
            if name != ctx.names.empty {
                let cur_scope = ctx.envs[env].info.scope;
                check::check_transparent_class(ctx, pos, c, cur_scope);
            }
            c
        }
    };

    if let TreeKind::ClassDecl { ref mut sym, .. } = ctx.trees[tree].kind {
        *sym = Some(csym);
    }

    // Check duplicate class in `ctx.compiled`.
    let flatname = types::flat_name(ctx, csym);
    if ctx.compiled.contains_key(&flatname) {
        let fullname_str = match &ctx.syms[csym].detail {
            SymKind::Class(cd) => ctx.names.as_str(cd.fullname).to_owned(),
            _ => ctx.names.as_str(name).to_owned(),
        };
        ctx.log.error(
            pos,
            "compiler.err.duplicate.class",
            vec![fullname_str.clone()],
            format!("duplicate class: {fullname_str}"),
        );
        let err_ty = ctx
            .types
            .alloc_error(ctx.symtab.err_symbol, Some(ctx.symtab.no_type));
        let err_sym = ctx.symtab.err_symbol;
        if let TreeKind::ClassDecl { ref mut sym, .. } = ctx.trees[tree].kind {
            *sym = Some(err_sym);
        }
        ctx.trees[tree].ty = Some(err_ty);
        return Some(err_ty);
    }
    ctx.compiled.insert(flatname, csym);

    if name != ctx.names.empty {
        ctx.scopes.enter(encl_scope, name, csym);
    }

    // Create class environment and record in `type_envs` and `class_defs`.
    let local_env = class_env(ctx, tree, env);
    ctx.type_envs.insert(csym, local_env);
    ctx.class_defs.insert(csym, tree);

    // Fill out class symbol fields.
    ctx.syms[csym].completer = Completer::None;
    let checked_flags = check::check_flags(ctx, pos, mods_flags, csym, tree);
    ctx.syms[csym].flags = checked_flags | flags::FROM_SOURCE | flags::SOURCE_SEEN;
    ctx.syms[csym].metadata = Default::default();

    let members_scope = ctx.scopes.create_writeable(csym, None);
    let sourcefile = source_file_name(ctx, src_idx);
    if let SymKind::Class(cd) = &mut ctx.syms[csym].detail {
        cd.members_field = Some(members_scope);
        cd.sourcefile = sourcefile;
        cd.is_binary = false;
    }

    // Compute enclosing type (`outer_field`) for non-static inner / local / anonymous classes.
    let cty = ctx.syms[csym].ty;
    if owner_kind != Kind::Pck && (checked_flags & flags::STATIC) == 0 {
        let mut owner1 = owner;
        for _ in 0..64 {
            let k = ctx.syms[owner1].kind;
            let f = ctx.syms[owner1].flags;
            if matches!(k, Kind::Var | Kind::Mth)
                && (f & flags::STATIC) == 0
                && let Some(next_o) = ctx.syms[owner1].owner
            {
                owner1 = next_o;
                continue;
            }
            break;
        }
        if ctx.syms[owner1].kind == Kind::Typ {
            let outer_ty = ctx.syms[owner1].ty;
            if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
                ct.outer_field = outer_ty;
            }
        }
    }

    // Enter type parameters into `local_env`.
    let tvars = class_enter_list(ctx, &typarams, Some(local_env));
    if let TypeKind::Class(ct) = &mut ctx.types[cty].kind {
        ct.typarams_field = tvars;
        ct.allparams_field = None;
    }

    // Schedule `Completer::TypeEnter`.
    let deferred = PENDING_COMPLETER.with(|p| {
        if let Some(vec) = p.borrow_mut().as_mut() {
            vec.push(csym);
            true
        } else {
            false
        }
    });
    if !deferred {
        ctx.syms[csym].completer = Completer::TypeEnter;
    }

    // Add non-local classes to `ctx.uncompleted` so they are completed in phase 2.
    if !check::is_directly_or_indirectly_local(ctx, csym) {
        ctx.uncompleted.push_back(csym);
    }

    // Recursively enter nested member classes.
    let _ = class_enter_list(ctx, &defs, Some(local_env));

    ctx.trees[tree].ty = Some(cty);
    Some(cty)
}

fn visit_type_parameter(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) -> Option<TypeId> {
    let pos = ctx.trees[tree].pos;
    let name = match ctx.trees[tree].kind {
        TreeKind::TypeParameter { name, .. } => name,
        _ => return None,
    };

    let scope = ctx.envs[env].info.scope;
    let owner = ctx.scopes[scope].owner;

    let tv_ty = if let Some(existing) = ctx.trees[tree].ty {
        existing
    } else {
        let tv_sym = ctx.syms.alloc(SymData {
            kind: Kind::Typ,
            flags: 0,
            name,
            owner: Some(owner),
            ty: ctx.symtab.no_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::TypeVariable,
        });
        let ty = ctx.types.alloc(TypeData {
            tag: TypeTag::TypeVar,
            tsym: Some(tv_sym),
            metadata: TypeMetadata::default(),
            kind: TypeKind::TypeVar {
                bound: None,
                lower: ctx.symtab.bot_type,
            },
        });
        ctx.syms[tv_sym].ty = ty;
        ty
    };

    ctx.trees[tree].ty = Some(tv_ty);
    if let Some(tv_sym) = ctx.types[tv_ty].tsym
        && check::check_unique(ctx, pos, tv_sym, scope)
    {
        ctx.scopes.enter(scope, name, tv_sym);
    }
    Some(tv_ty)
}

fn visit_module_def(ctx: &mut CompilerContext<'_>, tree: TreeId, env: EnvId) {
    let menv = module_env(ctx, tree, env);
    let TreeKind::ModuleDecl {
        mods,
        sym: Some(msym),
        ..
    } = ctx.trees[tree].kind
    else {
        return;
    };
    ctx.type_envs.insert(msym, menv);

    let annotations = match &ctx.trees[mods].kind {
        TreeKind::Modifiers { annotations, .. } => annotations.clone(),
        _ => Vec::new(),
    };
    if !annotations.is_empty() {
        annotate::annotate_later(ctx, &annotations, menv, msym);
    }

    let mi_sym = match &ctx.syms[msym].detail {
        SymKind::Module(m) => m.module_info,
        _ => None,
    };
    if let Some(mi_sym) = mi_sym {
        let mi_name = ctx.names.module_info;
        let mi_ty = ctx.syms[mi_sym].ty;
        ctx.make.at(ctx.trees[tree].pos);
        let mi_mods = ctx
            .make
            .modifiers(&mut ctx.trees, flags::MODULE, Vec::new());
        let mi_decl = ctx.make.make(
            &mut ctx.trees,
            TreeKind::ClassDecl {
                mods: mi_mods,
                name: mi_name,
                typarams: Vec::new(),
                extending: None,
                implementing: Vec::new(),
                permitting: Vec::new(),
                defs: Vec::new(),
                sym: Some(mi_sym),
            },
        );
        ctx.trees[mi_decl].ty = Some(mi_ty);
        let mi_env = ctx.envs.dup(menv, mi_decl, ctx.envs[menv].info.clone());
        ctx.envs[mi_env].encl_class = mi_decl;
        ctx.type_envs.insert(mi_sym, mi_env);
        ctx.class_defs.insert(mi_sym, mi_decl);
        ctx.todo.append(mi_env);
    } else {
        ctx.todo.append(menv);
    }
}

// =========================================================================
// Helpers
// =========================================================================

fn enter_or_create_source_class(
    ctx: &mut CompilerContext<'_>,
    modle: SymId,
    name: NameId,
    fullname: NameId,
    flatname: NameId,
    owner: SymId,
) -> SymId {
    if let Some(&existing) = ctx.symtab.classes.get(&(modle, flatname)) {
        // Reuse existing placeholder (e.g., from Symtab or binary discovery) and reparent if needed.
        ctx.syms[existing].name = name;
        ctx.syms[existing].owner = Some(owner);
        if let SymKind::Class(cd) = &mut ctx.syms[existing].detail {
            cd.fullname = fullname;
            cd.flatname = flatname;
            cd.is_binary = false;
        }
        return existing;
    }

    let csym = alloc_fresh_class(ctx, name, owner);
    if let SymKind::Class(cd) = &mut ctx.syms[csym].detail {
        cd.fullname = fullname;
        cd.flatname = flatname;
    }
    ctx.symtab.classes.insert((modle, flatname), csym);
    csym
}

fn alloc_fresh_class(ctx: &mut CompilerContext<'_>, name: NameId, owner: SymId) -> SymId {
    let csym = ctx.syms.alloc(SymData {
        kind: Kind::Typ,
        flags: 0,
        name,
        owner: Some(owner),
        ty: ctx.symtab.no_type,
        erasure_field: None,
        completer: Completer::None,
        metadata: Default::default(),
        detail: SymKind::Class(ClassSymData {
            members_field: None,
            fullname: name,
            flatname: name,
            sourcefile: None,
            is_binary: false,
            trans_local: None,
            record_components: Vec::new(),
            permitted: Vec::new(),
            nest_host: None,
            nest_members: Vec::new(),
            enclosing_method: None,
            annotation_type_metadata: None,
        }),
    });
    let cty = ctx.types.alloc_class(ctx.symtab.no_type, Vec::new(), csym);
    ctx.syms[csym].ty = cty;
    csym
}

fn source_file_name(ctx: &CompilerContext<'_>, src_idx: usize) -> Option<String> {
    ctx.log
        .sources
        .get(src_idx)
        .and_then(|s| s.path.file_name())
        .and_then(|n| n.to_str())
        .map(str::to_owned)
}

fn source_file_stem<'a>(ctx: &'a CompilerContext<'_>, src_idx: usize) -> Option<&'a str> {
    let fname = ctx.log.sources.get(src_idx)?.path.file_name()?.to_str()?;
    fname.strip_suffix(".java")
}

fn class_name_matches_file(ctx: &CompilerContext<'_>, name: NameId, src_idx: usize) -> bool {
    let Some(stem) = source_file_stem(ctx, src_idx) else {
        // Unnamed / in-memory source: don't reject.
        return true;
    };
    if stem.is_empty() {
        return true;
    }
    stem == ctx.names.as_str(name)
}
