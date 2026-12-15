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

//! Block-scoped classes and interfaces (JLS §14.3). A binary name lives
//! for the nest. A source name lives only from its declaration to the end
//! of its block, including within nested method and initializer bodies.
use crate::{
    Node, Required, Result,
    anonymous::Capture,
    body::Body,
    declarations::{Declaration, Header},
    error, literals,
    symbols::Symbols,
    types::Ty,
};
use jolt_classfile::{Field, Kind, access as a};
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, NodeId, TextSize};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Default)]
pub(super) struct LocalTypes {
    pub(super) entries: HashMap<String, LocalClass>,
    scopes: HashMap<String, HashMap<NodeId, Binding>>,
    /// Body and record component scopes with potential inherited types.
    inherited: HashMap<NodeId, String>,
    /// Reads of blank final fields by anonymous instance initializers.
    /// Each enclosing constructor reaches the site with its own flow state.
    pub final_reads: HashMap<NodeId, Vec<(String, NodeId)>>,
}

struct Binding {
    start: TextSize,
    binary: String,
}

pub(super) struct LocalClass {
    pub site: NodeId,
    pub simple: String,
    pub owner: String,
    pub member: bool,
    pub method: Option<(String, String)>,
    pub captures: Arc<[Capture]>,
    /// Enclosing variables hidden behind a static boundary. They still
    /// shadow fields of the enclosing class, but need no constructor slot.
    pub inaccessible: HashSet<String>,
}

impl LocalTypes {
    pub(super) fn has_bindings(&self) -> bool {
        !self.scopes.is_empty()
    }

    pub(super) fn get(&self, owner: &str) -> Option<&LocalClass> {
        self.entries.get(owner)
    }

    pub(super) fn check_static_reference(
        &self,
        owner: &str,
        name: &str,
        at: Node<'_>,
    ) -> Result<()> {
        if self
            .get(owner)
            .is_some_and(|c| c.inaccessible.contains(name))
        {
            return Err(crate::diagnostic::static_reference(
                at,
                "variable",
                name.into(),
            ));
        }
        Ok(())
    }

    pub(super) fn register_captures(&mut self, decl: &Declaration<'_>) -> Result<()> {
        if decl.captures.iter().any(|c| c.constant.is_none()) {
            self.entries
                .get_mut(&decl.name)
                .at(decl.header.node)?
                .captures = decl
                .captures
                .iter()
                .filter(|c| c.constant.is_none())
                .cloned()
                .collect();
        }
        Ok(())
    }

    pub(super) fn is_capturing(&self, owner: &str) -> bool {
        self.get(owner).is_some_and(|c| !c.captures.is_empty())
    }

    fn binding(&self, name: &str, scope: NodeId, at: TextSize) -> Option<&str> {
        let binding = self.scopes.get(name)?.get(&scope)?;
        (binding.start <= at).then_some(&binding.binary)
    }

    pub(super) fn resolve(&self, name: &str, at: Node<'_>) -> Option<&str> {
        if !self.scopes.contains_key(name) {
            return None;
        }
        std::iter::successors(Some(at), |n| n.parent())
            .find_map(|scope| self.binding(name, scope.id(), at.text_range().start()))
    }
}

impl Symbols<'_> {
    /// A local type can inherit a member with the same simple name as
    /// a local or member type in an enclosing scope. Search inside out.
    pub(super) fn local_type_name(&mut self, name: &str, at: Node<'_>) -> Result<Option<String>> {
        if self.local_types.inherited.is_empty() {
            return Ok(self.local_types.resolve(name, at).map(str::to_owned));
        }
        for scope in std::iter::successors(Some(at), |n| n.parent()) {
            if let Some(local) = self
                .local_types
                .binding(name, scope.id(), at.text_range().start())
            {
                return Ok(Some(local.to_owned()));
            }
            if let Some(owner) = self.local_types.inherited.get(&scope.id()).cloned()
                && let Some(member) = self.member_type_name(&owner, name, at)?
            {
                return Ok(Some(member));
            }
        }
        Ok(None)
    }

    /// A member of a local or anonymous class nested within a generic
    /// instance has a dotted signature suffix (JVMS §4.7.9.1). The local
    /// class itself keeps its binary name, even in a generic method.
    pub(super) fn local_member_owner(&self, member: &str, outer: &str, at: Node<'_>) -> Option<Ty> {
        let entry = self.local_types.get(member)?;
        if !entry.member || self.local_types.resolve(&entry.simple, at) != Some(member) {
            return None;
        }
        let mut enclosing = outer;
        loop {
            if self.type_parameters.contains_key(enclosing) {
                // Anonymous receivers keep the generic enclosing instance
                // for method lookup, but signatures name their binary class.
                if self.local_types.get(outer)?.simple.is_empty() {
                    return Some(Ty::Class(outer.into()));
                }
                return Some(self.implicit_type(outer));
            }
            enclosing = self.source.get(enclosing)?.enclosing_class.as_deref()?;
        }
    }
}

impl<'s> Body<'s, '_, '_> {
    /// The receiver of a constructor prologue is uninitialized. A class
    /// declared there can still capture its enclosing instance (JLS §8.8.7).
    pub(super) fn local_enclosing_instance(&self) -> Option<String> {
        if self.is_static() {
            None
        } else if self.early_receiver() {
            self.symbols.source[&self.class.name]
                .enclosing_class
                .clone()
        } else {
            Some(self.class.name.clone())
        }
    }

    pub(super) fn local_type(&mut self, local: j::LocalTypeDeclaration<'s>) -> Result<()> {
        let unit = self.class.unit;
        let headers = unit.local_headers(local, &mut self.symbols.log)?;
        let root = headers[0];
        let at = root.node;
        let scope = std::iter::successors(at.parent(), |n| n.parent())
            .find(|&n| {
                j::BlockStatementList::cast(n).is_some()
                    || j::ConstructorBodyEntryList::cast(n).is_some()
            })
            .at(at)?;
        let owner = &self.class.name;
        if let Some(existing) = self.symbols.local_types.resolve(root.name, at)
            && let Some(info) = self.symbols.local_types.get(existing)
            && info.owner == *owner
            && !info.member
        {
            // Initializers can be compiled once per constructor.
            if info.site == at.id() {
                return Ok(());
            }
            let previous = &self.symbols.source[existing];
            let kind = crate::diagnostic::symbol::class_kind(
                previous.access,
                previous.record_components.is_some(),
            );
            let location = crate::diagnostic::symbol::local_owner(self.class, at, self.symbols);
            return Err(root.local_duplicate(kind, location));
        }
        let count = self.class.sites(self.symbols).local.get(&at.id()).at(at)?;
        let binary = format!("{owner}${count}{}", root.name);
        let mut classes = self.enter_local_family(&headers, Some(scope), &binary)?;
        self.finish_local_family(&mut classes)
    }

    pub(super) fn finish_local_family(&mut self, classes: &mut [Declaration<'s>]) -> Result<()> {
        // Anonymous roots already have the resolved base and forwarding
        // constructor from their allocation site. Their member types use
        // ordinary declaration entry, just like a named local class.
        let start = usize::from(classes[0].anonymous.is_some());
        if start < classes.len() {
            crate::enter_members(&mut classes[start..], self.symbols)?;
            crate::annotations::validate(classes)?;
        }
        for decl in classes.iter_mut() {
            if decl.attr_errors.is_empty()
                && let Err(error) = decl.validate(self.symbols)
            {
                decl.attr_errors.push(error);
            }
            if let Some(last) = decl.attr_errors.pop() {
                for issue in decl.attr_errors.drain(..) {
                    self.symbols.log.at(decl.unit.source, issue);
                }
                return Err(last);
            }
        }
        crate::validate::bridge_metadata(classes, Some(self.class), self.symbols)?;
        for i in start..classes.len() {
            let (parents, current) = classes.split_at_mut(i);
            self.prepare_captures(&mut current[0], parents)?;
        }
        // A local class's own constant fields can depend on constant
        // variables from the enclosing method, including a lambda body.
        crate::constants::fields(classes, self.symbols)?;
        let mut lowered = Vec::with_capacity(classes.len());
        for decl in classes {
            lowered.push(decl.lower(self.symbols)?);
        }
        if self.symbols.log.has_errors() {
            return Ok(());
        }
        for class in lowered {
            let file = class.local(self.symbols)?;
            self.symbols.generated.push(file);
        }
        Ok(())
    }

    /// Enter all member names before resolving the family's signatures,
    /// including forward references between member declarations.
    pub(super) fn enter_local_family(
        &mut self,
        headers: &[Header<'s>],
        scope: Option<Node<'s>>,
        binary: &str,
    ) -> Result<Vec<Declaration<'s>>> {
        let owner = &self.class.name;
        let unit = self.class.unit;
        let at = headers[0].node;
        let mut classes: Vec<Declaration<'s>> = Vec::with_capacity(headers.len());
        for &header in headers {
            let parent = header.outer.map(|i| classes[i].name.as_str());
            let name = match parent {
                Some(outer) => format!("{outer}${}", header.name),
                None => binary.to_owned(),
            };
            self.class
                .check_local_class(header, &name, &classes, self.symbols)?;
            let mut decl = Declaration::enter_as(unit, header, name.clone(), parent, self.symbols)?;
            if header.outer.is_none() {
                self.symbols.enter_nest(
                    &name,
                    owner,
                    header.source_flags & a::STATIC == 0 && self.early_receiver(),
                );
                if header.source_flags & a::STATIC == 0
                    && let Some(outer) = self.local_enclosing_instance()
                {
                    decl.is_inner = true;
                    self.symbols.source.get_mut(&name).at(at)?.enclosing_class = Some(outer);
                }
            }
            if header.parent.is_some()
                || header.interfaces.is_some()
                || header.flags & a::ENUM != 0
                || header.name.is_empty()
            {
                for region in header.member_scopes() {
                    self.symbols
                        .local_types
                        .inherited
                        .insert(region.id(), name.clone());
                }
            }
            let regions = header
                .outer
                .into_iter()
                .flat_map(|i| headers[i].member_scopes())
                .chain(scope.filter(|_| header.outer.is_none()));
            for region in regions {
                let start = if header.outer.is_some() {
                    region.text_range().start()
                } else {
                    at.text_range().start()
                };
                self.symbols
                    .local_types
                    .scopes
                    .entry(header.name.into())
                    .or_default()
                    .insert(
                        region.id(),
                        Binding {
                            start,
                            binary: name.clone(),
                        },
                    );
            }
            let method = if parent.is_some() || j::EnumConstant::cast(at).is_some() {
                None
            } else {
                self.enclosing_method(at)
            };
            self.symbols.local_types.entries.insert(
                name.clone(),
                LocalClass {
                    site: header.node.id(),
                    simple: header.name.into(),
                    owner: parent.unwrap_or(owner).into(),
                    member: parent.is_some(),
                    method,
                    captures: Arc::default(),
                    inaccessible: HashSet::new(),
                },
            );
            if (header.outer.is_some() || scope.is_some()) && header.source_flags & a::STATIC == 0 {
                self.symbols
                    .enter_local_scope(unit, &name, None, header.node)?;
            }
            classes.push(decl);
        }
        Ok(classes)
    }

    fn prepare_captures(
        &mut self,
        decl: &mut Declaration<'s>,
        parents: &[Declaration<'s>],
    ) -> Result<()> {
        let at = decl.header.node;
        if decl.header.source_flags & a::STATIC != 0 {
            // A static member only sees names captured by its enclosing
            // class. Local records, enums and interfaces start at the
            // enclosing method's scope instead (JLS §6.5.6.1).
            let mut names = HashSet::new();
            let captures = if let Some(parent) = decl.header.outer {
                &parents[parent].captures
            } else {
                names.extend(self.locals.iter().map(|l| l.name));
                &self.class.captures
            };
            names.extend(
                captures
                    .iter()
                    .filter(|c| c.lexical)
                    .map(|c| c.name.as_str()),
            );
            if !names.is_empty() {
                let class = self
                    .symbols
                    .local_types
                    .entries
                    .get_mut(&decl.name)
                    .at(at)?;
                class.inaccessible.extend(
                    crate::anonymous::free_references(self.class.unit, decl.header.members)
                        .filter(|(name, _)| names.remove(*name))
                        .map(|(name, _)| name.to_owned()),
                );
            }
            return Ok(());
        }
        if self.is_static()
            && self
                .symbols
                .local_types
                .get(&decl.parent)
                .is_some_and(|parent| {
                    parent
                        .captures
                        .iter()
                        .any(|c| c.origin != self.class.header.node.id())
                })
        {
            return Err(error(at, "no enclosing value for superclass capture"));
        }
        decl.captures = self.capture_values(decl, &decl.parent)?;
        // A member of a local class receives the same values directly.
        // Its enclosing class may shadow some of those names with fields.
        if let Some(parent) = decl.header.outer {
            decl.captures.retain(|c| {
                parents[parent]
                    .captures
                    .iter()
                    .any(|p| p.name == c.name && p.origin == c.origin)
            });
        }
        decl.check_capture_fields(&self.symbols.source[&decl.name].fields)?;
        self.symbols.local_types.register_captures(decl)?;
        let captures = &self.symbols.local_types.get(&decl.name).at(at)?.captures;
        if captures.is_empty() {
            return Ok(());
        }
        let suffix: String = captures.iter().map(|c| c.ty.descriptor()).collect();
        let class = self.symbols.source.get_mut(&decl.name).at(at)?;
        for m in &mut decl.methods {
            if m.member.name != "<init>" {
                continue;
            }
            // Reflection reports the source signature without the
            // enclosing instance or the trailing captured variables.
            m.member.signature.get_or_insert_with(|| {
                let mut signature = String::from("(");
                for (_, ty, _) in &m.params {
                    signature.push_str(&ty.signature());
                }
                signature.push_str(")V");
                signature
            });
            let descriptor = &mut m.member.descriptor;
            descriptor.insert_str(descriptor.len() - 2, &suffix);
        }
        class.methods = decl.methods.iter().map(|m| m.member.clone()).collect();
        Ok(())
    }

    /// Constructor arguments must precede any locals declared in its prologue.
    pub(super) fn reserve_captures(&mut self) -> Result<()> {
        self.capture_start = self.next_slot;
        for c in self.class.captures.iter().filter(|c| c.constant.is_none()) {
            self.temp(&c.ty, self.method.node)?;
        }
        Ok(())
    }

    /// Lower.visitMethodDefInternal places captured values immediately before
    /// `super()`, where a dispatch to an override can observe them. The check
    /// and optional store of the enclosing instance come last, after the
    /// captures. Only lowering the entire nest determines whether it is stored.
    pub(super) fn initialize_captures(&mut self) {
        let mut slot = self.capture_start;
        for c in self.class.captures.iter().filter(|c| c.constant.is_none()) {
            self.code.load(Kind::Ref, 0);
            self.code.load(c.ty.kind(), slot);
            self.code.field(
                Field::PutField,
                &self.class.name,
                &c.field,
                &c.ty.descriptor(),
            );
            slot += 1 + u16::from(c.ty.wide());
        }
        if self.class.is_inner {
            self.code.defer();
        }
    }

    pub(super) fn load_capture(&mut self, index: usize, at: Node<'_>) -> Result<()> {
        let c = &self.class.captures[index];
        if self.is_static() {
            return Err(crate::diagnostic::static_reference(
                at,
                "variable",
                c.name.clone(),
            ));
        }
        if let Some(value) = &c.constant {
            self.code.constant(literals::constant(value));
        } else if let Some(context) = self.lambda_context
            && let Some(slot) = context
                .captures
                .iter()
                .position(|c| c.source == crate::lambda::Capture::Enclosing(index))
        {
            self.code.load(c.ty.kind(), self.locals[slot].slot);
        } else if self.method.member.name == "<init>" && self.initializing.is_none() {
            // Lower.visitMethodDefInternal keeps the parameter proxies
            // active throughout the constructor. Instance initializers
            // are translated in class scope, where the fields are visible.
            let offset: u16 = self.class.captures[..index]
                .iter()
                .filter(|p| p.constant.is_none())
                .map(|p| 1 + u16::from(p.ty.wide()))
                .sum();
            self.code.load(c.ty.kind(), self.capture_start + offset);
        } else {
            self.load_this(at)?;
            self.code.field(
                Field::GetField,
                &self.class.name,
                &c.field,
                &c.ty.descriptor(),
            );
        }
        Ok(())
    }

    pub(super) fn pass_capture(&mut self, capture: &Capture, at: Node<'_>) -> Result<()> {
        if capture.origin == self.class.header.node.id()
            && let Some(local) = self.locals.iter_mut().find(|l| l.name == capture.name)
        {
            if local.ty != capture.ty {
                return Err(error(at, format!("unavailable capture {}", capture.name)));
            }

            self.code.load(local.ty.kind(), local.slot);
            return Ok(());
        }
        if let Some(index) = self
            .class
            .captures
            .iter()
            .position(|c| c.origin == capture.origin && c.name == capture.name)
        {
            return self.load_capture(index, at);
        }
        Err(error(at, format!("no enclosing value of {}", capture.name)))
    }

    pub(super) fn pass_captures(&mut self, owner: &str, at: Node<'_>) -> Result<()> {
        if let Some(local) = self.symbols.local_types.get(owner) {
            // A static method can instantiate a class capturing its own
            // locals, but cannot supply values from an enclosing method.
            if self.is_static()
                && local
                    .captures
                    .iter()
                    .any(|c| c.origin != self.class.header.node.id())
            {
                return Err(crate::diagnostic::ReceiverError::LocalInstantiation(
                    local.simple.clone(),
                )
                .at(at));
            }
            let captures = Arc::clone(&local.captures);
            for capture in captures.iter() {
                self.pass_capture(capture, at)?;
            }
        }
        Ok(())
    }
}
