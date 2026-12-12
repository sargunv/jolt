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

//! Check.warnOnExplicitStrictfp and declaration-scoped lint suppression.
use crate::{
    Node,
    body::Local,
    declarations::Declaration,
    item,
    symbols::{Symbols, qualified},
    types::Ty,
};
use jolt_classpath::Constant;
use jolt_java_syntax::{self as j, JavaSyntaxKind as K};
use jolt_syntax::{AstNode, SyntaxToken};

/// An enclosing strict class implicitly made its members strict in older
/// Java releases. Only explicit modifiers get the Java 17+ warning.
pub(crate) fn strictfp(class: &Declaration<'_>, symbols: &mut Symbols<'_>) {
    let at = class.header.node;
    if let Some(keyword) = strict_type(at) {
        warn(class, symbols, at, keyword);
    }
    for method in &class.methods {
        if let Some(m) = j::MethodDeclaration::cast(method.node)
            && explicit(m.modifiers())
            && let Some(name) = m.name()
        {
            warn(class, symbols, method.node, name);
        }
    }
}

fn explicit(modifiers: Option<j::ModifierList<'_>>) -> bool {
    modifiers.is_some_and(|list| {
        list.items().any(
            |m| matches!(m, j::ModifierElement::Token(t) if t.kind() == K::StrictfpKw.to_raw()),
        )
    })
}

fn strict_type(at: Node<'_>) -> Option<SyntaxToken<'_>> {
    use j::ClassBodyMember as M;
    let (mods, keyword) = match M::cast(at)? {
        M::ClassDeclaration(c) => (c.modifiers(), c.class_keyword()),
        M::EnumDeclaration(e) => (e.modifiers(), e.enum_keyword()),
        M::RecordDeclaration(r) => (r.modifiers(), r.record_keyword()),
        M::InterfaceDeclaration(i) => (i.modifiers(), i.interface_keyword()),
        M::AnnotationInterfaceDeclaration(i) => (i.modifiers(), i.interface_keyword()),
        _ => return None,
    };
    keyword.filter(|_| explicit(mods))
}

fn warn(class: &Declaration<'_>, symbols: &mut Symbols<'_>, at: Node<'_>, token: SyntaxToken<'_>) {
    if !suppressed(class, symbols, at, &[], "strictfp") {
        symbols
            .log
            .strictfp(class.unit.source, token.text_range().start());
    }
}

/// `Check.checkVarargsMethodDecl` checks the declared element type before
/// body attribution. An unchecked declaration can itself trigger the note
/// even if no caller ever invokes the method.
pub(crate) fn varargs(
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
        if let Some(name) = j::MethodDeclaration::cast(at)
            .and_then(j::MethodDeclaration::name)
            .or_else(|| {
                j::ConstructorDeclaration::cast(at).and_then(j::ConstructorDeclaration::name)
            })
            .or_else(|| {
                j::CompactConstructorDeclaration::cast(at)
                    .and_then(j::CompactConstructorDeclaration::name)
            })
        {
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
            | K::ConstructorDeclaration
            | K::CompactConstructorDeclaration
            | K::FieldDeclaration
            | K::EnumConstant
            | K::FormalParameter => &[],
            _ => continue,
        };
        for ann in annotations(scope) {
            let Some(name) = ann.name() else { continue };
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
