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

//! `Flow.SnippetAliveAnalyzer` for a single reachable case (JLS §14.22).
//! Record dispatch needs this before emitting any case, without mutating
//! attribution, local assignment state or diagnostics. Unknown paths may
//! complete, so they cannot justify combining cases.
use jolt_java_syntax::{self as j, Statement as S};
use jolt_syntax::{AstNode, SyntaxElement};

/// Natural completion precedes insertion of implicit breaks and copying
/// fall-through statements across guards in `TransPatterns`.
pub(super) fn completes(entry: j::SwitchEntrySyntax<'_>, expression: bool) -> bool {
    use j::{SwitchEntrySyntax as Entry, SwitchRuleBody as Rule};
    const DEPTH: usize = 64;
    match entry {
        Entry::SwitchBlockStatementGroup(group) => sequence(group.statements(), DEPTH),
        Entry::SwitchRule(rule) => match rule.body() {
            // In a switch expression the parser's expression is a javac yield.
            Some(Rule::Expression(_)) => !expression,
            Some(Rule::ThrowStatement(_)) => false,
            Some(Rule::Block(block)) => sequence(block.statements(), DEPTH),
            None => true,
        },
        Entry::Bogus(_) => true,
    }
}

// A nonempty reachable sequence completes iff its last statement does.
// Visit only the tails, once each, with a fixed bound on stack depth.
fn sequence(statements: Option<j::BlockStatementList<'_>>, depth: usize) -> bool {
    let last = statements
        .and_then(|l| l.syntax().children().next_back())
        .and_then(SyntaxElement::as_node)
        .and_then(j::BlockStatement::cast)
        .and_then(j::BlockStatement::item)
        .and_then(|item| S::cast(item.syntax()));
    statement(last, depth)
}

fn statement(stmt: Option<S<'_>>, depth: usize) -> bool {
    let (Some(stmt), Some(depth)) = (stmt, depth.checked_sub(1)) else {
        return true;
    };
    let block = |body: j::Block<'_>| sequence(body.statements(), depth);
    match stmt {
        S::BreakStatement(_)
        | S::ContinueStatement(_)
        | S::ReturnStatement(_)
        | S::ThrowStatement(_)
        | S::YieldStatement(_) => false,
        S::Block(b) => block(b),
        S::IfStatement(s) => statement(s.else_branch(), depth) || statement(s.then_branch(), depth),
        S::SynchronizedStatement(s) => s.body().is_none_or(block),
        S::TryStatement(s) => try_statement(s.body(), s.catches(), s.finally(), depth),
        S::TryWithResourcesStatement(s) => try_statement(s.body(), s.catches(), s.finally(), depth),
        // Prove only syntactically infinite loops without a possible
        // break. A nested break is conservatively counted as an exit.
        S::WhileStatement(s) => !always_true(s.condition()) || has_break(s.body()),
        S::DoStatement(s) => !always_true(s.condition()) || has_break(s.body()),
        S::ForStatement(s) => match s.form() {
            Some(j::ForStatementForm::BasicForStatement(f)) => {
                (f.condition().is_some() && !always_true(f.condition())) || has_break(f.body())
            }
            _ => true,
        },
        _ => true,
    }
}

fn try_statement(
    body: Option<j::Block<'_>>,
    catches: Option<j::CatchClauseList<'_>>,
    finally: Option<j::FinallyClause<'_>>,
    depth: usize,
) -> bool {
    let block = |b: j::Block<'_>| sequence(b.statements(), depth);
    finally.and_then(j::FinallyClause::body).is_none_or(block)
        && (body.is_none_or(block)
            || catches
                .into_iter()
                .flat_map(j::CatchClauseList::elements)
                .any(|e| {
                    crate::item(e)
                        .and_then(j::CatchClause::body)
                        .is_none_or(block)
                }))
}

fn always_true(mut condition: Option<j::Expression<'_>>) -> bool {
    while let Some(j::Expression::ParenthesizedExpression(p)) = condition {
        condition = p.expression();
    }
    matches!(condition, Some(j::Expression::LiteralExpression(l))
        if l.literal().is_some_and(|t| j::lexical_text(t) == "true"))
}

fn has_break(body: Option<S<'_>>) -> bool {
    body.is_none_or(|s| {
        s.syntax()
            .descendants()
            .filter_map(SyntaxElement::as_node)
            .any(|n| j::BreakStatement::can_cast(n.kind()))
    })
}
