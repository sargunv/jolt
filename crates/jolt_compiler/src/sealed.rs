/*
 * Copyright (c) 2003, 2025, Oracle and/or its affiliates. All rights reserved.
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

//! Permitted direct subtypes (JLS §§8.1.6 and 9.1.4). Keep declaration
//! order for reflection and index permission checks separately.
use crate::{
    Diagnostic, Node, Required, Result,
    declarations::Declaration,
    error, item,
    symbols::{Symbols, package, qualified},
    unsupported,
};
use jolt_classfile::access;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
pub(super) enum Sealing<'s> {
    Ordinary,
    Sealed(Option<j::PermitsClause<'s>>),
    NonSealed,
}

impl Sealing<'_> {
    pub(super) fn set(&mut self, modifier: Self, at: Node<'_>) -> Result<()> {
        if !matches!(self, Self::Ordinary) {
            return Err(error(at, "duplicate or conflicting sealing modifiers"));
        }
        *self = modifier;
        Ok(())
    }
}

fn explicit(
    decl: &Declaration<'_>,
    clause: j::PermitsClause<'_>,
    symbols: &mut Symbols<'_>,
    children: &[&Declaration<'_>],
) -> Result<Vec<String>> {
    let direct: HashMap<_, _> = children
        .iter()
        .map(|child| (child.name.as_str(), *child))
        .collect();
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for name in clause
        .names()
        .at(clause.syntax())?
        .elements()
        .filter_map(item)
    {
        let at = name.syntax();
        let spelling = qualified(name);
        // Members of the sealed type itself only enter scope in its body.
        let scope = decl.header.node.parent().unwrap_or(at);
        let child = match symbols.resolve(decl.unit, &spelling, scope) {
            Ok(Some(child)) => child,
            Ok(None) => return Err(error(at, format!("unknown permitted subtype {spelling}"))),
            Err(mut failure)
                if matches!(
                    failure.detail.as_deref(),
                    Some(crate::diagnostic::Detail::Access(_))
                ) =>
            {
                // TypeEnter completes the remaining permits entries. An
                // inaccessible symbol cannot authorize a subclass in Attr.
                failure.offset = at
                    .last_token()
                    .and_then(jolt_syntax::SyntaxToken::prev)
                    .filter(|t| t.kind() == j::JavaSyntaxKind::Dot.to_raw())
                    .map_or_else(|| at.text_range().start(), |dot| dot.text_range().start());
                symbols.log.at(decl.unit.source, failure);
                continue;
            }
            Err(failure) => return Err(failure),
        };
        if !seen.insert(child.clone()) {
            return Err(error(at, "duplicate permitted subtype"));
        }
        if symbols.readable.is_none() && package(&child) != decl.unit.package {
            return Err(error(
                at,
                "permitted subtypes in the unnamed module must share a package",
            ));
        }
        let is_direct = if let Some(member) = direct.get(child.as_str()) {
            if member.header.outer.is_some()
                && spelling.rsplit('/').next() != Some(member.header.name)
            {
                return Err(error(at, "expected a source type name in permits"));
            }
            if member.header.source_flags & access::PRIVATE != 0
                && symbols.nest_host(&member.name) != symbols.nest_host(&decl.name)
            {
                return Err(error(at, "private permitted subtype is inaccessible"));
            }
            true
        } else if symbols.source.contains_key(&child) {
            false
        } else {
            let subtype = symbols.get(&child, at)?;
            subtype.super_name.as_ref() == Some(&decl.name)
                || subtype.interfaces.contains(&decl.name)
        };
        if child == decl.name || !is_direct {
            return Err(error(
                at,
                format!("{spelling} is not a direct subtype of {}", decl.header.name),
            ));
        }
        names.push(child);
    }
    Ok(names)
}

type Permissions = HashMap<String, HashSet<String>>;

/// Resolve every parent first, since a child can precede its parent or be
/// in another compilation unit. Only inferred lists are limited to one unit.
pub(super) fn validate(
    classes: &mut [Declaration<'_>],
    symbols: &mut Symbols<'_>,
) -> std::result::Result<(), Diagnostic> {
    let mut children: HashMap<_, _> = classes
        .iter()
        .filter(|d| matches!(d.header.sealing, Sealing::Sealed(_)))
        .map(|d| (d.name.as_str(), Vec::new()))
        .collect();
    if !children.is_empty() {
        for child in classes.iter() {
            let c = &symbols.source[&child.name];
            for parent in c.super_name.iter().chain(&c.interfaces) {
                if let Some(subtypes) = children.get_mut(parent.as_str()) {
                    subtypes.push(child);
                }
            }
        }
    }
    let mut permits = Permissions::new();
    for decl in classes.iter() {
        let Sealing::Sealed(clause) = decl.header.sealing else {
            continue;
        };
        let subtypes = &children[decl.name.as_str()];
        let names = if let Some(clause) = clause {
            explicit(decl, clause, symbols, subtypes).map_err(|e| decl.unit.source.diagnostic(e))?
        } else {
            subtypes
                .iter()
                .filter(|child| std::ptr::eq(child.unit, decl.unit))
                .map(|child| child.name.clone())
                .collect()
        };
        if names.is_empty() && clause.is_none() {
            return Err(decl.unit.source.diagnostic(error(
                decl.header.node,
                "sealed type has no permitted direct subtypes",
            )));
        }
        permits.insert(decl.name.clone(), names.iter().cloned().collect());
        symbols
            .source
            .get_mut(&decl.name)
            .at(decl.header.node)
            .map_err(|e| decl.unit.source.diagnostic(e))?
            .permitted_subclasses = names;
    }
    for child in classes {
        if child.header.parent.is_none()
            && child.header.interfaces.is_none()
            && !matches!(child.header.sealing, Sealing::NonSealed)
        {
            continue;
        }
        // Permission lists are completed for all classes by TypeEnter.
        // Attr checks a subtype against those lists when visiting it.
        if let Err(error) = check_child(child, symbols, &mut permits) {
            child.attr_error.get_or_insert_with(|| Box::new(error));
        }
    }
    Ok(())
}

/// JLS §5.1.6.1 requires a possible common subtype. A non-sealed branch may
/// admit a future implementation. Two unrelated concrete classes never can.
/// Visit each pair once and bound the product of two large sealed hierarchies.
pub(super) fn can_overlap(
    symbols: &mut Symbols<'_>,
    left: &str,
    right: &str,
    at: Node<'_>,
) -> Result<bool> {
    if symbols.get(left, at)?.permitted_subclasses.is_empty()
        && symbols.get(right, at)?.permitted_subclasses.is_empty()
    {
        return Ok(true);
    }
    let mut pending = vec![(left.to_owned(), right.to_owned())];
    let mut seen = HashSet::new();
    let mut budget = 4096_usize;
    while let Some((a, b)) = pending.pop() {
        if !seen.insert((a.clone(), b.clone())) {
            continue;
        }
        if a == b
            || symbols.hierarchy(&a, at, |c| c.name == b)?
            || symbols.hierarchy(&b, at, |c| c.name == a)?
        {
            return Ok(true);
        }
        let flags = symbols.get(&a, at)?.access | symbols.get(&b, at)?.access;
        if flags & access::FINAL != 0 || flags & access::INTERFACE == 0 {
            continue;
        }
        let (sealed, other) = if symbols.get(&a, at)?.permitted_subclasses.is_empty() {
            (b, a)
        } else {
            (a, b)
        };
        let permitted = &symbols.get(&sealed, at)?.permitted_subclasses;
        if permitted.is_empty() {
            return Ok(true);
        }
        budget = budget
            .checked_sub(permitted.len())
            .ok_or_else(|| unsupported(at, "sealed hierarchy too large"))?;
        pending.extend(permitted.iter().map(|child| (child.clone(), other.clone())));
    }
    Ok(false)
}

fn check_child(
    child: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
    permits: &mut Permissions,
) -> Result<()> {
    let at = child.header.node;
    let c = &symbols.source[&child.name];
    let mut restricted = false;
    for parent in c
        .super_name
        .iter()
        .filter(|_| child.header.parent.is_some())
        .chain(&c.interfaces)
    {
        if !symbols.source.contains_key(parent) && !permits.contains_key(parent) {
            let info = symbols
                .path
                .lookup(parent)
                .map_err(|e| unsupported(at, format!("reading {parent}: {e}")))?
                .ok_or_else(|| error(at, format!("cannot find class {parent}")))?;
            if !info.permitted_subclasses.is_empty() {
                permits.insert(
                    parent.clone(),
                    info.permitted_subclasses.iter().cloned().collect(),
                );
            }
        }
        if let Some(allowed) = permits.get(parent) {
            restricted = true;
            if !allowed.contains(&child.name)
                || symbols.readable.is_none() && package(parent) != child.unit.package
            {
                let parent = parent.clone();
                let owner = crate::diagnostic::symbol::class_name(&parent, at, symbols);
                let mut failure = error(
                    at,
                    format!(
                        "{} is not permitted to extend or implement {owner}",
                        child.name
                    ),
                )
                .with_detail(crate::diagnostic::Detail::CantInheritFromSealed(owner));
                if let Some(keyword) = j::ClassDeclaration::cast(at)
                    .and_then(j::ClassDeclaration::class_keyword)
                    .or_else(|| {
                        j::InterfaceDeclaration::cast(at)
                            .and_then(j::InterfaceDeclaration::interface_keyword)
                    })
                    .or_else(|| {
                        j::RecordDeclaration::cast(at)
                            .and_then(j::RecordDeclaration::record_keyword)
                    })
                    .or_else(|| {
                        j::EnumDeclaration::cast(at).and_then(j::EnumDeclaration::enum_keyword)
                    })
                {
                    failure.offset = keyword.text_range().start();
                }
                return Err(failure);
            }
        }
    }
    match child.header.sealing {
        Sealing::NonSealed if !restricted => Err(error(
            at,
            "non-sealed declaration requires a direct sealed supertype",
        )),
        Sealing::Ordinary if restricted && c.access & (access::FINAL | access::ENUM) == 0 => Err(
            error(at, "direct subtype must be final, sealed or non-sealed"),
        ),
        _ => Ok(()),
    }
}
