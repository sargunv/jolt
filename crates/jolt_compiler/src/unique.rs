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

//! Enter and Check's declaration identity checks. An error names the symbol
//! already in scope. Keep it there for later comparisons, even after clashes.
use crate::{
    Declaration, DiagnosticKind, Error, Node, Symbols,
    declarations::{Header, Method, Unit},
    diagnostic::{Detail, symbol},
    sealed::keyword,
};
use jolt_classfile::access;
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, SyntaxToken, TextSize};
use std::{fmt, hash::BuildHasher};

#[derive(Clone, Debug)]
pub(super) enum Clash {
    Duplicate {
        kind: &'static str,
        name: String,
        location: String,
        initializer: bool,
    },
    Class(String),
    Component(String),
    NoOverride(String, String, String, String, String),
    NoHide(String, String, String, String),
    Override {
        order: TextSize,
        is_static: bool,
    },
    Binary(String, String),
    Erasure(String, String),
    Varargs(String, String, String),
}

impl fmt::Display for Clash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoOverride(name, params, owner, inherited_params, inherited_owner) => write!(
                f,
                "compiler.err.name.clash.same.erasure.no.override: {name}, {params}, {owner}, {name}, {inherited_params}, {inherited_owner}"
            ),
            Self::Override {
                is_static: true, ..
            } => f.write_str("compiler.err.static.methods.cannot.be.annotated.with.override"),
            Self::Override {
                is_static: false, ..
            } => f.write_str("compiler.err.method.does.not.override.superclass"),
            Self::NoHide(method, owner, inherited, inherited_owner) => write!(
                f,
                "compiler.err.name.clash.same.erasure.no.hide: {method}, {owner}, {inherited}, {inherited_owner}"
            ),
            Self::Component(name) => {
                write!(f, "compiler.err.illegal.record.component.name: {name}")
            }
            Self::Duplicate {
                kind,
                name,
                location,
                initializer,
            } => {
                let suffix = if *initializer { ".in.clinit" } else { "" };
                write!(
                    f,
                    "compiler.err.already.defined{suffix}: kindname.{kind}, {name}, {location}"
                )
            }
            Self::Class(name) => write!(f, "compiler.err.duplicate.class: {name}"),
            Self::Binary(previous, name) => {
                write!(f, "compiler.err.same.binary.name: {previous}, {name}")
            }
            Self::Erasure(method, previous) => write!(
                f,
                "compiler.err.name.clash.same.erasure: {method}, {previous}"
            ),
            Self::Varargs(method, previous, owner) => write!(
                f,
                "compiler.err.array.and.varargs: {method}, {previous}, {owner}"
            ),
        }
    }
}

pub(super) fn local(kind: &'static str, name: &str, location: String, initializer: bool) -> Detail {
    Detail::Clash(Clash::Duplicate {
        kind,
        name: name.into(),
        location,
        initializer,
    })
}

fn duplicate(offset: TextSize, kind: &'static str, name: String, location: String) -> Error {
    Error {
        offset,
        kind: DiagnosticKind::Error,
        message: format!("duplicate {kind} {name}"),
        detail: Some(Box::new(Detail::Clash(Clash::Duplicate {
            kind,
            name,
            location,
            initializer: false,
        }))),
    }
}

fn type_pos(at: Node<'_>) -> TextSize {
    keyword(at).map_or_else(|| at.text_range().start(), |t| t.text_range().start())
}

fn method_name(at: Node<'_>) -> Option<SyntaxToken<'_>> {
    j::MethodDeclaration::cast(at)
        .and_then(j::MethodDeclaration::name)
        .or_else(|| j::ConstructorDeclaration::cast(at)?.name())
        .or_else(|| j::CompactConstructorDeclaration::cast(at)?.name())
        .or_else(|| j::AnnotationElementDeclaration::cast(at)?.name())
}

impl Header<'_> {
    fn kind(self) -> &'static str {
        symbol::class_kind(self.flags, j::RecordDeclaration::cast(self.node).is_some())
    }

    pub(super) fn local_duplicate(
        self,
        kind: &'static str,
        (location, initializer): (String, bool),
    ) -> Error {
        Error {
            offset: type_pos(self.node),
            kind: DiagnosticKind::Error,
            message: format!("duplicate local class {}", self.name),
            detail: Some(Box::new(local(kind, self.name, location, initializer))),
        }
    }
}

impl Unit<'_> {
    /// Enter.visitClassDef checks the immediate scope first. A repeated
    /// member or binary name prevents entry of that entire subtree. An
    /// enclosing name conflict is recoverable and still enters the class.
    pub(super) fn unique_class(&self, index: usize, symbols: &mut Symbols<'_>) -> bool {
        let header = self.classes[index];
        let binary = &self.names[index];
        if let Some(existing) = symbols.source.get(binary) {
            let previous = existing.member_of.as_ref().map_or_else(
                || binary.rsplit('/').next().unwrap(),
                |(_, simple)| simple.as_str(),
            );
            let issue = if header.outer.is_none() {
                Clash::Class(symbol::class_name(binary, header.node, symbols))
            } else if previous != header.name {
                Clash::Binary(previous.into(), header.name.into())
            } else {
                let first = self.classes[..index]
                    .iter()
                    .position(|h| h.outer == header.outer && h.name == header.name);
                if let Some(first) = first {
                    self.report_type(header, first, symbols);
                    return false;
                }
                Clash::Class(symbol::class_name(binary, header.node, symbols))
            };
            let mut e = crate::error(header.node, format!("duplicate class {binary}"))
                .with_detail(Detail::Clash(issue));
            e.offset = type_pos(header.node);
            symbols.log.at(self.source, e);
            return false;
        }
        if let Some(first) =
            std::iter::successors(header.outer, |&i| self.classes[i].outer).find(|&i| {
                self.classes[i].name == header.name
                    && j::CompilationUnit::cast(self.classes[i].node).is_none()
            })
        {
            self.report_type(header, first, symbols);
        }
        true
    }

    fn report_type(&self, header: Header<'_>, first: usize, symbols: &mut Symbols<'_>) {
        let previous = self.classes[first];
        let location = if let Some(owner) = previous.outer {
            format!(
                "kindname.{}, {}",
                self.classes[owner].kind(),
                symbol::class_name(&self.names[owner], header.node, symbols)
            )
        } else if self.package.is_empty() {
            "kindname.package, compiler.misc.unnamed.package".into()
        } else {
            format!("kindname.package, {}", self.package.replace('/', "."))
        };
        let name = symbol::class_name(&self.names[first], header.node, symbols);
        symbols.log.at(
            self.source,
            duplicate(type_pos(header.node), previous.kind(), name, location),
        );
    }

    fn enclosing_conflict(
        &self,
        header: Header<'_>,
        at: Node<'_>,
        symbols: &mut Symbols<'_>,
    ) -> bool {
        if let Some((index, _)) = self
            .classes
            .iter()
            .enumerate()
            .find(|(_, h)| h.node.id() == at.id())
        {
            self.report_type(header, index, symbols);
            return true;
        }
        false
    }
}

impl<'s> Declaration<'s> {
    /// A local type can conflict with a class outside its own family.
    /// Its previous declaration may have a method or initializer as owner.
    pub(super) fn check_local_class(
        &self,
        header: Header<'s>,
        binary: &str,
        family: &[Declaration<'s>],
        symbols: &mut Symbols<'_>,
    ) -> crate::Result<()> {
        if header.name.is_empty() {
            return Ok(());
        }
        if let Some(i) = header.outer
            && symbols.source.contains_key(binary)
            && let Some(previous) = family.iter().find(|d| d.name == binary)
        {
            let owner = &family[i];
            let name = if owner.header.name.is_empty() {
                header.name.into()
            } else {
                symbol::class_name(binary, header.node, symbols)
            };
            return Err(duplicate(
                type_pos(header.node),
                previous.header.kind(),
                name,
                owner.location(symbols),
            ));
        }
        let Some(previous) = std::iter::successors(header.node.parent(), |n| n.parent())
            .find(|&n| self.unit.declared_name(n) == Some(header.name))
        else {
            return Ok(());
        };
        if self.unit.enclosing_conflict(header, previous, symbols) {
            return Ok(());
        }
        let issue = if let Some(enclosing) = family.iter().find(|d| d.header.node == previous)
            && let Some(owner) = enclosing.header.outer
        {
            let name = symbol::class_name(&enclosing.name, previous, symbols);
            duplicate(
                type_pos(header.node),
                enclosing.header.kind(),
                name,
                family[owner].location(symbols),
            )
        } else {
            let location = symbol::local_owner(self, previous, symbols);
            let kind = family
                .iter()
                .find(|d| d.header.node == previous)
                .map_or_else(|| self.header.kind(), |d| d.header.kind());
            header.local_duplicate(kind, location)
        };
        symbols.log.at(self.unit.source, issue);
        Ok(())
    }

    fn location(&self, symbols: &mut Symbols<'_>) -> String {
        format!(
            "kindname.{}, {}",
            self.header.kind(),
            symbol::class_name(&self.name, self.header.node, symbols)
        )
    }

    pub(super) fn enter_field(
        &mut self,
        token: SyntaxToken<'s>,
        at: Node<'s>,
        is_static: bool,
        symbols: &mut Symbols<'_>,
    ) -> bool {
        let name = self.unit.text(token);
        if let std::collections::hash_map::Entry::Vacant(site) = self.field_sites.entry(name) {
            site.insert((at, is_static));
            return true;
        }
        let issue = duplicate(
            token.text_range().start(),
            "variable",
            name.into(),
            self.location(symbols),
        );
        symbols.log.at(self.unit.source, issue);
        false
    }

    pub(super) fn varargs_parameter(
        &self,
        at: Node<'_>,
        token: SyntaxToken<'_>,
        symbols: &mut Symbols<'_>,
    ) -> Error {
        let owner = j::MethodDeclaration::cast(at)
            .and_then(j::MethodDeclaration::name)
            .map_or_else(
                || symbol::class_name(&self.name, at, symbols),
                |t| self.unit.text(t).into(),
            );
        let name = self.unit.text(token);
        let mut e = crate::error(at, format!("duplicate parameter {name}")).with_detail(
            Detail::Clash(Clash::Varargs(name.into(), name.into(), owner)),
        );
        e.offset = token.text_range().start();
        e
    }

    pub(super) fn duplicate_component(
        &self,
        offset: TextSize,
        name: &str,
        accessor: bool,
        symbols: &mut Symbols<'_>,
    ) -> Error {
        let (kind, name) = if accessor {
            ("method", format!("{name}()"))
        } else {
            ("record.component", name.into())
        };
        duplicate(offset, kind, name, self.location(symbols))
    }

    /// The method type is incomplete while `MemberEnter` enters the parameters.
    pub(super) fn duplicate_parameter(
        &self,
        at: Node<'_>,
        token: SyntaxToken<'_>,
        kind: &'static str,
        symbols: &mut Symbols<'_>,
    ) -> Error {
        let location = if let Some(method) =
            j::MethodDeclaration::cast(at).and_then(j::MethodDeclaration::name)
        {
            format!("kindname.method, {}", self.unit.text(method))
        } else if j::ConstructorDeclaration::cast(at).is_some() {
            format!(
                "kindname.constructor, {}",
                symbol::class_name(&self.name, at, symbols)
            )
        } else {
            // Class type parameters enter with their owner, before its
            // binary name is available through Symbols.
            let name = if self.header.outer.is_none()
                && self.name != self.unit.qualify(self.header.name)
            {
                self.header.name.to_owned()
            } else {
                self.unit
                    .source_name(at)
                    .unwrap_or_else(|| self.header.name.into())
            };
            format!("kindname.{}, {name}", self.header.kind())
        };
        duplicate(
            token.text_range().start(),
            kind,
            self.unit.text(token).into(),
            location,
        )
    }

    pub(super) fn method_clash(
        &self,
        method: &Method<'_>,
        previous: &Method<'_>,
        symbols: &mut Symbols<'_>,
    ) -> Error {
        let at = method.node;
        let offset =
            method_name(at).map_or_else(|| at.text_range().start(), |t| t.text_range().start());
        let (old, owner) = symbol::source_member_symbol(&self.name, &previous.member, at, symbols);
        let varargs = (method.member.access ^ previous.member.access) & access::VARARGS != 0;
        if !varargs && same_args(method, previous) {
            let kind = if method.member.name == "<init>" {
                "constructor"
            } else {
                "method"
            };
            return duplicate(
                offset,
                kind,
                old,
                format!("kindname.{}, {owner}", self.header.kind()),
            );
        }
        let (new, _) = symbol::source_member_symbol(&self.name, &method.member, at, symbols);
        let mut error = crate::error(at, format!("method {new} clashes with {old}")).with_detail(
            Detail::Clash(if varargs {
                Clash::Varargs(new, old, owner)
            } else {
                Clash::Erasure(new, old)
            }),
        );
        error.offset = offset;
        error
    }
}

/// Check.checkUnique indexes erased parameter lists and alpha-equivalent
/// generic signatures. The latter can coincide despite different erasures.
/// Store indices into the declaration, without copying names or signatures.
#[derive(Default)]
pub(super) struct MethodScope {
    erased: hashbrown::HashTable<usize>,
    generic: hashbrown::HashTable<usize>,
    hash: hashbrown::DefaultHashBuilder,
}

impl MethodScope {
    pub(super) fn enter<'s>(
        &mut self,
        class: &mut Declaration<'s>,
        method: Method<'s>,
        symbols: &mut Symbols<'_>,
    ) {
        let methods = &class.methods;
        let erased = |m: &Method<'_>| self.hash.hash_one(crate::validate::key(&m.member));
        let generic = |m: &Method<'_>| self.hash.hash_one((&m.member.name, &m.generic_key));
        let previous = self
            .erased
            .find(erased(&method), |&i| {
                crate::validate::key(&methods[i].member) == crate::validate::key(&method.member)
            })
            .or_else(|| {
                method.generic_key.as_ref()?;
                self.generic.find(generic(&method), |&i| {
                    methods[i].member.name == method.member.name
                        && methods[i].generic_key == method.generic_key
                })
            });
        if let Some(&index) = previous {
            let old = &methods[index];
            let error = class.method_clash(&method, old, symbols);
            symbols.log.at(class.unit.source, error);
            // MemberEnter still enters CLASH symbols for overload lookup
            // during attribution. Leave them out of the uniqueness index.
            if (method.member.access ^ old.member.access) & access::VARARGS == 0
                && same_args(&method, old)
            {
                return;
            }
        } else {
            self.erased
                .insert_unique(erased(&method), methods.len(), |&i| erased(&methods[i]));
            if method.generic_key.is_some() {
                self.generic
                    .insert_unique(generic(&method), methods.len(), |&i| generic(&methods[i]));
            }
        }
        class.methods.push(method);
    }
}

fn same_args(a: &Method<'_>, b: &Method<'_>) -> bool {
    fn args(m: &jolt_classpath::Member) -> &str {
        m.signature
            .as_ref()
            .unwrap_or(&m.descriptor)
            .split(')')
            .next()
            .unwrap()
    }
    if a.generic_key.is_some() || b.generic_key.is_some() {
        return a.generic_key == b.generic_key;
    }
    args(&a.member) == args(&b.member)
}
