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

//! `Resolve.StaticError` and `RefBeforeCtorCalledError` both retain the
//! declaration found during lookup. Only the static error prints its kind.
use super::{Detail, lint};
use crate::{
    Error, Node, error,
    symbols::{Resolved, Symbols},
};
use std::fmt;

/// The identifier selected by Resolve, before Lower introduces an
/// enclosing-instance field or Gen chooses a local slot.
#[derive(Clone, Copy)]
pub(crate) enum ReceiverUse<'a> {
    This,
    Super,
    Member(&'a Resolved),
}

impl ReceiverUse<'_> {
    pub(crate) fn invalid(self, at: Node<'_>, symbols: &mut Symbols<'_>, early: bool) -> Error {
        let (kind, name) = match self {
            Self::This => ("variable", "this".into()),
            Self::Super => ("variable", "super".into()),
            Self::Member(m) if m.member.descriptor.starts_with('(') => {
                ("method", super::symbol::method_symbol(m, at, symbols).0)
            }
            Self::Member(m) => ("variable", m.member.name.clone()),
        };
        if early {
            ReceiverError::Early(name).at(at)
        } else {
            static_reference(at, kind, name)
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum ReceiverError {
    Static(&'static str, String),
    Early(String),
    Initialized(String),
    NotEnclosing(String),
    LocalInstantiation(String),
}

impl fmt::Display for ReceiverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Static(kind, name) => write!(
                f,
                "compiler.err.non-static.cant.be.ref: kindname.{kind}, {name}"
            ),
            Self::Early(name) => write!(f, "compiler.err.cant.ref.before.ctor.called: {name}"),
            Self::Initialized(name) => write!(
                f,
                "compiler.err.cant.assign.initialized.before.ctor.called: {name}"
            ),
            Self::LocalInstantiation(name) => write!(
                f,
                "compiler.err.local.cant.be.inst.static: kindname.class, {name}"
            ),
            Self::NotEnclosing(name) => write!(f, "compiler.err.not.encl.class: {name}"),
        }
    }
}

pub(crate) fn static_reference(at: Node<'_>, kind: &'static str, name: String) -> Error {
    ReceiverError::Static(kind, name).at(at)
}

impl ReceiverError {
    pub(crate) fn at(self, at: Node<'_>) -> Error {
        let message = match &self {
            Self::Static(_, name) => format!("cannot reference {name} from a static context"),
            Self::Early(name) => format!("cannot reference {name} before superclass constructor"),
            Self::Initialized(name) => {
                format!("cannot assign initialized field {name} before constructor invocation")
            }
            Self::LocalInstantiation(name) => {
                format!("cannot instantiate local class {name} from a static context")
            }
            Self::NotEnclosing(name) => format!("{name} is not an enclosing class"),
        };
        let mut e = error(at, message).with_detail(Detail::Receiver(self));
        e.offset = lint::use_position(at);
        e
    }
}

/// Resolve.SymbolNotFoundError distinguishes an empty candidate set from
/// declarations rejected during overload resolution.
#[derive(Debug, Clone)]
pub(crate) struct MissingMethod {
    name: String,
    params: String,
    args: String,
    location: Option<String>,
}

impl fmt::Display for MissingMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let loc = if self.location.is_some() {
            ".location"
        } else {
            ""
        };
        let suffix = if self.params.is_empty() {
            ""
        } else {
            ".params"
        };
        write!(
            f,
            "compiler.err.cant.resolve{loc}.args{suffix}: kindname.method, {}, {}, {}",
            self.name, self.params, self.args
        )?;
        if let Some(location) = &self.location {
            write!(f, ", {location}")?;
        }
        Ok(())
    }
}

pub(crate) fn missing_method(
    at: Node<'_>,
    owner: &str,
    name: &str,
    invocation: crate::symbols::Invocation<'_>,
    symbols: &mut Symbols<'_>,
) -> crate::Result<Error> {
    use jolt_java_syntax as j;
    use jolt_syntax::AstNode;
    let mut printer = super::symbol::TypePrinter::default();
    let mut list = |types: &[crate::types::Ty]| -> crate::Result<String> {
        Ok(types
            .iter()
            .map(|t| printer.ty(t, at, symbols))
            .collect::<crate::Result<Vec<_>>>()?
            .join(","))
    };
    let params = list(invocation.explicit)?;
    let args = list(invocation.args)?;
    let qualifier = j::QualifiedMethodInvocation::cast(at)
        .or_else(|| match j::MethodInvocationExpression::cast(at)?.form()? {
            j::MethodInvocationFormSyntax::QualifiedMethodInvocation(q) => Some(q),
            _ => None,
        })
        .and_then(j::QualifiedMethodInvocation::receiver);
    let location = if matches!(
        qualifier,
        Some(j::Expression::ThisExpression(_) | j::Expression::SuperExpression(_))
    ) {
        None
    } else {
        let site = crate::generics::Inference {
            receiver: invocation.receiver,
            enclosing: invocation.enclosing,
            ..Default::default()
        }
        .receiver_type(owner);
        let ty = printer.ty(&site, at, symbols)?;
        let class = symbols.get(owner, at)?;
        let kind = super::symbol::class_kind(class.access, class.record_components.is_some());
        Some(format!(
            "(compiler.misc.location: kindname.{kind}, {ty}, null)"
        ))
    };
    let mut failure = error(at, format!("cannot resolve method {name}({args})")).with_detail(
        Detail::MissingMethod(MissingMethod {
            name: name.into(),
            params,
            args,
            location,
        }),
    );
    failure.offset = lint::use_position(at);
    Ok(failure)
}
