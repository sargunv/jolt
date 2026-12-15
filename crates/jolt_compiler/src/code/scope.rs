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

#![expect(dead_code, reason = "complete 1:1 javac Scope.java arena representation")]

use std::fmt;
use std::ops::{Index, IndexMut};

use crate::code::SymId;
use crate::util::NameId;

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

#[derive(Debug, Clone)]
pub(crate) enum ScopeKind {
    /// `WriteableScope` / `ScopeImpl`: mutable lexical or member scope.
    Writeable {
        /// Ordered list of all symbols entered in this scope (reverse order matches javac's `elems` head list).
        entries: Vec<(NameId, SymId)>,
        /// Fast lookup by name -> indices into `entries` (in insertion order; iterate `.rev()` for javac's shadowing order).
        by_name: hashbrown::HashMap<NameId, Vec<usize>>,
    },
    /// `NamedImportScope` / `StarImportScope` / `CompoundScope`: delegates to sub-scopes.
    Compound {
        sub_scopes: Vec<ScopeId>,
    },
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
                by_name: hashbrown::HashMap::new(),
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
            let idx = entries.len();
            entries.push((name, sym));
            by_name.entry(name).or_default().push(idx);
        }
    }

    /// Enter `sym` only if not already present in this scope (`enterIfAbsent`).
    pub(crate) fn enter_if_absent(&mut self, scope: ScopeId, name: NameId, sym: SymId) {
        if let ScopeKind::Writeable { entries, by_name } = &mut self.items[scope.0 as usize].kind {
            if let Some(list) = by_name.get(&name)
                && list.iter().any(|&i| entries[i].1 == sym)
            {
                return;
            }
            let idx = entries.len();
            entries.push((name, sym));
            by_name.entry(name).or_default().push(idx);
        }
    }

    /// Remove `sym` from a `WriteableScope` (`WriteableScope.remove`).
    pub(crate) fn remove(&mut self, scope: ScopeId, name: NameId, sym: SymId) {
        if let ScopeKind::Writeable { entries, by_name } = &mut self.items[scope.0 as usize].kind
            && let Some(list) = by_name.get_mut(&name)
        {
            list.retain(|&i| entries[i].1 != sym);
        }
    }

    /// Append a sub-scope to a `CompoundScope`.
    pub(crate) fn prepend_subscope(&mut self, scope: ScopeId, sub: ScopeId) {
        if let ScopeKind::Compound { sub_scopes } = &mut self.items[scope.0 as usize].kind {
            sub_scopes.insert(0, sub);
        }
    }

    /// Look up all matching symbols by `name` in javac's LIFO/shadowing order (walking parents / sub-scopes).
    pub(crate) fn get_symbols_by_name(&self, scope: ScopeId, name: NameId) -> Vec<SymId> {
        let mut out = Vec::new();
        self.collect_by_name(scope, name, &mut out);
        out
    }

    fn collect_by_name(&self, scope: ScopeId, name: NameId, out: &mut Vec<SymId>) {
        let mut cur = Some(scope);
        while let Some(id) = cur {
            let data = &self.items[id.0 as usize];
            match &data.kind {
                ScopeKind::Writeable { entries, by_name } => {
                    if let Some(indices) = by_name.get(&name) {
                        for &idx in indices.iter().rev() {
                            out.push(entries[idx].1);
                        }
                    }
                }
                ScopeKind::Compound { sub_scopes } => {
                    for &sub in sub_scopes {
                        self.collect_by_name(sub, name, out);
                    }
                }
                ScopeKind::Error => {}
            }
            cur = data.parent;
        }
    }

    /// Find the first matching symbol by name (`Scope.findFirst`).
    pub(crate) fn find_first(&self, scope: ScopeId, name: NameId) -> Option<SymId> {
        let mut cur = Some(scope);
        while let Some(id) = cur {
            let data = &self.items[id.0 as usize];
            match &data.kind {
                ScopeKind::Writeable { entries, by_name } => {
                    if let Some(indices) = by_name.get(&name)
                        && let Some(&idx) = indices.last()
                    {
                        return Some(entries[idx].1);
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
            ScopeKind::Writeable { entries, by_name } => {
                // Respect removals via `by_name`
                entries
                    .iter()
                    .enumerate()
                    .filter(|(idx, (name, _))| {
                        by_name
                            .get(name)
                            .is_some_and(|list| list.contains(idx))
                    })
                    .map(|(_, &(_, sym))| sym)
                    .collect()
            }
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
