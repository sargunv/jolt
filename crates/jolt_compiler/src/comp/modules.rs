/*
 * Copyright (c) 2009, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
//! Rust port of OpenJDK javac 25.0.3 `comp/Modules.java`.

use std::cell::RefCell;
use std::collections::{HashMap as StdHashMap, VecDeque};

use hashbrown::{HashMap, HashSet};

use crate::code::{
    ClassSymData, Completer, ExportsDirective, Kind, ModuleSymData, OpensDirective,
    ProvidesDirective, RequiresDirective, SymData, SymId, SymKind, TypeData, TypeId, TypeKind,
    TypeMetadata, TypeTag, flags, types,
};
use crate::comp::{attr, check};
use crate::context::CompilerContext;
use crate::tree::{TreeId, TreeKind, tree_info};
use crate::util::{NameId, convert};

/// JVMS §4.7.25 `requires_flags` constants.
pub(crate) const REQUIRES_TRANSITIVE: u16 = 0x0020;
pub(crate) const REQUIRES_STATIC_PHASE: u16 = 0x0040;
pub(crate) const REQUIRES_MANDATED: u16 = 0x8000;

thread_local! {
    /// Maps source `ModuleSymbol` -> its `TreeKind::ModuleDecl` `TreeId` for lazy completion.
    static MODULE_DECLS: RefCell<HashMap<SymId, (TreeId, usize)>> = RefCell::new(HashMap::new());
    /// Tracks binary `ModuleSymbol`s that have been populated from `ctx.classpath`.
    static POPULATED_BINARY: RefCell<HashSet<SymId>> = RefCell::new(HashSet::new());
    /// Tracks whether `init_modules` has already completed for this compilation.
    static MODULES_INITIALIZED: RefCell<bool> = const { RefCell::new(false) };
}

/// Reset per-thread module state at the start of a new compilation.
fn reset_state() {
    MODULE_DECLS.with(|m| m.borrow_mut().clear());
    POPULATED_BINARY.with(|s| s.borrow_mut().clear());
    MODULES_INITIALIZED.with(|f| *f.borrow_mut() = false);
}

/// Return whether module initialization has completed.
#[expect(dead_code, reason = "helper for Enter/TypeEnter module graph checks")]
pub(crate) fn modules_initialized() -> bool {
    MODULES_INITIALIZED.with(|f| *f.borrow())
}

/// Initialize modules across all parsed compilation units (`Modules.initModules`).
///
/// - Detects `module-info.java` (`TreeKind::ModuleDecl`), creates the named `ModuleSymbol`
///   and its synthetic `module-info` `ClassSymbol`.
/// - Populates `ctx.current_module`.
/// - Resolves direct & transitive `requires`, automatic modules, and exported packages.
/// - Switches `ctx.classpath` to a named view when compiling a named module.
/// - Assigns `CompilationUnit.modle` on every root.
pub(crate) fn init_modules(ctx: &mut CompilerContext<'_>, roots: &[TreeId]) {
    reset_state();

    // 1. Scan roots for `TreeKind::ModuleDecl`
    let mut found_module: Option<(SymId, TreeId, usize)> = None;

    for &root in roots {
        let (src_idx, defs) = match &ctx.trees[root].kind {
            TreeKind::CompilationUnit {
                source_index, defs, ..
            } => (*source_index, defs.clone()),
            _ => continue,
        };

        for def in defs {
            let (is_open, qualid, pos) = match ctx.trees[def].kind {
                TreeKind::ModuleDecl {
                    is_open, qualid, ..
                } => (is_open, qualid, ctx.trees[def].pos),
                _ => continue,
            };

            let mod_name = tree_info::full_name(&ctx.trees, qualid, &mut ctx.names);

            if found_module.is_some() {
                let prev = ctx.log.use_source(Some(src_idx));
                let mname = ctx.names.as_str(mod_name).to_owned();
                ctx.log.error(
                    pos,
                    "compiler.err.duplicate.module",
                    vec![mname.clone()],
                    format!("duplicate module: {mname}"),
                );
                ctx.log.use_source(prev);
                continue;
            }

            let msym = enter_source_module(ctx, mod_name, is_open, src_idx);
            if let TreeKind::ModuleDecl { ref mut sym, .. } = ctx.trees[def].kind {
                *sym = Some(msym);
            }
            MODULE_DECLS.with(|m| {
                m.borrow_mut().insert(msym, (def, src_idx));
            });
            found_module = Some((msym, def, src_idx));
        }
    }

    // 2. Assign current_module and assign CompilationUnit.modle on all roots.
    let active_module = if let Some((msym, _, _)) = found_module {
        ctx.current_module = msym;
        msym
    } else {
        ctx.current_module = ctx.symtab.unnamed_module;
        ctx.symtab.unnamed_module
    };

    for &root in roots {
        if let TreeKind::CompilationUnit { ref mut modle, .. } = ctx.trees[root].kind {
            *modle = Some(active_module);
        }
    }

    // 3. Always populate `java.base` from the classpath so `import module java.base` and
    //    readable-package checks work for both named and unnamed compilations.
    let target_name = ctx.names.as_str(ctx.syms[active_module].name).to_owned();
    let java_base = ctx.symtab.java_base;
    populate_binary_module(ctx, java_base, &target_name);

    // 4. Complete the named module (if any) and compute readability + classpath named view.
    if let Some((msym, _, _)) = found_module {
        ctx.complete(msym);
        setup_named_module_graph(ctx, msym);
    } else {
        setup_unnamed_module_graph(ctx, active_module);
    }

    MODULES_INITIALIZED.with(|f| *f.borrow_mut() = true);
}

/// Complete a `ModuleSymbol` by resolving its `requires`, `exports`, `opens`,
/// `uses`, and `provides` directives onto `ModuleSymData` (`Modules.completeModule`).
pub(crate) fn complete_module(ctx: &mut CompilerContext<'_>, sym: SymId) {
    let decl_entry = MODULE_DECLS.with(|m| m.borrow().get(&sym).copied());
    let Some((mdecl, src_idx)) = decl_entry else {
        // Binary module completion: load from classpath.
        let target_name = ctx
            .names
            .as_str(ctx.syms[ctx.current_module].name)
            .to_owned();
        populate_binary_module(ctx, sym, &target_name);
        return;
    };

    let prev_src = ctx.log.use_source(Some(src_idx));

    let (is_open, directives) = match &ctx.trees[mdecl].kind {
        TreeKind::ModuleDecl {
            is_open,
            directives,
            ..
        } => (*is_open, directives.clone()),
        _ => {
            ctx.log.use_source(prev_src);
            return;
        }
    };

    let self_name = ctx.syms[sym].name;
    let self_name_str = ctx.names.as_str(self_name).to_owned();

    let mut requires: Vec<RequiresDirective> = Vec::new();
    let mut exports: Vec<ExportsDirective> = Vec::new();
    let mut opens: Vec<OpensDirective> = Vec::new();

    let mut seen_requires: HashSet<NameId> = HashSet::new();
    let mut seen_exports: HashSet<NameId> = HashSet::new();
    let mut seen_opens: HashSet<NameId> = HashSet::new();
    let mut requires_java_base = false;

    for dir in directives {
        let pos = ctx.trees[dir].pos;
        match ctx.trees[dir].kind.clone() {
            TreeKind::Requires {
                is_transitive,
                is_static_phase,
                module_name,
            } => {
                let req_name = tree_info::full_name(&ctx.trees, module_name, &mut ctx.names);
                if req_name == ctx.names.empty {
                    continue;
                }
                if !seen_requires.insert(req_name) {
                    let rstr = ctx.names.as_str(req_name).to_owned();
                    ctx.log.error(
                        pos,
                        "compiler.err.duplicate.requires",
                        vec![rstr.clone()],
                        format!("duplicate requires: {rstr}"),
                    );
                    continue;
                }
                if req_name == self_name {
                    let rstr = ctx.names.as_str(req_name).to_owned();
                    ctx.log.error(
                        pos,
                        "compiler.err.cyclic.requires",
                        vec![rstr.clone()],
                        format!("cyclic dependence involving {rstr}"),
                    );
                    continue;
                }

                let mut rflags: u16 = 0;
                if is_transitive {
                    rflags |= REQUIRES_TRANSITIVE;
                }
                if is_static_phase {
                    rflags |= REQUIRES_STATIC_PHASE;
                }
                if req_name == ctx.names.java_base {
                    requires_java_base = true;
                    if is_transitive || is_static_phase {
                        ctx.log.error(
                            pos,
                            "compiler.err.mod.not.allowed.here",
                            vec!["java.base".to_owned()],
                            "modifier not allowed on requires java.base".to_owned(),
                        );
                    }
                }

                match load_module(ctx, req_name, &self_name_str) {
                    Some(req_sym) => {
                        let version = match &ctx.syms[req_sym].detail {
                            SymKind::Module(m) => m.version,
                            _ => None,
                        };
                        requires.push(RequiresDirective {
                            module: req_sym,
                            flags: rflags,
                            version,
                        });
                    }
                    None => {
                        let rstr = ctx.names.as_str(req_name).to_owned();
                        ctx.log.error(
                            pos,
                            "compiler.err.module.not.found",
                            vec![rstr.clone()],
                            format!("module not found: {rstr}"),
                        );
                    }
                }
            }
            TreeKind::Exports {
                qualid,
                module_names,
            } => {
                let pkg_name = tree_info::full_name(&ctx.trees, qualid, &mut ctx.names);
                if pkg_name == ctx.names.empty {
                    continue;
                }
                if !seen_exports.insert(pkg_name) {
                    let pstr = ctx.names.as_str(pkg_name).to_owned();
                    ctx.log.error(
                        pos,
                        "compiler.err.duplicate.exports",
                        vec![pstr.clone()],
                        format!("duplicate exports: {pstr}"),
                    );
                    continue;
                }
                let pkg_sym = ctx.symtab.enter_package(
                    sym,
                    pkg_name,
                    &mut ctx.names,
                    &mut ctx.types,
                    &mut ctx.syms,
                    &mut ctx.scopes,
                );
                let target_mods = module_names.map(|targets| {
                    let mut seen_t = HashSet::new();
                    let mut out = Vec::with_capacity(targets.len());
                    for t in targets {
                        let tpos = ctx.trees[t].pos;
                        let tname = tree_info::full_name(&ctx.trees, t, &mut ctx.names);
                        if !seen_t.insert(tname) {
                            let tstr = ctx.names.as_str(tname).to_owned();
                            ctx.log.error(
                                tpos,
                                "compiler.err.duplicate.module.on.exports",
                                vec![tstr.clone()],
                                format!("duplicate module on exports: {tstr}"),
                            );
                            continue;
                        }
                        out.push(get_or_create_module_symbol(ctx, tname));
                    }
                    out
                });
                exports.push(ExportsDirective {
                    package: pkg_sym,
                    modules: target_mods,
                    flags: 0,
                });
            }
            TreeKind::Opens {
                qualid,
                module_names,
            } => {
                if is_open {
                    ctx.log.error(
                        pos,
                        "compiler.err.no.opens.unless.strong",
                        Vec::new(),
                        "opens directive not allowed in open module".to_owned(),
                    );
                    continue;
                }
                let pkg_name = tree_info::full_name(&ctx.trees, qualid, &mut ctx.names);
                if pkg_name == ctx.names.empty {
                    continue;
                }
                if !seen_opens.insert(pkg_name) {
                    let pstr = ctx.names.as_str(pkg_name).to_owned();
                    ctx.log.error(
                        pos,
                        "compiler.err.duplicate.opens",
                        vec![pstr.clone()],
                        format!("duplicate opens: {pstr}"),
                    );
                    continue;
                }
                let pkg_sym = ctx.symtab.enter_package(
                    sym,
                    pkg_name,
                    &mut ctx.names,
                    &mut ctx.types,
                    &mut ctx.syms,
                    &mut ctx.scopes,
                );
                let target_mods = module_names.map(|targets| {
                    let mut seen_t = HashSet::new();
                    let mut out = Vec::with_capacity(targets.len());
                    for t in targets {
                        let tpos = ctx.trees[t].pos;
                        let tname = tree_info::full_name(&ctx.trees, t, &mut ctx.names);
                        if !seen_t.insert(tname) {
                            let tstr = ctx.names.as_str(tname).to_owned();
                            ctx.log.error(
                                tpos,
                                "compiler.err.duplicate.module.on.opens",
                                vec![tstr.clone()],
                                format!("duplicate module on opens: {tstr}"),
                            );
                            continue;
                        }
                        out.push(get_or_create_module_symbol(ctx, tname));
                    }
                    out
                });
                opens.push(OpensDirective {
                    package: pkg_sym,
                    modules: target_mods,
                    flags: 0,
                });
            }
            TreeKind::Uses { .. } | TreeKind::Provides { .. } => {
                // Resolved after `setup_named_module_graph` populates `visible_packages`
                // so service types from required modules are entered under their true owner.
            }
            _ => {}
        }
    }

    // Add implicit `requires mandated java.base` unless compiling `java.base` itself.
    if self_name != ctx.names.java_base && !requires_java_base {
        let jb = ctx.symtab.java_base;
        let jb_version = match &ctx.syms[jb].detail {
            SymKind::Module(m) => m.version,
            _ => None,
        };
        requires.insert(
            0,
            RequiresDirective {
                module: jb,
                flags: REQUIRES_MANDATED,
                version: jb_version,
            },
        );
    }

    if let SymKind::Module(mdata) = &mut ctx.syms[sym].detail {
        mdata.requires = requires;
        mdata.exports = exports;
        mdata.opens = opens;
    }

    ctx.log.use_source(prev_src);
}

/// Look up a module by name in `ctx.symtab.modules` or load it from `ctx.classpath`
/// (`Modules.getObservableModule` / `Symtab.enterModule`).
pub(crate) fn load_module(
    ctx: &mut CompilerContext<'_>,
    mod_name: NameId,
    target_module_name: &str,
) -> Option<SymId> {
    if let Some(&existing) = ctx.symtab.modules.get(&mod_name) {
        if is_source_module(existing) || is_binary_populated(existing) {
            return Some(existing);
        }
        let name_str = ctx.names.as_str(mod_name).to_owned();
        let bin = ctx.classpath.module(&name_str, target_module_name).ok()??;
        apply_binary_module(ctx, existing, &bin, target_module_name);
        mark_binary_populated(existing);
        return Some(existing);
    }

    let name_str = ctx.names.as_str(mod_name).to_owned();
    let bin = ctx.classpath.module(&name_str, target_module_name).ok()??;
    let msym = alloc_module_symbol(ctx, mod_name, false, false, Completer::None);
    ctx.symtab.modules.insert(mod_name, msym);
    apply_binary_module(ctx, msym, &bin, target_module_name);
    mark_binary_populated(msym);
    Some(msym)
}

/// Load a system module readable by default from the unnamed module (JEP 261),
/// registering its unqualified exports into `unnamed_module.visible_packages`.
pub(crate) fn load_default_module(
    ctx: &mut CompilerContext<'_>,
    mod_name: NameId,
) -> Option<SymId> {
    let name_str = ctx.names.as_str(mod_name).to_owned();
    let bin = ctx.classpath.default_module(&name_str).ok()??;
    let msym = if let Some(&existing) = ctx.symtab.modules.get(&mod_name) {
        existing
    } else {
        let sym = alloc_module_symbol(ctx, mod_name, false, false, Completer::None);
        ctx.symtab.modules.insert(mod_name, sym);
        sym
    };
    if !is_source_module(msym) && !is_binary_populated(msym) {
        apply_binary_module(ctx, msym, &bin, "");
        mark_binary_populated(msym);
    }
    let unnamed = ctx.symtab.unnamed_module;
    let m_exports = match &ctx.syms[msym].detail {
        SymKind::Module(m) => m.exports.clone(),
        _ => Vec::new(),
    };
    let mut new_pkgs: Vec<(NameId, SymId)> = Vec::new();
    for exp in m_exports {
        if exp.modules.is_none()
            && let SymKind::Package(p) = &ctx.syms[exp.package].detail
        {
            new_pkgs.push((p.fullname, exp.package));
        }
    }
    if let SymKind::Module(u) = &mut ctx.syms[unnamed].detail {
        if !u.read_modules.contains(&msym) {
            u.read_modules.push(msym);
        }
        for (pname, psym) in new_pkgs {
            u.visible_packages.entry(pname).or_insert(psym);
        }
    }
    Some(msym)
}

fn is_source_module(sym: SymId) -> bool {
    MODULE_DECLS.with(|m| m.borrow().contains_key(&sym))
}

fn is_binary_populated(sym: SymId) -> bool {
    POPULATED_BINARY.with(|s| s.borrow().contains(&sym))
}

fn mark_binary_populated(sym: SymId) {
    POPULATED_BINARY.with(|s| s.borrow_mut().insert(sym));
}

fn enter_source_module(
    ctx: &mut CompilerContext<'_>,
    mod_name: NameId,
    is_open: bool,
    src_idx: usize,
) -> SymId {
    let msym = if mod_name == ctx.names.java_base {
        let jb = ctx.symtab.java_base;
        if let SymKind::Module(m) = &mut ctx.syms[jb].detail {
            m.is_open = is_open;
        }
        ctx.syms[jb].completer = Completer::Modules;
        jb
    } else {
        let sym = alloc_module_symbol(ctx, mod_name, is_open, false, Completer::Modules);
        ctx.symtab.modules.insert(mod_name, sym);
        sym
    };

    // Create the synthetic `module-info` ClassSymbol owned by `msym`.
    let sourcefile = ctx
        .log
        .sources
        .get(src_idx)
        .and_then(|s| s.path.file_name())
        .and_then(|n| n.to_str())
        .map(str::to_owned);
    let mi_name = ctx.names.module_info;
    let mi_sym = ctx.syms.alloc(SymData {
        kind: Kind::Typ,
        flags: flags::MODULE | flags::FROM_SOURCE,
        name: mi_name,
        owner: Some(msym),
        ty: ctx.symtab.no_type,
        erasure_field: None,
        completer: Completer::None,
        metadata: Default::default(),
        detail: SymKind::Class(ClassSymData {
            members_field: None,
            fullname: mi_name,
            flatname: mi_name,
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
    let mi_ty = ctx
        .types
        .alloc_class(ctx.symtab.no_type, Vec::new(), mi_sym);
    ctx.syms[mi_sym].ty = mi_ty;
    let mi_scope = ctx.scopes.create_writeable(mi_sym, None);
    if let SymKind::Class(c) = &mut ctx.syms[mi_sym].detail {
        c.members_field = Some(mi_scope);
    }
    if let SymKind::Module(m) = &mut ctx.syms[msym].detail {
        m.module_info = Some(mi_sym);
    }

    msym
}

fn alloc_module_symbol(
    ctx: &mut CompilerContext<'_>,
    name: NameId,
    is_open: bool,
    is_unnamed: bool,
    completer: Completer,
) -> SymId {
    let mtype = ctx.types.alloc(TypeData {
        tag: TypeTag::Module,
        tsym: None,
        metadata: TypeMetadata::default(),
        kind: TypeKind::Module,
    });
    let sym = ctx.syms.alloc(SymData {
        kind: Kind::Mdl,
        flags: 0,
        name,
        owner: None,
        ty: mtype,
        erasure_field: None,
        completer,
        metadata: Default::default(),
        detail: SymKind::Module(ModuleSymData {
            is_open,
            is_unnamed,
            ..Default::default()
        }),
    });
    ctx.types[mtype].tsym = Some(sym);
    sym
}

fn get_or_create_module_symbol(ctx: &mut CompilerContext<'_>, name: NameId) -> SymId {
    if let Some(&existing) = ctx.symtab.modules.get(&name) {
        return existing;
    }
    let sym = alloc_module_symbol(ctx, name, false, false, Completer::None);
    ctx.symtab.modules.insert(name, sym);
    sym
}

fn populate_binary_module(ctx: &mut CompilerContext<'_>, msym: SymId, target_module_name: &str) {
    let _ = populate_binary_module_checked(ctx, msym, target_module_name);
}

fn populate_binary_module_checked(
    ctx: &mut CompilerContext<'_>,
    msym: SymId,
    target_module_name: &str,
) -> bool {
    if is_binary_populated(msym) {
        return true;
    }
    let mod_name_str = ctx.names.as_str(ctx.syms[msym].name).to_owned();
    if mod_name_str.is_empty() {
        return false;
    }
    let Ok(Some(bin)) = ctx.classpath.module(&mod_name_str, target_module_name) else {
        return false;
    };
    apply_binary_module(ctx, msym, &bin, target_module_name);
    mark_binary_populated(msym);
    true
}

fn apply_binary_module(
    ctx: &mut CompilerContext<'_>,
    msym: SymId,
    bin: &jolt_classpath::BinaryModule,
    target_module_name: &str,
) {
    if bin.automatic {
        ctx.syms[msym].flags |= flags::AUTOMATIC_MODULE;
    }
    let version = bin.version.as_deref().map(|v| ctx.names.from_str(v));

    let mut exports = Vec::with_capacity(bin.exports.len());
    for pkg_slash in &bin.exports {
        let pkg_dot = convert::externalize(pkg_slash);
        let pkg_name = ctx.names.from_str(&pkg_dot);
        let pkg_sym = ctx.symtab.enter_package(
            msym,
            pkg_name,
            &mut ctx.names,
            &mut ctx.types,
            &mut ctx.syms,
            &mut ctx.scopes,
        );
        ctx.syms[pkg_sym].flags |= flags::EXISTS;
        exports.push(ExportsDirective {
            package: pkg_sym,
            modules: None,
            flags: 0,
        });
    }

    let mut requires = Vec::with_capacity(bin.requires.len());
    for req in &bin.requires {
        let req_name = ctx.names.from_str(&req.name);
        let req_sym = get_or_create_module_symbol(ctx, req_name);
        let mut rflags = 0u16;
        if req.transitive {
            rflags |= REQUIRES_TRANSITIVE;
        }
        if req.optional {
            rflags |= REQUIRES_STATIC_PHASE;
        }
        requires.push(RequiresDirective {
            module: req_sym,
            flags: rflags,
            version: None,
        });
    }

    if let SymKind::Module(mdata) = &mut ctx.syms[msym].detail {
        mdata.version = version;
        mdata.exports = exports;
        mdata.requires = requires;
    }
    let _ = target_module_name;
}

/// Compute transitive readability, linkage closure, automatic module closure,
/// per-module visible packages, and switch `ctx.classpath` to the named module view
/// (`Modules.computeTransitiveClosure` / `Modules.setupAllModules`).
fn setup_named_module_graph(ctx: &mut CompilerContext<'_>, root_mod: SymId) {
    let target_name = ctx.names.as_str(ctx.syms[root_mod].name).to_owned();
    let decl_info = MODULE_DECLS.with(|m| m.borrow().get(&root_mod).copied());
    let decl_pos = decl_info.map_or(crate::util::NOPOS, |(t, _)| ctx.trees[t].pos);
    let src_idx = decl_info.map(|(_, s)| s);

    // Map each direct `requires` target module to its AST position for cycle/missing diagnostics.
    let mut req_positions: HashMap<SymId, crate::util::Pos> = HashMap::new();
    if let Some((mdecl, _)) = decl_info
        && let TreeKind::ModuleDecl { ref directives, .. } = ctx.trees[mdecl].kind
    {
        let directives = directives.clone();
        for dir in directives {
            if let TreeKind::Requires { module_name, .. } = ctx.trees[dir].kind {
                let rname = tree_info::full_name(&ctx.trees, module_name, &mut ctx.names);
                if let Some(&rsym) = ctx.symtab.modules.get(&rname) {
                    req_positions.entry(rsym).or_insert(ctx.trees[dir].pos);
                }
            }
        }
    }

    // Two-queue BFS (matching javac & JPMS): drain `visible` (readable) before `linkage`.
    // Both queues share `seen`, and neither pre-inserts `root_mod` so indirect cycles
    // back to `root_mod` are always detected and reported at the direct `requires` site.
    let mut visible_q: VecDeque<(SymId, crate::util::Pos, bool)> = VecDeque::new();
    let mut linkage_q: VecDeque<(SymId, crate::util::Pos, bool)> = VecDeque::new();
    let mut seen: HashSet<SymId> = HashSet::new();
    let mut read_modules: Vec<SymId> = vec![root_mod];
    let mut resolved_modules: Vec<SymId> = Vec::new();
    let mut added_automatic = false;

    let direct_reqs = match &ctx.syms[root_mod].detail {
        SymKind::Module(m) => m.requires.clone(),
        _ => Vec::new(),
    };
    for req in direct_reqs {
        let site_pos = req_positions.get(&req.module).copied().unwrap_or(decl_pos);
        let optional = (req.flags & REQUIRES_STATIC_PHASE) != 0;
        visible_q.push_back((req.module, site_pos, optional));
    }

    let prev_src = ctx.log.use_source(src_idx);
    while let Some((dep, site_pos, optional, readable)) = visible_q
        .pop_front()
        .map(|(m, p, opt)| (m, p, opt, true))
        .or_else(|| linkage_q.pop_front().map(|(m, p, opt)| (m, p, opt, false)))
    {
        if dep == root_mod {
            ctx.log.error(
                site_pos,
                "compiler.err.cyclic.requires",
                vec![target_name.clone()],
                format!("cyclic dependence involving {target_name}"),
            );
            continue;
        }
        if !seen.insert(dep) {
            continue;
        }
        if !is_source_module(dep) && !populate_binary_module_checked(ctx, dep, &target_name) {
            if readable && !optional {
                let dstr = ctx.names.as_str(ctx.syms[dep].name).to_owned();
                ctx.log.error(
                    site_pos,
                    "compiler.err.module.not.found",
                    vec![dstr.clone()],
                    format!("module not found: {dstr}"),
                );
            }
            continue;
        }

        if readable {
            read_modules.push(dep);
        }
        resolved_modules.push(dep);

        let dep_reqs = match &ctx.syms[dep].detail {
            SymKind::Module(m) => m.requires.clone(),
            _ => Vec::new(),
        };
        for req in dep_reqs {
            let req_opt = (req.flags & REQUIRES_STATIC_PHASE) != 0;
            if req.module == root_mod {
                ctx.log.error(
                    site_pos,
                    "compiler.err.cyclic.requires",
                    vec![target_name.clone()],
                    format!("cyclic dependence involving {target_name}"),
                );
                continue;
            }
            if readable && (req.flags & REQUIRES_TRANSITIVE) != 0 {
                visible_q.push_back((req.module, site_pos, req_opt));
            } else {
                linkage_q.push_back((req.module, site_pos, req_opt));
            }
        }

        // JPMS rule: reading any automatic module reads ALL automatic modules.
        if (ctx.syms[dep].flags & flags::AUTOMATIC_MODULE) != 0 && !added_automatic {
            added_automatic = true;
            let auto_names: Vec<String> = ctx.classpath.automatic_modules().to_vec();
            for auto_name in auto_names {
                if auto_name == target_name {
                    continue;
                }
                let nid = ctx.names.from_str(&auto_name);
                if let Some(asym) = load_module(ctx, nid, &target_name) {
                    if readable {
                        visible_q.push_back((asym, site_pos, false));
                    } else {
                        linkage_q.push_back((asym, site_pos, false));
                    }
                }
            }
        }
    }

    // Build `root_mod`'s `visible_packages` and classpath named-view `owners` table
    // strictly from `read_modules` (readable closure), while `resolved_names` includes
    // all resolved modules (readable + linkage) so binary supertypes/signatures can link.
    let mut visible_packages: HashMap<NameId, SymId> = HashMap::new();
    let mut owners: StdHashMap<String, String> = StdHashMap::new();

    for &rmod in &read_modules {
        if rmod == root_mod {
            continue;
        }
        let rmod_name = ctx.names.as_str(ctx.syms[rmod].name).to_owned();
        let r_exports = match &ctx.syms[rmod].detail {
            SymKind::Module(m) => m.exports.clone(),
            _ => Vec::new(),
        };
        for exp in r_exports {
            if let Some(ref targets) = exp.modules
                && !targets.contains(&root_mod)
            {
                continue;
            }
            let pkg_sym = exp.package;
            let pkg_fullname = match &ctx.syms[pkg_sym].detail {
                SymKind::Package(p) => p.fullname,
                _ => continue,
            };
            let pkg_dot = ctx.names.as_str(pkg_fullname).to_owned();
            let pkg_slash = convert::internalize(&pkg_dot);

            if let Some(&prev_pkg) = visible_packages.get(&pkg_fullname)
                && prev_pkg != pkg_sym
            {
                let prev_mod_name = match &ctx.syms[prev_pkg].detail {
                    SymKind::Package(p) => p
                        .modle
                        .map(|m| ctx.names.as_str(ctx.syms[m].name).to_owned())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                if prev_mod_name != rmod_name {
                    ctx.log.error(
                        decl_pos,
                        "compiler.err.package.clash.from.requires",
                        vec![
                            target_name.clone(),
                            pkg_dot.clone(),
                            prev_mod_name.clone(),
                            rmod_name.clone(),
                        ],
                        format!(
                            "module {target_name} reads package {pkg_dot} from both {prev_mod_name} and {rmod_name}"
                        ),
                    );
                    continue;
                }
            }

            visible_packages.insert(pkg_fullname, pkg_sym);
            owners.insert(pkg_slash, rmod_name.clone());
        }
    }
    ctx.log.use_source(prev_src);

    if let SymKind::Module(mdata) = &mut ctx.syms[root_mod].detail {
        mdata.read_modules = read_modules;
        mdata.visible_packages = visible_packages;
    }

    // Populate `visible_packages` on every resolved binary module so `ClassReader`
    // enters cross-module references (e.g. `Bridge` -> `api.Greeting` or
    // `ObjectMapper` -> `TypeReference`) under their canonical exporting module.
    populate_resolved_binary_visible_packages(ctx, &resolved_modules);

    // Resolve `uses` and `provides` directives now that `root_mod.visible_packages`
    // is populated so service interfaces resolve to their exporting module.
    resolve_module_services(ctx, root_mod);

    let mut resolved_names: Vec<String> = Vec::with_capacity(resolved_modules.len());
    for &rmod in &resolved_modules {
        let name = ctx.names.as_str(ctx.syms[rmod].name).to_owned();
        if !name.is_empty() {
            resolved_names.push(name);
        }
    }

    // Update `ctx.classpath` to the named module view when error-free.
    if ctx.log.nerrors() == 0
        && let Ok(named_cp) = ctx.classpath.named(&resolved_names, &owners)
    {
        *ctx.classpath = named_cp;
    }
}

/// Populate `visible_packages` for each resolved binary module from its own readability
/// graph (direct `requires`, `requires transitive` closure, and automatic-module rules).
fn populate_resolved_binary_visible_packages(ctx: &mut CompilerContext<'_>, resolved: &[SymId]) {
    let jb = ctx.symtab.java_base;
    for &bmod in resolved {
        if is_source_module(bmod) {
            continue;
        }
        let bmod_name = ctx.names.as_str(ctx.syms[bmod].name).to_owned();
        let bmod_is_auto = (ctx.syms[bmod].flags & flags::AUTOMATIC_MODULE) != 0;

        let mut b_reads: Vec<SymId> = Vec::new();
        let mut b_seen: HashSet<SymId> = HashSet::new();
        let mut b_queue: VecDeque<SymId> = VecDeque::new();
        b_seen.insert(bmod);

        if bmod_is_auto {
            // An automatic module reads every resolved module in the graph.
            for &other in resolved {
                if b_seen.insert(other) {
                    b_reads.push(other);
                }
            }
        } else {
            if bmod != jb && b_seen.insert(jb) {
                b_reads.push(jb);
                b_queue.push_back(jb);
            }
            let direct = match &ctx.syms[bmod].detail {
                SymKind::Module(m) => m.requires.clone(),
                _ => Vec::new(),
            };
            let mut reads_auto = false;
            for req in direct {
                if b_seen.insert(req.module) {
                    b_reads.push(req.module);
                    b_queue.push_back(req.module);
                    if (ctx.syms[req.module].flags & flags::AUTOMATIC_MODULE) != 0 {
                        reads_auto = true;
                    }
                }
            }
            while let Some(dep) = b_queue.pop_front() {
                let dep_reqs = match &ctx.syms[dep].detail {
                    SymKind::Module(m) => m.requires.clone(),
                    _ => Vec::new(),
                };
                for req in dep_reqs {
                    if (req.flags & REQUIRES_TRANSITIVE) != 0 && b_seen.insert(req.module) {
                        b_reads.push(req.module);
                        b_queue.push_back(req.module);
                        if (ctx.syms[req.module].flags & flags::AUTOMATIC_MODULE) != 0 {
                            reads_auto = true;
                        }
                    }
                }
            }
            if reads_auto {
                for &other in resolved {
                    if (ctx.syms[other].flags & flags::AUTOMATIC_MODULE) != 0
                        && b_seen.insert(other)
                    {
                        b_reads.push(other);
                    }
                }
            }
        }

        let mut vis: HashMap<NameId, SymId> = HashMap::new();
        for dmod in b_reads {
            if is_source_module(dmod) {
                continue;
            }
            let dmod_name = ctx.names.as_str(ctx.syms[dmod].name).to_owned();
            if dmod_name.is_empty() {
                continue;
            }
            let Ok(Some(bin)) = ctx.classpath.module(&dmod_name, &bmod_name) else {
                continue;
            };
            for pkg_slash in &bin.exports {
                let pkg_dot = convert::externalize(pkg_slash);
                let pkg_name = ctx.names.from_str(&pkg_dot);
                let pkg_sym = ctx.symtab.enter_package(
                    dmod,
                    pkg_name,
                    &mut ctx.names,
                    &mut ctx.types,
                    &mut ctx.syms,
                    &mut ctx.scopes,
                );
                ctx.syms[pkg_sym].flags |= flags::EXISTS;
                vis.entry(pkg_name).or_insert(pkg_sym);
            }
        }

        if let SymKind::Module(mdata) = &mut ctx.syms[bmod].detail {
            mdata.visible_packages = vis;
        }
    }
}

/// Resolve `uses` and `provides` directives on a source module using its computed
/// `visible_packages` so classes from read modules are entered under their true owner.
fn resolve_module_services(ctx: &mut CompilerContext<'_>, sym: SymId) {
    let Some((mdecl, _)) = MODULE_DECLS.with(|m| m.borrow().get(&sym).copied()) else {
        return;
    };
    let directives = match &ctx.trees[mdecl].kind {
        TreeKind::ModuleDecl { directives, .. } => directives.clone(),
        _ => return,
    };

    let mut uses: Vec<SymId> = Vec::new();
    let mut provides: Vec<ProvidesDirective> = Vec::new();

    for dir in directives {
        match ctx.trees[dir].kind.clone() {
            TreeKind::Uses { qualid } => {
                let svc_name = tree_info::full_name(&ctx.trees, qualid, &mut ctx.names);
                if svc_name != ctx.names.empty {
                    let csym = enter_module_class_ref(ctx, sym, svc_name);
                    uses.push(csym);
                }
            }
            TreeKind::Provides {
                service_name,
                impl_names,
            } => {
                let svc_name = tree_info::full_name(&ctx.trees, service_name, &mut ctx.names);
                if svc_name == ctx.names.empty {
                    continue;
                }
                let service = enter_module_class_ref(ctx, sym, svc_name);
                let mut impls = Vec::with_capacity(impl_names.len());
                for imp in impl_names {
                    let iname = tree_info::full_name(&ctx.trees, imp, &mut ctx.names);
                    if iname != ctx.names.empty {
                        impls.push(enter_module_class_ref(ctx, sym, iname));
                    }
                }
                provides.push(ProvidesDirective { service, impls });
            }
            _ => {}
        }
    }

    if let SymKind::Module(mdata) = &mut ctx.syms[sym].detail {
        mdata.uses = uses;
        mdata.provides = provides;
    }
}

/// Validate source module directives (`exports`, `opens`, `uses`, `provides`) after `Enter`
/// and `TypeEnter` have discovered all source packages, imports, and class hierarchies
/// (matching `Attr.visitModuleDef` / `Check.checkModule`).
pub(crate) fn check_source_modules(ctx: &mut CompilerContext<'_>) {
    let entries: Vec<(SymId, TreeId, usize)> = MODULE_DECLS.with(|m| {
        m.borrow()
            .iter()
            .map(|(&sym, &(tree, src_idx))| (sym, tree, src_idx))
            .collect()
    });
    for (msym, mdecl, src_idx) in entries {
        let prev_src = ctx.log.use_source(Some(src_idx));
        let menv = ctx.type_envs.get(&msym).copied();
        let directives = match &ctx.trees[mdecl].kind {
            TreeKind::ModuleDecl { directives, .. } => directives.clone(),
            _ => {
                ctx.log.use_source(prev_src);
                continue;
            }
        };

        let mut seen_uses: HashSet<SymId> = HashSet::new();
        let mut resolved_uses: Vec<SymId> = Vec::new();
        let mut resolved_provides: Vec<ProvidesDirective> = Vec::new();
        let mut seen_provides: HashSet<SymId> = HashSet::new();

        let cur_mod_name = ctx.names.as_str(ctx.syms[msym].name).to_owned();
        let suppress_module_warn =
            check::effective_lint(ctx, msym).is_suppressed(crate::code::LintCategory::Module);
        for dir in directives {
            match ctx.trees[dir].kind.clone() {
                TreeKind::Exports {
                    qualid,
                    module_names,
                }
                | TreeKind::Opens {
                    qualid,
                    module_names,
                } => {
                    let pkg_name = tree_info::full_name(&ctx.trees, qualid, &mut ctx.names);
                    if pkg_name == ctx.names.empty {
                        continue;
                    }
                    let has_types = ctx
                        .symtab
                        .packages
                        .get(&(msym, pkg_name))
                        .copied()
                        .is_some_and(|psym| {
                            ctx.complete(psym);
                            match &ctx.syms[psym].detail {
                                SymKind::Package(p) => p.members_field.is_some_and(|sc| {
                                    ctx.scopes
                                        .local_symbols(sc)
                                        .into_iter()
                                        .any(|s| ctx.syms[s].kind == Kind::Typ)
                                }),
                                _ => false,
                            }
                        });
                    if !has_types {
                        let pstr = ctx.names.as_str(pkg_name).to_owned();
                        ctx.log.error(
                            ctx.trees[qualid].pos,
                            "compiler.err.package.empty.or.not.found",
                            vec![pstr.clone()],
                            format!("package is empty or does not exist: {pstr}"),
                        );
                    }
                    if let Some(targets) = module_names {
                        for mtree in targets {
                            let target_mod =
                                tree_info::full_name(&ctx.trees, mtree, &mut ctx.names);
                            if target_mod == ctx.names.empty {
                                continue;
                            }
                            let tstr = ctx.names.as_str(target_mod).to_owned();
                            let exists =
                                target_mod == ctx.syms[msym].name
                                    || ctx.symtab.modules.get(&target_mod).copied().is_some_and(
                                        |m| is_source_module(m) || is_binary_populated(m),
                                    )
                                    || ctx
                                        .classpath
                                        .module(&tstr, &cur_mod_name)
                                        .ok()
                                        .flatten()
                                        .is_some();
                            if !exists && !suppress_module_warn {
                                ctx.log.warning(
                                    ctx.trees[mtree].pos,
                                    "compiler.warn.module.not.found",
                                    vec![tstr.clone()],
                                    format!("module not found: {tstr}"),
                                );
                            }
                        }
                    }
                }
                TreeKind::Uses { qualid } => {
                    let svc_sym = if let Some(env) = menv {
                        let ty = attr::attrib_type(ctx, qualid, env);
                        if ctx.types[ty].tag == TypeTag::Class {
                            ctx.types[ty].tsym
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let Some(csym) = svc_sym else { continue };
                    if !seen_uses.insert(csym) {
                        let cname = check::sym_display_name(ctx, csym);
                        ctx.log.error(
                            ctx.trees[qualid].pos,
                            "compiler.err.duplicate.uses",
                            vec![cname.clone()],
                            format!("duplicate uses: {cname}"),
                        );
                        continue;
                    }
                    resolved_uses.push(csym);
                }
                TreeKind::Provides {
                    service_name,
                    impl_names,
                } => {
                    let Some(env) = menv else { continue };
                    let svc_ty = attr::attrib_type(ctx, service_name, env);
                    if ctx.types[svc_ty].tag != TypeTag::Class {
                        continue;
                    }
                    let Some(service_sym) = ctx.types[svc_ty].tsym else {
                        continue;
                    };
                    ctx.complete(service_sym);
                    if !seen_provides.insert(service_sym) {
                        let sname = check::sym_display_name(ctx, service_sym);
                        ctx.log.error(
                            ctx.trees[service_name].pos,
                            "compiler.err.duplicate.provides",
                            vec![sname.clone()],
                            format!("duplicate provides: {sname}"),
                        );
                    }

                    let mut impls = Vec::with_capacity(impl_names.len());
                    let mut seen_impls: HashSet<SymId> = HashSet::new();
                    for imp in impl_names {
                        let imp_ty = attr::attrib_type(ctx, imp, env);
                        if ctx.types[imp_ty].tag != TypeTag::Class {
                            continue;
                        }
                        let Some(imp_sym) = ctx.types[imp_ty].tsym else {
                            continue;
                        };
                        ctx.complete(imp_sym);
                        if !seen_impls.insert(imp_sym) {
                            let iname = check::sym_display_name(ctx, imp_sym);
                            ctx.log.error(
                                ctx.trees[imp].pos,
                                "compiler.err.duplicate.provides.impl",
                                vec![iname.clone()],
                                format!("duplicate provides implementation: {iname}"),
                            );
                            continue;
                        }
                        // Check provider is defined in this module.
                        let imp_mod = symbol_module(ctx, imp_sym);
                        if imp_mod != Some(msym) {
                            let iname = check::sym_display_name(ctx, imp_sym);
                            ctx.log.error(
                                ctx.trees[imp].pos,
                                "compiler.err.service.implementation.not.in.right.module",
                                vec![iname.clone()],
                                format!(
                                    "service implementation must be defined in the same module as the provides directive: {iname}"
                                ),
                            );
                            continue;
                        }
                        // Check provider is a subtype of service OR has `public static S provider()`.
                        let has_provider_method = has_valid_provider_method(ctx, imp_sym, svc_ty);
                        if !has_provider_method && !types::is_subtype(ctx, imp_ty, svc_ty) {
                            let iname = check::sym_display_name(ctx, imp_sym);
                            let sname = check::sym_display_name(ctx, service_sym);
                            ctx.log.error(
                                ctx.trees[imp].pos,
                                "compiler.err.service.implementation.must.be.subtype.of.service.interface",
                                vec![iname.clone(), sname.clone()],
                                format!(
                                    "the service implementation type must be a subtype of the service interface type, or have a public static no-args method named \"provider\" returning the service implementation: {iname}"
                                ),
                            );
                            continue;
                        }
                        impls.push(imp_sym);
                    }
                    if !impls.is_empty() {
                        resolved_provides.push(ProvidesDirective {
                            service: service_sym,
                            impls,
                        });
                    }
                }
                _ => {}
            }
        }

        if let SymKind::Module(mdata) = &mut ctx.syms[msym].detail {
            if !resolved_uses.is_empty() {
                mdata.uses = resolved_uses;
            }
            if !resolved_provides.is_empty() {
                mdata.provides = resolved_provides;
            }
        }
        ctx.log.use_source(prev_src);
    }
}

fn symbol_module(ctx: &CompilerContext<'_>, mut sym: SymId) -> Option<SymId> {
    for _ in 0..64 {
        match &ctx.syms[sym].detail {
            SymKind::Package(p) => return p.modle,
            SymKind::Module(_) => return Some(sym),
            _ => sym = ctx.syms[sym].owner?,
        }
    }
    None
}

fn has_valid_provider_method(
    ctx: &mut CompilerContext<'_>,
    imp_sym: SymId,
    svc_ty: TypeId,
) -> bool {
    let provider_name = ctx.names.from_str("provider");
    let mscope = match &ctx.syms[imp_sym].detail {
        SymKind::Class(c) => c.members_field,
        _ => None,
    };
    let Some(sc) = mscope else { return false };
    for s in ctx.scopes.get_symbols_by_name(sc, provider_name) {
        if ctx.syms[s].kind == Kind::Mth
            && (ctx.syms[s].flags & flags::PUBLIC) != 0
            && ctx.syms[s].is_static()
            && types::param_types(ctx, ctx.syms[s].ty).is_empty()
        {
            let ret = types::return_type(ctx, ctx.syms[s].ty);
            if types::is_subtype(ctx, ret, svc_ty) {
                return true;
            }
        }
    }
    false
}

/// Set up readability for the unnamed module (reads `java.base` and default platform
/// modules on demand via `ClassPath::default_module`; application `--module-path`
/// entries are excluded unless explicitly added).
fn setup_unnamed_module_graph(ctx: &mut CompilerContext<'_>, unnamed: SymId) {
    let read_modules = vec![unnamed, ctx.symtab.java_base];
    let mut visible_packages: HashMap<NameId, SymId> = HashMap::new();

    // Populate java.base exported packages into visible_packages.
    let jb = ctx.symtab.java_base;
    let jb_exports = match &ctx.syms[jb].detail {
        SymKind::Module(m) => m.exports.clone(),
        _ => Vec::new(),
    };
    for exp in jb_exports {
        if exp.modules.is_none()
            && let SymKind::Package(p) = &ctx.syms[exp.package].detail
        {
            visible_packages.insert(p.fullname, exp.package);
        }
    }

    if let SymKind::Module(mdata) = &mut ctx.syms[unnamed].detail {
        mdata.read_modules = read_modules;
        mdata.visible_packages = visible_packages;
    }
}

/// Enter or look up a class symbol referenced by a `uses` / `provides` directive,
/// routing packages exported by readable modules to their true exporting module.
fn enter_module_class_ref(ctx: &mut CompilerContext<'_>, msym: SymId, fullname: NameId) -> SymId {
    let pkg_name = ctx.names.package_part(fullname);
    let owner_mod = match &ctx.syms[msym].detail {
        SymKind::Module(m) => {
            m.visible_packages
                .get(&pkg_name)
                .and_then(|&psym| match &ctx.syms[psym].detail {
                    SymKind::Package(p) => p.modle,
                    _ => None,
                })
        }
        _ => None,
    }
    .unwrap_or(msym);

    if let Some(&existing) = ctx.symtab.classes.get(&(owner_mod, fullname)) {
        return existing;
    }
    if let Some(&existing) = ctx.symtab.classes.get(&(ctx.symtab.java_base, fullname)) {
        return existing;
    }
    ctx.symtab.enter_class(
        owner_mod,
        fullname,
        &mut ctx.names,
        &mut ctx.types,
        &mut ctx.syms,
        &mut ctx.scopes,
    )
}
