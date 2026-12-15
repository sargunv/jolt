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

//! Resolve.AccessError reports the inaccessible declaration together with
//! its location. A member of an inaccessible site has a distinct diagnostic,
//! even if that member is public and inherited from an accessible class.

use super::{Detail, lint, symbol};
use crate::{
    Error, Node, error,
    symbols::{Resolved, Symbols, package},
};
use jolt_classfile::access;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::fmt;

#[derive(Debug, Clone)]
pub(crate) struct AccessError {
    symbol: String,
    owner: String,
    reason: Reason,
}

#[derive(Debug, Clone, Copy)]
enum Reason {
    Restricted(&'static str),
    Package,
    Site,
}

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.draw(f, "err")
    }
}

impl AccessError {
    pub(super) fn fragment(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(")?;
        self.draw(f, "misc")?;
        f.write_str(")")
    }

    fn draw(&self, f: &mut fmt::Formatter<'_>, kind: &str) -> fmt::Result {
        let Self {
            symbol,
            owner,
            reason,
        } = self;
        match reason {
            Reason::Restricted(level) => write!(
                f,
                "compiler.{kind}.report.access: {symbol}, {level}, {owner}"
            ),
            Reason::Package => write!(
                f,
                "compiler.{kind}.not.def.public.cant.access: {symbol}, {owner}"
            ),
            Reason::Site => write!(
                f,
                "compiler.{kind}.not.def.access.class.intf.cant.access: {symbol}, {owner}"
            ),
        }
    }

    fn level(flags: u16) -> Reason {
        if flags & access::PRIVATE != 0 {
            Reason::Restricted("private")
        } else if flags & access::PROTECTED != 0 {
            Reason::Restricted("protected")
        } else {
            Reason::Package
        }
    }

    pub(super) fn member(member: &Resolved, at: Node<'_>, symbols: &mut Symbols<'_>) -> Self {
        let (symbol, owner) = symbol::method_symbol(member, at, symbols);
        Self {
            symbol,
            owner,
            reason: Self::level(member.member.access),
        }
    }

    fn diagnostic(self, at: Node<'_>) -> Error {
        let Self {
            ref symbol,
            ref owner,
            reason,
        } = self;
        let message = match reason {
            Reason::Site => format!("{symbol} is defined in an inaccessible class or interface"),
            Reason::Restricted(level) => format!("{symbol} has {level} access in {owner}"),
            Reason::Package => format!(
                "{symbol} is not public in {owner} and cannot be accessed from outside its package"
            ),
        };
        let mut failure = error(at, message);
        failure.offset = lint::use_position(at);
        failure.with_detail(Detail::Access(self))
    }
}

impl Symbols<'_> {
    pub(crate) fn member_access_error(&mut self, member: &Resolved, at: Node<'_>) -> Error {
        AccessError::member(member, at, self).diagnostic(at)
    }

    pub(crate) fn site_access_error(
        &mut self,
        member: &Resolved,
        at: Node<'_>,
        failure: Error,
    ) -> Error {
        if !matches!(failure.detail.as_deref(), Some(Detail::Access(_))) {
            return failure;
        }
        let (symbol, owner) = symbol::method_symbol(member, at, self);
        AccessError {
            symbol,
            owner,
            reason: Reason::Site,
        }
        .diagnostic(at)
    }

    pub(crate) fn type_access_error(&mut self, candidate: &str, flags: u16, at: Node<'_>) -> Error {
        let at = if j::ClassTypeSegmentList::cast(at).is_some() {
            at.parent().unwrap_or(at)
        } else {
            at
        };
        let outer = self
            .get(candidate, at)
            .ok()
            .and_then(|class| class.member_of.as_ref())
            .map(|(owner, _)| owner.clone());
        let owner = match outer {
            Some(outer) => symbol::class_name(&outer, at, self),
            None => package(candidate).replace('/', "."),
        };
        let symbol = symbol::class_name(candidate, at, self);
        let mut failure = AccessError {
            symbol,
            owner,
            reason: AccessError::level(flags),
        }
        .diagnostic(at);
        // TransTypes inserts a cast at the expression's preferred position.
        // Attr checks an anonymous diamond's inferred arguments in the
        // enclosing attribution environment, e.g. the enclosing invocation.
        if let Some(expr) = j::Expression::cast(at) {
            failure.offset = crate::body::expression_pos(expr);
            if let j::Expression::ObjectCreationExpression(creation) = expr
                && creation.body().is_some()
                && let Some(open) = at
                    .parent()
                    .and_then(j::ExpressionList::cast)
                    .and_then(|args| args.syntax().parent())
                    .and_then(j::ArgumentList::cast)
                    .and_then(j::ArgumentList::open_paren)
            {
                failure.offset = open.text_range().start();
            }
        }
        failure
    }
}
