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

//! Compilation units, type headers, and member entry (before body attribution).
use crate::{
    ClassFile, Node, Required, Result, Source,
    body::{Assignment, Body},
    diagnostic::{AssignmentIssue, variable_position},
    error, feature, item, literals,
    sealed::Sealing,
    symbols::{Symbols, dimensions, qualified},
    types::Ty,
    unsupported,
};
use jolt_classfile::{Class as Writer, access as a};
use jolt_classpath::{Class, Member};
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, LineIndex, NodeId, SyntaxToken, TokenId};
use std::collections::{HashMap, HashSet};

pub(super) struct Lexical {
    pub lines: LineIndex,
    pub may_need_cache: bool,
    class_bodies: Vec<jolt_syntax::TextSize>,
    names: HashMap<TokenId, String>,
    /// Only walk a signature for type paths if the parse contains annotations there.
    pub annotated: HashSet<NodeId>,
    pub checks: crate::annotations::Checks,
    pub doc_deprecation: bool,
}

pub(super) struct Unit<'s> {
    pub lexical: &'s Lexical,
    pub source: &'s Source,
    pub module: Option<j::ModuleDeclaration<'s>>,
    pub package: String,
    pub package_site: Option<Node<'s>>,
    pub imports: Vec<j::ImportDeclaration<'s>>,
    pub bindings: std::sync::OnceLock<crate::imports::Imports>,
    pub classes: Vec<Header<'s>>,
    /// Binary names parallel to headers, including every enclosing name.
    names: Vec<String>,
}

/// A lexical lookup also identifies the scope through which the type was
/// selected. A subclass can inherit a member of a generic superclass.
pub(super) struct NestedType<'a> {
    pub binary: String,
    pub scope: &'a str,
    pub body: jolt_syntax::TextRange,
}

#[derive(Clone, Copy)]
pub(super) struct Header<'s> {
    pub(super) node: Node<'s>,
    pub(super) name: &'s str,
    pub(super) flags: u16,
    pub(super) sealing: Sealing<'s>,
    pub(super) parent: Option<j::ExtendsClause<'s>>,
    pub(super) interfaces: Option<j::TypeList<'s>>,
    pub(super) members: Node<'s>,
    /// Direct declaring type in the unit's pre-order header list.
    pub(super) outer: Option<usize>,
    pub(super) source_flags: u16,
}

impl<'s> Header<'s> {
    /// Enum constants and record components are in scope for member
    /// lookup (JLS §6.3). A record's implements clause between the
    /// component list and body is outside both regions.
    pub(super) fn member_scopes(self) -> impl Iterator<Item = Node<'s>> {
        let body = if self.flags & a::ENUM != 0
            && let Some(body) = self.members.parent().and_then(j::EnumBody::cast)
        {
            body.syntax()
        } else {
            self.members
        };
        let components = j::RecordDeclaration::cast(self.node)
            .and_then(j::RecordDeclaration::components)
            .map(AstNode::syntax);
        std::iter::once(body).chain(components)
    }
}

impl Lexical {
    /// Code.markStatBegin omits line numbers that do not fit in a u2.
    pub(super) fn line(&self, offset: jolt_syntax::TextSize) -> Option<u16> {
        u16::try_from(self.lines.line_col(offset).line + 1).ok()
    }

    // Retain only changed spellings. Ordinary names continue to borrow source
    // text, while all references and declarations can borrow for the parse lifetime.
    pub(super) fn new(source: &Source, parse: &j::JavaParse<'_>) -> Result<Self> {
        let mut lexical = Self {
            lines: LineIndex::new(&source.text),
            may_need_cache: false,
            class_bodies: Vec::new(),
            names: HashMap::new(),
            annotated: HashSet::new(),
            checks: crate::annotations::Checks::default(),
            doc_deprecation: source.text.contains("@deprecated") || source.text.contains(r"\u"),
        };
        for token in parse.syntax().tokens() {
            if token.kind() == j::JavaSyntaxKind::Identifier.to_raw()
                && let std::borrow::Cow::Owned(name) = j::lexical_text(token)
            {
                lexical.names.insert(token.id(), name);
            } else if matches!(
                j::JavaSyntaxKind::from_raw(token.kind()),
                j::JavaSyntaxKind::SwitchKw | j::JavaSyntaxKind::AssertKw
            ) {
                lexical.may_need_cache = true;
            } else if token.kind() == j::JavaSyntaxKind::LBrace.to_raw()
                && matches!(
                    j::JavaSyntaxKind::from_raw(token.parent().kind()),
                    j::JavaSyntaxKind::ClassBody
                        | j::JavaSyntaxKind::EnumBody
                        | j::JavaSyntaxKind::InterfaceBody
                        | j::JavaSyntaxKind::RecordBody
                )
            {
                lexical.class_bodies.push(token.text_range().start());
            } else if token.kind() == j::JavaSyntaxKind::UnderscoreKw.to_raw() {
                check_unnamed(token.parent())?;
                if token.text() != "_" {
                    lexical.names.insert(token.id(), "_".into());
                }
            } else if token.kind() == j::JavaSyntaxKind::At.to_raw()
                && let Some(ann) = j::Annotation::cast(token.parent())
                && let Some(owner) = crate::annotations::check_site(ann)?
            {
                lexical.annotated.insert(owner);
                lexical.checks.record(ann, owner)?;
            }
        }
        Ok(lexical)
    }

    /// Lower.noClassDefIn must preserve declarations even in a dead arm.
    /// Index the starts once so an else-if ladder never rescans its tail.
    pub(super) fn no_class_def_in(&self, node: Node<'_>) -> bool {
        let range = node.text_range();
        let i = self
            .class_bodies
            .partition_point(|&start| start < range.start());
        self.class_bodies
            .get(i)
            .is_none_or(|&start| start >= range.end())
    }

    fn text<'s>(&'s self, token: SyntaxToken<'s>) -> &'s str {
        self.names
            .get(&token.id())
            .map_or_else(|| token.text(), String::as_str)
    }
}

/// The grammar shares declarators between named and unnamed variables.
/// An underscore takes no array suffix. Brackets on the type itself are
/// legal (JLS §10.2), and only lambda parameters may omit a formal name.
fn check_unnamed(at: Node<'_>) -> Result<()> {
    if j::FormalParameter::cast(at).is_some() {
        return Err(error(
            at,
            "method and constructor parameters require a name",
        ));
    }
    if at
        .children()
        .any(|e| e.as_node().and_then(j::ArrayDimensions::cast).is_some())
    {
        return Err(error(at, "array brackets must precede an unnamed variable"));
    }
    if let Some(v) = j::VariableDeclarator::cast(at)
        && v.initializer().is_none()
    {
        return Err(error(at, "an unnamed variable needs an initializer"));
    }
    Ok(())
}

impl<'s> Unit<'s> {
    pub(super) fn text(&self, token: SyntaxToken<'s>) -> &'s str {
        self.lexical.text(token)
    }

    pub(super) fn new(
        source: &'s Source,
        root: j::CompilationUnit<'s>,
        lexical: &'s Lexical,
    ) -> Result<Self> {
        use j::CompilationUnitItem as I;
        let mut unit = Self {
            source,
            lexical,
            module: None,
            package: String::new(),
            package_site: None,
            imports: vec![],
            bindings: std::sync::OnceLock::new(),
            classes: vec![],
            names: vec![],
        };
        let mut headers = HeaderList {
            lexical,
            classes: vec![],
        };
        // A field or method makes *every* type in this unit a member of
        // its implicit class, even types preceding the first method (§7.3).
        let items = root.items().at(root.syntax())?;
        let compact = items
            .items()
            .any(|item| matches!(item, I::FieldDeclaration(_) | I::MethodDeclaration(_)));
        for entry in items.items() {
            let at = entry.syntax();
            if unit.module.is_some() {
                return Err(error(at, "declaration after module"));
            }
            match entry {
                I::ModuleDeclaration(m) => {
                    if !source.path.ends_with("module-info.java")
                        || unit.package_site.is_some()
                        || !headers.classes.is_empty()
                        || compact
                    {
                        return Err(error(
                            at,
                            "expected a modular compilation unit in module-info.java",
                        ));
                    }
                    unit.module = Some(m);
                }
                I::PackageDeclaration(p) => {
                    if !unit.package.is_empty()
                        || !unit.imports.is_empty()
                        || !headers.classes.is_empty()
                    {
                        return Err(error(at, "misplaced package declaration"));
                    }
                    if p.annotations()
                        .is_some_and(|a| a.elements().next().is_some())
                        && !source.path.ends_with("package-info.java")
                    {
                        return Err(error(at, "package annotations require package-info.java"));
                    }
                    unit.package_site = Some(at);
                    unit.package = qualified(p.name().at(at)?);
                }
                I::ImportDeclaration(i) => {
                    if !headers.classes.is_empty() {
                        return Err(error(at, "import after type declaration"));
                    }
                    unit.imports.push(i);
                }
                I::EmptyDeclaration(_) => (),
                I::Bogus(_) => return Err(feature(at)),
                _ if compact => {
                    if headers.classes.is_empty() {
                        headers.add_header(unit.compact_header(root)?)?;
                    }
                }
                I::AnnotationInterfaceDeclaration(a) => headers.add_annotation(a, None)?,
                I::EnumDeclaration(e) => headers.add_enum(e, None)?,
                I::RecordDeclaration(r) => headers.add_record(r, None)?,
                I::ClassDeclaration(c) => headers.add_class(c, None)?,
                I::InterfaceDeclaration(i) => headers.add_interface(i, None)?,
                I::FieldDeclaration(_) | I::MethodDeclaration(_) => return Err(feature(at)),
            }
        }
        unit.classes = headers.classes;
        unit.names.reserve(unit.classes.len());
        for h in &unit.classes {
            unit.names.push(match h.outer {
                Some(parent) => format!("{}${}", unit.names[parent], h.name),
                None => unit.qualify(h.name),
            });
        }
        Ok(unit)
    }

    fn compact_header(&self, root: j::CompilationUnit<'s>) -> Result<Header<'s>> {
        let at = root.syntax();
        if let Some(package) = self.package_site {
            return Err(error(package, "compact source cannot declare a package"));
        }
        let name = self
            .source
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .at(at)?;
        if name.is_empty()
            || name.starts_with(|c: char| c.is_numeric())
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        {
            return Err(error(at, "invalid compact source name"));
        }
        Ok(Header {
            node: at,
            sealing: Sealing::Ordinary,
            name,
            flags: a::FINAL | a::SUPER,
            source_flags: a::FINAL,
            outer: None,
            parent: None,
            interfaces: None,
            members: root.items().at(at)?.syntax(),
        })
    }

    /// Source type names retain literal dollar signs in each identifier.
    pub(super) fn source_name(&self, at: Node<'s>) -> Option<String> {
        let mut parts: Vec<_> = std::iter::successors(Some(at), |n| n.parent())
            .filter_map(|n| self.declared_name(n))
            .collect();
        parts.reverse();
        (!parts.is_empty()).then(|| self.qualify(&parts.join(".")).replace('/', "."))
    }

    pub(super) fn declared_name(&self, node: Node<'s>) -> Option<&'s str> {
        let name = j::ClassDeclaration::cast(node)
            .and_then(j::ClassDeclaration::name)
            .or_else(|| j::InterfaceDeclaration::cast(node).and_then(j::InterfaceDeclaration::name))
            .or_else(|| j::RecordDeclaration::cast(node).and_then(j::RecordDeclaration::name))
            .or_else(|| j::EnumDeclaration::cast(node).and_then(j::EnumDeclaration::name))
            .or_else(|| {
                j::AnnotationInterfaceDeclaration::cast(node)
                    .and_then(j::AnnotationInterfaceDeclaration::name)
            })?;
        Some(self.text(name))
    }

    pub(super) fn anonymous_headers(&self, header: Header<'s>) -> Result<Vec<Header<'s>>> {
        let mut headers = HeaderList {
            lexical: self.lexical,
            classes: vec![],
        };
        headers.add_header(header)?;
        Ok(headers.classes)
    }

    pub(super) fn local_headers(
        &self,
        local: j::LocalTypeDeclaration<'s>,
    ) -> Result<Vec<Header<'s>>> {
        use j::LocalTypeDeclaration as L;
        let mut headers = HeaderList {
            lexical: self.lexical,
            classes: vec![],
        };
        match local {
            L::ClassDeclaration(c) => headers.add_class(c, None)?,
            L::EnumDeclaration(e) => headers.add_enum(e, None)?,
            L::RecordDeclaration(r) => headers.add_record(r, None)?,
            L::InterfaceDeclaration(i) => headers.add_interface(i, None)?,
            L::AnnotationInterfaceDeclaration(a) => {
                return Err(error(
                    a.syntax(),
                    "a local interface cannot be an annotation interface",
                ));
            }
            L::Bogus(b) => return Err(feature(b.syntax())),
        }
        let root = &mut headers.classes[0];
        if root.source_flags & VIS != 0 || !matches!(root.sealing, Sealing::Ordinary) {
            return Err(error(root.node, "invalid local type modifier"));
        }
        if !matches!(local, L::ClassDeclaration(_)) {
            root.source_flags |= a::STATIC;
        }
        Ok(headers.classes)
    }

    /// Enclosing source types whose member scope contains the use site,
    /// innermost first. A member is not in scope in its own class header.
    pub(super) fn enclosing_scopes(
        &self,
        site: Node<'_>,
    ) -> impl Iterator<Item = (&str, jolt_syntax::TextRange)> {
        let range = site.text_range();
        let index = self
            .classes
            .partition_point(|h| h.node.text_range().start() <= range.start())
            .checked_sub(1);
        std::iter::successors(index, |&i| self.classes[i].outer).filter_map(move |i| {
            let body = self.classes[i]
                .member_scopes()
                .map(Node::text_range)
                .find(|r| r.start() <= range.start() && range.end() <= r.end())?;
            Some((self.names[i].as_str(), body))
        })
    }

    pub(super) fn nested(
        &self,
        symbols: &mut Symbols<'_>,
        name: &str,
        site: Node<'_>,
    ) -> Result<Option<NestedType<'_>>> {
        for (scope, body) in self.enclosing_scopes(site) {
            if let Some(binary) = symbols.member_type_name(scope, name, site)? {
                return Ok(Some(NestedType {
                    binary,
                    scope,
                    body,
                }));
            }
        }
        Ok(None)
    }

    pub(super) fn qualify(&self, name: &str) -> String {
        if self.package.is_empty() {
            name.into()
        } else {
            format!("{}/{name}", self.package)
        }
    }
}

struct HeaderList<'s> {
    lexical: &'s Lexical,
    classes: Vec<Header<'s>>,
}

impl<'s> HeaderList<'s> {
    /// Enter member types before resolving any declarations. Members of an
    /// interface (including an annotation interface) are implicitly public
    /// and static, regardless of the member's own declaration kind.
    fn add_header(&mut self, mut header: Header<'s>) -> Result<()> {
        use j::ClassBodyMember as M;
        if let Some(parent) = header.outer {
            // Bound recursive header entry, enclosing-instance paths and
            // nested generic signatures even on generated source.
            for (depth, index) in
                std::iter::successors(Some(parent), |&i| self.classes[i].outer).enumerate()
            {
                if depth >= 31 {
                    return Err(unsupported(
                        header.node,
                        "member type nesting exceeds 32 levels",
                    ));
                }
                if self.classes[index].name == header.name {
                    return Err(error(
                        header.node,
                        "member type has an enclosing type's name",
                    ));
                }
            }
            let parent = self.classes[parent];
            if parent.flags & a::INTERFACE != 0 {
                if header.source_flags & (a::PRIVATE | a::PROTECTED) != 0 {
                    return Err(error(header.node, "interface members are public"));
                }
                header.flags |= a::PUBLIC;
                header.source_flags |= a::PUBLIC | a::STATIC;
            }
        }
        let nested = Some(self.classes.len());
        self.classes.push(header);
        for member in header
            .members
            .children()
            .filter_map(|e| M::cast(e.as_node()?))
        {
            let at = member.syntax();
            if header.flags & a::ANNOTATION != 0 && matches!(member, M::MethodDeclaration(_)) {
                return Err(error(
                    at,
                    "annotation elements cannot declare parameters, throws or a body",
                ));
            }
            match member {
                M::ClassDeclaration(c) => self.add_class(c, nested)?,
                M::RecordDeclaration(r) => self.add_record(r, nested)?,
                M::EnumDeclaration(e) => self.add_enum(e, nested)?,
                M::InterfaceDeclaration(i) => self.add_interface(i, nested)?,
                M::AnnotationInterfaceDeclaration(a) => self.add_annotation(a, nested)?,
                _ => (),
            }
        }
        Ok(())
    }

    fn add_interface(
        &mut self,
        i: j::InterfaceDeclaration<'s>,
        outer: Option<usize>,
    ) -> Result<()> {
        let at = i.syntax();
        let allowed = if outer.is_some() {
            VIS | a::STATIC
        } else {
            a::PUBLIC
        };
        let (flags, sealing) = class_modifiers(i.modifiers(), allowed | a::ABSTRACT, i.permits())?;
        let body = i.body().and_then(j::InterfaceBody::members).at(at)?;
        let name = self.lexical.text(i.name().at(at)?);
        self.add_header(Header {
            node: at,
            sealing,
            name,
            flags: class_visibility(flags) | a::INTERFACE | a::ABSTRACT,
            source_flags: flags
                | a::INTERFACE
                | a::ABSTRACT
                | if outer.is_some() { a::STATIC } else { 0 },
            outer,
            parent: None,
            interfaces: i.extends().and_then(j::ExtendsClause::types),
            members: body.syntax(),
        })
    }

    fn add_class(&mut self, c: j::ClassDeclaration<'s>, outer: Option<usize>) -> Result<()> {
        let at = c.syntax();
        let allowed = if outer.is_some() {
            VIS | a::STATIC
        } else {
            a::PUBLIC
        };
        let (flags, sealing) =
            class_modifiers(c.modifiers(), allowed | a::ABSTRACT | a::FINAL, c.permits())?;
        let name = self.lexical.text(c.name().at(at)?);
        let members = c.body().and_then(j::ClassBody::members).at(at)?;
        self.add_header(Header {
            node: at,
            sealing,
            name,
            source_flags: flags,
            flags: class_visibility(flags) | (flags & (a::FINAL | a::ABSTRACT)) | a::SUPER,
            outer,
            parent: c.extends(),
            interfaces: c.implements().and_then(j::ImplementsClause::types),
            members: members.syntax(),
        })
    }

    fn add_annotation(
        &mut self,
        decl: j::AnnotationInterfaceDeclaration<'s>,
        outer: Option<usize>,
    ) -> Result<()> {
        let at = decl.syntax();
        let allowed = if outer.is_some() {
            VIS | a::STATIC
        } else {
            a::PUBLIC
        };
        let source_flags = type_modifiers(decl.modifiers(), allowed | a::ABSTRACT)?
            | a::ANNOTATION
            | a::INTERFACE
            | a::ABSTRACT
            | if outer.is_some() { a::STATIC } else { 0 };
        let body = decl
            .body()
            .and_then(j::AnnotationInterfaceBody::members)
            .at(at)?;
        let name = self.lexical.text(decl.name().at(at)?);
        self.add_header(Header {
            node: at,
            sealing: Sealing::Ordinary,
            name,
            flags: class_visibility(source_flags) | a::ANNOTATION | a::INTERFACE | a::ABSTRACT,
            source_flags,
            outer,
            parent: None,
            interfaces: None,
            members: body.syntax(),
        })
    }

    fn add_enum(&mut self, e: j::EnumDeclaration<'s>, outer: Option<usize>) -> Result<()> {
        let at = e.syntax();
        let allowed = if outer.is_some() {
            VIS | a::STATIC
        } else {
            a::PUBLIC
        };
        let body = e.body().at(at)?;
        // An enum with a constant-specific body is implicitly sealed (JLS §8.9).
        let subclassed = body
            .constants()
            .into_iter()
            .flat_map(j::EnumConstantList::elements)
            .filter_map(item)
            .any(|value| value.body().is_some());
        let kind = if subclassed {
            a::ENUM
        } else {
            a::ENUM | a::FINAL
        };
        let source_flags = type_modifiers(e.modifiers(), allowed)?
            | kind
            | if outer.is_some() { a::STATIC } else { 0 };
        let flags = kind | a::SUPER | class_visibility(source_flags);
        self.add_header(Header {
            node: at,
            sealing: Sealing::Ordinary,
            name: self.lexical.text(e.name().at(at)?),
            flags,
            source_flags,
            outer,
            parent: None,
            interfaces: e.implements().and_then(j::ImplementsClause::types),
            members: body
                .members()
                .map_or_else(|| body.syntax(), jolt_syntax::AstNode::syntax),
        })
    }

    fn add_record(&mut self, r: j::RecordDeclaration<'s>, outer: Option<usize>) -> Result<()> {
        let at = r.syntax();
        let visibility = if outer.is_some() {
            VIS | a::STATIC
        } else {
            a::PUBLIC
        };
        let source_flags = type_modifiers(r.modifiers(), visibility | a::FINAL)?
            | a::FINAL
            | if outer.is_some() { a::STATIC } else { 0 };
        let flags = a::FINAL | a::SUPER | class_visibility(source_flags);
        let members = r.body().and_then(j::RecordBody::members).at(at)?;
        self.add_header(Header {
            node: at,
            sealing: Sealing::Ordinary,
            name: self.lexical.text(r.name().at(at)?),
            flags,
            source_flags,
            outer,
            parent: None,
            interfaces: r.implements().and_then(j::ImplementsClause::types),
            members: members.syntax(),
        })
    }
}

// A protected member type must be accessible to subclasses in other
// packages. Its source visibility lives in InnerClasses (JVMS §4.7.6).
fn class_visibility(flags: u16) -> u16 {
    if flags & (a::PUBLIC | a::PROTECTED) != 0 {
        a::PUBLIC
    } else {
        0
    }
}

// Source-only flag. As with strictfp on Java 25, never emit this bit.
const DEFAULT: u16 = 0x8000;
const VIS: u16 = a::PUBLIC | a::PRIVATE | a::PROTECTED;
pub(super) fn modifiers(mods: Option<j::ModifierList<'_>>, allowed: u16) -> Result<u16> {
    let Some(list) = mods else {
        return Ok(0);
    };
    let (flags, sealing) = read_modifiers(list, allowed, None)?;
    if !matches!(sealing, Sealing::Ordinary) {
        return Err(error(
            list.syntax(),
            "sealed and non-sealed require a class or interface",
        ));
    }
    Ok(flags)
}

fn class_modifiers<'s>(
    mods: Option<j::ModifierList<'s>>,
    allowed: u16,
    permits: Option<j::PermitsClause<'s>>,
) -> Result<(u16, Sealing<'s>)> {
    let (flags, sealing) = if let Some(list) = mods {
        read_modifiers(list, allowed | a::STRICT, permits)?
    } else {
        (0, Sealing::Ordinary)
    };
    if let Some(clause) = permits
        && !matches!(sealing, Sealing::Sealed(_))
    {
        return Err(error(
            clause.syntax(),
            "permits requires a sealed class or interface",
        ));
    }
    Ok((flags & !a::STRICT, sealing))
}

fn read_modifiers<'s>(
    list: j::ModifierList<'s>,
    allowed: u16,
    permits: Option<j::PermitsClause<'s>>,
) -> Result<(u16, Sealing<'s>)> {
    let mut sealing = Sealing::Ordinary;
    let mut flags = 0;
    let at = list.syntax();
    for m in list.items() {
        let flag = match m {
            j::ModifierElement::Token(t) => match j::lexical_text(t).as_ref() {
                "sealed" => {
                    sealing.set(Sealing::Sealed(permits), at)?;
                    continue;
                }
                "public" => a::PUBLIC,
                "private" => a::PRIVATE,
                "protected" => a::PROTECTED,
                "static" => a::STATIC,
                "abstract" => a::ABSTRACT,
                "final" => a::FINAL,
                "native" => a::NATIVE,
                "synchronized" => a::SYNCHRONIZED,
                "volatile" => a::VOLATILE,
                "transient" => a::TRANSIENT,
                "default" => DEFAULT,
                "strictfp" => a::STRICT,
                _ => return Err(unsupported(at, format!("modifier {}", t.text()))),
            },
            j::ModifierElement::Annotation(_) => continue,
            j::ModifierElement::NonSealedModifier(_) => {
                sealing.set(Sealing::NonSealed, at)?;
                continue;
            }
            j::ModifierElement::Bogus(_) => return Err(feature(at)),
        };
        if flag & allowed == 0 || flags & flag != 0 || (flag & VIS != 0 && flags & VIS != 0) {
            return Err(error(at, "invalid or duplicate modifier"));
        }
        flags |= flag;
        if flags & a::ABSTRACT != 0 && flags & a::FINAL != 0 {
            return Err(error(at, "invalid abstract declaration"));
        }
    }
    if flags & a::FINAL != 0 && !matches!(sealing, Sealing::Ordinary) {
        return Err(error(at, "final conflicts with sealed or non-sealed"));
    }
    Ok((flags, sealing))
}

fn type_modifiers(mods: Option<j::ModifierList<'_>>, allowed: u16) -> Result<u16> {
    Ok(modifiers(mods, allowed | a::STRICT)? & !a::STRICT)
}

pub(super) fn final_modifier(mods: Option<j::ParameterModifierList<'_>>) -> Result<bool> {
    let Some(list) = mods else { return Ok(false) };
    let mut found = false;
    for modifier in list.items() {
        match modifier {
            j::ParameterModifier::Token(t)
                if !found && t.kind() == j::JavaSyntaxKind::FinalKw.to_raw() =>
            {
                found = true;
            }
            j::ParameterModifier::Annotation(_) => (),
            _ => {
                return Err(error(
                    list.syntax(),
                    "invalid or duplicate variable modifier",
                ));
            }
        }
    }
    Ok(found)
}

pub(super) struct Declaration<'s> {
    pub unit: &'s Unit<'s>,
    pub name: String,
    pub parent: String,
    pub(super) header: Header<'s>,
    pub(super) bridges: Vec<crate::validate::Bridge>,
    pub(super) methods: Vec<Method<'s>>,
    pub(super) finals: Vec<(String, bool)>,
    pub(super) is_inner: bool,
    pub(super) sites: std::sync::OnceLock<crate::anonymous::Sites>,
    pub(super) assertions: std::sync::OnceLock<String>,
    pub(super) anonymous: Option<crate::anonymous::Enclosing>,
    pub(super) captures: Vec<crate::anonymous::Capture>,
    /// Header and member type references. Only the latter are queued
    /// during member entry. Both participate in deferred lint checks.
    pub type_uses: Vec<(String, NodeId)>,
    pub(super) override_lints: Vec<crate::diagnostic::lint::Override>,
    pub header_uses: usize,
    pub cyclic: bool,
    pub(super) annotations: Option<Box<crate::annotations::Metadata<'s>>>,
    pub attr_error: Option<Box<crate::Error>>,
    pub constant_refs: Vec<crate::constants::References>,
    pub initializers: Vec<Initializer<'s>>,
    pub(super) field_sites: HashMap<&'s str, (Node<'s>, bool)>,
}

pub(super) enum Initializer<'s> {
    Field {
        name: &'s str,
        ty: Ty,
        value: j::VariableInitializer<'s>,
        position: jolt_syntax::TextSize,
        is_static: bool,
    },
    Block(j::Block<'s>, bool),
}

pub(super) struct Method<'s> {
    pub node: Node<'s>,
    pub member: Member,
    pub params: Vec<(SyntaxToken<'s>, Ty, bool)>,
    pub ret: Ty,
    /// Source-level throws clause when erasure loses a type variable.
    pub generic_throws: Vec<Ty>,
    /// Alpha-equivalent signature for generic method identity (JLS §8.4.2).
    pub generic_key: Option<Box<str>>,
    /// Target descriptor and position of the explicit `this` call.
    pub delegates_to: std::sync::OnceLock<(String, jolt_syntax::TextSize)>,
    pub body: Implementation<'s>,
}

#[derive(Clone, Copy)]
pub(super) enum Implementation<'s> {
    Constructor(Option<j::ConstructorBody<'s>>),
    Block(j::Block<'s>),
    Lambda(j::LambdaExpression<'s>),
    Abstract,
    StaticInit,
    Record,
    Enum,
    Anonymous,
}

impl Implementation<'_> {
    pub(super) fn generated_constructor(self) -> bool {
        matches!(self, Self::Constructor(None) | Self::Anonymous)
    }
}

impl<'s> Declaration<'s> {
    pub(super) fn enter(
        unit: &'s Unit<'s>,
        index: usize,
        symbols: &mut Symbols<'_>,
    ) -> Result<Self> {
        Self::enter_as(
            unit,
            unit.classes[index],
            unit.names[index].clone(),
            unit.classes[index].outer.map(|i| unit.names[i].as_str()),
            symbols,
        )
    }

    pub(super) fn enter_as(
        unit: &'s Unit<'s>,
        header: Header<'s>,
        name: String,
        member_of: Option<&str>,
        symbols: &mut Symbols<'_>,
    ) -> Result<Self> {
        if let Some(outer) = member_of {
            symbols.enter_nest(&name, outer, false);
        }
        if header.outer.is_none()
            && header.flags & a::PUBLIC != 0
            && unit
                .source
                .path
                .file_stem()
                .is_none_or(|s| s != header.name)
        {
            return Err(error(
                header.node,
                format!("public class must be in {}.java", header.name),
            ));
        }
        // Inherited member types (including Enum.EnumDesc) must be
        // visible before any other source file resolves its signatures.
        let parent = if j::RecordDeclaration::cast(header.node).is_some() {
            crate::records::RECORD
        } else if j::EnumDeclaration::cast(header.node).is_some() {
            crate::enums::ENUM
        } else {
            "java/lang/Object"
        };
        let enclosing_class = member_of
            .filter(|_| header.source_flags & a::STATIC == 0)
            .map(str::to_owned);
        let is_inner = enclosing_class.is_some();
        let class = Class {
            proprietary: false,
            deprecation: None,
            member_of: member_of.map(|owner| (owner.to_owned(), header.name.to_owned())),
            enclosing_class,
            member_types: Vec::new(),
            permitted_subclasses: vec![],
            record_components: None,
            annotation: None,
            signature: {
                let prefix = crate::generics::prefix(header.node, None, None)?;
                (!prefix.is_empty()).then(|| format!("{prefix}L{parent};"))
            },
            name: name.clone(),
            access: (header.flags & !VIS) | (header.source_flags & (VIS | a::STATIC)),
            super_name: Some(parent.into()),
            interfaces: if header.flags & a::ANNOTATION != 0 {
                vec!["java/lang/annotation/Annotation".into()]
            } else {
                vec![]
            },
            fields: vec![],
            methods: vec![],
        };
        if let Some(outer) = member_of {
            symbols
                .source
                .get_mut(outer)
                .at(header.node)?
                .member_types
                .push((header.name.to_owned(), name.clone()));
        }
        if symbols.source.contains_key(&name) {
            return Err(error(header.node, format!("duplicate class {name}")));
        }
        symbols.source.insert(name.clone(), class);
        Ok(Self {
            unit,
            name,
            header,
            parent: parent.into(),
            methods: vec![],
            bridges: vec![],
            is_inner,
            sites: std::sync::OnceLock::new(),
            assertions: std::sync::OnceLock::new(),
            anonymous: None,
            captures: vec![],
            type_uses: Vec::new(),
            override_lints: Vec::new(),
            header_uses: 0,
            cyclic: false,
            annotations: None,
            attr_error: None,
            constant_refs: vec![],
            initializers: vec![],
            field_sites: HashMap::new(),
            finals: vec![],
        })
    }

    pub(super) fn declare(&mut self, symbols: &mut Symbols<'_>) -> Result<()> {
        let h = self.header;
        let interface = h.flags & a::INTERFACE != 0;
        let mut class = symbols.source[&self.name].clone();
        if j::EnumBody::cast(h.members).is_none() {
            self.members(&mut class, symbols)?;
        }
        if j::RecordDeclaration::cast(h.node).is_some() {
            crate::records::declare(self, &mut class, symbols)?;
        }
        if j::CompilationUnit::cast(h.node).is_some()
            && !self.methods.iter().any(|m| {
                m.member.name == "main"
                    && m.member.access & a::PRIVATE == 0
                    && matches!(
                        m.member.descriptor.as_str(),
                        "()V" | "([Ljava/lang/String;)V"
                    )
            })
        {
            return Err(error(h.node, "compact source must declare a main method"));
        }
        if !interface && !self.methods.iter().any(|m| m.member.name == "<init>") {
            self.methods.insert(
                0,
                Method::new(
                    h.node,
                    "<init>",
                    if h.flags & a::ENUM != 0 {
                        a::PRIVATE
                    } else {
                        h.source_flags & VIS
                    },
                    Ty::Void,
                    Implementation::Constructor(None),
                ),
            );
        }
        if h.flags & a::ENUM != 0 {
            crate::enums::declare(self, &mut class, symbols)?;
        }
        self.declare_static_initializer();
        if self.is_inner {
            symbols.prepare_inner(
                &self.name,
                class.enclosing_class.as_deref().at(h.node)?,
                &class.fields,
                &mut self.methods,
            );
        }
        class.methods = self.methods.iter().map(|m| m.member.clone()).collect();
        symbols.source.insert(self.name.clone(), class);
        Ok(())
    }

    pub(super) fn declare_static_initializer(&mut self) {
        let h = self.header;
        if h.flags & a::ENUM != 0 && self.anonymous.is_none()
            || self.initializers.iter().any(|i| {
                matches!(
                    i,
                    Initializer::Block(_, true)
                        | Initializer::Field {
                            is_static: true,
                            ..
                        }
                )
            })
        {
            self.methods.push(Method::new(
                h.node,
                "<clinit>",
                a::STATIC,
                Ty::Void,
                Implementation::StaticInit,
            ));
        }
    }

    pub(super) fn supertypes(&mut self, symbols: &mut Symbols<'_>) -> Result<()> {
        let h = self.header;
        let is_enum = j::EnumDeclaration::cast(h.node).is_some();
        if !is_enum
            && h.parent.is_none()
            && h.interfaces.is_none()
            && symbols.source[&self.name].signature.is_none()
        {
            return Ok(());
        }
        let mut class = symbols.source[&self.name].clone();
        let parent = if let Some(ext) = h.parent {
            let mut types = ext.types().at(h.node)?.elements().filter_map(item);
            let syntax = types.next().at(h.node)?;
            let ty = symbols.ty(self.unit, syntax)?;
            if ty.enclosing_type().is_some()
                && let Some(nest) = symbols.nests.get_mut(&self.name)
                && let j::Type::ClassType(c) = syntax
            {
                let mut parts = c.segments().at(h.node)?.elements().filter_map(item);
                let first = parts.next().at(h.node)?;
                nest.lexical_super =
                    parts.next().is_none() && !qualified(first.name().at(h.node)?).contains('/');
            }
            let owner = ty
                .class_name()
                .ok_or_else(|| error(h.node, "expected superclass"))?;
            if owner == self.name && symbols.local_types.get(&self.name).is_some() {
                return Err(crate::diagnostic::cycles::failure(self));
            }
            if matches!(ty, Ty::Variable(..))
                || types.next().is_some()
                || symbols.get(owner, h.node)?.access & (a::FINAL | a::INTERFACE) != 0
            {
                return Err(error(h.node, "invalid superclass"));
            }
            self.parent = owner.to_owned();
            class.super_name = Some(owner.to_owned());
            // A static import used in a bound can refer to an inherited
            // member of this very class (JLS §7.5.3).
            symbols
                .source
                .get_mut(&self.name)
                .at(h.node)?
                .super_name
                .clone_from(&class.super_name);
            ty
        } else if is_enum {
            Ty::Applied(self.parent.clone(), vec![Ty::Class(self.name.clone())])
        } else {
            Ty::Class(self.parent.clone())
        };
        // A local superclass can have a parameterized enclosing instance
        // even though its JVM signature uses the simple binary class name.
        let mut generic = class.signature.is_some()
            || !matches!(parent, Ty::Class(_))
            || (symbols.local_types.get(&self.parent).is_some()
                && symbols.source[&self.parent]
                    .enclosing_class
                    .as_deref()
                    .is_some_and(|outer| !matches!(symbols.implicit_type(outer), Ty::Class(_))));
        let mut variables = Vec::new();
        let mut signature =
            crate::generics::prefix(h.node, Some((symbols, self.unit)), Some(&mut variables))?;
        if !variables.is_empty() {
            symbols.type_parameters.insert(self.name.clone(), variables);
        }
        signature.push_str(&parent.signature());
        for ty in h
            .interfaces
            .into_iter()
            .flat_map(j::TypeList::elements)
            .filter_map(item)
        {
            let ty = symbols.ty(self.unit, ty)?;
            let name = ty
                .class_name()
                .ok_or_else(|| error(h.node, "expected interface"))?;
            if name == self.name && symbols.local_types.get(&self.name).is_some() {
                return Err(crate::diagnostic::cycles::failure(self));
            }
            if matches!(ty, Ty::Variable(..))
                || symbols.get(name, h.node)?.access & a::INTERFACE == 0
                || class.interfaces.iter().any(|i| i == name)
            {
                return Err(error(h.node, "invalid superinterface"));
            }
            generic |= !ty.arguments().is_empty();
            signature.push_str(&ty.signature());
            class.interfaces.push(name.into());
        }
        class.signature = generic.then_some(signature);
        symbols.source.insert(self.name.clone(), class);
        Ok(())
    }

    fn declare_method(
        &mut self,
        m: j::MethodDeclaration<'s>,
        interface: bool,
        symbols: &mut Symbols<'_>,
    ) -> Result<()> {
        let node = m.syntax();
        let common = a::PUBLIC | a::PRIVATE | a::STATIC | a::ABSTRACT | a::STRICT;
        let allowed = if interface {
            common | DEFAULT
        } else {
            common | a::PROTECTED | a::FINAL | a::SYNCHRONIZED | a::NATIVE
        };
        let mut flags = modifiers(m.modifiers(), allowed)?;
        let default = flags & DEFAULT != 0;
        if interface {
            if flags & a::PRIVATE == 0 {
                flags |= a::PUBLIC;
            }
            if flags & (a::PRIVATE | a::STATIC | DEFAULT) == 0 {
                flags |= a::ABSTRACT;
            }
        }
        if flags & a::ABSTRACT != 0 && j::EnumConstant::cast(self.header.node).is_some() {
            return Err(error(
                self.header.node,
                "an enum constant cannot declare an abstract method",
            ));
        }
        if default && flags & (a::ABSTRACT | a::STATIC | a::PRIVATE) != 0
            || flags & a::ABSTRACT != 0
                && (self.header.flags & (a::ABSTRACT | a::ENUM) == 0
                    || flags & (a::PRIVATE | a::STATIC | a::NATIVE | a::STRICT | a::SYNCHRONIZED)
                        != 0)
            || flags & a::NATIVE != 0 && flags & a::STRICT != 0
        {
            return Err(error(node, "incompatible method modifiers"));
        }
        let body = match m.body().at(node)? {
            j::MethodBody::Block(b) => Implementation::Block(b),
            j::MethodBody::Token(_) => Implementation::Abstract,
        };
        if matches!(body, Implementation::Abstract) != (flags & (a::ABSTRACT | a::NATIVE) != 0) {
            return Err(error(node, "invalid method body or modifiers"));
        }
        let name = self.unit.text(m.name().at(node)?);
        let method = Method::new(node, name, flags & !(DEFAULT | a::STRICT), Ty::Void, body);
        self.add_method(method, m.parameters(), m.throws(), symbols)?;
        if default {
            let method = &self.methods.last().at(node)?.member;
            if symbols
                .get("java/lang/Object", node)?
                .methods
                .iter()
                .any(|m| {
                    m.access & a::PUBLIC != 0
                        && crate::validate::key(m) == crate::validate::key(method)
                })
            {
                return Err(error(node, "default method overrides an Object method"));
            }
        }
        Ok(())
    }

    pub(super) fn members(&mut self, class: &mut Class, symbols: &mut Symbols<'_>) -> Result<()> {
        let h = self.header;
        let interface = h.flags & a::INTERFACE != 0;
        for node in h
            .members
            .children()
            .filter_map(jolt_syntax::SyntaxElement::as_node)
        {
            if let Some(elem) = j::AnnotationElementDeclaration::cast(node) {
                let method = crate::annotations::element(self, elem, symbols)?;
                if self
                    .methods
                    .iter()
                    .any(|m| m.member.name == method.member.name)
                {
                    return Err(error(node, "duplicate annotation element"));
                }
                self.methods.push(method);
            } else if let Some(field) = j::FieldDeclaration::cast(node) {
                self.fields(field, class, symbols)?;
            } else if let Some(m) = j::MethodDeclaration::cast(node) {
                self.declare_method(m, interface, symbols)?;
            } else if let Some(c) = j::ConstructorDeclaration::cast(node) {
                if self.unit.text(c.name().at(node)?) != h.name {
                    return Err(error(node, "constructor name differs from class"));
                }
                let method = Method::new(
                    node,
                    "<init>",
                    if h.flags & a::ENUM != 0 {
                        modifiers(c.modifiers(), a::PRIVATE)? | a::PRIVATE
                    } else {
                        modifiers(c.modifiers(), VIS)?
                    },
                    Ty::Void,
                    Implementation::Constructor(Some(c.body().at(node)?)),
                );
                self.add_method(method, c.parameters(), c.throws(), symbols)?;
            } else if let Some(s) = j::StaticInitializer::cast(node) {
                self.initializers
                    .push(Initializer::Block(s.body().at(node)?, true));
            } else if let Some(s) = j::InstanceInitializer::cast(node) {
                self.initializers
                    .push(Initializer::Block(s.body().at(node)?, false));
            } else if j::EmptyDeclaration::cast(node).is_none()
                && j::ClassDeclaration::cast(node).is_none()
                && j::InterfaceDeclaration::cast(node).is_none()
                && j::AnnotationInterfaceDeclaration::cast(node).is_none()
                && j::EnumDeclaration::cast(node).is_none()
                && j::RecordDeclaration::cast(node).is_none()
                && !(j::CompactConstructorDeclaration::cast(node).is_some()
                    && j::RecordDeclaration::cast(h.node).is_some())
                && j::ImportDeclaration::cast(node).is_none()
            {
                return Err(feature(node));
            }
        }
        Ok(())
    }

    /// JLS §8.3.3. Compare against each declarator, including comma-separated
    /// ones, so both self references and reads of later fields are rejected.
    pub(super) fn forward_read(&self, name: &str, site: Node<'_>, static_init: bool) -> bool {
        self.field_sites
            .get(name)
            .is_some_and(|&(site_of_field, is_static)| {
                static_init == is_static
                    && site.text_range().start() < site_of_field.text_range().end()
            })
    }

    fn fields(
        &mut self,
        field: j::FieldDeclaration<'s>,
        class: &mut Class,
        symbols: &mut Symbols<'_>,
    ) -> Result<()> {
        let at = field.syntax();
        let mut flags = modifiers(
            field.modifiers(),
            VIS | a::STATIC | a::FINAL | a::TRANSIENT | a::VOLATILE,
        )?;
        if class.access & a::INTERFACE != 0 {
            if flags & !(a::PUBLIC | a::STATIC | a::FINAL) != 0 {
                return Err(error(at, "invalid interface field modifiers"));
            }
            flags |= a::PUBLIC | a::STATIC | a::FINAL;
        }
        if flags & a::FINAL != 0 && flags & a::VOLATILE != 0 {
            return Err(error(at, "final volatile field"));
        }
        let base = match symbols.ty(self.unit, field.r#type().at(at)?) {
            Err(e)
                if matches!(
                    e.detail.as_deref(),
                    Some(crate::diagnostic::Detail::MissingClass { .. })
                ) && symbols.body_depth == 0 =>
            {
                symbols.log.at(self.unit.source, e);
                return Ok(());
            }
            other => other?,
        };
        for var in field.declarators().at(at)?.elements().filter_map(item) {
            let ty = base.clone().array(dimensions(var.dimensions()), at)?;
            let token = var.name().at(at)?;
            let name = self.unit.text(token);
            let is_static = flags & a::STATIC != 0;
            if self
                .field_sites
                .insert(name, (var.syntax(), is_static))
                .is_some()
            {
                return Err(error(var.syntax(), format!("duplicate field {name}")));
            }
            let signature = ty.signature();
            let member = Member {
                deprecation: None,
                signature: (signature != ty.descriptor()).then_some(signature),
                name: name.into(),
                descriptor: ty.descriptor(),
                access: flags,
                constant: None,
                exceptions: vec![],
            };
            if let Some(value) = var.initializer() {
                // Gen.normalizeDefs uses vdef.pos (the name) for static
                // fields and vdef.pos() (the declaration start) for instances.
                let position = if is_static {
                    token.text_range().start()
                } else {
                    at.text_range().start()
                };
                self.initializers.push(Initializer::Field {
                    position,
                    name,
                    ty,
                    value,
                    is_static,
                });
            } else if class.access & a::INTERFACE != 0 {
                return Err(error(at, "missing initializer for interface field"));
            } else if flags & a::FINAL != 0 {
                self.finals.push((name.into(), is_static));
            }
            class.fields.push(member);
        }
        Ok(())
    }

    /// The explicit receiver names an existing instance. It contributes
    /// annotations but no argument to the source or JVM descriptor (JLS §8.4.1).
    fn receiver_parameter(
        &self,
        receiver: j::ReceiverParameter<'s>,
        method: &Method<'s>,
        symbols: &mut Symbols<'_>,
    ) -> Result<()> {
        let at = receiver.syntax();
        if method.member.access & a::STATIC != 0 {
            symbols.log.at(
                self.unit.source,
                crate::diagnostic::static_reference(at, "variable", "this".into()),
            );
            return Ok(());
        }
        let qualifier = receiver.qualifier().map(|token| self.unit.text(token));
        let ty = symbols.ty(self.unit, receiver.r#type().at(at)?)?;
        let owner = if method.member.name == "<init>" {
            let enclosing = std::iter::successors(self.header.node.parent(), |n| n.parent())
                .find_map(|n| self.unit.declared_name(n));
            if qualifier.is_none() || qualifier != enclosing {
                return Err(error(at, "expected enclosing instance receiver"));
            }
            // A local class in a constructor prologue names its lexical
            // owner here even though it cannot capture the uninitialized
            // instance. Its descriptor may have no enclosing parameter.
            if let Some(local) = symbols.local_types.get(&self.name)
                && self.header.source_flags & a::STATIC == 0
                && local
                    .method
                    .as_ref()
                    .is_some_and(|(name, _)| name == "<init>")
            {
                &local.owner
            } else {
                symbols.source[&self.name]
                    .enclosing_class
                    .as_deref()
                    .ok_or_else(|| {
                        crate::diagnostic::static_reference(at, "variable", "this".into())
                    })?
            }
        } else {
            if qualifier.is_some() {
                return Err(error(at, "unexpected receiver qualifier"));
            }
            &self.name
        };
        if ty.class_name() != Some(owner) {
            return Err(error(at, "receiver type must match enclosing class"));
        }
        // Method type parameters can shadow class variables with the
        // same name and erasure. A receiver cannot use those substitutes.
        if let Some(params) = crate::generics::parameters(method.node) {
            let shadowed: HashSet<_> = params
                .parameters()
                .at(at)?
                .elements()
                .filter_map(item)
                .filter_map(j::TypeParameter::name)
                .map(|n| self.unit.text(n))
                .collect();
            for arg in at
                .descendants()
                .filter_map(|n| j::TypeArgument::cast(n.as_node()?))
            {
                if let Some(j::Type::ClassType(c)) = arg.r#type()
                    && let Some(part) = c.segments().at(at)?.elements().find_map(item)
                    && let Some(j::NameSyntax::Name(name)) = part.name()
                    && shadowed.contains(self.unit.text(name.identifier().at(at)?))
                {
                    return Err(error(at, "receiver uses a method type parameter"));
                }
            }
        }
        let mut part = &ty;
        loop {
            let class = part.class_name().at(at)?;
            let expected = symbols
                .type_parameters
                .get(class)
                .map_or(&[][..], Vec::as_slice);
            if matches!(part, Ty::Variable(..)) || part.arguments() != expected {
                return Err(error(at, "receiver must use declaring type parameters"));
            }
            let Ty::Inner(_, inner) = part else { break };
            part = &inner.owner;
        }
        Ok(())
    }

    fn method_parameters(
        &self,
        method: &mut Method<'s>,
        params: Option<j::FormalParameterList<'s>>,
        symbols: &mut Symbols<'_>,
    ) -> Result<(String, Option<j::ReceiverParameter<'s>>)> {
        let node = method.node;
        let mut desc = String::from("(");
        let mut receiver = None;
        for (index, param) in params
            .into_iter()
            .flat_map(j::FormalParameterList::elements)
            .filter_map(item)
            .enumerate()
        {
            if let j::FormalParameterSyntax::ReceiverParameter(r) = param {
                if index != 0 {
                    return Err(error(r.syntax(), "invalid receiver parameter"));
                }
                receiver = Some(r);
                continue;
            }
            let j::FormalParameterSyntax::FormalParameter(p) = param else {
                return Err(feature(param.syntax()));
            };
            let ty = symbols.ty(self.unit, p.r#type().at(node)?)?.array(
                dimensions(p.dimensions()) + usize::from(p.ellipsis().is_some()),
                node,
            )?;
            if method.member.access & a::VARARGS != 0 {
                return Err(error(node, "varargs parameter must be last"));
            }
            if p.ellipsis().is_some() {
                if dimensions(p.dimensions()) != 0 {
                    return Err(error(
                        p.syntax(),
                        "array dimensions after a varargs parameter name",
                    ));
                }
                method.member.access |= a::VARARGS;
            }
            desc.push_str(&ty.descriptor());
            let name = p.name().at(node)?;
            if method
                .params
                .iter()
                .any(|(t, _, _)| self.unit.text(*t) == self.unit.text(name))
            {
                return Err(error(p.syntax(), "duplicate parameter name"));
            }
            method
                .params
                .push((name, ty, final_modifier(p.modifiers())?));
        }
        desc.push(')');
        Ok((desc, receiver))
    }

    fn add_method(
        &mut self,
        mut method: Method<'s>,
        params: Option<j::FormalParameterList<'s>>,
        throws: Option<j::ThrowsClause<'s>>,
        symbols: &mut Symbols<'_>,
    ) -> Result<()> {
        let node = method.node;
        // MemberEnter.signature attributes these in diagnostic order.
        let mut signature = crate::generics::prefix(node, Some((symbols, self.unit)), None)?;
        let (mut desc, receiver) = self.method_parameters(&mut method, params, symbols)?;
        if let Some(m) = j::MethodDeclaration::cast(node) {
            method.ret = symbols.ty(self.unit, m.return_type().at(node)?)?;
            if m.dimensions().is_some() {
                method.ret = method.ret.array(dimensions(m.dimensions()), node)?;
            }
        }
        if let Some(receiver) = receiver {
            self.receiver_parameter(receiver, &method, symbols)?;
        }
        let mut exceptions = vec![];
        for ty in throws
            .and_then(j::ThrowsClause::exceptions)
            .into_iter()
            .flat_map(j::TypeList::elements)
            .filter_map(item)
        {
            let ty = symbols.ty(self.unit, ty)?;
            let (Ty::Class(name) | Ty::Variable(_, name)) = &ty else {
                return Err(error(node, "expected exception type"));
            };
            method.member.exceptions.push(name.clone());
            exceptions.push(ty);
        }
        if self
            .methods
            .iter()
            .any(|m| m.member.name == method.member.name && m.member.descriptor.starts_with(&desc))
        {
            return Err(error(
                node,
                format!("duplicate method {}", method.member.name),
            ));
        }
        desc.push_str(&method.ret.descriptor());
        signature.push('(');
        for (_, ty, _) in &method.params {
            signature.push_str(&ty.signature());
        }
        signature.push(')');
        signature.push_str(&method.ret.signature());
        if exceptions.iter().any(|t| matches!(t, Ty::Variable(..))) {
            for ty in &exceptions {
                signature.push('^');
                signature.push_str(&ty.signature());
            }
            method.generic_throws = exceptions;
        }
        // Check.checkUnique compares signatures during member entry. Two
        // equivalent lists of bounds need not have the same first erasure.
        if signature.starts_with('<') && method.member.name != "<init>" {
            let receiver = symbols.implicit_type(&self.name);
            let key = symbols.method_key(&receiver, &signature, node)?;
            if self.methods.iter().any(|m| {
                m.member.name == method.member.name && m.generic_key.as_deref() == Some(&key)
            }) {
                return Err(error(node, "duplicate generic method signature"));
            }
            method.generic_key = Some(key.into_boxed_str());
        }
        method.member.signature = (signature != desc).then_some(signature);
        method.member.descriptor = desc;
        self.methods.push(method);
        Ok(())
    }

    fn emit_nest(&self, symbols: &Symbols<'_>, generated: &[Generated], out: &mut Writer) {
        let host = symbols.nest_host(&self.name);
        if let Some(local) = symbols.local_types.get(&self.name)
            && !local.member
        {
            out.enclosing_method(
                &local.owner,
                local.method.as_ref().map(|(n, d)| (n.as_str(), d.as_str())),
            );
        }
        if generated.is_empty() && symbols.source[&self.name].member_types.is_empty() {
            out.nest(host, &[]);
            return;
        }

        // Lower prepends locals to their lexical owner's trans_local list.
        // Initializers can be generated out of source order, so recover
        // declaration order before walking each owner's list backwards.
        let mut locals: HashMap<&str, Vec<_>> = HashMap::new();
        let mut synthetic = Vec::new();
        for file in generated {
            let Some(local) = symbols.local_types.get(&file.name) else {
                synthetic.push(file.name.as_str());
                continue;
            };
            if !local.member {
                let pos = self.header.node.node(local.site).text_range().start();
                locals
                    .entry(&local.owner)
                    .or_default()
                    .push((pos, file.name.as_str()));
            }
        }

        // ClassWriter.listNested visits members in reverse entry order,
        // each followed by its descendants, then the owner's locals.
        // Synthetic cache classes are already in reverse entry order.
        let mut entries = Vec::new();
        let mut pending = vec![(self.name.as_str(), host)];
        while let Some((name, owner)) = pending.pop() {
            if name != self.name {
                entries.push((name, owner));
                if self.name != host {
                    continue;
                }
            }
            if let Some(children) = locals.get_mut(name) {
                children.sort_unstable_by_key(|&(pos, _)| pos);
                pending.extend(children.iter().map(|&(_, child)| (child, name)));
            }
            if let Some(class) = symbols.source.get(name) {
                pending.extend(
                    class
                        .member_types
                        .iter()
                        .map(|(_, child)| (child.as_str(), name)),
                );
            }
            if name == host {
                pending.extend(synthetic.iter().rev().map(|&child| (child, name)));
            }
        }
        out.nest(host, &entries);
    }

    fn class_writer(
        &self,
        symbols: &Symbols<'_>,
        metadata: &crate::annotations::Metadata<'_>,
    ) -> Result<Writer> {
        let at = self.header.node;
        let c = &symbols.source[&self.name];
        let mut out = Writer::new(self.header.flags, &self.name, &self.parent);
        out.permitted_subclasses(&c.permitted_subclasses);
        if let Some(signature) = &c.signature {
            out.signature(signature);
        }
        if let Some(file) = self.unit.source.path.file_name().and_then(|s| s.to_str()) {
            out.source_file(file);
        }
        out.annotations(&metadata.class);
        for i in &c.interfaces {
            out.interface(i);
        }
        if j::RecordDeclaration::cast(at).is_some() {
            metadata.record(c, &mut out);
        }
        for f in &c.fields {
            out.field_with_metadata(
                f.access,
                &f.name,
                &f.descriptor,
                f.constant.as_ref().map(literals::constant),
                f.signature.as_deref(),
                metadata.fields.get(f.name.as_str()),
            );
        }
        for capture in self.captures.iter().filter(|c| c.constant.is_none()) {
            out.field(
                a::FINAL | a::SYNTHETIC,
                &capture.field,
                &capture.ty.descriptor(),
                None,
            );
        }
        let is_enum = j::EnumDeclaration::cast(at).is_some();
        if is_enum {
            crate::enums::emit_values_array(self, c, &mut out)?;
        }
        Ok(out)
    }

    pub(super) fn lower(&self, symbols: &mut Symbols<'_>) -> Result<Lowered<'_, 's>> {
        let outer = symbols.body_type_uses.replace(Vec::new());
        let result = self.lower_class(symbols);
        if let Some(uses) = std::mem::replace(&mut symbols.body_type_uses, outer) {
            crate::diagnostic::lint::type_uses(self, symbols, &uses);
        }
        result
    }

    fn lower_class(&self, symbols: &mut Symbols<'_>) -> Result<Lowered<'_, 's>> {
        let at = self.header.node;
        let metadata = crate::annotations::prepare(self, symbols)?;
        crate::diagnostic::lint::class(self, &metadata, symbols);
        let mut out = self.class_writer(symbols, &metadata)?;
        let first_generated = symbols.generated.len();
        let mut lambdas = crate::lambda::Lambdas::default();
        // Static blank finals need checking even when there is no
        // initialization code and therefore no <clinit> to lower.
        if !self.finals.is_empty()
            && !self
                .methods
                .iter()
                .any(|m| matches!(m.body, Implementation::StaticInit))
        {
            for (name, is_static) in &self.finals {
                if *is_static {
                    let offset = self.field_sites[name.as_str()].0.text_range().start();
                    symbols.log.at(
                        self.unit.source,
                        AssignmentIssue::Uninitialized.error(name, offset),
                    );
                }
            }
        }
        let mut initializer = None;
        let mut bridges = !self.bridges.is_empty();
        for m in &self.methods {
            // TransTypes appends bridges to the source definitions. Lower
            // then appends the record's mandated accessors and Object methods.
            if bridges && matches!(m.body, Implementation::Record) && m.member.name != "<init>" {
                self.emit_bridges(&mut out);
                bridges = false;
            }
            let mut attributes = crate::annotations::method(self, m, symbols)?;
            crate::diagnostic::lint::method(self, m, &attributes.annotations, symbols);
            let code = match Body::compile(self, m, symbols, &mut lambdas, None, None) {
                Ok((code, _)) => code,
                Err(e) if symbols.body_depth == 0 => {
                    // Resume attribution at the next member. No method in
                    // this environment can reach ClassWriter after failure.
                    symbols.log.at(self.unit.source, e);
                    symbols.outer_cache.pruned = false;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if matches!(m.body, Implementation::StaticInit) {
                initializer = code;
                continue;
            }
            if self.is_inner && m.member.name == "<init>" {
                self.inner_parameters(m, &mut attributes)?;
            }
            let descriptor = if self.header.flags & a::ENUM != 0 {
                crate::enums::method(m, &mut attributes)?
            } else {
                m.member.descriptor.as_str().into()
            };
            if matches!(m.body, Implementation::Record) {
                metadata.record_method(self.unit, m, &mut attributes);
            }
            // Every noncanonical constructor delegates. Only the canonical
            // constructor publishes parameter names without -parameters.
            if m.member.name == "<init>"
                && j::RecordDeclaration::cast(at).is_some()
                && m.delegates_to.get().is_none()
            {
                attributes.method_parameters = crate::records::parameters(self, m);
            }
            out.method_with_metadata(
                m.member.access,
                &m.member.name,
                &descriptor,
                code,
                &m.member.exceptions,
                attributes,
            );
        }
        // TransTypes enters bridges before Lower enters the enum array
        // factory and LambdaToMethod enters synthetic lambda bodies.
        if bridges {
            self.emit_bridges(&mut out);
        }
        if j::RecordDeclaration::cast(at).is_some() {
            let implicit = self.methods.first().is_some_and(|m| {
                m.member.name == "<init>" && j::RecordDeclaration::cast(m.node).is_some()
            });
            out.order_record_methods(implicit);
        } else if j::EnumDeclaration::cast(at).is_some() {
            out.order_enum_methods();
        }
        out.mark_accessor_position();
        lambdas.write(&mut out);
        // Gen.normalizeDefs appends <clinit> after the methods synthesized
        // by TransTypes and LambdaToMethod.
        self.emit_initializer(&mut out, initializer, symbols)?;
        self.validate_constructors(symbols);
        Ok(Lowered {
            decl: self,
            out,
            generated: first_generated..symbols.generated.len(),
        })
    }
}

/// An inner constructor may need an enclosing instance solely for a
/// descendant. Hold its code until all bodies in this nest are checked.
pub(super) struct Lowered<'d, 's> {
    decl: &'d Declaration<'s>,
    out: Writer,
    generated: std::ops::Range<usize>,
}

/// Local declarations live only for the duration of their enclosing
/// body. Keep their writers until `LambdaToMethod` has visited the nest.
pub(super) struct Generated {
    pub name: String,
    pub out: Writer,
    pub site: NodeId,
    pub constructor: crate::body::ConstructorReturn,
    pub methods: Vec<(String, String, NodeId)>,
}

impl Generated {
    pub(super) fn write(
        mut self,
        host: &Declaration<'_>,
        symbols: &mut Symbols<'_>,
    ) -> Result<ClassFile> {
        self.constructor
            .emit(&mut self.out, host.unit.lexical, symbols.maker_position);
        let bytes = self
            .out
            .finish_with(|name| symbols.member_class(name))
            .map_err(|e| {
                let location = match &e {
                    jolt_classfile::Error::Limit {
                        method: Some(key), ..
                    } => self
                        .methods
                        .iter()
                        .find(|(n, d, _)| n == &key.0 && d == &key.1)
                        .map_or(self.site, |(_, _, id)| *id),
                    _ => self.site,
                };
                crate::diagnostic::encoding(host.header.node.node(location), e)
            })?;
        Ok(ClassFile {
            name: self.name,
            bytes,
        })
    }
}

impl Lowered<'_, '_> {
    fn prepare(self, symbols: &mut Symbols<'_>) -> Result<Writer> {
        let Self {
            decl,
            mut out,
            generated,
        } = self;
        decl.check_capture_conflict(symbols)?;
        symbols.accessors.emit(decl, &mut out)?;
        if decl.is_inner {
            decl.emit_inner(symbols, &mut out)?;
        }
        let members = if symbols.nest_host(&decl.name) == decl.name {
            &symbols.generated[..]
        } else {
            &symbols.generated[generated]
        };
        decl.emit_nest(symbols, members, &mut out);
        decl.enter_references(symbols, &mut out);
        Ok(out)
    }

    pub(super) fn local(self, symbols: &mut Symbols<'_>) -> Result<Generated> {
        let decl = self.decl;
        Ok(Generated {
            name: decl.name.clone(),
            site: decl.header.node.id(),
            constructor: decl.constructor_return(),
            methods: decl
                .methods
                .iter()
                .map(|m| {
                    (
                        m.member.name.clone(),
                        m.member.descriptor.clone(),
                        m.node.id(),
                    )
                })
                .collect(),
            out: self.prepare(symbols)?,
        })
    }

    pub(super) fn finish(self, symbols: &mut Symbols<'_>) -> Result<ClassFile> {
        let decl = self.decl;
        let mut out = self.prepare(symbols)?;
        decl.constructor_return()
            .emit(&mut out, decl.unit.lexical, symbols.maker_position);
        let at = decl.header.node;
        let bytes = out
            .finish_with(|name| symbols.member_class(name))
            .map_err(|e| {
                let location = match &e {
                    jolt_classfile::Error::Limit {
                        method: Some(key), ..
                    } => decl
                        .methods
                        .iter()
                        .find(|m| m.member.name == key.0 && m.member.descriptor == key.1)
                        .map_or(at, |m| m.node),
                    _ => at,
                };
                crate::diagnostic::encoding(location, e)
            })?;
        Ok(ClassFile {
            name: decl.name.clone(),
            bytes,
        })
    }
}

impl<'s> Method<'s> {
    pub(super) fn new(
        node: Node<'s>,
        name: &str,
        access: u16,
        ret: Ty,
        body: Implementation<'s>,
    ) -> Self {
        let member = Member {
            deprecation: None,
            signature: None,
            name: name.into(),
            access,
            descriptor: format!("(){}", ret.descriptor()),
            constant: None,
            exceptions: vec![],
        };
        Self {
            node,
            member,
            params: vec![],
            ret,
            generic_throws: vec![],
            generic_key: None,
            body,
            delegates_to: std::sync::OnceLock::new(),
        }
    }
}

/// Definite assignment of blank final fields during initialization. Fields
/// with a declaration initializer are never assignable by the constructor.
#[derive(Clone, Default)]
pub(super) struct Finals {
    pub(super) names: Vec<String>,
    pub(super) assigned: Vec<Assignment>,
}

impl Finals {
    pub(super) fn new(class: &Declaration<'_>, method: &Method<'_>) -> Self {
        let mode = match method.body {
            Implementation::Constructor(_) | Implementation::Anonymous => Some(false),
            Implementation::StaticInit => Some(true),
            _ => None,
        };
        let names: Vec<_> = class
            .finals
            .iter()
            .filter(|(_, s)| Some(*s) == mode)
            .map(|(n, _)| n.clone())
            .collect();
        Self {
            assigned: vec![Assignment::Never; names.len()],
            names,
        }
    }

    pub(super) fn read(&self, name: &str, at: Node<'_>) -> Result<()> {
        if let Some(i) = self.names.iter().position(|n| n == name)
            && !self.assigned[i].is_assigned()
        {
            return Err(AssignmentIssue::Uninitialized.error(name, variable_position(at)));
        }
        Ok(())
    }

    pub(super) fn write(&mut self, name: &str) -> Option<(usize, Assignment)> {
        let index = self.names.iter().position(|n| n == name)?;
        Some((
            index,
            std::mem::replace(&mut self.assigned[index], Assignment::Always),
        ))
    }
}
