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

//! Declaration diagnostics and declaration-scoped lint suppression.
use crate::{
    Node, Source,
    body::{Body, Local},
    declarations::{Declaration, Unit},
    item,
    symbols::{Resolved, Symbols, qualified},
    types::Ty,
};
use jolt_classfile::Annotations;
use jolt_classpath::{Constant, Deprecation};
use jolt_java_syntax::{self as j, JavaSyntaxKind as K};
use jolt_syntax::{AstNode, SyntaxToken, TextSize};

/// Overrides are matched before source annotations and their constant
/// arguments are available. Keep a stable method table index until Attr.
pub(crate) struct Override {
    pub site: jolt_syntax::NodeId,
    pub owner: String,
    pub index: usize,
    pub deprecated: bool,
    pub unchecked: bool,
}

fn overrides(class: &Declaration<'_>, symbols: &mut Symbols<'_>) {
    let at = class.header.node;
    let mut abstract_methods = Vec::new();
    for lint in &class.override_lints {
        let site = at.node(lint.site);
        let Ok(owner) = symbols.get(&lint.owner, site) else {
            continue;
        };
        let parent = &owner.methods[lint.index];
        // Check.checkImplementations runs under the class's lint scope.
        // Check.checkOverride augments the scope for deprecation warnings.
        let scope = if parent.access & jolt_classfile::access::ABSTRACT != 0 {
            at
        } else {
            site
        };
        if lint.deprecated
            && let Some(status) = parent.deprecation
        {
            if status == Deprecation::Removal && scope == at {
                abstract_methods.push((lint, parent.clone()));
            } else {
                let member = parent.clone();
                check_deprecated(
                    class,
                    symbols,
                    site,
                    &[],
                    &lint.owner,
                    status,
                    Some(&member),
                );
            }
        }
        if lint.unchecked {
            unchecked(class, symbols, scope, &[]);
        }
    }
    // Check.checkImplementations visits the closure by descending rank,
    // then qualified name. A scope enumerates members in reverse order.
    if abstract_methods.len() > 1 {
        let mut ranks = std::collections::HashMap::new();
        abstract_methods.sort_by_cached_key(|(lint, _)| {
            (
                std::cmp::Reverse(rank(&lint.owner, symbols, at, &mut ranks)),
                lint.owner.replace(['/', '$'], "."),
                std::cmp::Reverse(lint.index),
            )
        });
    }
    for (lint, member) in abstract_methods {
        check_deprecated(
            class,
            symbols,
            at.node(lint.site),
            &[],
            &lint.owner,
            Deprecation::Removal,
            Some(&member),
        );
    }
}

/// Types.rank is the longest supertype path to Object. Visit each
/// reachable declaration at most twice, even for a binary cycle.
fn rank(
    name: &str,
    symbols: &mut Symbols<'_>,
    at: Node<'_>,
    ranks: &mut std::collections::HashMap<String, usize>,
) -> usize {
    let mut pending = vec![(name.to_owned(), false)];
    while let Some((ty, finish)) = pending.pop() {
        if !finish && ranks.contains_key(&ty) {
            continue;
        }
        let Ok(class) = symbols.get(&ty, at) else {
            continue;
        };
        let parents = class.super_name.iter().chain(&class.interfaces);
        if finish {
            let rank = parents
                .filter_map(|p| ranks.get(p))
                .max()
                .map_or(0, |r| r + 1);
            ranks.insert(ty, rank);
        } else {
            ranks.insert(ty.clone(), 0);
            pending.push((ty, true));
            pending.extend(parents.map(|parent| (parent.clone(), false)));
        }
    }
    ranks.get(name).copied().unwrap_or_default()
}

pub(crate) fn class(
    class: &Declaration<'_>,
    metadata: &crate::annotations::Metadata<'_>,
    symbols: &mut Symbols<'_>,
) {
    type_uses(class, symbols, &class.type_uses);
    let at = class.header.node;
    overrides(class, symbols);
    if let Some((modifiers, keyword)) = type_declaration(at) {
        if explicit(modifiers) {
            strictfp(class, symbols, at, keyword);
        }
        if missing_deprecated(&metadata.class) {
            dep_ann(class, symbols, at, keyword, at.text_range().end());
        }
    }
    if metadata.fields.values().any(missing_deprecated) {
        // Preserve declaration order even when the warning limit is reached.
        let fields: Vec<_> = symbols.source[&class.name]
            .fields
            .iter()
            .filter(|f| {
                metadata
                    .fields
                    .get(f.name.as_str())
                    .is_some_and(missing_deprecated)
            })
            .filter_map(|f| {
                class
                    .field_sites
                    .get(f.name.as_str())
                    .map(|&(node, _)| node)
            })
            .collect();
        for node in fields {
            let name = j::VariableDeclarator::cast(node)
                .and_then(j::VariableDeclarator::name)
                .or_else(|| j::EnumConstant::cast(node)?.syntax().first_token());
            if let Some(name) = name {
                dep_ann(class, symbols, node, name, name.text_range().start());
            }
        }
    }
}

/// `Check.checkDeprecatedAnnotation` tests the independent Deprecated flag
/// against the resolved annotation. A user-defined Deprecated does not count.
fn missing_deprecated(annotations: &Annotations) -> bool {
    annotations.deprecated
        && !annotations
            .visible
            .iter()
            .any(|a| a.descriptor == "Ljava/lang/Deprecated;")
}

fn dep_ann(
    class: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
    at: Node<'_>,
    token: SyntaxToken<'_>,
    order: jolt_syntax::TextSize,
) {
    if !suppressed(class, symbols, at, &[], "dep-ann") {
        symbols.log.at(
            class.unit.source,
            crate::Error {
                offset: token.text_range().start(),
                kind: crate::DiagnosticKind::Warning,
                message: "deprecated item is not annotated with @Deprecated".into(),
                detail: Some(Box::new(super::Detail::MissingDeprecatedAnnotation {
                    order,
                })),
            },
        );
    }
}

/// An enclosing strict class implicitly made its members strict in older
/// Java releases. Only explicit modifiers get the Java 17+ warning.
fn explicit(modifiers: Option<j::ModifierList<'_>>) -> bool {
    modifiers.is_some_and(|list| {
        list.items().any(
            |m| matches!(m, j::ModifierElement::Token(t) if t.kind() == K::StrictfpKw.to_raw()),
        )
    })
}

fn type_declaration(at: Node<'_>) -> Option<(Option<j::ModifierList<'_>>, SyntaxToken<'_>)> {
    use j::ClassBodyMember as M;
    let (mods, keyword) = match M::cast(at)? {
        M::ClassDeclaration(c) => (c.modifiers(), c.class_keyword()),
        M::EnumDeclaration(e) => (e.modifiers(), e.enum_keyword()),
        M::RecordDeclaration(r) => (r.modifiers(), r.record_keyword()),
        M::InterfaceDeclaration(i) => (i.modifiers(), i.interface_keyword()),
        M::AnnotationInterfaceDeclaration(i) => (i.modifiers(), i.interface_keyword()),
        _ => return None,
    };
    Some((mods, keyword?))
}

fn strictfp(
    class: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
    at: Node<'_>,
    token: SyntaxToken<'_>,
) {
    if !suppressed(class, symbols, at, &[], "strictfp") {
        symbols
            .log
            .strictfp(class.unit.source, token.text_range().start());
    }
}

fn method_name(at: Node<'_>) -> Option<SyntaxToken<'_>> {
    use j::ClassBodyMember as M;
    if let Some(a) = j::AnnotationElementDeclaration::cast(at) {
        return a.name();
    }
    match M::cast(at)? {
        M::MethodDeclaration(m) => m.name(),
        M::ConstructorDeclaration(c) => c.name(),
        M::CompactConstructorDeclaration(c) => c.name(),
        _ => None,
    }
}

pub(crate) fn method(
    class: &Declaration<'_>,
    method: &crate::declarations::Method<'_>,
    annotations: &Annotations,
    symbols: &mut Symbols<'_>,
) {
    let at = method.node;
    if let Some(m) = j::MethodDeclaration::cast(at)
        && explicit(m.modifiers())
        && let Some(name) = m.name()
    {
        strictfp(class, symbols, at, name);
    }
    if missing_deprecated(annotations)
        && let Some(name) = method_name(at)
    {
        dep_ann(class, symbols, at, name, name.text_range().start());
    }
    varargs(class, method, annotations, symbols);
}

/// `Check.checkVarargsMethodDecl` checks the declared element type before
/// body attribution. An unchecked declaration can itself trigger the note
/// even if no caller ever invokes the method.
fn varargs(
    class: &Declaration<'_>,
    method: &crate::declarations::Method<'_>,
    annotations: &jolt_classfile::Annotations,
    symbols: &mut Symbols<'_>,
) {
    use jolt_classfile::access::{FINAL, PRIVATE, STATIC, VARARGS};
    let flags = method.member.access;
    let variadic = flags & VARARGS != 0;
    if annotations
        .visible
        .iter()
        .any(|a| a.descriptor == "Ljava/lang/SafeVarargs;")
    {
        if variadic && (method.member.name == "<init>" || flags & (STATIC | FINAL | PRIVATE) != 0) {
            return;
        }
        let at = method.node;
        let mut failure = crate::error(at, "invalid @SafeVarargs annotation").with_detail(
            super::Detail::InvalidSafeVarargs {
                method: super::method_name(class, method),
                variadic,
            },
        );
        if let Some(name) = method_name(at) {
            failure.offset = name.text_range().start();
        }
        symbols.log.at(class.unit.source, failure);
    } else if variadic
        && method
            .params
            .last()
            .is_some_and(|(_, ty, _)| !ty.reifiable())
    {
        unchecked(class, symbols, method.node, &[]);
    }
}

pub(crate) fn unchecked(
    class: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
    at: Node<'_>,
    locals: &[Local<'_>],
) {
    if !suppressed(class, symbols, at, locals, "unchecked") {
        symbols.log.unchecked(class.unit.source);
    }
}

/// The warning belongs to the final argument itself. javac positions
/// method invocations on the opening parenthesis and selections on the dot.
pub(crate) fn inexact_call(
    source: &Source,
    symbols: &mut Symbols<'_>,
    last: j::Expression<'_>,
    element: &Ty,
) {
    let element = element.to_string().replace('$', ".").replace(", ", ",");
    symbols.log.at(source, crate::Error {
        offset: crate::body::expression_pos(last),
        kind: crate::DiagnosticKind::Warning,
        message: format!("inexact argument type for non-varargs call. Cast to {element} for a varargs call or {element}[] for a non-varargs call"),
        detail: Some(Box::new(super::Detail::InexactNonVarargsCall { element, order: last.syntax().text_range().end() })),
    });
}

/// Lint.augment adds the keys of each declaration on the lexical path.
/// A parameter's annotation applies to that parameter alone. Only the
/// declaration's own annotation lists can cover its initializer or body.
fn suppressed(
    class: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
    at: Node<'_>,
    locals: &[Local<'_>],
    category: &str,
) -> bool {
    for scope in std::iter::successors(Some(at), |n| n.parent()) {
        let bindings = match K::from_raw(scope.kind()) {
            K::LocalVariableDeclaration
            | K::ResourceVariableDeclaration
            | K::LambdaParameter
            | K::CatchParameter
            | K::EnhancedForVariable => locals,
            // A local at the use site cannot shadow a field mentioned
            // by an annotation on the enclosing class or method.
            K::ClassDeclaration
            | K::RecordDeclaration
            | K::EnumDeclaration
            | K::InterfaceDeclaration
            | K::AnnotationInterfaceDeclaration
            | K::MethodDeclaration
            | K::AnnotationElementDeclaration
            | K::ConstructorDeclaration
            | K::CompactConstructorDeclaration
            | K::FieldDeclaration
            | K::EnumConstant
            | K::FormalParameter => &[],
            _ => continue,
        };
        if category == "deprecation" && scope.first_token().is_some_and(j::has_deprecated_tag) {
            return true;
        }
        for ann in annotations(scope) {
            let Some(name) = ann.name() else { continue };
            if category == "deprecation"
                && name
                    .syntax()
                    .last_token()
                    .is_some_and(|t| class.unit.text(t) == "Deprecated")
                && matches!(symbols.resolve(class.unit, &qualified(name), ann.syntax()), Ok(Some(owner)) if owner == "java/lang/Deprecated")
            {
                return true;
            }
            if name
                .syntax()
                .last_token()
                .is_none_or(|t| class.unit.text(t) != "SuppressWarnings")
            {
                continue;
            }
            let owner = symbols.resolve(class.unit, &qualified(name), ann.syntax());
            if matches!(owner, Ok(Some(name)) if name == "java/lang/SuppressWarnings")
                && contains(class, symbols, ann, bindings, category)
            {
                return true;
            }
        }
    }
    false
}

fn annotations(scope: Node<'_>) -> impl Iterator<Item = j::Annotation<'_>> {
    scope
        .children()
        .filter_map(jolt_syntax::SyntaxElement::as_node)
        .filter(|n| {
            matches!(
                K::from_raw(n.kind()),
                K::ModifierList
                    | K::AnnotationList
                    | K::ParameterModifierList
                    | K::LambdaModifierList
            )
        })
        .flat_map(Node::children)
        .filter_map(|e| j::Annotation::cast(e.as_node()?))
}

/// Annotation attribution diagnoses malformed arguments. Read only a
/// recognized string key here, including a constant expression (§15.29).
fn contains(
    class: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
    ann: j::Annotation<'_>,
    locals: &[Local<'_>],
    category: &str,
) -> bool {
    use j::AnnotationElementValueContent as E;
    let Some(arg) = ann
        .arguments()
        .and_then(j::AnnotationArgumentList::elements)
        .and_then(|args| args.elements().find_map(item))
    else {
        return false;
    };
    let value = match arg {
        j::AnnotationArgumentSyntax::AnnotationElementValue(value) => Some(value),
        j::AnnotationArgumentSyntax::AnnotationElementValuePair(pair) => pair.value(),
        j::AnnotationArgumentSyntax::Bogus(_) => None,
    };
    let Some(value) = value else { return false };
    let mut matches = |v: j::AnnotationElementValue<'_>| {
        let Some(E::Expression(expr)) = v.value() else {
            return false;
        };
        match crate::constants::annotation(class, symbols, locals, expr, &Ty::string()) {
            Ok(Constant::String(text)) => text == category,
            Ok(Constant::Utf16(units)) => units.into_iter().eq(category.encode_utf16()),
            _ => false,
        }
    };
    if let Some(E::AnnotationArrayInitializer(array)) = value.value() {
        array
            .values()
            .into_iter()
            .flat_map(j::AnnotationElementValueList::elements)
            .filter_map(item)
            .any(matches)
    } else {
        matches(value)
    }
}

/// Resolve deprecation after annotation attribution. Signatures can mention
/// source classes that have not been completed when the type is first read.
pub(crate) fn type_uses(
    class: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
    uses: &[(String, jolt_syntax::NodeId)],
) {
    for (owner, id) in uses {
        type_use(class, symbols, owner, class.header.node.node(*id), &[]);
    }
}

pub(crate) fn type_use(
    class: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
    owner: &str,
    at: Node<'_>,
    locals: &[Local<'_>],
) {
    let Ok(ty) = symbols.get(owner, at) else {
        return;
    };
    let proprietary = ty.proprietary;
    if let Some(status) = ty.deprecation {
        check_deprecated(class, symbols, at, locals, owner, status, None);
    }
    if proprietary {
        warn_proprietary(
            class.unit.source,
            symbols,
            owner,
            use_position(at),
            type_order(at),
        );
    }
}

pub(crate) fn import(
    unit: &Unit<'_>,
    symbols: &mut Symbols<'_>,
    owner: &str,
    offset: TextSize,
    qualifier: bool,
    at: Node<'_>,
) -> crate::Result<()> {
    let declaration = symbols.get(owner, at)?;
    let proprietary = declaration.proprietary;
    if qualifier {
        match declaration.deprecation {
            Some(Deprecation::Removal) => {
                let (symbol, location) = type_location(declaration);
                warn_removal(unit.source, symbols, offset, offset, symbol, location);
            }
            Some(Deprecation::Standard) => symbols.log.deprecated(unit.source),
            None => (),
        }
    }
    if proprietary {
        warn_proprietary(unit.source, symbols, owner, offset, offset);
    }
    Ok(())
}

/// Check.checkSunAPI reports a mandatory warning regardless of lint suppression.
fn warn_proprietary(
    source: &Source,
    symbols: &mut Symbols<'_>,
    owner: &str,
    offset: TextSize,
    order: TextSize,
) {
    let symbol = owner.replace(['/', '$'], ".");
    symbols.log.at(
        source,
        crate::Error {
            offset,
            kind: crate::DiagnosticKind::Warning,
            message: format!(
                "{symbol} is internal proprietary API and may be removed in a future release"
            ),
            detail: Some(Box::new(super::Detail::Proprietary { symbol, order })),
        },
    );
}

impl Body<'_, '_, '_> {
    pub(crate) fn deprecated_member(&mut self, resolved: &Resolved, at: Node<'_>) {
        if let Some(status) = resolved.member.deprecation {
            check_deprecated(
                self.class,
                self.symbols,
                at,
                &self.locals,
                &resolved.owner,
                status,
                Some(&resolved.member),
            );
        }
    }
}

/// `Check.checkDeprecated` and `Check.warnDeprecated`. A use inside the
/// same top-level type is exempt. Removal warnings have their own lint key
/// and apply even in declarations that are themselves deprecated.
fn check_deprecated(
    class: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
    at: Node<'_>,
    locals: &[Local<'_>],
    owner: &str,
    status: Deprecation,
    member: Option<&jolt_classpath::Member>,
) {
    if symbols.nest_host(owner) == symbols.nest_host(&class.name) {
        return;
    }
    if status == Deprecation::Standard {
        if !suppressed(class, symbols, at, locals, "deprecation") {
            symbols.log.deprecated(class.unit.source);
        }
        return;
    }
    if suppressed(class, symbols, at, locals, "removal") {
        return;
    }
    let (symbol, location, order) = if let Some(m) = member {
        let order = if let Some(name) = method_name(at) {
            if m.access & jolt_classfile::access::ABSTRACT != 0 {
                class.header.node.text_range().start()
            } else {
                name.text_range().start()
            }
        } else {
            at.text_range().end()
        };
        (
            member_name(owner, m, at),
            owner.replace(['/', '$'], "."),
            order,
        )
    } else if let Ok(c) = symbols.get(owner, at) {
        let (name, location) = type_location(c);
        (name, location, type_order(at))
    } else {
        return;
    };
    warn_removal(
        class.unit.source,
        symbols,
        use_position(at),
        order,
        symbol,
        location,
    );
}

fn type_location(class: &jolt_classpath::Class) -> (String, String) {
    let location = if let Some((outer, _)) = &class.member_of {
        outer.replace(['/', '$'], ".")
    } else if let Some((pkg, _)) = class.name.rsplit_once('/') {
        pkg.replace('/', ".")
    } else {
        "compiler.misc.unnamed.package".to_owned()
    };
    (class.name.replace(['/', '$'], "."), location)
}

fn member_name(owner: &str, m: &jolt_classpath::Member, at: Node<'_>) -> String {
    let name = if m.name == "<init>" {
        owner.rsplit(['/', '$']).next().unwrap_or(owner)
    } else {
        &m.name
    };
    if !m.descriptor.starts_with('(') {
        return name.to_owned();
    }
    // MethodSymbol.toString uses the declaration's type variables and
    // formal types even when the invocation has inferred concrete arguments.
    if let Some((variables, parameters)) = m
        .signature
        .as_deref()
        .and_then(Symbols::diagnostic_parameters)
    {
        let mut symbol = String::new();
        if !variables.is_empty() {
            symbol.push('<');
            symbol.push_str(&variables.join(","));
            symbol.push('>');
        }
        symbol.push_str(name);
        return super::append_parameters(symbol, m, parameters.iter())
            .replace(", ", ",")
            .replace('$', ".");
    }
    if let Ok((parameters, _)) = Ty::method(&m.descriptor, at) {
        return super::append_parameters(name.to_owned(), m, parameters.iter()).replace('$', ".");
    }
    name.to_owned()
}

fn warn_removal(
    source: &Source,
    symbols: &mut Symbols<'_>,
    offset: TextSize,
    order: TextSize,
    symbol: String,
    location: String,
) {
    symbols.log.at(
        source,
        crate::Error {
            offset,
            kind: crate::DiagnosticKind::Warning,
            message: format!("{symbol} in {location} has been deprecated and marked for removal"),
            detail: Some(Box::new(super::Detail::DeprecatedForRemoval {
                order,
                symbol,
                location,
            })),
        },
    );
}

// Attr.visitApply attributes the actual arguments before selecting the
// method's declaring type. Keep the diagnostic anchored to the qualifier.
fn type_order(at: Node<'_>) -> TextSize {
    at.parent()
        .and_then(j::QualifiedMethodInvocation::cast)
        .map_or_else(|| use_position(at), |call| call.syntax().text_range().end())
}

// javac positions a qualified selection on the dot preceding its last name.
fn use_position(at: Node<'_>) -> jolt_syntax::TextSize {
    if let Some(name) = method_name(at) {
        return name.text_range().start();
    }
    let call =
        j::QualifiedMethodInvocation::cast(at).or_else(
            || match j::MethodInvocationExpression::cast(at)?.form()? {
                j::MethodInvocationFormSyntax::QualifiedMethodInvocation(q) => Some(q),
                _ => None,
            },
        );
    let dot = call
        .and_then(j::QualifiedMethodInvocation::dot)
        .or_else(|| j::FieldAccessExpression::cast(at)?.dot())
        .or_else(|| {
            let first = j::ClassType::cast(at)?
                .segments()?
                .elements()
                .find_map(item)?;
            let last = first.name()?.syntax().last_token()?;
            last.prev().filter(|t| t.kind() == K::Dot.to_raw())
        });
    dot.map_or_else(|| at.text_range().start(), |t| t.text_range().start())
}
