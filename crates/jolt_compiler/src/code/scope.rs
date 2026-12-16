/*
 * Copyright (c) 1999, 2024, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
// Rust port of OpenJDK javac 25.0.3 code/Scope.java.

#![expect(
    dead_code,
    reason = "complete 1:1 javac Scope.java arena representation"
)]

use std::fmt;
use std::ops::{Index, IndexMut};

use crate::code::SymId;
use crate::util::NameId;

const NO_LINK: u32 = u32::MAX;
const LINEAR_THRESHOLD: usize = 8;

/// Handle into `ScopeArena` (1:1 with `com.sun.tools.javac.code.Scope`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub(crate) struct ScopeId(pub(crate) u32);

impl fmt::Debug for ScopeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ScopeId({})", self.0)
    }
}

/// Entry stored inside a `WriteableScope`. Preserves javac's LIFO insertion
/// order per name (most recently entered symbol shadows earlier ones) AND
/// overall declaration order (`elems`).
#[derive(Debug, Clone)]
pub(crate) struct ScopeData {
    pub(crate) owner: SymId,
    pub(crate) parent: Option<ScopeId>,
    pub(crate) kind: ScopeKind,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ScopeEntry {
    pub(crate) name: NameId,
    pub(crate) sym: SymId,
    /// Previous entry index in `entries` with the same `name` (or `NO_LINK`).
    prev: u32,
    removed: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum ScopeKind {
    /// `WriteableScope` / `ScopeImpl`: mutable lexical or member scope.
    Writeable {
        /// Ordered list of all symbols entered in this scope.
        entries: Vec<ScopeEntry>,
        /// Lazily populated once `entries.len() > LINEAR_THRESHOLD`: maps `name` to the head
        /// index into `entries` (following `prev` yields javac's LIFO shadowing order with zero
        /// per-name heap allocations).
        by_name: Option<hashbrown::HashMap<NameId, u32>>,
    },
    /// `NamedImportScope` / `StarImportScope` / `CompoundScope`: delegates to sub-scopes.
    Compound { sub_scopes: Vec<ScopeId> },
    /// `ErrorScope`: always returns an error symbol.
    Error,
}

#[derive(Debug, Default)]
pub(crate) struct ScopeArena {
    items: Vec<ScopeData>,
}

impl ScopeArena {
    pub(crate) fn create_writeable(&mut self, owner: SymId, parent: Option<ScopeId>) -> ScopeId {
        let id = ScopeId(u32::try_from(self.items.len()).expect("scope arena overflow"));
        self.items.push(ScopeData {
            owner,
            parent,
            kind: ScopeKind::Writeable {
                entries: Vec::new(),
                by_name: None,
            },
        });
        id
    }

    pub(crate) fn create_compound(&mut self, owner: SymId) -> ScopeId {
        let id = ScopeId(u32::try_from(self.items.len()).expect("scope arena overflow"));
        self.items.push(ScopeData {
            owner,
            parent: None,
            kind: ScopeKind::Compound {
                sub_scopes: Vec::new(),
            },
        });
        id
    }

    /// Create a nested child scope (`WriteableScope.dup()`).
    pub(crate) fn dup(&mut self, parent: ScopeId) -> ScopeId {
        let owner = self.items[parent.0 as usize].owner;
        self.create_writeable(owner, Some(parent))
    }

    /// Enter `sym` under `name` in a `WriteableScope` (`WriteableScope.enter`).
    pub(crate) fn enter(&mut self, scope: ScopeId, name: NameId, sym: SymId) {
        if let ScopeKind::Writeable { entries, by_name } = &mut self.items[scope.0 as usize].kind {
            let idx = u32::try_from(entries.len()).expect("scope entry overflow");
            if let Some(map) = by_name {
                let prev = map.insert(name, idx).unwrap_or(NO_LINK);
                entries.push(ScopeEntry {
                    name,
                    sym,
                    prev,
                    removed: false,
                });
            } else {
                entries.push(ScopeEntry {
                    name,
                    sym,
                    prev: NO_LINK,
                    removed: false,
                });
                if entries.len() > LINEAR_THRESHOLD {
                    let mut map = hashbrown::HashMap::with_capacity(entries.len());
                    for (i, entry) in entries.iter_mut().enumerate() {
                        if !entry.removed {
                            entry.prev = map.insert(entry.name, i as u32).unwrap_or(NO_LINK);
                        }
                    }
                    *by_name = Some(map);
                }
            }
        }
    }

    /// Enter `sym` only if not already present in this scope (`enterIfAbsent`).
    pub(crate) fn enter_if_absent(&mut self, scope: ScopeId, name: NameId, sym: SymId) {
        if let ScopeKind::Writeable { entries, by_name } = &mut self.items[scope.0 as usize].kind {
            if let Some(map) = by_name {
                let mut cur = map.get(&name).copied().unwrap_or(NO_LINK);
                while cur != NO_LINK {
                    let e = entries[cur as usize];
                    if !e.removed && e.sym == sym {
                        return;
                    }
                    cur = e.prev;
                }
                let idx = u32::try_from(entries.len()).expect("scope entry overflow");
                let prev = map.insert(name, idx).unwrap_or(NO_LINK);
                entries.push(ScopeEntry {
                    name,
                    sym,
                    prev,
                    removed: false,
                });
            } else {
                if entries
                    .iter()
                    .any(|e| !e.removed && e.name == name && e.sym == sym)
                {
                    return;
                }
                entries.push(ScopeEntry {
                    name,
                    sym,
                    prev: NO_LINK,
                    removed: false,
                });
                if entries.len() > LINEAR_THRESHOLD {
                    let mut map = hashbrown::HashMap::with_capacity(entries.len());
                    for (i, entry) in entries.iter_mut().enumerate() {
                        if !entry.removed {
                            entry.prev = map.insert(entry.name, i as u32).unwrap_or(NO_LINK);
                        }
                    }
                    *by_name = Some(map);
                }
            }
        }
    }

    /// Remove `sym` from a `WriteableScope` (`WriteableScope.remove`).
    pub(crate) fn remove(&mut self, scope: ScopeId, name: NameId, sym: SymId) {
        if let ScopeKind::Writeable { entries, by_name } = &mut self.items[scope.0 as usize].kind {
            if let Some(map) = by_name {
                let Some(&head) = map.get(&name) else {
                    return;
                };
                let mut new_head = head;
                let mut prev_alive = NO_LINK;
                let mut cur = head;
                while cur != NO_LINK {
                    let next = entries[cur as usize].prev;
                    if entries[cur as usize].sym == sym {
                        entries[cur as usize].removed = true;
                        entries[cur as usize].prev = NO_LINK;
                        if prev_alive == NO_LINK {
                            new_head = next;
                        } else {
                            entries[prev_alive as usize].prev = next;
                        }
                    } else {
                        prev_alive = cur;
                    }
                    cur = next;
                }
                if new_head == NO_LINK {
                    map.remove(&name);
                } else if new_head != head {
                    map.insert(name, new_head);
                }
            } else {
                entries.retain(|e| !(e.name == name && e.sym == sym));
            }
        }
    }

    /// Prepend a sub-scope to a `CompoundScope`.
    pub(crate) fn prepend_subscope(&mut self, scope: ScopeId, sub: ScopeId) {
        if let ScopeKind::Compound { sub_scopes } = &mut self.items[scope.0 as usize].kind {
            sub_scopes.insert(0, sub);
        }
    }

    /// Append a sub-scope to a `CompoundScope` (preserving declaration/FIFO order,
    /// matching `NamedImportScope.appendScope`).
    pub(crate) fn append_subscope(&mut self, scope: ScopeId, sub: ScopeId) {
        if let ScopeKind::Compound { sub_scopes } = &mut self.items[scope.0 as usize].kind {
            sub_scopes.push(sub);
        }
    }

    /// Visit all matching symbols by `name` in javac's LIFO/shadowing order without heap allocation.
    pub(crate) fn for_each_by_name(&self, scope: ScopeId, name: NameId, f: &mut impl FnMut(SymId)) {
        let mut cur = Some(scope);
        while let Some(id) = cur {
            let data = &self.items[id.0 as usize];
            match &data.kind {
                ScopeKind::Writeable { entries, by_name } => {
                    if let Some(map) = by_name {
                        let mut idx = map.get(&name).copied().unwrap_or(NO_LINK);
                        while idx != NO_LINK {
                            let e = entries[idx as usize];
                            if !e.removed {
                                f(e.sym);
                            }
                            idx = e.prev;
                        }
                    } else {
                        for e in entries.iter().rev() {
                            if !e.removed && e.name == name {
                                f(e.sym);
                            }
                        }
                    }
                }
                ScopeKind::Compound { sub_scopes } => {
                    for &sub in sub_scopes {
                        self.for_each_by_name(sub, name, f);
                    }
                }
                ScopeKind::Error => {}
            }
            cur = data.parent;
        }
    }

    /// Visit all matching symbols by `name` in this scope only (without walking parents),
    /// in javac's LIFO/shadowing order without heap allocation.
    pub(crate) fn for_each_local_by_name(
        &self,
        scope: ScopeId,
        name: NameId,
        f: &mut impl FnMut(SymId),
    ) {
        match &self.items[scope.0 as usize].kind {
            ScopeKind::Writeable { entries, by_name } => {
                if let Some(map) = by_name {
                    let mut idx = map.get(&name).copied().unwrap_or(NO_LINK);
                    while idx != NO_LINK {
                        let e = entries[idx as usize];
                        if !e.removed {
                            f(e.sym);
                        }
                        idx = e.prev;
                    }
                } else {
                    for e in entries.iter().rev() {
                        if !e.removed && e.name == name {
                            f(e.sym);
                        }
                    }
                }
            }
            ScopeKind::Compound { sub_scopes } => {
                for &sub in sub_scopes {
                    self.for_each_local_by_name(sub, name, f);
                }
            }
            ScopeKind::Error => {}
        }
    }

    /// Find the first matching symbol by `name` satisfying `pred` in javac's LIFO/shadowing order,
    /// stopping immediately without walking outer scopes or allocating.
    pub(crate) fn find_by_name(
        &self,
        scope: ScopeId,
        name: NameId,
        pred: &mut impl FnMut(SymId) -> bool,
    ) -> Option<SymId> {
        let mut cur = Some(scope);
        while let Some(id) = cur {
            let data = &self.items[id.0 as usize];
            match &data.kind {
                ScopeKind::Writeable { entries, by_name } => {
                    if let Some(map) = by_name {
                        let mut idx = map.get(&name).copied().unwrap_or(NO_LINK);
                        while idx != NO_LINK {
                            let e = entries[idx as usize];
                            if !e.removed && pred(e.sym) {
                                return Some(e.sym);
                            }
                            idx = e.prev;
                        }
                    } else {
                        for e in entries.iter().rev() {
                            if !e.removed && e.name == name && pred(e.sym) {
                                return Some(e.sym);
                            }
                        }
                    }
                }
                ScopeKind::Compound { sub_scopes } => {
                    for &sub in sub_scopes {
                        if let Some(found) = self.find_by_name(sub, name, pred) {
                            return Some(found);
                        }
                    }
                }
                ScopeKind::Error => {}
            }
            cur = data.parent;
        }
        None
    }

    /// Look up all matching symbols by `name` in javac's LIFO/shadowing order (walking parents / sub-scopes).
    pub(crate) fn get_symbols_by_name(&self, scope: ScopeId, name: NameId) -> Vec<SymId> {
        let mut out = Vec::new();
        self.for_each_by_name(scope, name, &mut |sym| out.push(sym));
        out
    }

    /// Find the first matching symbol by name (`Scope.findFirst`).
    pub(crate) fn find_first(&self, scope: ScopeId, name: NameId) -> Option<SymId> {
        let mut cur = Some(scope);
        while let Some(id) = cur {
            let data = &self.items[id.0 as usize];
            match &data.kind {
                ScopeKind::Writeable { entries, by_name } => {
                    if let Some(map) = by_name {
                        let mut idx = map.get(&name).copied().unwrap_or(NO_LINK);
                        while idx != NO_LINK {
                            let e = entries[idx as usize];
                            if !e.removed {
                                return Some(e.sym);
                            }
                            idx = e.prev;
                        }
                    } else {
                        for e in entries.iter().rev() {
                            if !e.removed && e.name == name {
                                return Some(e.sym);
                            }
                        }
                    }
                }
                ScopeKind::Compound { sub_scopes } => {
                    for &sub in sub_scopes {
                        if let Some(found) = self.find_first(sub, name) {
                            return Some(found);
                        }
                    }
                }
                ScopeKind::Error => {}
            }
            cur = data.parent;
        }
        None
    }

    /// Iterate all symbols in this scope (without walking parents), in insertion order.
    pub(crate) fn local_symbols(&self, scope: ScopeId) -> Vec<SymId> {
        match &self.items[scope.0 as usize].kind {
            ScopeKind::Writeable { entries, .. } => entries
                .iter()
                .filter(|e| !e.removed)
                .map(|e| e.sym)
                .collect(),
            ScopeKind::Compound { sub_scopes } => {
                let mut out = Vec::new();
                for &sub in sub_scopes {
                    out.extend(self.local_symbols(sub));
                }
                out
            }
            ScopeKind::Error => Vec::new(),
        }
    }
}

impl Index<ScopeId> for ScopeArena {
    type Output = ScopeData;

    fn index(&self, id: ScopeId) -> &Self::Output {
        &self.items[id.0 as usize]
    }
}

impl IndexMut<ScopeId> for ScopeArena {
    fn index_mut(&mut self, id: ScopeId) -> &mut Self::Output {
        &mut self.items[id.0 as usize]
    }
}
