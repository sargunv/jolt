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
// Rust port of OpenJDK javac 25.0.3 comp/Env.java, comp/AttrContext.java, and comp/Todo.java.

#![expect(
    dead_code,
    reason = "complete 1:1 javac Env/AttrContext/Todo structures"
)]

use std::collections::VecDeque;
use std::fmt;
use std::ops::{Index, IndexMut};

use crate::code::{Lint, ScopeId, SymId, TypeId};
use crate::tree::TreeId;

/// Handle into `EnvArena` (`com.sun.tools.javac.comp.Env<AttrContext>`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub(crate) struct EnvId(pub(crate) u32);

impl fmt::Debug for EnvId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EnvId({})", self.0)
    }
}

/// Attribution context (`com.sun.tools.javac.comp.AttrContext`).
#[derive(Debug, Clone)]
pub(crate) struct AttrContext {
    pub(crate) scope: ScopeId,
    pub(crate) static_level: u32,
    pub(crate) is_self_call: bool,
    pub(crate) select_super: bool,
    pub(crate) var_args: bool,
    pub(crate) encl_var: Option<SymId>,
    pub(crate) return_result: Option<TypeId>,
    pub(crate) lint: Lint,
    pub(crate) is_speculative: bool,
    pub(crate) is_ctor_prologue: bool,
    pub(crate) speculative_implicit_lambda_depth: u32,
    /// When attributing a poly argument in an invocation context (`DeferredAttr`):
    /// `Some(true)` = strict invocation (no boxing, no constant narrowing, JLS §5.3 / §15.12.2.2);
    /// `Some(false)` = loose invocation (boxing allowed, no constant narrowing, JLS §5.3 / §15.12.2.3);
    /// `None` = assignment context (boxing and constant narrowing allowed, JLS §5.2).
    pub(crate) invocation_strict: Option<bool>,
}

impl AttrContext {
    pub(crate) fn new(scope: ScopeId) -> Self {
        Self {
            scope,
            static_level: 0,
            is_self_call: false,
            select_super: false,
            var_args: false,
            encl_var: None,
            return_result: None,
            lint: Lint::default(),
            is_speculative: false,
            is_ctor_prologue: false,
            speculative_implicit_lambda_depth: 0,
            invocation_strict: None,
        }
    }
}

/// Compilation environment (`com.sun.tools.javac.comp.Env<AttrContext>`).
#[derive(Debug, Clone)]
pub(crate) struct EnvData {
    pub(crate) next: Option<EnvId>,
    pub(crate) outer: Option<EnvId>,
    pub(crate) tree: TreeId,
    pub(crate) toplevel: TreeId,
    pub(crate) encl_class: TreeId,
    pub(crate) encl_method: Option<TreeId>,
    pub(crate) info: AttrContext,
    pub(crate) base_clause: bool,
}

#[derive(Debug, Default)]
pub(crate) struct EnvArena {
    items: Vec<EnvData>,
}

impl EnvArena {
    pub(crate) fn alloc(&mut self, data: EnvData) -> EnvId {
        let id = EnvId(u32::try_from(self.items.len()).expect("env arena overflow"));
        self.items.push(data);
        id
    }

    pub(crate) fn dup(&mut self, base: EnvId, tree: TreeId, info: AttrContext) -> EnvId {
        let prev = &self.items[base.0 as usize];
        let toplevel = prev.toplevel;
        let encl_class = prev.encl_class;
        let encl_method = prev.encl_method;
        let outer = prev.outer;
        self.alloc(EnvData {
            next: Some(base),
            outer,
            tree,
            toplevel,
            encl_class,
            encl_method,
            info,
            base_clause: false,
        })
    }
}

impl Index<EnvId> for EnvArena {
    type Output = EnvData;

    fn index(&self, id: EnvId) -> &Self::Output {
        &self.items[id.0 as usize]
    }
}

impl IndexMut<EnvId> for EnvArena {
    fn index_mut(&mut self, id: EnvId) -> &mut Self::Output {
        &mut self.items[id.0 as usize]
    }
}

/// `BY_TODO` environment work queue (`com.sun.tools.javac.comp.Todo`).
#[derive(Debug, Default)]
pub(crate) struct Todo {
    queue: VecDeque<EnvId>,
    seen: hashbrown::HashSet<EnvId>,
}

impl Todo {
    pub(crate) fn append(&mut self, env: EnvId) {
        if self.seen.insert(env) {
            self.queue.push_back(env);
        }
    }

    pub(crate) fn pop(&mut self) -> Option<EnvId> {
        self.queue.pop_front()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}
