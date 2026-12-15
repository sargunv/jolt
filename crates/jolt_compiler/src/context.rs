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
// Central arena-backed compiler context (1:1 replacement for javac util/Context.java).

use hashbrown::{HashMap, HashSet};
use jolt_classpath::ClassPath;
use std::collections::VecDeque;

use crate::ClassFile;
use crate::code::{ScopeArena, SymArena, SymId, Symtab, TypeArena, TypeId};
use crate::comp::env::{EnvArena, EnvId, Todo};
use crate::comp::resolve::MethodResolutionPhase;
use crate::jvm::codegen::GeneratedClass;
use crate::tree::{TreeArena, TreeId, TreeMaker};
use crate::util::{Log, NameId, Names};

/// Owns all compiler arenas, tables, and phase state for a single compilation.
pub(crate) struct CompilerContext<'cp> {
    pub(crate) names: Names,
    pub(crate) trees: TreeArena,
    pub(crate) make: TreeMaker,
    pub(crate) types: TypeArena,
    pub(crate) syms: SymArena,
    pub(crate) scopes: ScopeArena,
    pub(crate) symtab: Symtab,
    pub(crate) envs: EnvArena,
    pub(crate) todo: Todo,
    pub(crate) log: Log,
    pub(crate) classpath: &'cp mut ClassPath,
    /// Maps each source `ClassSymbol` / `PackageSymbol` / `ModuleSymbol` to its `Enter` environment (`Enter.typeEnvs`).
    pub(crate) type_envs: HashMap<SymId, EnvId>,
    /// Maps each source `ClassSymbol` to its `JCClassDecl` `TreeId`.
    pub(crate) class_defs: HashMap<SymId, TreeId>,
    /// Compiled classes indexed by flatname (`Check.compiled`).
    pub(crate) compiled: HashMap<NameId, SymId>,
    /// Uncompleted source classes queue (`Enter.uncompleted`).
    pub(crate) uncompleted: VecDeque<SymId>,
    /// Dummy enclosing class tree for toplevel environments (`Enter.predefClassDef`).
    pub(crate) predef_class_def: Option<TreeId>,
    /// Classes currently in `TypeEnter` to guard recursive completion.
    pub(crate) type_enter_active: HashSet<SymId>,
    /// Classes whose `TypeEnter` has finished.
    pub(crate) type_enter_done: HashSet<SymId>,
    /// Whether `TypeEnter` completion is currently enabled (`TypeEnter.completionEnabled`).
    pub(crate) type_enter_enabled: bool,
    /// Classes whose `Attr.attribClass` has already completed.
    pub(crate) attributed_classes: HashSet<SymId>,
    /// Per-outer-class counters for local/anonymous class binary names (`Check.localClassNameIndexes`).
    pub(crate) local_class_counts: HashMap<(SymId, NameId), u32>,
    /// Active compilation module (`Modules.defaultModule` / named module).
    pub(crate) current_module: SymId,
    /// Generated constant pools and method bytecode awaiting `ClassWriter` serialization.
    pub(crate) generated_classes: HashMap<SymId, GeneratedClass>,
    /// Compiled class files produced by `ClassWriter`.
    pub(crate) outputs: Vec<ClassFile>,
    /// Maps speculatively cloned `TreeId`s back to their canonical source `TreeId`.
    pub(crate) cloned_from: HashMap<TreeId, TreeId>,
    /// Memoized winning overload `(sym, site, phase)` per canonical `Apply` `TreeId`
    /// (`ArgumentAttr` speculative cache, avoiding exponential re-attribution of nested calls).
    pub(crate) overload_cache: HashMap<TreeId, (SymId, TypeId, MethodResolutionPhase)>,
    /// Memoized `is_poly_apply_speculative` predicate per canonical `Apply` `TreeId`.
    pub(crate) poly_apply_cache: HashMap<TreeId, bool>,
    /// Memoized standalone speculative type (`pt = no_type`) per canonical `Apply` `TreeId`
    /// (`ArgumentAttr.argumentTypeCache` for nested generic invocations).
    pub(crate) speculative_apply_cache: HashMap<TreeId, Option<TypeId>>,
}

impl<'cp> CompilerContext<'cp> {
    pub(crate) fn new(classpath: &'cp mut ClassPath) -> Self {
        let mut names = Names::new();
        let mut types = TypeArena::default();
        let mut syms = SymArena::default();
        let mut scopes = ScopeArena::default();
        let symtab = Symtab::new(&mut names, &mut types, &mut syms, &mut scopes);
        let current_module = symtab.unnamed_module;
        Self {
            names,
            trees: TreeArena::default(),
            make: TreeMaker::default(),
            types,
            syms,
            scopes,
            symtab,
            envs: EnvArena::default(),
            todo: Todo::default(),
            log: Log::default(),
            classpath,
            type_envs: HashMap::new(),
            class_defs: HashMap::new(),
            compiled: HashMap::new(),
            uncompleted: VecDeque::new(),
            predef_class_def: None,
            type_enter_active: HashSet::new(),
            type_enter_done: HashSet::new(),
            type_enter_enabled: true,
            attributed_classes: HashSet::new(),
            local_class_counts: HashMap::new(),
            current_module,
            generated_classes: HashMap::new(),
            outputs: Vec::new(),
            cloned_from: HashMap::new(),
            overload_cache: HashMap::new(),
            poly_apply_cache: HashMap::new(),
            speculative_apply_cache: HashMap::new(),
        }
    }

    /// Return the canonical (pre-clone) `TreeId` for `id`.
    pub(crate) fn canonical_tree(&self, id: TreeId) -> TreeId {
        self.cloned_from.get(&id).copied().unwrap_or(id)
    }

    /// Complete a symbol lazily (`Symbol.complete()`).
    pub(crate) fn complete(&mut self, sym: SymId) {
        let completer = self.syms[sym].completer;
        if completer == crate::code::Completer::None {
            return;
        }
        self.syms[sym].completer = crate::code::Completer::None;
        match completer {
            crate::code::Completer::None => {}
            crate::code::Completer::ClassFinder => {
                crate::jvm::class_reader::complete_symbol(self, sym);
            }
            crate::code::Completer::TypeEnter => {
                crate::comp::type_enter::complete_class(self, sym);
            }
            crate::code::Completer::Modules => {
                crate::comp::modules::complete_module(self, sym);
            }
        }
    }
}
