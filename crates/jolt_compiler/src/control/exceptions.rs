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

//! Checked exception flow (JLS §§11.2.2, 11.2.3). Collect a try body's
//! exceptions before attributing its catches. Only propagate the uncaught
//! types if the finally block can complete normally.

use super::Handler;
use crate::{
    Node, Required, Result,
    body::{Body, expression_pos},
    declarations::Implementation,
    diagnostic::{Detail, DiagnosticKind, symbol::TypePrinter},
    error,
    symbols::{MethodLookup, Symbols},
    types::Ty,
    unsupported,
};
use jolt_classfile::access;
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, TextSize};
use std::{
    collections::{HashMap, HashSet},
    fmt,
};

/// `FlowAnalyzer` keeps every pending exit in evaluation order. The distinct
/// thrown types used for catch reachability and precise rethrow are computed
/// separately, once the try body has been visited.
#[derive(Default)]
pub(super) struct Effects<'s> {
    exits: Vec<(Ty, Node<'s>)>,
}

#[derive(Debug, Clone)]
pub(crate) enum ExceptionIssue {
    Uncaught(String),
    DefaultConstructor(String),
    ImplicitClose(String, String),
    AlreadyCaught(String),
    NeverThrown(String),
    Unreachable(Vec<String>),
}

impl fmt::Display for ExceptionIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Uncaught(ty) => write!(
                f,
                "compiler.err.unreported.exception.need.to.catch.or.throw: {ty}"
            ),
            Self::DefaultConstructor(ty) => write!(
                f,
                "compiler.err.unreported.exception.default.constructor: {ty}"
            ),
            Self::ImplicitClose(ty, name) => write!(
                f,
                "compiler.err.unreported.exception.implicit.close: {ty}, {name}"
            ),
            Self::AlreadyCaught(ty) => write!(f, "compiler.err.except.already.caught: {ty}"),
            Self::NeverThrown(ty) => write!(f, "compiler.err.except.never.thrown.in.try: {ty}"),
            Self::Unreachable(types) => {
                let suffix = if types.len() == 1 { "" } else { ".1" };
                write!(
                    f,
                    "compiler.warn.unreachable.catch{suffix}: {}",
                    types.join(",")
                )
            }
        }
    }
}

pub(crate) struct Catch<'s> {
    pub name: &'s str,
    /// Extra intersection constraints for casts of a multi-catch variable.
    pub alternatives: Vec<Ty>,
    /// None for a parameter assigned anywhere in the catch body. An empty
    /// set means a rethrow can propagate only unchecked exceptions.
    precise: Option<Vec<Ty>>,
}

impl<'s> Body<'s, '_, '_> {
    pub(crate) fn throw_stmt(&mut self, t: j::ThrowStatement<'s>) -> Result<bool> {
        let at = t.syntax();
        let mut expr = t.expression().at(at)?;
        let ty = self.expr(expr)?;
        if !self
            .symbols
            .assignable(&ty, &Ty::Class("java/lang/Throwable".into()), at)?
        {
            return Err(error(at, "throw requires a Throwable"));
        }
        while let j::Expression::ParenthesizedExpression(p) = expr {
            expr = p.expression().at(at)?;
        }
        if let j::Expression::NameExpression(n) = expr
            && let name = self.class.unit.text(n.identifier().at(at)?)
            && let Some(catch) = self.control.catches.iter().find(|catch| catch.name == name)
            && let Some(precise) = catch.precise.clone()
        {
            for exception in precise {
                self.check_throw(&exception, at)?;
            }
        } else {
            self.check_throw(&ty, at)?;
        }
        self.code.emit(jolt_classfile::Op::AThrow);
        Ok(false)
    }

    pub(crate) fn unchecked(&mut self, ty: &Ty, at: Node<'_>) -> Result<bool> {
        Ok(*ty == Ty::Null
            || self
                .symbols
                .assignable(ty, &Ty::Class("java/lang/RuntimeException".into()), at)?
            || self
                .symbols
                .assignable(ty, &Ty::Class("java/lang/Error".into()), at)?)
    }

    pub(crate) fn check_throw(&mut self, ty: &Ty, at: Node<'s>) -> Result<()> {
        if !self.unchecked(ty, at)? {
            self.escape(ty.clone(), at)?;
        }
        Ok(())
    }

    fn escape(&mut self, ty: Ty, at: Node<'s>) -> Result<()> {
        if let Some(effects) = &mut self.control.exceptions {
            effects.exits.push((ty, at));
            return Ok(());
        }
        for (i, declared) in self.method.member.exceptions.iter().enumerate() {
            let erased;
            let allowed = if let Some(typed) = self.method.generic_throws.get(i) {
                typed
            } else {
                erased = Ty::Class(declared.clone());
                &erased
            };
            if self.symbols.assignable(&ty, allowed, at)? {
                if matches!(
                    self.method.body,
                    crate::declarations::Implementation::Lambda(_)
                ) {
                    self.control.lambda.thrown.push(ty);
                }
                return Ok(());
            }
        }
        self.control.uncaught.push((ty, at));
        Ok(())
    }

    fn report_exception(&mut self, at: Node<'s>, offset: TextSize, issue: ExceptionIssue) {
        let message = match &issue {
            ExceptionIssue::Uncaught(ty) => format!("unreported exception {ty}"),
            ExceptionIssue::DefaultConstructor(ty) => {
                format!("unreported exception {ty} in default constructor")
            }
            ExceptionIssue::ImplicitClose(ty, name) => {
                format!("unreported exception {ty} from implicit close of {name}")
            }
            ExceptionIssue::AlreadyCaught(ty) => format!("exception {ty} already caught"),
            ExceptionIssue::NeverThrown(ty) => {
                format!("exception {ty} is never thrown in the try body")
            }
            ExceptionIssue::Unreachable(types) => {
                format!("unreachable catch clause for {}", types.join(", "))
            }
        };
        let mut failure = error(at, message);
        failure.offset = offset;
        if matches!(issue, ExceptionIssue::Unreachable(_)) {
            failure.kind = DiagnosticKind::Warning;
        }
        self.symbols.log.at(
            self.class.unit.source,
            failure.with_detail(Detail::Exception {
                issue,
                class_end: self.class.header.node.text_range().end(),
                static_init: self.initializing == Some(true)
                    || matches!(self.method.body, Implementation::StaticInit),
            }),
        );
    }

    /// Flush a method, initializer or lambda after its nested bodies have
    /// been visited. Log.shouldReport owns suppression at a repeated position.
    pub(crate) fn error_uncaught(&mut self) -> Result<()> {
        for (ty, at) in std::mem::take(&mut self.control.uncaught) {
            let ty = TypePrinter::default().ty(&ty, at, self.symbols)?;
            let mut offset = at.text_range().start();
            let issue = if let Some(value) = j::Resource::cast(at).and_then(j::Resource::value) {
                match value {
                    j::ResourceValueSyntax::ResourceVariableDeclaration(v) => {
                        let name = v.name().at(at)?;
                        offset = name.text_range().start();
                        ExceptionIssue::ImplicitClose(ty, self.class.unit.text(name).into())
                    }
                    j::ResourceValueSyntax::VariableAccess(v) => {
                        offset =
                            crate::diagnostic::variable_position(v.expression().at(at)?.syntax());
                        ExceptionIssue::Uncaught(ty)
                    }
                    j::ResourceValueSyntax::Bogus(_) => return Err(crate::feature(at)),
                }
            } else if at.id() == self.method.node.id() && self.method.body.generated_constructor() {
                offset = self.class.generated_constructor_position();
                ExceptionIssue::DefaultConstructor(ty)
            } else {
                if let Some(expr) = j::Expression::cast(at) {
                    offset = match expr {
                        j::Expression::ObjectCreationExpression(o) => {
                            o.new_keyword().at(at)?.text_range().start()
                        }
                        _ => expression_pos(expr),
                    };
                } else if let Some(call) = j::ConstructorInvocation::cast(at) {
                    offset = call
                        .arguments()
                        .at(at)?
                        .open_paren()
                        .at(at)?
                        .text_range()
                        .start();
                } else if at.id() == self.method.node.id()
                    && let Implementation::Constructor(Some(block)) = self.method.body
                {
                    offset = block.syntax().text_range().start();
                }
                ExceptionIssue::Uncaught(ty)
            };
            self.report_exception(at, offset, issue);
        }
        Ok(())
    }

    /// `AutoCloseable` can be a secondary bound of a resource type, as
    /// in `T extends Readable & AutoCloseable`. Check the whole intersection.
    pub(super) fn check_close(&mut self, ty: Ty, at: Node<'s>) -> Result<()> {
        let auto = Ty::Class("java/lang/AutoCloseable".into());
        let mut bounds = vec![ty];
        let mut visited = HashSet::new();
        let mut thrown: Option<Vec<Ty>> = None;
        let mut budget = 4096;
        while let Some(ty) = bounds.pop() {
            if let Ty::Variable(name, _) = &ty
                && let Some(list) =
                    crate::generics::variable(name, at).and_then(j::TypeParameter::bounds)
                && visited.insert(name.clone())
            {
                for bound in crate::generics::bounds(list)? {
                    bounds.push(self.symbols.ty(self.class.unit, bound)?);
                }
                continue;
            }
            if ty == Ty::Null || !self.symbols.assignable(&ty, &auto, at)? {
                continue;
            }
            let close = self
                .symbols
                .method(&self.class.name, ty.class_name().at(at)?, "close", &[], at)?
                .method;
            let allowed =
                self.symbols
                    .effective_throws(&ty, &close.owner, &close.member, vec![], at)?;
            thrown = Some(match thrown {
                None => allowed,
                Some(types) => self
                    .symbols
                    .intersect_throws(&types, &allowed, &mut budget, at)?,
            });
        }
        for exception in thrown.ok_or_else(|| error(at, "resource must be AutoCloseable"))? {
            self.check_throw(&exception, at)?;
        }
        Ok(())
    }

    pub(super) fn propagate(&mut self, effects: Effects<'s>) -> Result<()> {
        for (ty, at) in effects.exits {
            self.escape(ty, at)?;
        }
        Ok(())
    }

    pub(super) fn distribute(
        &mut self,
        effects: Effects<'s>,
        handlers: &mut [Handler],
    ) -> Result<()> {
        if handlers.is_empty() || effects.exits.is_empty() {
            return self.propagate(effects);
        }
        // A rethrow can carry the same type through many paths. Check each
        // distinct type against the handlers once. Bound the pairwise work
        // for unrelated exception classes independently of the site count.
        let mut budget = 65536usize;
        let mut caught = HashMap::new();
        let mut thrown = Vec::new();
        let at = effects.exits[0].1;
        for (ty, site) in effects.exits {
            let handled = if let Some(&handled) = caught.get(&ty) {
                handled
            } else {
                budget = budget
                    .checked_sub(thrown.len() + handlers.len())
                    .ok_or_else(|| unsupported(site, "complex exception flow"))?;
                self.include_thrown(&mut thrown, &ty, site)?;
                let mut handled = false;
                for h in &*handlers {
                    if self.symbols.assignable(&ty, &h.ty, site)? {
                        handled = true;
                        break;
                    }
                }
                caught.insert(ty.clone(), handled);
                handled
            };
            if !handled {
                self.escape(ty, site)?;
            }
        }
        // FlowAnalyzer.checkCaughtType considers every thrown type, but
        // precise rethrow excludes types handled by an earlier clause.
        let mut handled = vec![false; thrown.len()];
        for h in handlers {
            for (ty, caught) in thrown.iter().zip(&mut handled) {
                if self.symbols.assignable(ty, &h.ty, at)? {
                    h.catchable.push(ty.clone());
                    if !*caught {
                        h.precise.push(ty.clone());
                        *caught = true;
                    }
                } else if self.symbols.assignable(&h.ty, ty, at)? {
                    h.catchable.push(h.ty.clone());
                    if !*caught {
                        h.precise.push(h.ty.clone());
                    }
                }
            }
        }
        Ok(())
    }

    /// `Check.incl` keeps only maximal types. Store the list in reverse
    /// so the second prepend in `Check.intersect` restores encounter order.
    fn include_thrown(&mut self, thrown: &mut Vec<Ty>, ty: &Ty, at: Node<'s>) -> Result<()> {
        let mut keep = 0;
        for i in 0..thrown.len() {
            if self.symbols.assignable(ty, &thrown[i], at)? {
                // No earlier element can be narrower than ty, since then
                // it would also be narrower than this element.
                return Ok(());
            }
            if !self.symbols.assignable(&thrown[i], ty, at)? {
                thrown.swap(i, keep);
                keep += 1;
            }
        }
        thrown.truncate(keep);
        thrown.push(ty.clone());
        Ok(())
    }

    pub(super) fn related_alternatives(
        &mut self,
        at: Node<'s>,
        sub: &Ty,
        sup: &Ty,
    ) -> Result<crate::Error> {
        let mut printer = TypePrinter::default();
        let subtype = printer.ty(sub, at, self.symbols)?;
        let supertype = printer.ty(sup, at, self.symbols)?;
        let mut failure = error(at, "related alternatives in multi-catch");
        failure.offset = crate::diagnostic::lint::use_position(at);
        Ok(failure.with_detail(Detail::RelatedAlternatives { subtype, supertype }))
    }

    pub(super) fn check_caught_types(
        &mut self,
        at: Node<'s>,
        alternatives: &[Handler],
    ) -> Result<()> {
        for h in alternatives {
            let mut printer = TypePrinter::default();
            let issue = if h.already_caught {
                ExceptionIssue::AlreadyCaught(printer.ty(&h.ty, at, self.symbols)?)
            } else if !h.precise.is_empty()
                || self.unchecked(&h.ty, at)?
                || matches!(
                    h.ty.class_name(),
                    Some("java/lang/Exception" | "java/lang/Throwable")
                )
            {
                continue;
            } else if h.catchable.is_empty() {
                ExceptionIssue::NeverThrown(printer.ty(&h.ty, at, self.symbols)?)
            } else {
                ExceptionIssue::Unreachable(
                    h.catchable
                        .iter()
                        .map(|ty| printer.ty(ty, at, self.symbols))
                        .collect::<Result<_>>()?,
                )
            };
            self.report_exception(at, h.offset, issue);
        }
        Ok(())
    }

    pub(super) fn enter_catch(
        &mut self,
        name: &'s str,
        handlers: &[Handler],
        is_final: bool,
        body: j::Block<'s>,
    ) {
        // Effective finality covers the whole body, including assignments
        // after a conditional rethrow. A catch parameter cannot be shadowed
        // by another local in that scope. Nested classes have a new scope.
        let precise = (is_final || !self.writes_parameter(body, name)).then(|| {
            // Check.intersect prepends matching alternatives.
            handlers
                .iter()
                .rev()
                .flat_map(|h| h.precise.iter().cloned())
                .collect()
        });
        self.control.catches.push(Catch {
            name,
            alternatives: handlers.iter().map(|h| h.ty.clone()).collect(),
            precise,
        });
    }

    fn writes_parameter(&self, body: j::Block<'s>, name: &str) -> bool {
        let mut stack = vec![body.syntax()];
        while let Some(node) = stack.pop() {
            if j::ClassBody::cast(node).is_some() {
                continue;
            }
            if let Some(assignment) = j::AssignmentExpression::cast(node)
                && let Some(left) = assignment.left()
            {
                let mut lhs = left.syntax();
                while let Some(inner) = j::ParenthesizedExpression::cast(lhs)
                    .and_then(j::ParenthesizedExpression::expression)
                {
                    lhs = inner.syntax();
                }
                if let Some(token) =
                    j::NameExpression::cast(lhs).and_then(j::NameExpression::identifier)
                    && self.class.unit.text(token) == name
                {
                    return true;
                }
            }
            stack.extend(
                node.children()
                    .filter_map(jolt_syntax::SyntaxElement::as_node),
            );
        }
        false
    }
}

impl Symbols<'_> {
    /// The throws clause of inherited abstract methods is the intersection
    /// of the declarations, after substitution (JLS §§9.9, 15.12.2.5).
    /// Each pair contributes its narrower type when the types are related.
    pub(crate) fn effective_throws(
        &mut self,
        receiver: &Ty,
        owner: &str,
        method: &Member,
        specialized: Vec<Ty>,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        let mut thrown = if specialized.is_empty() {
            self.member_exceptions(receiver, owner, method, at)?
        } else {
            specialized
        };
        if thrown.is_empty()
            || method.access & access::ABSTRACT == 0
            || receiver.class_name() == Some(owner)
        {
            return Ok(thrown);
        }
        let lookup = MethodLookup::Type(receiver.class_name().at(at)?);
        let mut budget = 4096usize;
        for other in self.candidates(lookup, &method.name, at)? {
            if other.owner == owner
                || other.member.access & access::ABSTRACT == 0
                || crate::validate::key(&other.member) != crate::validate::key(method)
            {
                continue;
            }
            let allowed = self.member_exceptions(receiver, &other.owner, &other.member, at)?;
            thrown = self.intersect_throws(&thrown, &allowed, &mut budget, at)?;
            if thrown.is_empty() {
                break;
            }
        }
        Ok(thrown)
    }

    pub(crate) fn intersect_throws(
        &mut self,
        thrown: &[Ty],
        allowed: &[Ty],
        budget: &mut usize,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        *budget = budget
            .checked_sub(thrown.len().saturating_mul(allowed.len()))
            .ok_or_else(|| unsupported(at, "complex inherited throws clause"))?;
        let mut intersection = vec![];
        let mut seen = HashSet::new();
        for a in thrown {
            for b in allowed {
                let narrower = if self.assignable(a, b, at)? {
                    a
                } else if self.assignable(b, a, at)? {
                    b
                } else {
                    continue;
                };
                if seen.insert(narrower.signature()) {
                    intersection.push(narrower.clone());
                }
            }
        }
        Ok(intersection)
    }
}
