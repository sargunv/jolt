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

//! Modifier checks that javac performs while parsing, before any symbols
//! are entered. Use the existing lexical walk to visit each list once.
use super::{Detail, Error, Node};
use crate::modifiers::{self, Issue};
use jolt_classfile::access::{FINAL, STATIC};
use jolt_java_syntax::{self as j, JavaSyntaxKind as K};
use jolt_syntax::{AstNode, NodeId, SyntaxToken};

#[derive(Default)]
pub(crate) struct ModifierLists {
    list: Option<NodeId>,
}

impl ModifierLists {
    pub(crate) fn check(&mut self, token: SyntaxToken<'_>, mut report: impl FnMut(Error)) {
        let kind = K::from_raw(token.kind());
        if kind == K::LBrace
            && let Some(error) = record_initializer(token)
        {
            report(error);
        }
        if modifiers::flag(kind) == 0 {
            return;
        }
        let parent = token.parent();
        let list = match K::from_raw(parent.kind()) {
            K::ModifierList | K::ParameterModifierList | K::LambdaModifierList => parent,
            K::NonSealedModifier => {
                let Some(list) = parent.parent() else { return };
                list
            }
            K::VariableDeclarator => {
                if let Some(error) = record_field(parent, token) {
                    report(error);
                }
                return;
            }
            K::PermitsClause => {
                if let Some(error) = permits(parent, token) {
                    report(error);
                }
                return;
            }
            _ => return,
        };
        if self.list.replace(list.id()) != Some(list.id()) {
            check_list(list, &mut report);
        }
    }
}

/// JavacParser.modifiersOpt reports repetitions as they occur. Only
/// afterwards does optFinal diagnose the lowest forbidden flag at the type.
fn check_list(list: Node<'_>, report: &mut impl FnMut(Error)) {
    let mut flags = 0;
    for item in list.children() {
        let (flag, token) = if let Some(token) = item.as_token() {
            let kind = K::from_raw(token.kind());
            if kind == K::Identifier && list.kind() == K::LambdaModifierList.to_raw() {
                continue;
            }
            (modifiers::flag(kind), token)
        } else if item.kind() == K::NonSealedModifier.to_raw()
            && let Some(token) = item.last_token()
        {
            // javac consumes 'non' and '-' before checking this flag.
            (modifiers::NON_SEALED, token)
        } else {
            continue;
        };
        if flags & flag != 0 {
            report(Issue::Repeated.error(token));
        }
        flags |= flag;
    }
    if list.kind() != K::ParameterModifierList.to_raw() || flags == 0 {
        return;
    }
    if list.parent().and_then(j::RecordComponent::cast).is_some() {
        report(
            crate::error(list, "record components cannot declare field modifiers")
                .with_detail(Detail::RecordModifiers { positioned: true }),
        );
    } else {
        let illegal = flags & !FINAL;
        if illegal != 0
            && let Some(pos) = list.last_token().and_then(SyntaxToken::next)
        {
            report(Issue::Forbidden(illegal & illegal.wrapping_neg()).error(pos));
        }
    }
}

fn permits(clause: Node<'_>, token: SyntaxToken<'_>) -> Option<Error> {
    let at = clause.parent()?;
    let (mods, kind) = if let Some(c) = j::ClassDeclaration::cast(at) {
        (c.modifiers(), "class")
    } else {
        (j::InterfaceDeclaration::cast(at)?.modifiers(), "interface")
    };
    (modifiers::explicit(mods) & modifiers::SEALED == 0)
        .then(|| Issue::InvalidPermits(kind).error(token))
}

fn record_field(var: Node<'_>, token: SyntaxToken<'_>) -> Option<Error> {
    let list = var.parent()?;
    if list.first_token()? != token {
        return None;
    }
    let field = j::FieldDeclaration::cast(list.parent()?)?;
    j::RecordBodyMemberList::cast(field.syntax().parent()?)?;
    (modifiers::explicit(field.modifiers()) & STATIC == 0).then(|| Issue::RecordField.error(token))
}

fn record_initializer(token: SyntaxToken<'_>) -> Option<Error> {
    let init = j::InstanceInitializer::cast(token.parent().parent()?)?;
    j::RecordBodyMemberList::cast(init.syntax().parent()?)?;
    Some(Issue::RecordInitializer.error(token))
}
