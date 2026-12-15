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

//! Field references in initializers (Attr.checkInit, JLS §§8.3.3, 8.9.2).
use super::{Detail, lint};
use crate::{Declaration, Error, Node, body::Body, error, symbols::Resolved};
use jolt_classfile::access;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::fmt;

#[derive(Debug, Clone, Copy)]
pub(crate) enum Issue {
    Forward,
    SelfReference,
    EnumStatic,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Forward => "compiler.err.illegal.forward.ref",
            Self::SelfReference => "compiler.err.illegal.self.ref",
            Self::EnumStatic => "compiler.err.illegal.enum.static.ref",
        })
    }
}

impl Issue {
    pub(crate) fn at(self, at: Node<'_>) -> Error {
        let message = match self {
            Self::Forward => "illegal forward reference",
            Self::SelfReference => "illegal self reference",
            Self::EnumStatic => "enum initialization cannot reference a non-constant static field",
        };
        let mut issue = error(at, message).with_detail(Detail::Initialization(self));
        issue.offset = lint::use_position(at);
        issue
    }
}

impl Declaration<'_> {
    /// Both folding and attribution use the same declaration site. A reference
    /// inside the declarator is a self-reference, even in a comma-separated list.
    pub(crate) fn initializer_read(
        &self,
        name: &str,
        site: Node<'_>,
        static_init: bool,
    ) -> Option<Issue> {
        let &(declaration, is_static) = self.field_sites.get(name)?;
        if is_static != static_init {
            return None;
        }
        let range = declaration.text_range();
        let pos = site.text_range().start();
        if pos < range.start() {
            Some(Issue::Forward)
        } else if pos < range.end() {
            Some(Issue::SelfReference)
        } else {
            None
        }
    }
}

/// Only simple assignment is exempt. Parentheses around the assigned
/// variable do not change its identity. An update still reads the field.
fn assignment_target(mut site: Node<'_>) -> bool {
    while let Some(parent) = site.parent().and_then(j::ParenthesizedExpression::cast) {
        site = parent.syntax();
    }
    site.parent()
        .and_then(j::AssignmentExpression::cast)
        .is_some_and(|a| {
            a.left().is_some_and(|lhs| lhs.syntax() == site)
                && a.operator().is_some_and(|op| j::lexical_text(op) == "=")
        })
}

impl Body<'_, '_, '_> {
    /// Check the actual resolved field before conversions or lowering.
    /// Qualified reads normally permit forward references. Nonconstant
    /// static fields of an enum are subject to the check even when qualified.
    pub(crate) fn check_init(&mut self, field: &Resolved, at: Node<'_>) {
        let same = field.owner == self.class.name;
        let enum_static = self.class.header.flags & access::ENUM != 0
            && (same || self.class.anonymous.is_some() && field.owner == self.class.parent)
            && field.member.access & access::STATIC != 0
            && field.member.constant.is_none();
        let initializer = self
            .initializing
            .or_else(|| (self.method.member.name == "<clinit>").then_some(true));
        if same
            && let Some(mode) = initializer
            && (j::NameExpression::cast(at).is_some() || enum_static)
            && let Some(issue) = self.class.initializer_read(&field.member.name, at, mode)
            && !assignment_target(at)
        {
            self.symbols.log.at(self.class.unit.source, issue.at(at));
        }
        if enum_static && (self.method.member.name == "<init>" || self.initializing == Some(false))
        {
            self.symbols
                .log
                .at(self.class.unit.source, Issue::EnumStatic.at(at));
        }
    }
}
