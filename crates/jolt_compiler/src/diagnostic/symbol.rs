/*
 * Copyright (c) 2009, 2024, Oracle and/or its affiliates. All rights reserved.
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
// Modified for Jolt on 2026-12-13. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Declaration symbols in diagnostics. Always print the declaration's
//! formal types, even when invocation inference has substituted them.
use crate::{
    Node,
    symbols::{Resolved, Symbols},
    types::Ty,
};
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::fmt::Write;

pub(super) fn method_symbol(
    method: &Resolved,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> (String, String) {
    member_symbol(&method.owner, &method.member, at, symbols)
}

pub(crate) fn member_symbol(
    owner: &str,
    member: &Member,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> (String, String) {
    let params = member
        .signature
        .as_deref()
        .and_then(Symbols::diagnostic_parameters)
        .or_else(|| {
            if !member.descriptor.starts_with('(') {
                return None;
            }
            let (types, _) = symbols
                .source_parameters(owner, &member.name, &member.descriptor, at)
                .ok()?;
            Some((Vec::new(), types))
        });
    render_member(owner, member, params, at, symbols)
}

/// Before lowering, a constructor descriptor contains only declared
/// parameters. There are no enclosing or captured arguments to strip.
pub(crate) fn source_member_symbol(
    owner: &str,
    member: &Member,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> (String, String) {
    let signature = member.signature.as_deref().unwrap_or(&member.descriptor);
    render_member(
        owner,
        member,
        Symbols::diagnostic_parameters(signature),
        at,
        symbols,
    )
}

/// `RichPrinter.visitMethodSymbol` uses the qualified owner for constructors.
fn render_member(
    owner: &str,
    member: &Member,
    params: Option<(Vec<&str>, Vec<Ty>)>,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> (String, String) {
    let location = class_name(owner, at, symbols);
    let name = if member.name == "<init>" {
        &location
    } else {
        &member.name
    };
    let Some((variables, parameters)) = params else {
        return (name.to_owned(), location);
    };
    let mut symbol = String::new();
    if !variables.is_empty() {
        symbol.push('<');
        symbol.push_str(&variables.join(","));
        symbol.push('>');
    }
    symbol.push_str(name);
    let mut printer = TypePrinter::default();
    let symbol = append_parameters(symbol, member, parameters.iter(), |text, ty| {
        let start = text.len();
        if printer.render(text, ty, at, symbols).is_err() {
            text.truncate(start);
            write!(text, "{ty}").unwrap();
        }
    });
    (symbol, location)
}

/// `Printer.printMethodArgs`. Only the outer dimension of the final
/// parameter becomes an ellipsis.
pub(super) fn append_parameters<'a>(
    mut text: String,
    method: &Member,
    params: impl ExactSizeIterator<Item = &'a Ty>,
    mut print: impl FnMut(&mut String, &Ty),
) -> String {
    let count = params.len();
    text.push('(');
    for (index, ty) in params.enumerate() {
        if index != 0 {
            text.push(',');
        }
        if method.access & jolt_classfile::access::VARARGS != 0
            && index + 1 == count
            && let Ty::Array(element) = ty
        {
            print(&mut text, element);
            text.push_str("...");
        } else {
            print(&mut text, ty);
        }
    }
    text.push(')');
    text
}

/// Resolve member boundaries from the class declaration. A dollar sign
/// can be part of a Java identifier, and local owners have no package.
pub(crate) fn class_name(mut name: &str, at: Node<'_>, symbols: &mut Symbols<'_>) -> String {
    let mut members = Vec::new();
    let mut display = loop {
        if !name.contains('$') {
            break name.replace('/', ".");
        }
        let (outer, simple) = if let Some(local) = symbols.local_types.get(name) {
            if local.simple.is_empty() {
                break format!("compiler.misc.anonymous.class: {}", name.replace('/', "."));
            }
            if !local.member {
                break local.simple.clone();
            }
            (&local.owner, &local.simple)
        } else if let Ok(class) = symbols.get(name, at)
            && let Some((outer, simple)) = &class.member_of
        {
            (outer, simple)
        } else {
            break name.replace('/', ".");
        };
        // Only follow proper prefixes, even for malformed InnerClasses.
        let Some(parent) = name
            .strip_suffix(simple)
            .and_then(|n| n.strip_suffix('$'))
            .filter(|n| *n == outer)
        else {
            break name.replace('/', ".");
        };
        members.push(&name[parent.len() + 1..]);
        name = parent;
    };
    for member in members.into_iter().rev() {
        display.push('.');
        display.push_str(member);
    }
    display
}

/// `Kinds.kindName` treats annotation types as classes, even though they
/// also carry the interface flag.
pub(crate) fn class_kind(flags: u16, record: bool) -> &'static str {
    use jolt_classfile::access;
    if record {
        "record"
    } else if flags & access::ENUM != 0 {
        "enum"
    } else if flags & (access::ANNOTATION | access::INTERFACE) == access::INTERFACE {
        "interface"
    } else {
        "class"
    }
}

/// `Check.duplicateError` uses the source scope that owns a local. Lambdas
/// share that scope, except in a field initializer where `Attr.lambdaEnv`
/// creates a synthetic zero-argument constructor or class initializer.
pub(crate) fn local_owner<'s>(
    class: &crate::Declaration<'s>,
    at: Node<'s>,
    symbols: &mut Symbols<'_>,
) -> (String, bool) {
    use j::JavaSyntaxKind as K;
    let mut lambda = false;
    let mut static_init = false;
    for scope in std::iter::successors(Some(at), |n| n.parent()) {
        if scope == class.header.node {
            break;
        }
        match K::from_raw(scope.kind()) {
            K::LambdaExpression => lambda = true,
            K::MethodDeclaration | K::ConstructorDeclaration | K::CompactConstructorDeclaration => {
                if let Some(m) = class.methods.iter().find(|m| m.node == scope) {
                    let kind = if m.member.name == "<init>" {
                        "constructor"
                    } else {
                        "method"
                    };
                    let (name, _) = member_symbol(&class.name, &m.member, at, symbols);
                    return (format!("kindname.{kind}, {name}"), false);
                }
            }
            K::StaticInitializer => {
                static_init = true;
                break;
            }
            K::InstanceInitializer => break,
            K::VariableDeclarator | K::EnumConstant => {
                let token = j::VariableDeclarator::cast(scope)
                    .and_then(j::VariableDeclarator::name)
                    .or_else(|| j::EnumConstant::cast(scope)?.name());
                if let Some(field) = token.map(|t| class.unit.text(t))
                    && let Some(&(site, is_static)) = class.field_sites.get(field)
                    && site == scope
                {
                    if !lambda {
                        return (format!("kindname.variable, {field}"), false);
                    }
                    if !is_static {
                        let name = class_name(&class.name, at, symbols);
                        return (format!("kindname.constructor, {name}()"), false);
                    }
                    static_init = true;
                    break;
                }
            }
            _ => {}
        }
    }
    let block = if static_init { "static" } else { "instance" };
    let kind = class_kind(
        class.header.flags,
        j::RecordDeclaration::can_cast(class.header.node.kind()),
    );
    let name = class_name(&class.name, at, symbols);
    (
        format!("kindname.{block}.init, kindname.{kind}, {name}"),
        true,
    )
}

/// Resolve reports a single inapplicable symbol with its owner's declaration
/// type. Non-static members retain their enclosing type's formal parameters.
pub(super) fn method_location(
    method: &Resolved,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> crate::Result<(&'static str, String)> {
    let class = symbols.get(&method.owner, at)?;
    let kind = class_kind(class.access, class.record_components.is_some());
    let mut name = method.owner.clone();
    let mut members = Vec::new();
    // Match the bound for walks over enclosing classes in raw_member.
    for _ in 0..64 {
        let class = symbols.get(&name, at)?;
        let outer = class.member_of.as_ref().and(class.enclosing_class.clone());
        let ty = if class
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
        {
            symbols.generic_declaration(&name, at)?
        } else {
            Ty::Class(name)
        };
        let Some(outer) = outer else {
            let owner = members
                .into_iter()
                .rev()
                .fold(ty, |outer, inner: Ty| inner.with_owner(outer));
            return Ok((kind, TypePrinter::default().ty(&owner, at, symbols)?));
        };
        members.push(ty);
        name = outer;
    }
    Err(crate::unsupported(at, "enclosing type chain exceeds 64"))
}

/// `RichDiagnosticFormatter` numbers captures by first use in a diagnostic.
/// Expanding a capture or an intersection can expose more of either, so
/// bound the total expansions across every argument and nested diagnostic.
#[derive(Default)]
pub(crate) struct TypePrinter {
    ids: std::collections::HashMap<crate::types::TypeVar, usize>,
    expansions: usize,
}

pub(super) fn conversion_types(
    found: &Ty,
    required: &Ty,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> Option<[String; 2]> {
    let mut printer = TypePrinter::default();
    Some([
        printer.ty(found, at, symbols).ok()?,
        printer.ty(required, at, symbols).ok()?,
    ])
}

impl TypePrinter {
    pub(crate) fn ty(
        &mut self,
        ty: &Ty,
        at: Node<'_>,
        symbols: &mut Symbols<'_>,
    ) -> crate::Result<String> {
        let mut text = String::new();
        self.render(&mut text, ty, at, symbols)?;
        Ok(text)
    }

    fn expand(&mut self, at: Node<'_>) -> crate::Result<()> {
        if self.expansions == 256 {
            return Err(crate::unsupported(
                at,
                "too many type expansions in diagnostic",
            ));
        }
        self.expansions += 1;
        Ok(())
    }

    /// `Printer.visitClassType` preserves a parameterized enclosing type and
    /// separates type arguments with commas, without interstitial spaces.
    fn render(
        &mut self,
        text: &mut String,
        ty: &Ty,
        at: Node<'_>,
        symbols: &mut Symbols<'_>,
    ) -> crate::Result<()> {
        match ty {
            Ty::Null => text.push_str("compiler.misc.type.null"),
            Ty::Class(name) | Ty::Applied(name, _)
                if symbols
                    .local_types
                    .get(name)
                    .is_some_and(|l| l.simple.is_empty()) =>
            {
                self.expand(at)?;
                // An anonymous class symbol uses its binary name, but the
                // corresponding type uses the base at its allocation site.
                let mut bases = Vec::new();
                symbols.direct_supertypes(ty, &mut bases, &mut 4096, at)?;
                let base = bases
                    .last()
                    .ok_or_else(|| crate::unsupported(at, "anonymous class without a base"))?;
                text.push_str("compiler.misc.anonymous.class: ");
                return self.render(text, base, at, symbols);
            }
            Ty::Class(name) | Ty::Applied(name, _) => text.push_str(&class_name(name, at, symbols)),
            Ty::Inner(name, inner) => {
                self.render(text, &inner.owner, at, symbols)?;
                text.push('.');
                text.push_str(inner.simple_name(name));
            }
            Ty::Array(element) => {
                self.render(text, element, at, symbols)?;
                text.push_str("[]");
            }
            Ty::Extends(bound) | Ty::Super(bound) => {
                text.push_str(if matches!(ty, Ty::Extends(_)) {
                    "? extends "
                } else {
                    "? super "
                });
                self.render(text, bound, at, symbols)?;
            }
            Ty::Variable(name, _)
                if let Some(wildcard) = symbols.captures.wildcard(name).cloned() =>
            {
                self.expand(at)?;
                let next = self.ids.len() + 1;
                let index = self.ids.entry(name.clone()).or_insert(next);
                write!(text, "compiler.misc.type.captureof: {index}, ").unwrap();
                self.render(text, &wildcard, at, symbols)?;
            }
            Ty::Variable(..) if let Some(bounds) = symbols.intersection_bounds(ty) => {
                self.expand(at)?;
                if let Some(first) = bounds.first().and_then(Ty::class_name)
                    && symbols.get(first, at)?.access & jolt_classfile::access::INTERFACE != 0
                {
                    text.push_str("java.lang.Object&");
                }
                for (index, bound) in bounds.iter().enumerate() {
                    if index != 0 {
                        text.push('&');
                    }
                    self.render(text, bound, at, symbols)?;
                }
            }
            _ => write!(text, "{ty}").unwrap(),
        }
        if !ty.arguments().is_empty() {
            text.push('<');
            for (index, arg) in ty.arguments().iter().enumerate() {
                if index != 0 {
                    text.push(',');
                }
                self.render(text, arg, at, symbols)?;
            }
            text.push('>');
        }
        Ok(())
    }
}
