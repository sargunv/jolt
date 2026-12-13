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

//! Compilation-unit and lexical lookup (JLS §§6.4–6.5, 7.5). Resolve
//! imports against packages and canonical names, never other imports.
//! Members can be inherited, so check static imports after member entry.
use crate::{
    Diagnostic, Node, Required, Result,
    declarations::{Declaration, Unit},
    error,
    expression::Receiver,
    symbols::{Resolved, Symbols, package, qualified},
    unsupported,
};
use jolt_classfile::access;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct Imports {
    types: HashMap<String, (String, usize)>,
    stars: Vec<StarImport>,
    module_packages: Vec<String>,
    statics: Vec<StaticImport>,
}

/// Scope.StarImportScope combines all on-demand imports into one scope,
/// preserving the relative order of package, type and static imports.
enum StarImport {
    Package(String),
    Member(String),
    Static(usize),
}

impl Imports {
    pub(super) fn completions(&self) -> impl Iterator<Item = &str> {
        self.statics.iter().map(|import| import.owner.as_str())
    }

    // NamedImportScope appends each import. StarImportScope prepends
    // each distinct scope, so the last new wildcard is searched first.
    fn static_imports<'a>(
        &'a self,
        name: &'a str,
        wildcard: bool,
    ) -> impl Iterator<Item = &'a StaticImport> {
        let (named, stars) = if wildcard {
            (&[][..], self.stars.as_slice())
        } else {
            (self.statics.as_slice(), &[][..])
        };
        named
            .iter()
            .filter(move |i| i.member.as_deref() == Some(name))
            .chain(stars.iter().rev().filter_map(|star| match star {
                StarImport::Static(index) => Some(&self.statics[*index]),
                _ => None,
            }))
    }
}

struct StaticImport {
    index: usize,
    owner: String,
    member: Option<String>,
}

fn visible(flags: u16, owner: &str, unit: &Unit<'_>) -> bool {
    flags & access::PRIVATE == 0 && (flags & access::PUBLIC != 0 || package(owner) == unit.package)
}

impl Symbols<'_> {
    fn merge_type(
        &mut self,
        found: &mut Option<String>,
        candidate: String,
        name: &str,
        at: Node<'_>,
    ) -> Result<()> {
        if let Some(old) = found
            && old != &candidate
        {
            return Err(self.ambiguous_type(at, name, old, &candidate)?);
        }
        *found = Some(candidate);
        Ok(())
    }

    // Once a prefix denotes a type, the rest must name its direct
    // members. A class with the same name as a package shadows it.
    fn canonical(
        &mut self,
        unit: &Unit<'_>,
        name: &str,
        import: j::ImportDeclaration<'_>,
    ) -> Result<Option<String>> {
        let at = import.syntax();
        let mut ty = None;
        // The first segment can only be a package. Retain the corresponding
        // source segment for diagnostics on each type in a nested import.
        let j::NameSyntax::QualifiedName(path) = import.name().at(at)? else {
            return Ok(None);
        };
        let mut segments = path
            .remaining_segments()
            .at(at)?
            .elements()
            .filter_map(crate::item);
        let ends = name.match_indices('/').map(|(i, _)| i).chain([name.len()]);
        for end in ends.skip(1) {
            let segment = segments.next().at(at)?;
            let prefix = &name[..end];
            let next = if let Some(owner) = ty.as_deref() {
                let simple = prefix.rsplit('/').next().at(at)?;
                self.get(owner, at)?
                    .member_types
                    .iter()
                    .find(|(n, _)| n == simple)
                    .map(|(_, member)| member.clone())
                    .ok_or_else(|| error(at, format!("cannot resolve member type {prefix}")))?
            } else if let Some(c) = self.visible_class(prefix, at)? {
                if c.enclosing_class.is_some() || c.access & access::STATIC != 0 {
                    return Err(error(at, format!("expected canonical name for {prefix}")));
                }
                prefix.to_owned()
            } else {
                continue;
            };
            self.check_type_access(unit, &next, at)?;
            let class = self.get(&next, at)?;
            if class.proprietary || class.deprecation.is_some() {
                // TypeEnter.doImport attributes the qualifier independently.
                // Only the final name in a single-type import suppresses
                // deprecation checks. Proprietary API warnings still apply.
                let qualifier = end != name.len()
                    || import.static_keyword().is_some()
                    || import.star().is_some();
                let dot = segment.identifier().at(at)?.prev().at(at)?;
                crate::diagnostic::lint::import(
                    unit,
                    self,
                    &next,
                    dot.text_range().start(),
                    qualifier,
                    at,
                )?;
            }
            ty = Some(next);
        }
        Ok(ty)
    }

    /// A top-level type and a subpackage cannot share a name (§7.6).
    /// Report the conflicting source declaration when both are in the
    /// batch. A binary conflict can only be diagnosed at the package.
    pub(super) fn check_package(
        &mut self,
        unit: &Unit<'_>,
        classes: &[Declaration<'_>],
    ) -> std::result::Result<(), Diagnostic> {
        let Some(at) = unit.package_site else {
            return Ok(());
        };
        let report = |mut e: crate::Error| {
            if let Some(keyword) = jolt_java_syntax::PackageDeclaration::cast(at)
                .and_then(jolt_java_syntax::PackageDeclaration::package_keyword)
            {
                e.offset = keyword.text_range().start();
            }
            unit.source.diagnostic(e)
        };
        let pkg = &unit.package;
        if self
            .path
            .exported_package(pkg)
            .map_err(|e| report(unsupported(at, format!("reading package {pkg}: {e}"))))?
        {
            return Err(report(error(
                at,
                format!(
                    "package {} belongs to another readable module",
                    pkg.replace('/', ".")
                ),
            )));
        }
        // The first segment cannot conflict with an unnamed-package type.
        for end in pkg
            .match_indices('/')
            .map(|(i, _)| i)
            .chain([pkg.len()])
            .skip(1)
        {
            let prefix = &pkg[..end];
            if self.visible_class(prefix, at).map_err(report)?.is_none() {
                continue;
            }
            if (!unit.classes.is_empty() || unit.source.path.ends_with("package-info.java"))
                && let Some(class) = classes
                    .iter()
                    .find(|d| d.header.outer.is_none() && d.name == prefix)
            {
                return Err(class.unit.source.diagnostic(error(
                    class.header.node,
                    format!("type clashes with package {}", prefix.replace('/', ".")),
                )));
            }
            return Err(report(error(
                at,
                format!("package clashes with class {prefix}"),
            )));
        }
        Ok(())
    }

    pub(super) fn enter_imports(
        &mut self,
        unit: &Unit<'_>,
        packages: &HashSet<&str>,
    ) -> Result<()> {
        let mut imports = Imports::default();
        imports.stars.push(StarImport::Package("java/lang".into()));
        let mut scopes = HashSet::new();
        let mut modules = Vec::new();
        if let Some(header) = unit.classes.first()
            && jolt_java_syntax::CompilationUnit::cast(header.node).is_some()
        {
            modules.push(("java.base".to_owned(), header.node));
        }
        for (index, import) in unit.imports.iter().enumerate() {
            let at = import.syntax();
            let name = qualified(import.name().at(at)?);
            let wildcard = import.star().is_some();
            let is_static = import.static_keyword().is_some();
            if wildcard
                && ((!is_static && name == "java/lang")
                    || !scopes.insert((is_static, name.clone())))
            {
                continue;
            }
            if import.module_keyword().is_some() {
                if import.static_keyword().is_some() {
                    return Err(error(at, "static module import"));
                }
                modules.push((name.replace('/', "."), at));
            } else if import.static_keyword().is_some() {
                let (ty, member) = if wildcard {
                    (name.as_str(), None)
                } else {
                    let (ty, member) = name.rsplit_once('/').at(at)?;
                    (ty, Some(member.to_owned()))
                };
                let owner = self
                    .canonical(unit, ty, *import)?
                    .ok_or_else(|| error(at, format!("cannot find class {ty}")))?;
                if wildcard {
                    imports
                        .stars
                        .push(StarImport::Static(imports.statics.len()));
                }
                imports.statics.push(StaticImport {
                    index,
                    owner,
                    member,
                });
            } else if let Some(ty) = self.canonical(unit, &name, *import)? {
                if wildcard {
                    imports.stars.push(StarImport::Member(ty));
                } else {
                    let simple = name.rsplit('/').next().at(at)?;
                    if unit.classes.iter().any(|h| {
                        h.outer.is_none() && h.name == simple && unit.qualify(simple) != ty
                    }) || imports.types.get(simple).is_some_and(|(old, _)| old != &ty)
                    {
                        return Err(error(at, format!("conflicting import for {simple}")));
                    }
                    imports
                        .types
                        .entry(simple.to_owned())
                        .or_insert((ty, index));
                }
            } else if wildcard
                && (packages.contains(name.as_str())
                    || self
                        .path
                        .visible_package(&name)
                        .map_err(|e| unsupported(at, format!("reading package {name}: {e}")))?)
            {
                imports.stars.push(StarImport::Package(name));
            } else {
                return Err(error(at, format!("cannot resolve import {name}")));
            }
        }
        if !modules.is_empty() {
            imports.module_packages = crate::modules::imported(self.path, self.readable, modules)?;
        }
        let _ = unit.bindings.set(imports);
        Ok(())
    }

    fn imported_member_type(
        &mut self,
        unit: &Unit<'_>,
        owner: &str,
        name: &str,
        only_static: bool,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        // An ordinary on-demand import requires canonical names (JLS
        // §7.5.2). Static imports may also select inherited members.
        let member = if only_static {
            self.member_type_name(owner, name, at)?
        } else {
            self.get(owner, at)?
                .member_types
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, binary)| binary.clone())
        };
        let Some(member) = member else {
            return Ok(None);
        };
        let Some(class) = self.visible_class(&member, at)? else {
            return Ok(None);
        };
        let flags = class.access;
        Ok(
            (visible(flags, &member, unit) && (!only_static || flags & access::STATIC != 0))
                .then_some(member),
        )
    }

    // Resolve.findType rejects an unqualified inner type in a static
    // context only when both the lookup class and the declaring outer
    // class are parameterized.
    fn check_static_type(
        &mut self,
        member: &str,
        scope: &str,
        at: Node<'_>,
        in_scope: impl Fn(&Node<'_>) -> bool,
    ) -> Result<()> {
        if let Some(outer) = self.get(member, at)?.enclosing_class.clone()
            && self.raw_member(scope, &[], None, at)?
            && (scope == outer || self.raw_member(&outer, &[], None, at)?)
            && std::iter::successors(at.parent(), |n| n.parent())
                .take_while(in_scope)
                .any(crate::generics::static_boundary)
        {
            let symbol = crate::diagnostic::symbol::class_name(member, at, self);
            let head = j::ClassType::cast(at)
                .and_then(j::ClassType::segments)
                .map_or(at, AstNode::syntax);
            return Err(crate::diagnostic::static_reference(head, "class", symbol));
        }
        Ok(())
    }

    pub(super) fn simple_type(
        &mut self,
        unit: &Unit<'_>,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        let imports = unit.bindings.get().at(at)?;
        if let Some(local) = self.local_type_name(name, at)? {
            if let Some(entry) = self.local_types.get(&local)
                && entry.member
                && let Some(parent) = self.local_types.get(&entry.owner)
            {
                let site = parent.site;
                self.check_static_type(&local, &entry.owner.clone(), at, |n| n.id() != site)?;
            }
            return Ok(Some(local));
        }
        if let Some(nested) = unit.nested(self, name, at)? {
            self.check_static_type(&nested.binary, nested.scope, at, |n| {
                nested.body.start() <= n.text_range().start()
                    && n.text_range().end() <= nested.body.end()
            })?;
            return Ok(Some(nested.binary));
        }
        let mut found = imports.types.get(name).map(|(ty, _)| ty.clone());
        for import in imports.static_imports(name, false) {
            if let Some(ty) = self.imported_member_type(unit, &import.owner, name, true, at)? {
                self.merge_type(&mut found, ty, name, at)?;
            }
        }
        if found.is_some() {
            return Ok(found);
        }
        let local = unit.qualify(name);
        if self.top_level(&local, at)?.is_some() {
            self.check_type_access(unit, &local, at)?;
            return Ok(Some(local));
        }
        for scope in imports.stars.iter().rev() {
            let candidate = match scope {
                StarImport::Package(pkg) => {
                    let full = format!("{pkg}/{name}");
                    self.top_level(&full, at)?
                        .filter(|class| class.access & access::PUBLIC != 0)
                        .map(|_| full)
                }
                StarImport::Member(owner) => {
                    self.imported_member_type(unit, owner, name, false, at)?
                }
                StarImport::Static(index) => {
                    let owner = &imports.statics[*index].owner;
                    self.imported_member_type(unit, owner, name, true, at)?
                }
            };
            if let Some(ty) = candidate {
                self.merge_type(&mut found, ty, name, at)?;
            }
        }
        // Ordinary on-demand imports shadow module imports (JLS §6.4.1).
        if found.is_none() {
            for pkg in &imports.module_packages {
                let full = format!("{pkg}/{name}");
                if let Some(class) = self.top_level(&full, at)?
                    && class.access & access::PUBLIC != 0
                {
                    self.merge_type(&mut found, full, name, at)?;
                }
            }
        }
        Ok(found)
    }

    pub(super) fn check_imports(&mut self, unit: &Unit<'_>) -> Result<()> {
        let Some(imports) = unit.bindings.get() else {
            return Ok(());
        };
        for import in &imports.statics {
            let owner = &import.owner;
            let at = unit.imports[import.index].syntax();
            if let Some(name) = &import.member {
                if let Some(ty) = self.imported_member_type(unit, owner, name, true, at)? {
                    if unit
                        .classes
                        .iter()
                        .any(|h| h.outer.is_none() && h.name == name)
                    {
                        return Err(error(at, format!("conflicting import for {name}")));
                    }
                    // Static imports resolve after ordinary ones. Diagnose
                    // the later declaration regardless of resolution order.
                    if let Some((old, index)) = imports.types.get(name)
                        && old != &ty
                    {
                        let later = unit.imports[import.index.max(*index)].syntax();
                        return Err(error(later, format!("conflicting import for {name}")));
                    }
                    continue;
                }
                let found = self.hierarchy(owner, at, |c| {
                    let methods = c
                        .methods
                        .iter()
                        .filter(|_| c.name == *owner || c.access & access::INTERFACE == 0);
                    c.fields.iter().chain(methods).any(|m| {
                        m.name == *name
                            && m.access & access::STATIC != 0
                            && visible(m.access, &c.name, unit)
                    })
                })?;
                if !found {
                    return Err(error(at, format!("cannot import static member {name}")));
                }
            }
        }
        Ok(())
    }

    fn lexical_owner(&self, caller: &str) -> Option<String> {
        self.nests.get(caller).map(|n| n.owner.clone())
    }

    pub(super) fn simple_field(
        &mut self,
        unit: &Unit<'_>,
        caller: &str,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<Resolved>> {
        Ok(self
            .lexical_field(unit, caller, name, at)?
            .map(|(field, _)| field))
    }

    pub(super) fn lexical_field(
        &mut self,
        unit: &Unit<'_>,
        caller: &str,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<(Resolved, Receiver)>> {
        if let Some(r) = self.field(caller, caller, name, false, at)? {
            return Ok(Some((r, Receiver::Implicit)));
        }
        self.local_types.check_static_reference(caller, name, at)?;
        let mut outer = self.lexical_owner(caller);
        while let Some(owner) = outer {
            // A protected field inherited by the enclosing subclass is
            // accessible through that subclass (§6.6.2.1).
            if let Some(r) = self.field(&owner, &owner, name, false, at)? {
                return Ok(Some((r, Receiver::Enclosing(owner))));
            }
            self.local_types.check_static_reference(&owner, name, at)?;
            outer = self.lexical_owner(&owner);
        }
        let imports = unit.bindings.get().at(at)?;
        if imports.statics.is_empty() {
            return Ok(None);
        }
        let mut found: Option<(Resolved, Receiver)> = None;
        for wildcard in [false, true] {
            for import in imports.static_imports(name, wildcard) {
                let owner = &import.owner;
                if let Some(field) = self.find_field(owner, name, at)?
                    && field.member.access & access::STATIC != 0
                    && visible(field.member.access, &field.owner, unit)
                {
                    if let Some((other, _)) = &found {
                        if other.owner != field.owner {
                            return Err(crate::diagnostic::ambiguous_field(
                                at,
                                name,
                                &other.owner,
                                &field.owner,
                                self,
                            ));
                        }
                        // Scope.getOrigin keeps the first import that
                        // contributes this declaration for binary linkage.
                        continue;
                    }
                    found = Some((field, Receiver::Type(owner.clone())));
                }
            }
            if found.is_some() {
                break;
            }
        }
        Ok(found)
    }

    pub(super) fn lexical_method(
        &mut self,
        unit: &Unit<'_>,
        caller: &str,
        name: &str,
        at: Node<'_>,
    ) -> Result<Receiver> {
        let imports = unit.bindings.get().at(at)?;
        let mut outer = self.lexical_owner(caller);
        if imports.statics.is_empty() && outer.is_none()
            || self.hierarchy(caller, at, |c| {
                c.methods
                    .iter()
                    .any(|m| m.name == name && Self::method_visible_on(caller, c, m))
            })?
        {
            return Ok(Receiver::Implicit);
        }
        while let Some(owner) = outer {
            if self.hierarchy(&owner, at, |c| {
                c.methods
                    .iter()
                    .any(|m| m.name == name && Self::method_visible_on(&owner, c, m))
            })? {
                return Ok(Receiver::Enclosing(owner));
            }
            outer = self.lexical_owner(&owner);
        }
        // The same method can be inherited through multiple imports.
        // Deduplicate declarations, not signatures: two unrelated owners
        // with an identical applicable method make the call ambiguous.
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        for wildcard in [false, true] {
            for import in imports.static_imports(name, wildcard) {
                let owner = &import.owner;
                let mut hidden = HashSet::new();
                self.hierarchy(owner, at, |c| {
                    let interface = c.access & access::INTERFACE != 0;
                    if !interface || c.name == *owner {
                        for m in &c.methods {
                            if m.name == name
                                && m.access & (access::STATIC | access::BRIDGE) == access::STATIC
                                && visible(m.access, &c.name, unit)
                                && hidden.insert(crate::validate::key(m).1.to_owned())
                                && seen.insert((c.name.clone(), m.descriptor.clone()))
                            {
                                // Resolve.findFun links inherited statics
                                // through the type named by the import.
                                candidates.push(Resolved {
                                    recovered: false,
                                    owner: owner.clone(),
                                    member: m.clone(),
                                    interface,
                                });
                            }
                        }
                    }
                    false
                })?;
            }
            if !candidates.is_empty() {
                return Ok(Receiver::Imported(candidates));
            }
        }
        Ok(Receiver::Implicit)
    }
}
