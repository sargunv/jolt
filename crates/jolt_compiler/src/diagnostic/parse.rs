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

//! Translate shared syntax recovery into javac parser diagnostics.
use super::{Detail, DiagnosticKind, Error, Node};
use jolt_java_syntax::{self as j, JavaSyntaxKind as K};
use jolt_syntax::{AstNode, Diagnostic, Expected, SyntaxToken, TextSize};

// Tokens occupy a flat range. Binary search avoids a full scan per error.
fn token_at(root: Node<'_>, offset: TextSize) -> Option<SyntaxToken<'_>> {
    let (mut start, mut end) = (0, root.tree().token_count());
    while start < end {
        let mid = start.midpoint(end);
        let token = root.tokens().nth(mid)?;
        match token.text_range().start().cmp(&offset) {
            std::cmp::Ordering::Less => start = mid + 1,
            std::cmp::Ordering::Greater => end = mid,
            std::cmp::Ordering::Equal => return Some(token),
        }
    }
    None
}

// The shared parser's parse_until wraps a complete expression and the
// skipped tokens in a Bogus node. JavacParser returns that expression to
// the enclosing production, which calls accept(SEMI) at its end. Restrict
// this to productions that actually expect a semicolon at that point.
fn missing_semicolon(root: Node<'_>, d: &Diagnostic) -> Option<TextSize> {
    // An illegal character can trigger both a lexer error and recovery
    // at the same position. Preserve that lexical diagnostic.
    if !d.code.starts_with("java.parse.") {
        return None;
    }
    let token = token_at(root, d.range.start())?;
    let recovery = token.parent();
    if token.kind() == K::Unknown.to_raw() || recovery.kind() != K::Bogus.to_raw() {
        return None;
    }
    let mut children = recovery.children();
    let expr = children.next()?.as_node()?;
    if children.next()?.as_token()? != token || !expr.is_recovery_free() {
        return None;
    }
    j::Expression::cast(expr)?;
    let owner = recovery.parent()?;
    match K::from_raw(owner.kind()) {
        K::VariableInitializer => {
            let declarator = j::VariableDeclarator::cast(owner.parent()?)?;
            let list = j::VariableDeclaratorList::cast(declarator.syntax().parent()?)?;
            if !matches!(
                K::from_raw(list.syntax().parent()?.kind()),
                K::FieldDeclaration | K::LocalVariableDeclaration
            ) {
                return None;
            }
        }
        K::ReturnStatement
        | K::ThrowStatement
        | K::YieldStatement
        | K::AssertStatement
        | K::ExpressionStatement => (),
        _ => return None,
    }
    Some(expr.text_range().end())
}

pub(crate) fn syntax(root: Node<'_>, d: &Diagnostic) -> Error {
    let mut failure = Error {
        offset: d.range.start(),
        kind: DiagnosticKind::Error,
        message: d.message.clone(),
        detail: None,
    };
    // JavacParser.accept points at the previous token's end, while
    // illegal() points at the token that cannot start an expression.
    if let Some(Expected::Token { offset, .. }) = d.expected {
        failure.offset = offset;
    }
    let detail = match d.expected {
        None => {
            let Some(offset) = missing_semicolon(root, d) else {
                return failure;
            };
            failure.offset = offset;
            failure.message = "expected `;`".into();
            Detail::Expected(";")
        }
        Some(_) if d.range.is_empty() => Detail::PrematureEof,
        Some(Expected::Expression) => Detail::IllegalStartOfExpression,
        Some(Expected::Token { kind, .. }) => Detail::Expected(match K::from_raw(kind) {
            K::Semicolon => ";",
            K::Comma => ",",
            K::Colon => ":",
            K::Dot => ".",
            K::LParen => "(",
            K::RParen => ")",
            K::LBrace => "{",
            K::RBrace => "}",
            K::LBracket => "[",
            K::RBracket => "]",
            K::Assign => "=",
            K::Gt => ">",
            K::Lt => "<",
            _ => return failure,
        }),
    };
    failure.with_detail(detail)
}
