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

use hashbrown::HashMap;
use jolt_classpath::ClassPath;

use crate::ClassFile;
use crate::code::{ScopeArena, SymArena, SymId, Symtab, TypeArena};
use crate::comp::env::{EnvArena, EnvId, Todo};
use crate::tree::{TreeArena, TreeMaker};
use crate::util::{Log, Names};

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
    /// Maps each source `ClassSymbol` to its `Enter` environment (`Enter.typeEnvs`).
    pub(crate) type_envs: HashMap<SymId, EnvId>,
    /// Compiled class files produced by `ClassWriter`.
    pub(crate) outputs: Vec<ClassFile>,
}

impl<'cp> CompilerContext<'cp> {
    pub(crate) fn new(classpath: &'cp mut ClassPath) -> Self {
        let mut names = Names::new();
        let mut types = TypeArena::default();
        let mut syms = SymArena::default();
        let mut scopes = ScopeArena::default();
        let symtab = Symtab::new(&mut names, &mut types, &mut syms, &mut scopes);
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
            outputs: Vec::new(),
        }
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
