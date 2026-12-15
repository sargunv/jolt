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

//! `Check.checkNonCyclicDecl` and `Check.handleCyclic` for named source types.
use super::Detail;
use crate::{Declaration, Symbols, error};
use hashbrown::HashMap;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

#[derive(Clone, Copy)]
enum State {
    New,
    Active,
    Done,
}

/// A source type depends on its superclass, superinterfaces and declaring
/// type, including the owner of a static member (JLS §§8.1.4, 9.1.3).
/// Keep the next edge on the stack so even a deep interface diamond visits
/// each type and edge once without growing the native stack.
pub(crate) fn check(
    classes: &mut [Declaration<'_>],
    symbols: &mut Symbols<'_>,
    completed: &[usize],
) {
    if !classes
        .iter()
        .any(|c| c.header.parent.is_some() || c.header.interfaces.is_some())
    {
        return;
    }
    for id in find(classes, symbols, completed) {
        repair(&mut classes[id], symbols);
    }
}

/// Keep every symbol, including its declared type parameters, available
/// to other declarations. Remove the invalid supertypes from both the
/// erased hierarchy and the generic signature before member entry.
pub(crate) fn repair(class: &mut Declaration<'_>, symbols: &mut Symbols<'_>) {
    class.cyclic = true;
    class.parent = "java/lang/Object".into();
    let symbol = symbols.source.get_mut(&class.name).expect("entered symbol");
    symbol.super_name = Some(class.parent.clone());
    symbol.interfaces.clear();
    symbol.signature = symbol.signature.take().and_then(detach);
}

fn find(classes: &[Declaration<'_>], symbols: &mut Symbols<'_>, completed: &[usize]) -> Vec<usize> {
    let indices: HashMap<_, _> = classes
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.as_str(), i))
        .collect();
    let edges = |id: usize| {
        let class = &classes[id];
        let symbol = &symbols.source[&class.name];
        std::iter::once(&class.parent)
            .chain(&symbol.interfaces)
            .chain(symbol.member_of.as_ref().map(|(owner, _)| owner))
            .filter_map(|name| indices.get(name.as_str()).copied())
    };
    let mut states = vec![State::New; classes.len()];
    let mut stack = Vec::new();
    let mut cyclic = Vec::new();
    for &root in completed {
        // Qualified selection completes the selected member's owner first.
        // Publish its cycle here, in order with ordinary inheritance cycles.
        if classes[root].cyclic {
            symbols
                .log
                .at(classes[root].unit.source, failure(&classes[root]));
            continue;
        }
        if !matches!(states[root], State::New) {
            continue;
        }
        states[root] = State::Active;
        stack.push((root, edges(root)));
        while let Some((id, remaining)) = stack.last_mut() {
            let Some(next) = remaining.next() else {
                states[*id] = State::Done;
                stack.pop();
                continue;
            };
            match states[next] {
                State::New => {
                    states[next] = State::Active;
                    stack.push((next, edges(next)));
                }
                State::Done => (),
                State::Active => {
                    symbols
                        .log
                        .at(classes[next].unit.source, failure(&classes[next]));
                    // Declaring or extending an erroneous class need not
                    // suppress diagnostics in the rest of the current path.
                    while let Some((member, _)) = stack.pop() {
                        states[member] = State::Done;
                        cyclic.push(member);
                        if member == next {
                            break;
                        }
                    }
                }
            }
        }
    }
    cyclic
}

// A class signature starts with optional type parameters, whose bounds
// may themselves be parameterized. Preserve those bounds verbatim.
fn detach(mut signature: String) -> Option<String> {
    if !signature.starts_with('<') {
        return None;
    }
    let mut depth = 0;
    for (index, byte) in signature.bytes().enumerate() {
        match byte {
            b'<' => depth += 1,
            b'>' => depth -= 1,
            _ => continue,
        }
        if depth == 0 {
            signature.truncate(index + 1);
            signature.push_str("Ljava/lang/Object;");
            return Some(signature);
        }
    }
    None
}

pub(crate) fn failure(class: &Declaration<'_>) -> crate::Error {
    let at = class.header.node;
    let name = class
        .unit
        .source_name(at)
        .unwrap_or_else(|| class.name.replace('/', "."));
    let mut failure = error(at, format!("cyclic inheritance involving {name}"))
        .with_detail(Detail::CyclicInheritance(name));
    if let Some(keyword) = j::ClassDeclaration::cast(at)
        .and_then(j::ClassDeclaration::class_keyword)
        .or_else(|| {
            j::InterfaceDeclaration::cast(at).and_then(j::InterfaceDeclaration::interface_keyword)
        })
    {
        failure.offset = keyword.text_range().start();
    }
    failure
}
