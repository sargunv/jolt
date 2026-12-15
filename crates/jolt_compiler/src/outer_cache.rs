/*
 * Copyright (c) 1999, 2025, Oracle and/or its affiliates. All rights reserved.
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

//! Lower's synthetic static classes belong to a single outermost type.
//! An enum keeps the first holder that acquired its runtime mapping.
//! Interface assertions start a fresh holder, also used by later mappings.
use crate::{declarations::Declaration, enum_mapping::EnumMappings, symbols::Symbols};
use jolt_classfile::{MemberClass, access};

#[derive(Default)]
pub(super) struct OuterCache {
    /// Attr and Flow check constant-dead arms. Lower omits their synthetic
    /// members, which would otherwise run unwanted class initializers.
    pub(super) pruned: bool,
    next: usize,
    holders: Vec<Holder>,
}

struct Holder {
    name: String,
    assertions: Option<u16>,
    mappings: EnumMappings,
}

impl Symbols<'_> {
    pub(super) fn begin_cache(&mut self, host: &Declaration<'_>) {
        self.outer_cache = OuterCache::default();
        if host.unit.lexical.may_need_cache {
            self.outer_cache.next = host.last_anonymous_index(self);
        }
    }

    fn new_holder(&mut self, class: &str, assertions: Option<u16>) -> usize {
        let name = loop {
            self.outer_cache.next += 1;
            let name = format!("{}${}", self.nest_host(class), self.outer_cache.next);
            if !self.source.contains_key(&name) {
                break name;
            }
        };
        let index = self.outer_cache.holders.len();
        self.outer_cache.holders.push(Holder {
            name,
            assertions,
            mappings: EnumMappings::default(),
        });
        index
    }

    pub(super) fn assertion_holder(&mut self, class: &str, line: u16) -> String {
        if let Some(holder) = self.outer_cache.holders.last()
            && holder.assertions.is_some()
        {
            return holder.name.clone();
        }
        let index = self.new_holder(class, Some(line));
        self.outer_cache.holders[index].name.clone()
    }

    pub(super) fn enum_holder(&mut self, class: &str, owner: &str) -> (&str, &mut EnumMappings) {
        // There are at most two holders. An interface assertion can
        // introduce a second one after a switch has acquired the first.
        let holders = &self.outer_cache.holders;
        let index = match holders.len() {
            0 => self.new_holder(class, None),
            2 if !holders[0].mappings.contains(owner) => 1,
            _ => 0,
        };
        let holder = &mut self.outer_cache.holders[index];
        (&holder.name, &mut holder.mappings)
    }

    pub(super) fn emit_cache(&mut self, host: &Declaration<'_>) {
        let source = host
            .unit
            .source
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        for i in (0..self.outer_cache.holders.len()).rev() {
            let holder = &mut self.outer_cache.holders[i];
            let name = holder.name.clone();
            let assertions = holder.assertions;
            let mappings = std::mem::take(&mut holder.mappings);
            let out = mappings.emit(&name, &host.name, source, assertions);
            self.generated.push(crate::declarations::Generated {
                name,
                out,
                site: host.header.node.id(),
                constructor: crate::body::ConstructorReturn::Explicit,
                methods: Vec::new(),
            });
        }
    }

    pub(super) fn member_class(
        &mut self,
        name: &str,
    ) -> std::result::Result<Option<MemberClass>, jolt_classfile::Error> {
        if self.outer_cache.holders.iter().any(|h| h.name == name) {
            return Ok(Some(MemberClass {
                owner: String::new(),
                simple: String::new(),
                flags: access::STATIC | access::SYNTHETIC,
                local: true,
            }));
        }
        if let Some(local) = self.local_types.get(name) {
            return Ok(Some(MemberClass {
                owner: local.owner.clone(),
                simple: local.simple.clone(),
                flags: self.source[name].access & !access::SUPER,
                local: !local.member,
            }));
        }
        let class = if let Some(class) = self.source.get(name) {
            Some(class)
        } else {
            self.path
                .lookup(name)
                .map_err(|e| jolt_classfile::Error::Invalid(format!("reading {name}: {e}")))?
        };
        Ok(class.and_then(|c| {
            c.member_of.as_ref().map(|(owner, simple)| MemberClass {
                owner: owner.clone(),
                simple: simple.clone(),
                flags: c.access & !access::SUPER,
                local: false,
            })
        }))
    }
}
