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
// Modified for Jolt on 2026-12-12. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Declaration symbols in diagnostics. Always print the declaration's
//! formal types, even when invocation inference has substituted them.
use crate::{
    Node,
    symbols::{Resolved, Symbols},
    types::Ty,
};
use jolt_classpath::Member;
use std::fmt::Write;

pub(super) fn method_symbol(
    method: &Resolved,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> (String, String) {
    member_symbol(&method.owner, &method.member, at, symbols)
}

/// `RichPrinter.visitMethodSymbol` uses the qualified owner for constructors.
pub(super) fn member_symbol(
    owner: &str,
    member: &Member,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> (String, String) {
    let location = class_name(owner, at, symbols);
    let name = if member.name == "<init>" {
        &location
    } else {
        &member.name
    };
    if !member.descriptor.starts_with('(') {
        return (name.to_owned(), location);
    }
    let (variables, parameters) = if let Some(signature) = member
        .signature
        .as_deref()
        .and_then(Symbols::diagnostic_parameters)
    {
        signature
    } else if let Ok((parameters, _)) =
        symbols.source_parameters(owner, &member.name, &member.descriptor, at)
    {
        (Vec::new(), parameters)
    } else {
        return (name.to_owned(), location);
    };
    let mut symbol = String::new();
    if !variables.is_empty() {
        symbol.push('<');
        symbol.push_str(&variables.join(","));
        symbol.push('>');
    }
    symbol.push_str(name);
    let symbol = append_parameters(symbol, member, parameters.iter(), |text, ty| {
        print_type(text, ty, at, symbols);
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

pub(super) fn print_type(text: &mut String, ty: &Ty, at: Node<'_>, symbols: &mut Symbols<'_>) {
    render(text, ty, at, symbols, &mut None);
}

/// Every expansion can expose earlier captures. Bound the total number
/// expanded across both types, including repeated occurrences.
struct CaptureIds {
    ids: std::collections::HashMap<String, usize>,
    remaining: usize,
}

/// `RichDiagnosticFormatter` numbers captures by first use in a diagnostic.
pub(super) fn conversion_types(
    found: &Ty,
    required: &Ty,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> Option<[String; 2]> {
    let mut captures = Some(CaptureIds {
        ids: std::collections::HashMap::new(),
        remaining: 256,
    });
    let types = [found, required].map(|ty| {
        let mut text = String::new();
        render(&mut text, ty, at, symbols, &mut captures);
        text
    });
    captures.map(|_| types)
}

/// `Printer.visitClassType` preserves a parameterized enclosing type and
/// separates type arguments with commas, without interstitial spaces.
fn render(
    text: &mut String,
    ty: &Ty,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
    captures: &mut Option<CaptureIds>,
) {
    match ty {
        Ty::Class(name) | Ty::Applied(name, _) => text.push_str(&class_name(name, at, symbols)),
        Ty::Inner(name, inner) => {
            render(text, &inner.owner, at, symbols, captures);
            text.push('.');
            text.push_str(inner.simple_name(name));
        }
        Ty::Array(element) => {
            render(text, element, at, symbols, captures);
            text.push_str("[]");
        }
        Ty::Extends(bound) | Ty::Super(bound) => {
            text.push_str(if matches!(ty, Ty::Extends(_)) {
                "? extends "
            } else {
                "? super "
            });
            render(text, bound, at, symbols, captures);
        }
        Ty::Variable(name, _)
            if let Some(ids) = captures
                && let Some(wildcard) = symbols.captures.wildcard(name).cloned() =>
        {
            if ids.remaining == 0 {
                *captures = None;
                return;
            }
            ids.remaining -= 1;
            let next = ids.ids.len() + 1;
            let index = ids.ids.entry(name.clone()).or_insert(next);
            write!(text, "compiler.misc.type.captureof: {index}, ").unwrap();
            render(text, &wildcard, at, symbols, captures);
        }
        _ => write!(text, "{ty}").unwrap(),
    }
    if !ty.arguments().is_empty() {
        text.push('<');
        for (index, arg) in ty.arguments().iter().enumerate() {
            if index != 0 {
                text.push(',');
            }
            render(text, arg, at, symbols, captures);
        }
        text.push('>');
    }
}
