/*
 * Copyright (c) 1999, 2024, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 *
 * This code is distributed in the hope that it will be useful, but WITHOUT
 * ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or
 * FITNESS FOR A PARTICULAR PURPOSE.  See the GNU General Public License
 * version 2 for more details (a copy is included in the LICENSE file that
 * accompanied this code).
 *
 * You should have received a copy of the GNU General Public License version
 * 2 along with this work; if not, write to the Free Software Foundation,
 * Inc., 51 Franklin St, Fifth Floor, Boston, MA 02110-1301 USA.
 *
 * Please contact Oracle, 500 Oracle Parkway, Redwood Shores, CA 94065 USA
 * or visit www.oracle.com if you need additional information or have any
 * questions.
 */
// Modified for Jolt on 2026-12-12. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Nested classes referenced by a class file (JVMS §4.7.6).
use super::{Nest, Pool, Result, annotations, count, u2};
use hashbrown::HashSet;

/// The class's own `InnerClasses` entry identifies its owner and simple name.
/// A static member has a declaring class even without an enclosing instance.
pub struct MemberClass {
    pub owner: String,
    pub simple: String,
    pub flags: u16,
}

pub(super) fn write(
    out: &mut Vec<u8>,
    pool: &mut Pool,
    nest: Option<Nest>,
    mut resolve: impl FnMut(&str) -> Result<Option<MemberClass>>,
) -> Result<u16> {
    let mut entries = nest.map_or_else(Vec::new, |n| n.members);
    let mut seen: HashSet<_> = entries.iter().map(|entry| entry.0.clone()).collect();
    for mut name in std::mem::take(&mut pool.referenced) {
        let start = entries.len();
        while name.contains('$') && !seen.contains(&name) {
            seen.insert(name.clone());
            let Some(member) = resolve(&name)? else { break };
            let owner = member.owner;
            entries.push((name, owner.clone(), member.simple, member.flags));
            name = owner;
        }
        // PoolWriter.enterInner visits owners first. The visited set also
        // terminates malformed cycles in classpath metadata.
        entries[start..].reverse();
    }
    if entries.is_empty() {
        return Ok(0);
    }
    annotations::attribute(out, pool, "InnerClasses", |out, pool| {
        u2(out, count(entries.len(), "too many nested types")?);
        for (name, owner, simple, flags) in entries {
            u2(out, pool.class(&name));
            u2(
                out,
                if owner.is_empty() || simple.is_empty() {
                    0
                } else {
                    pool.class(&owner)
                },
            );
            u2(
                out,
                if simple.is_empty() {
                    0
                } else {
                    pool.utf8(&simple)
                },
            );
            u2(out, flags);
        }
        Ok(())
    })?;
    Ok(1)
}
