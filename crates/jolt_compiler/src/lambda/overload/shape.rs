/*
 * Copyright (c) 2012, 2025, Oracle and/or its affiliates. All rights reserved.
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

//! Inspect each lambda result once before probing the overloads. A shape
//! can contain nested functions, never a speculatively lowered body.
use super::Functional;
use crate::{
    Node, Required, Result,
    body::Body,
    error,
    expression::{CallResult, Receiver, functional_operand, switch_results},
    generics::{FunctionalOperand, Inference},
    item,
    lambda::statement_expression,
    literals,
    symbols::{MethodLookup, Resolved, Symbols, dimensions},
    types::{InferenceVar, Ty, TypeVar},
    unsupported,
};
use jolt_classfile::{Kind, access};
use jolt_java_syntax::{self as j, Expression as E, JavaSyntaxKind as K};
use jolt_syntax::AstNode;

#[derive(Clone, Copy)]
enum CallMode<'a> {
    Argument(Option<&'a Ty>),
    Standalone,
    LambdaResult,
}

pub(super) enum Shape {
    Argument(Option<Ty>),
    Lambda {
        params: Vec<Option<Ty>>,
        void: bool,
        value: bool,
        returns: Vec<Shape>,
        literal: Option<(Ty, jolt_classpath::Constant)>,
    },
    Reference(Vec<Prototype>),
    Alternatives {
        results: Vec<Shape>,
        switch: bool,
    },
}

pub(super) struct Prototype {
    params: Vec<Ty>,
    result: Ty,
    varargs: bool,
    inexact: bool,
    throws: Option<Vec<String>>,
}

impl Shape {
    /// Only standalone result expressions contribute lower bounds here.
    /// An overloaded reference can still have a single known result,
    /// as for the accessible constructors of a non-generic class.
    pub(super) fn result_bounds(&self, arity: usize, lower: &mut Vec<Ty>) -> Option<()> {
        match self {
            // Each branch is checked against the same functional type.
            Self::Alternatives { results, .. } => {
                for branch in results {
                    branch.result_bounds(arity, lower)?;
                }
            }
            Self::Reference(methods) => {
                let mut matching = methods.iter().filter(|m| {
                    m.params.len() == arity || m.varargs && arity + 1 >= m.params.len()
                });
                let first = &matching.next()?.result;
                if matching.any(|m| &m.result != first) {
                    return None;
                }
                lower.push(first.clone());
            }
            Self::Lambda { returns, .. } => {
                for result in returns {
                    let Self::Argument(Some(ty)) = result else {
                        return None;
                    };
                    lower.push(ty.clone());
                }
            }
            Self::Argument(_) => return None,
        }
        Some(())
    }

    // Non-pertinence propagates through results of explicit lambdas as
    // well as through conditional and switch operands (§15.12.2.2).
    fn pertinent(&self) -> bool {
        match self {
            Self::Argument(_) => true,
            Self::Lambda { returns, .. } => self.exact() && returns.iter().all(Self::pertinent),
            Self::Reference(_) => self.exact(),
            Self::Alternatives { results, .. } => results.iter().all(Self::pertinent),
        }
    }

    pub(super) fn inputs(&self) -> Option<Vec<Ty>> {
        match self {
            Self::Lambda { params, .. } if !params.is_empty() => params.iter().cloned().collect(),
            Self::Reference(methods) if self.exact() => Some(methods[0].params.clone()),
            Self::Alternatives { results, .. } => {
                let mut inputs = results.iter().filter_map(Self::inputs);
                let first = inputs.next()?;
                inputs.all(|v| v == first).then_some(first)
            }
            _ => None,
        }
    }

    /// Exact references can contribute exception constraints before
    /// their target is instantiated (§18.2.5).
    pub(super) fn reference_throws(&self) -> Option<Vec<Ty>> {
        let Self::Reference(methods) = self else {
            return None;
        };
        if !self.exact() {
            return None;
        }
        let types = methods[0].throws.as_ref()?;
        Some(types.iter().cloned().map(Ty::Class).collect())
    }

    pub(super) fn exact(&self) -> bool {
        match self {
            Self::Lambda { params, .. } => params.iter().all(Option::is_some),
            Self::Reference(methods) => {
                matches!(methods.as_slice(), [m] if !m.varargs && !m.inexact)
            }
            // javac 25 checks switch results for applicability, but does
            // not use them to break ties between unrelated SAMs.
            Self::Alternatives {
                results,
                switch: false,
            } => results.iter().all(Self::exact),
            _ => false,
        }
    }

    pub(super) fn unresolved(&self) -> bool {
        match self {
            Self::Alternatives { results, .. } => results
                .iter()
                .any(|r| matches!(r, Self::Argument(None)) || r.unresolved()),
            Self::Lambda { returns, .. } => {
                self.pertinent()
                    && returns
                        .iter()
                        .any(|r| matches!(r, Self::Argument(None)) || r.unresolved())
            }
            _ => false,
        }
    }

    pub(super) fn reference_result(&self) -> Option<bool> {
        match self {
            Self::Reference(methods) => Some(methods.first()?.result.kind() == Kind::Ref),
            Self::Alternatives { results, .. } => {
                let first = results.first()?.reference_result()?;
                results
                    .iter()
                    .all(|r| r.reference_result() == Some(first))
                    .then_some(first)
            }
            Self::Lambda { returns, .. } => {
                let is_ref = |r: &Self| match r {
                    Self::Argument(t) => t.as_ref().map(|ty| ty.kind() == Kind::Ref),
                    _ => Some(true),
                };
                let first = is_ref(returns.first()?)?;
                returns
                    .iter()
                    .all(|r| is_ref(r) == Some(first))
                    .then_some(first)
            }
            Self::Argument(_) => None,
        }
    }

    // Potential compatibility applies even when explicit type checks
    // have to wait for the invocation target (JLS §15.12.2.1).
    fn potential(&self, arity: usize, is_void: bool) -> bool {
        match self {
            Self::Lambda {
                params,
                void,
                value,
                ..
            } => arity == params.len() && if is_void { *void } else { *value },
            Self::Reference(methods) => methods
                .iter()
                .any(|m| arity == m.params.len() || m.varargs && arity + 1 >= m.params.len()),
            Self::Alternatives { results, .. } => {
                results.iter().all(|r| r.potential(arity, is_void))
            }
            Self::Argument(_) => true,
        }
    }

    pub(super) fn accepts(
        &self,
        symbols: &mut Symbols<'_>,
        sam: &Functional,
        target: &Ty,
        generic: bool,
        at: Node<'_>,
    ) -> Result<bool> {
        let void = sam.result == Ty::Void;
        if !self.potential(sam.parameters.len(), void) {
            return Ok(false);
        }
        if !self.pertinent() {
            return Ok(true);
        }
        match self {
            Self::Alternatives { results, .. } => {
                for result in results {
                    if !result.accepts(symbols, sam, target, generic, at)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Self::Lambda {
                params,
                returns,
                literal,
                ..
            } => {
                if !sam.bounds.is_empty() {
                    return Ok(false);
                }
                // The explicit parameter types can supply a different ground
                // target for applicability. Specificity still compares the
                // declared wildcard types (§15.12.2.5).
                let explicit;
                let sam = if symbols.has_wildcard_target(target)
                    && let Some(ty) = symbols.explicit_target(target, params, at)?
                {
                    explicit = symbols.functional(&ty, at)?;
                    &explicit
                } else {
                    sam
                };
                for (expected, actual) in sam.parameters.iter().zip(params.iter().flatten()) {
                    if expected != actual {
                        if generic && expected.class_name() == Some("java/lang/Object") {
                            return Err(unsupported(
                                at,
                                "overload requires inference from explicit lambda parameters",
                            ));
                        }
                        return Ok(false);
                    }
                }
                if !void {
                    for result in returns {
                        let Self::Argument(actual) = result else {
                            let nested = symbols.functional(&sam.result, at)?;
                            if !result.accepts(symbols, &nested, &sam.result, generic, at)? {
                                return Ok(false);
                            }
                            continue;
                        };
                        if let Some(actual) = actual
                            && !symbols.convertible(actual, &sam.result, at)?
                            && !literal
                                .as_ref()
                                .is_some_and(|v| crate::constants::fits(v, &sam.result))
                        {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            }
            Self::Reference(methods) => {
                let m = &methods[0];
                symbols.with_sam_bounds(&sam.bounds, |symbols| {
                    for (actual, expected) in sam.parameters.iter().zip(&m.params) {
                        if !symbols.convertible(actual, expected, at)? {
                            if generic && actual.class_name() == Some("java/lang/Object") {
                                return Err(unsupported(
                                    at,
                                    "overload requires inference from method reference",
                                ));
                            }
                            return Ok(false);
                        }
                    }
                    Ok(void || symbols.convertible(&m.result, &sam.result, at)?)
                })
            }
            Self::Argument(Some(ty)) => symbols.convertible(ty, target, at),
            Self::Argument(None) => Ok(true),
        }
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(crate) fn ordinary_bound(&mut self, expr: E<'s>) -> Result<Option<Ty>> {
        Ok(match self.standalone(expr, &[])? {
            None | Some(Ty::Null | Ty::Void) => None,
            Some(ty) => Some(match ty.wrapper() {
                Some(wrapper) => Ty::Class(wrapper.into()),
                None => ty,
            }),
        })
    }

    pub(super) fn argument_shape(
        &mut self,
        mut expr: E<'s>,
        bindings: &[(&'s str, Option<Ty>)],
    ) -> Result<Shape> {
        while let E::ParenthesizedExpression(p) = expr {
            expr = p.expression().at(p.syntax())?;
        }
        Ok(match expr {
            E::LambdaExpression(l) => self.lambda_shape(l, bindings)?,
            E::MethodReferenceExpression(r) => self.reference_shape(r, bindings)?,
            E::ConditionalExpression(_) | E::SwitchExpression(_) if functional_operand(expr) => {
                // Flatten once, before probing any overload. Nested result
                // expressions receive the same functional target.
                let mut results = vec![];
                let mut pending = vec![expr];
                let mut switch = false;
                while let Some(child) = pending.pop() {
                    let at = child.syntax();
                    match child {
                        E::ParenthesizedExpression(p) => pending.push(p.expression().at(at)?),
                        E::ConditionalExpression(c) => {
                            pending.push(c.else_expression().at(at)?);
                            pending.push(c.then_expression().at(at)?);
                        }
                        E::SwitchExpression(s) => {
                            switch = true;
                            switch_results(s.body().at(at)?, |e| {
                                pending.push(e);
                                false
                            });
                        }
                        _ => results.push(self.argument_shape(child, bindings)?),
                    }
                }
                Shape::Alternatives { results, switch }
            }
            _ => Shape::Argument(self.standalone(expr, bindings)?),
        })
    }

    pub(super) fn exact_inputs(
        &mut self,
        expr: E<'s>,
        open: &Ty,
        bindings: &mut std::collections::HashMap<InferenceVar, Ty>,
    ) -> Result<Option<Vec<Ty>>> {
        match expr {
            E::LambdaExpression(l) => {
                let inputs = self.lambda_bindings(l)?;
                // A cast fixes nested invariant arguments independently of
                // the lambda input. A direct result T is only a lower bound.
                let body = l.body().and_then(|b| E::cast(b.syntax()));
                let written = match body {
                    Some(E::ObjectCreationExpression(o))
                        if inputs.is_empty() && o.qualifier().is_none() =>
                    {
                        o.r#type().and_then(|t| j::Type::cast(t.syntax()))
                    }
                    Some(E::CastExpression(c)) => c.r#type(),
                    _ => None,
                };
                if let Some(ty) = written {
                    let result = self.symbols.ty(self.class.unit, ty)?;
                    let sam = self.symbols.functional(open, l.syntax())?;
                    // A written cast can fix an independent result variable.
                    // The return of a stuck lambda cannot constrain its inputs.
                    if inputs.iter().any(|(_, ty)| ty.is_none())
                        && sam.result.shares_variable(&sam.parameters)
                    {
                        return Ok(None);
                    }
                    if !matches!(body, Some(E::CastExpression(_)))
                        || matches!(sam.result, Ty::Applied(..))
                    {
                        constrain_result(&sam.result, &result, bindings);
                    }
                }
                Ok(if inputs.is_empty() {
                    None
                } else {
                    inputs.into_iter().map(|(_, ty)| ty).collect()
                })
            }
            E::MethodReferenceExpression(r) => match self.reference_shape(r, &[]) {
                Ok(shape) => {
                    if let Shape::Reference(methods) = &shape
                        && let Some(method) = methods.first()
                        && (methods.len() == 1
                            && matches!(method.result, Ty::Array(_) | Ty::Applied(..))
                            || r.target().is_some_and(|t| t.kind() == K::NewKw.to_raw()))
                    {
                        let sam = self.symbols.functional(open, r.syntax())?;
                        // A constructor result is only a lower bound. In
                        // BiFunction<U,T,T> the input can require a wider T.
                        if !sam.parameters.contains(&sam.result)
                            && (shape.exact() || !sam.result.shares_variable(&sam.parameters))
                        {
                            constrain_result(&sam.result, &method.result, bindings);
                        }
                    }
                    Ok(shape.inputs())
                }
                Err(e) if e.kind == crate::DiagnosticKind::Unsupported => Ok(None),
                Err(e) => Err(e),
            },
            _ => Ok(None),
        }
    }

    /// An explicitly typed lambda can narrow an upper wildcard, or
    /// widen a lower wildcard (JLS §18.5.3). Project fresh variables
    /// through inherited SAMs before matching the written parameter types.
    pub(crate) fn explicit_lambda_target(
        &mut self,
        expr: j::LambdaExpression<'s>,
        target: &Ty,
    ) -> Result<Option<Ty>> {
        let at = expr.syntax();
        if !expr
            .parameters()
            .at(at)?
            .elements()
            .filter_map(item)
            .any(|p| p.r#type().is_some())
        {
            return Ok(None);
        }
        if !self.symbols.has_wildcard_target(target) {
            return Ok(None);
        }
        let params: Vec<_> = self
            .lambda_bindings(expr)?
            .into_iter()
            .map(|(_, ty)| ty)
            .collect();
        self.symbols.explicit_target(target, &params, at)
    }

    pub(super) fn lambda_bindings(
        &mut self,
        l: j::LambdaExpression<'s>,
    ) -> Result<Vec<(&'s str, Option<Ty>)>> {
        let at = l.syntax();
        l.parameters()
            .at(at)?
            .elements()
            .filter_map(item)
            .map(|p| {
                let ty = if let Some(ty) = p.r#type() {
                    let dims = dimensions(p.dimensions()) + usize::from(p.ellipsis().is_some());
                    Some(self.symbols.ty(self.class.unit, ty)?.array(dims, at)?)
                } else {
                    None
                };
                Ok((self.class.unit.text(p.name().at(at)?), ty))
            })
            .collect()
    }

    /// When only one method is in play, the result of a later lambda
    /// can constrain an earlier inexact method reference (§18.5.2).
    /// Probe an expression body only if its type is independent of the
    /// unknown inputs. Null slots leave the remaining constraints open.
    pub(crate) fn lambda_hint(
        &mut self,
        lambda: j::LambdaExpression<'s>,
        formal: &Ty,
    ) -> Result<Option<Ty>> {
        let at = lambda.syntax();
        let Some(expr) = lambda.body().and_then(|b| E::cast(b.syntax())) else {
            return Ok(None);
        };
        let sam = self.symbols.functional(formal, at)?;
        if !matches!(sam.result, Ty::Variable(TypeVar::Inference(_), _))
            || sam.parameters.contains(&sam.result)
        {
            return Ok(None);
        }
        let Some(slot) = formal.arguments().iter().position(|arg| *arg == sam.result) else {
            return Ok(None);
        };
        let bindings = self.lambda_bindings(lambda)?;
        let Some(value) = self.standalone(expr, &bindings)? else {
            return Ok(None);
        };
        if matches!(value, Ty::Void | Ty::Null) {
            return Ok(None);
        }
        let mut args = vec![Ty::Null; formal.arguments().len()];
        args[slot] = value.wrapper().map_or(value, |w| Ty::Class(w.into()));
        Ok(Some(Ty::Applied(formal.class_name().at(at)?.into(), args)))
    }

    // A later exact reference can constrain a preceding poly expression,
    // e.g. map(List.of("a"), String::length). Preserve the formal variance
    // when the invocation solver reads the resulting input constraints.
    pub(crate) fn reference_hint(
        &mut self,
        reference: j::MethodReferenceExpression<'s>,
        formal: &Ty,
    ) -> Result<Option<Ty>> {
        let at = reference.syntax();
        let shape = self.reference_shape(reference, &[])?;
        let Some(inputs) = shape.inputs() else {
            return Ok(None);
        };
        let sam = self.symbols.functional(formal, at)?;
        if inputs.len() != sam.parameters.len() {
            return Ok(None);
        }
        let mut slots = vec![Ty::Null; formal.arguments().len()];
        for (parameter, actual) in sam.parameters.iter().zip(inputs) {
            if !matches!(parameter, Ty::Variable(TypeVar::Inference(_), _)) {
                continue;
            }
            for (slot, arg) in slots.iter_mut().zip(formal.arguments()) {
                let bound = if let Ty::Super(t) = arg {
                    t.as_ref()
                } else {
                    arg
                };
                if parameter == bound {
                    *slot = actual
                        .wrapper()
                        .map_or_else(|| actual.clone(), |w| Ty::Class(w.into()));
                }
            }
        }
        Ok(Some(Ty::Applied(formal.class_name().at(at)?.into(), slots)))
    }

    fn lambda_result(&mut self, expr: E<'s>, bindings: &[(&'s str, Option<Ty>)]) -> Result<Shape> {
        if functional_operand(expr) {
            // Charge one expression frame per nested function. Shape
            // comparisons recurse only along this bounded tree.
            return self
                .nested_expression(expr.syntax(), |body| body.argument_shape(expr, bindings));
        }
        let mut expr = expr;
        while let E::ParenthesizedExpression(p) = expr {
            expr = p.expression().at(p.syntax())?;
        }
        Ok(Shape::Argument(match expr {
            E::MethodInvocationExpression(call) => self
                .call_result(call, bindings, CallMode::LambdaResult)?
                .known(),
            _ => self.standalone(expr, bindings)?,
        }))
    }

    // A return of a local variable has its declared type. Its initializer
    // need not be evaluated or lowered while comparing overloads. Leave
    // inferred types and potential constant narrowing to attribution.
    fn block_bindings(
        &mut self,
        declaration: j::LocalVariableDeclaration<'s>,
        bindings: &mut Vec<(&'s str, Option<Ty>)>,
    ) -> Result<()> {
        let at = declaration.syntax();
        let ty = match declaration.r#type().at(at)? {
            j::LocalVariableType::Type(t) => self.symbols.ty(self.class.unit, t).ok(),
            j::LocalVariableType::Token(_) => None,
        };
        let constant = crate::declarations::final_modifier(declaration.modifiers())?
            && matches!(ty, Some(Ty::Int | Ty::Short | Ty::Byte | Ty::Char));
        for var in declaration
            .declarators()
            .at(at)?
            .elements()
            .filter_map(item)
        {
            let name = self.class.unit.text(var.name().at(at)?);
            let rank = dimensions(var.dimensions());
            let local = if constant && rank == 0 {
                None
            } else {
                ty.clone().map(|t| t.array(rank, at)).transpose()?
            };
            bindings.push((name, local));
        }
        Ok(())
    }

    fn lambda_shape(
        &mut self,
        l: j::LambdaExpression<'s>,
        outer: &[(&'s str, Option<Ty>)],
    ) -> Result<Shape> {
        let at = l.syntax();
        let mut bindings = self.lambda_bindings(l)?;
        let params: Vec<_> = bindings.iter().map(|(_, ty)| ty.clone()).collect();
        let explicit = params.iter().all(Option::is_some);
        bindings.extend_from_slice(outer);
        let mut returns = vec![];
        let body = l.body().at(at)?.syntax();
        let mut literal = None;
        let (void, value) = if let Some(block) = j::Block::cast(body) {
            let mut bare = false;
            let mut pending = vec![(body, bindings.len())];
            while let Some((n, depth)) = pending.pop() {
                bindings.truncate(depth);
                if j::LambdaExpression::cast(n).is_some() || j::ClassBody::cast(n).is_some() {
                    continue;
                }
                if explicit && let Some(list) = j::BlockStatementList::cast(n) {
                    // The stack visits siblings in reverse order, so each
                    // statement sees precisely the preceding declarations.
                    for statement in list.elements().filter_map(item) {
                        if let Some(j::BlockItem::LocalVariableDeclaration(d)) = statement.item() {
                            self.block_bindings(d, &mut bindings)?;
                        } else {
                            pending.push((statement.syntax(), bindings.len()));
                        }
                    }
                    continue;
                }
                let Some(r) = j::ReturnStatement::cast(n) else {
                    pending.extend(
                        n.children()
                            .filter_map(jolt_syntax::SyntaxElement::as_node)
                            .map(|child| (child, depth)),
                    );
                    continue;
                };
                if let Some(expr) = r.expression() {
                    returns.push(if explicit {
                        self.lambda_result(expr, &bindings)?
                    } else {
                        Shape::Argument(None)
                    });
                } else {
                    bare = true;
                }
            }
            let last = block
                .statements()
                .into_iter()
                .flat_map(j::BlockStatementList::elements)
                .filter_map(item)
                .last()
                .and_then(j::BlockStatement::item);
            let abrupt = last.is_some_and(|n| j::ThrowStatement::cast(n.syntax()).is_some());
            (returns.is_empty(), !bare && (!returns.is_empty() || abrupt))
        } else {
            let expr = E::cast(body).at(at)?;
            let result = if explicit && let E::LiteralExpression(lit) = expr {
                let (ty, value) = literals::literal(lit, false)?;
                literal = value.map(|v| (ty.clone(), v));
                Shape::Argument(Some(ty))
            } else if explicit {
                self.lambda_result(expr, &bindings)?
            } else {
                Shape::Argument(None)
            };
            let value = !matches!(result, Shape::Argument(Some(Ty::Void)));
            returns.push(result);
            (statement_expression(expr), value)
        };
        Ok(Shape::Lambda {
            params,
            void,
            value,
            returns,
            literal,
        })
    }

    /// `Integer.compareTo(Integer)` overrides `Comparable<T>.compareTo(T)`.
    /// For exactness (§15.13.1), count the inherited method in the
    /// declaration's context, before applying use-site type arguments.
    fn reference_candidates(
        &mut self,
        owner: &str,
        name: &str,
        at: Node<'_>,
    ) -> Result<Vec<Resolved>> {
        let methods = self
            .symbols
            .candidates(MethodLookup::Type(owner), name, at)?;
        let mut candidates = vec![];
        let mut seen = std::collections::HashSet::new();
        let mut declaration = None;
        for method in methods {
            if !self.symbols.accessible(&self.class.name, &method, at)? {
                continue;
            }
            let erased = crate::validate::key(&method.member).1;
            if !seen.insert(erased.to_owned()) {
                continue;
            }
            if method.owner != owner
                && method
                    .member
                    .signature
                    .as_deref()
                    .is_some_and(|s| s.starts_with('('))
                && !candidates.is_empty()
            {
                let receiver = match &declaration {
                    Some(ty) => ty,
                    None if self.symbols.raw_receiver(owner, &[], at)? => {
                        declaration.insert(self.symbols.generic_declaration(owner, at)?)
                    }
                    None => declaration.insert(Ty::Class(owner.into())),
                };
                if let Some(parent) = self.symbols.supertype(receiver, &method.owner, at)? {
                    let (params, _) = self.symbols.member_signature(&parent, &method.member, at)?;
                    let mut key = String::from("(");
                    key.extend(params.iter().map(Ty::descriptor));
                    if key != erased && seen.contains(&key) {
                        continue;
                    }
                }
            }
            candidates.push(method);
        }
        Ok(candidates)
    }

    fn reference_shape(
        &mut self,
        r: j::MethodReferenceExpression<'s>,
        bindings: &[(&'s str, Option<Ty>)],
    ) -> Result<Shape> {
        let at = r.syntax();
        let receiver = r.receiver().at(at)?.syntax();
        let token = r.target().at(at)?;
        let constructor = token.kind() == K::NewKw.to_raw();
        let name = if constructor {
            "<init>"
        } else {
            self.class.unit.text(token)
        };
        let (ty, is_type) = self.reference_qualifier(r, receiver, bindings)?;
        if matches!(ty, Ty::Array(_)) && (constructor || name == "clone") {
            let params = if constructor {
                vec![Ty::Int]
            } else if is_type {
                vec![ty.clone()]
            } else {
                vec![]
            };
            return Ok(Shape::Reference(vec![Prototype {
                params,
                result: ty,
                varargs: false,
                inexact: false,
                throws: Some(vec![]),
            }]));
        }
        let owner = ty.class_name().at(at)?.to_owned();
        let explicit =
            self.symbols
                .invocation_types(self.class.unit, r.target_type_arguments(), at)?;
        let raw =
            is_type && matches!(ty, Ty::Class(_)) && self.symbols.raw_receiver(&owner, &[], at)?;
        let candidates = self.reference_candidates(&owner, name, at)?;
        // Exactness depends on the number of accessible declarations,
        // before filtering by arity or staticness (§15.13.1).
        let unique = candidates.len() == 1;
        let mut methods = vec![];
        for m in candidates {
            let static_method = m.member.access & access::STATIC != 0;
            if !is_type && static_method {
                continue;
            }
            // javac 25 defers generic references in overload resolution
            // even with written method arguments. Those arguments still
            // constrain a unique target's result.
            let inexact = !unique
                || raw
                || m.member
                    .signature
                    .as_deref()
                    .is_some_and(|s| s.starts_with('<'));
            let specialized = if !unique || raw {
                None
            } else {
                self.symbols.reference_signature(&ty, &m, &explicit, at)?
            };
            let (mut params, mut result) = match specialized {
                Some(signature) => signature,
                None => self
                    .symbols
                    .source_parameters(&m.owner, name, &m.member.descriptor, at)?,
            };
            if constructor {
                result = ty.clone();
            } else if is_type && !static_method {
                params.insert(0, ty.clone());
            }
            methods.push(Prototype {
                params,
                result,
                varargs: m.member.access & access::VARARGS != 0,
                inexact,
                // An abstract member may require intersecting inherited
                // throws clauses. A generic throws clause needs substitution.
                throws: (m.member.access & access::ABSTRACT == 0
                    && !m
                        .member
                        .signature
                        .as_deref()
                        .is_some_and(|s| s.contains("^T")))
                .then_some(m.member.exceptions),
            });
        }
        if methods.is_empty() {
            return Err(error(
                at,
                format!("invalid method reference {owner}::{name}"),
            ));
        }
        Ok(Shape::Reference(methods))
    }

    fn reference_qualifier(
        &mut self,
        r: j::MethodReferenceExpression<'s>,
        receiver: Node<'s>,
        bindings: &[(&'s str, Option<Ty>)],
    ) -> Result<(Ty, bool)> {
        let at = r.syntax();
        // A constructor qualifier is a type even when represented as
        // field accesses. Resolve the whole name without evaluating it.
        let probe = if r.target().is_some_and(|t| t.kind() == K::NewKw.to_raw())
            && let Some(mut expr) = E::cast(receiver)
        {
            let mut names = vec![];
            while let E::FieldAccessExpression(f) = expr {
                names.push(self.class.unit.text(f.name().at(at)?));
                expr = f.receiver().at(at)?;
            }
            let E::NameExpression(head) = expr else {
                return Err(unsupported(at, "constructor reference qualifier"));
            };
            names.push(self.class.unit.text(head.identifier().at(at)?));
            names.reverse();
            self.symbols
                .resolve(self.class.unit, &names.join("/"), at)?
                .map(|name| (Ty::Class(name), true))
        } else if let Some(ty) = self.reference_variable(receiver)? {
            Some((ty, true))
        } else {
            self.probe_receiver(receiver, bindings)?
        };
        let Some((mut ty, is_type)) = probe else {
            if j::NameExpression::cast(receiver).is_some() {
                return Err(error(receiver, "cannot resolve method reference receiver"));
            }
            return Err(unsupported(
                at,
                "overload depends on method reference receiver",
            ));
        };
        if is_type
            && let Some(args) = r.receiver_type_arguments().or_else(|| {
                j::FieldAccessExpression::cast(receiver)
                    .and_then(j::FieldAccessExpression::type_arguments)
            })
        {
            ty = self.symbols.applied_type(
                self.class.unit,
                ty.class_name().at(at)?.to_owned(),
                args,
                at,
            )?;
        }
        Ok((ty, is_type))
    }

    fn probe_receiver(
        &mut self,
        at: Node<'s>,
        bindings: &[(&'s str, Option<Ty>)],
    ) -> Result<Option<(Ty, bool)>> {
        if let Some(expr) = j::SuperExpression::cast(at) {
            if let Some(q) = expr.qualifier() {
                let Some(n) = j::NameExpression::cast(q.syntax()) else {
                    return Ok(None);
                };
                let name = self.class.unit.text(n.identifier().at(at)?);
                let Some(owner) = self.symbols.resolve(self.class.unit, name, at)? else {
                    return Ok(None);
                };
                let class = self.symbols.get(&owner, at)?;
                return Ok(if class.access & access::INTERFACE != 0 {
                    Some((Ty::Class(owner), false))
                } else {
                    class.super_name.clone().map(|s| (Ty::Class(s), false))
                });
            }
            return Ok(Some((Ty::Class(self.class.parent.clone()), false)));
        }
        if let Some(ty) = j::Type::cast(at) {
            return Ok(Some((self.symbols.ty(self.class.unit, ty)?, true)));
        }
        // Probe a package-qualified type as a whole. A value binding
        // for its first identifier takes precedence over a package.
        let mut head = at;
        let mut parts = Vec::new();
        while let Some(field) = j::FieldAccessExpression::cast(head) {
            if parts.len() == 32 {
                return Ok(None);
            }
            parts.push(self.class.unit.text(field.name().at(head)?));
            head = field.receiver().at(head)?.syntax();
        }
        if let Some(name) = j::NameExpression::cast(head) {
            let first = self.class.unit.text(name.identifier().at(head)?);
            if !bindings.iter().any(|(s, _)| *s == first)
                && !self.locals.iter().any(|l| l.name == first)
                && self.class.lexical_capture(first).is_none()
                && self
                    .symbols
                    .simple_field(self.class.unit, &self.class.name, first, head)?
                    .is_none()
            {
                let mut name = std::borrow::Cow::Borrowed(first);
                for part in parts.into_iter().rev() {
                    name.to_mut().push('/');
                    name.to_mut().push_str(part);
                }
                if let Some(owner) = self.symbols.resolve(self.class.unit, &name, at)? {
                    return Ok(Some((Ty::Class(owner), true)));
                }
                if head.id() == at.id() {
                    return Ok(None);
                }
            }
        }
        let Some(expr) = E::cast(at) else {
            return Ok(None);
        };
        Ok(self
            .nested_expression(at, |body| body.standalone(expr, bindings))?
            .filter(|ty| ty.class_name().is_some() || matches!(ty, Ty::Array(_)))
            .map(|ty| (ty, false)))
    }

    fn standalone(
        &mut self,
        mut expr: E<'s>,
        bindings: &[(&'s str, Option<Ty>)],
    ) -> Result<Option<Ty>> {
        while let E::ParenthesizedExpression(p) = expr {
            expr = p.expression().at(p.syntax())?;
        }
        let at = expr.syntax();
        Ok(match expr {
            E::ThisExpression(t) => {
                let owner = t
                    .qualifier()
                    .map(|q| self.qualifier_type(q, at))
                    .transpose()?;
                Some(self.this_type(owner.as_deref().unwrap_or(&self.class.name)))
            }
            E::NameExpression(n) => {
                let name = self.class.unit.text(n.identifier().at(at)?);
                if let Some((_, ty)) = bindings.iter().find(|(s, _)| *s == name) {
                    ty.clone()
                } else if let Some(local) = self.locals.iter().rev().find(|l| l.name == name) {
                    Some(local.ty.clone())
                } else if let Some(field) =
                    self.symbols
                        .simple_field(self.class.unit, &self.class.name, name, at)?
                {
                    Some(
                        self.symbols
                            .field_type(
                                self.class.unit,
                                &field,
                                Some(&self.this_type(&self.class.name)),
                                at,
                            )?
                            .0,
                    )
                } else {
                    None
                }
            }
            E::LiteralExpression(l) => Some(literals::literal(l, false)?.0),
            E::CastExpression(c) => Some(self.symbols.ty(self.class.unit, c.r#type().at(at)?)?),
            E::ObjectCreationExpression(o) if o.qualifier().is_none() => {
                let ty = j::Type::cast(o.r#type().at(at)?.syntax()).at(at)?;
                Some(self.symbols.ty(self.class.unit, ty)?)
            }
            E::MethodInvocationExpression(m) => {
                self.call_result(m, bindings, CallMode::Standalone)?.known()
            }
            E::FieldAccessExpression(f) => {
                let Some((owner, _)) =
                    self.probe_receiver(f.receiver().at(at)?.syntax(), bindings)?
                else {
                    return Ok(None);
                };
                let name = self.class.unit.text(f.name().at(at)?);
                if matches!(owner, Ty::Array(_)) {
                    return Ok((name == "length").then_some(Ty::Int));
                }
                self.symbols
                    .find_field(owner.class_name().at(at)?, name, at)?
                    .map(|field| Ty::parse(&field.member.descriptor, at))
                    .transpose()?
            }
            _ => None,
        })
    }

    /// Collect upper bounds when applicability leaves the result open.
    /// Implicit lambda bodies are checked later (§15.12.2.2), null adds
    /// no bound, and nested constructor variables can remain free.
    fn open_result_bounds(
        &mut self,
        method: &crate::generics::MethodType,
        args: Option<j::ArgumentList<'s>>,
    ) -> Result<Option<Vec<Ty>>> {
        let Some(inputs) = method.free_inputs(self.symbols.fresh_scope()) else {
            return Ok(None);
        };
        let Some(list) = args.and_then(j::ArgumentList::arguments) else {
            return Ok(None);
        };
        let mut args = list.elements().filter_map(item);
        let mut upper = Vec::new();
        for formal in inputs {
            let Some(mut arg) = args.next() else {
                return Ok(None);
            };
            while let E::ParenthesizedExpression(p) = arg {
                arg = p.expression().at(p.syntax())?;
            }
            match arg {
                E::LambdaExpression(l)
                    if l.parameters().is_some_and(|params| {
                        let mut params = params.elements().filter_map(item).peekable();
                        params.peek().is_some() && params.all(|p| p.r#type().is_none())
                    }) => {}
                E::LiteralExpression(l) if literals::literal(l, false)?.0 == Ty::Null => {}
                E::ObjectCreationExpression(o)
                    if crate::expression::uses_diamond(o)
                        && o.qualifier().is_none()
                        && o.arguments()
                            .and_then(j::ArgumentList::arguments)
                            .is_none_or(|list| list.elements().find_map(item).is_none()) =>
                {
                    let at = o.syntax();
                    let ty = j::Type::cast(o.r#type().at(at)?.syntax()).at(at)?;
                    let owner = self.symbols.ty(self.class.unit, ty)?;
                    let Some(bounds) =
                        self.symbols
                            .projected_bounds(owner.class_name().at(at)?, &formal, at)?
                    else {
                        return Ok(None);
                    };
                    upper.extend(bounds);
                }
                _ => return Ok(None),
            }
        }
        Ok(args.next().is_none().then_some(upper))
    }

    /// A nested invocation may have a fixed result class, or it may
    /// need the enclosing overload's target before its result is known.
    pub(crate) fn argument_result(
        &mut self,
        call: j::MethodInvocationExpression<'s>,
        receiver: Option<&Receiver>,
    ) -> Result<CallResult> {
        let ty = match receiver {
            Some(Receiver::Value(ty)) => Some(ty),
            _ => None,
        };
        self.call_result(call, &[], CallMode::Argument(ty))
    }

    fn call_result(
        &mut self,
        m: j::MethodInvocationExpression<'s>,
        bindings: &[(&'s str, Option<Ty>)],
        mode: CallMode<'_>,
    ) -> Result<CallResult> {
        let at = m.syntax();
        let (owner, name, args, inferred) = match m.form().at(at)? {
            j::MethodInvocationFormSyntax::QualifiedMethodInvocation(q) => {
                let owner = if let CallMode::Argument(Some(ty)) = mode {
                    ty.clone()
                } else if let Some((owner, _)) =
                    self.probe_receiver(q.receiver().at(at)?.syntax(), bindings)?
                {
                    owner
                } else {
                    return Ok(CallResult::Unknown);
                };
                (
                    owner,
                    q.name().at(at)?.element(),
                    q.arguments(),
                    q.type_arguments().is_none(),
                )
            }
            j::MethodInvocationFormSyntax::UnqualifiedMethodInvocation(u) => (
                Ty::Class(self.class.name.clone()),
                u.name().at(at)?.element(),
                u.arguments(),
                u.type_arguments().is_none(),
            ),
            j::MethodInvocationFormSyntax::Bogus(_) => return Ok(CallResult::Unknown),
        };
        let name = self.class.unit.text(name.first_token().at(at)?);
        if matches!(owner, Ty::Array(_)) {
            return Ok(if name == "clone" {
                CallResult::Known(owner)
            } else {
                CallResult::Unknown
            });
        }
        let arity = args
            .and_then(j::ArgumentList::arguments)
            .map_or(0, |a| a.elements().filter_map(item).count());
        let lookup = MethodLookup::Type(owner.class_name().at(at)?);
        let mut result = None;
        let mut conflict = false;
        let candidates = self.symbols.candidates(lookup, name, at)?;
        let unique = candidates.len() == 1;
        for method in candidates {
            let (params, ret) = Ty::method(&method.member.descriptor, at)?;
            if params.len() != arity
                && !(method.member.access & access::VARARGS != 0 && arity + 1 >= params.len())
            {
                continue;
            }
            if ret.kind() == Kind::Ref
                && let Some(sig) = method.member.signature.as_deref()
            {
                let declaration = self.symbols.method_type(sig, at)?;
                let output = &declaration.result;
                // A supplier chain must have the same lexical bindings at
                // its leaf as at the call. Leave other lambda inputs open.
                if bindings.is_empty()
                    && matches!(output, Ty::Variable(..))
                    && matches!(mode, CallMode::LambdaResult)
                {
                    return Ok(self.supplier_result(m)?.into());
                }
                if unique
                    && matches!(output, Ty::Variable(..))
                    && matches!(mode, CallMode::Argument(_))
                    && inferred
                    && let Some(upper) = self.open_result_bounds(&declaration, args)?
                {
                    return Ok(CallResult::Deferred(upper));
                }
                if !(matches!(mode, CallMode::Argument(_))
                    && matches!(output, Ty::Class(_) | Ty::Applied(..) | Ty::Inner(..)))
                    && output != &ret
                {
                    return Ok(CallResult::Unknown);
                }
            }
            conflict |= result.as_ref().is_some_and(|t| *t != ret);
            result = Some(ret);
        }
        if !conflict {
            return Ok(result.into());
        }
        if !matches!(mode, CallMode::LambdaResult) {
            return Ok(CallResult::Unknown);
        }
        Ok(self
            .overloaded_result(&owner, name, args, bindings, at)?
            .into())
    }

    fn overloaded_result(
        &mut self,
        owner: &Ty,
        name: &str,
        args: Option<j::ArgumentList<'s>>,
        bindings: &[(&'s str, Option<Ty>)],
        at: Node<'s>,
    ) -> Result<Option<Ty>> {
        let lookup = MethodLookup::Type(owner.class_name().at(at)?);
        let expressions: Vec<_> = args
            .and_then(j::ArgumentList::arguments)
            .into_iter()
            .flat_map(j::ExpressionList::elements)
            .filter_map(item)
            .collect();
        let Some(first) = expressions.iter().find(|e| functional_operand(**e)) else {
            return Ok(None);
        };
        // Only a closed result can be selected without an outer target.
        // Resolve the inner invocation once and feed its type upwards.
        let site = Inference {
            receiver: owner.arguments(),
            enclosing: owner.enclosing_type(),
            functional: FunctionalOperand::Lambda,
            ..Inference::default()
        };
        let search = self.symbols.search(lookup, name, at)?;
        let choices =
            self.symbols
                .potential_targets(&self.class.name, &search, &expressions, site, at)?;
        if choices
            .potential
            .iter()
            .any(|c| c.generic.is_some() || c.spread)
        {
            return Ok(None);
        }
        self.nested_expression(at, |body| {
            let shapes = expressions
                .iter()
                .map(|&e| body.argument_shape(e, bindings))
                .collect::<Result<Vec<_>>>()?;
            Ok(Some(
                body.symbols
                    .select_functional(name, choices, &shapes, first.syntax(), None, at)?
                    .result,
            ))
        })
    }
}

impl Symbols<'_> {
    fn has_wildcard_target(&self, target: &Ty) -> bool {
        self.intersection_bounds(target).is_some()
            || target
                .arguments()
                .iter()
                .any(|t| matches!(t, Ty::Wildcard | Ty::Super(_) | Ty::Extends(_)))
    }

    pub(super) fn explicit_target(
        &mut self,
        target: &Ty,
        params: &[Option<Ty>],
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let intersection = self.intersection_bounds(target);
        let components = intersection
            .as_deref()
            .unwrap_or(std::slice::from_ref(target));
        let mut changes = None;
        for (i, ty) in components.iter().enumerate() {
            let Ty::Applied(name, args) = ty else {
                continue;
            };
            if !args
                .iter()
                .any(|t| matches!(t, Ty::Wildcard | Ty::Super(_) | Ty::Extends(_)))
            {
                continue;
            }
            // A marker component has no descriptor to constrain.
            if intersection.is_some()
                && !self.hierarchy(name, at, |c| {
                    c.methods.iter().any(|m| m.access & access::ABSTRACT != 0)
                })?
            {
                continue;
            }
            let scope = self.fresh_scope();
            let mut open = args.clone();
            for (slot, arg) in open.iter_mut().enumerate() {
                if matches!(arg, Ty::Wildcard | Ty::Super(_) | Ty::Extends(_)) {
                    *arg = Ty::Variable(
                        TypeVar::Inference(InferenceVar { scope, slot }),
                        "java/lang/Object".into(),
                    );
                }
            }
            let probe = Ty::Applied(name.clone(), open.clone());
            let sam = self.functional(&probe, at)?;
            let mut bindings = std::collections::HashMap::new();
            for (formal, actual) in sam.parameters.iter().zip(params) {
                if let Some(actual) = actual {
                    constrain_result(formal, actual, &mut bindings);
                }
            }
            let mut grounded = args.clone();
            for (slot, arg) in grounded.iter_mut().zip(&open) {
                if let Ty::Variable(TypeVar::Inference(var), _) = arg
                    && var.scope == scope
                    && let Some(input) = bindings.get(var)
                {
                    slot.clone_from(input);
                }
            }
            if *args == grounded {
                continue;
            }
            let candidate = Ty::Applied(name.clone(), grounded);
            if !self.assignable(&candidate, ty, at)? {
                return Err(error(at, "lambda parameter incompatible with target bound"));
            }
            self.validate_arguments(&candidate, at)?;
            changes.get_or_insert_with(|| components.to_vec())[i] = candidate;
        }
        Ok(changes.map(|types| self.intersection(types)))
    }
}

/// Nested invariant slots and array components in a standalone result
/// constrain an invocation's open variables (JLS §18.2.1).
pub(super) fn constrain_result(
    formal: &Ty,
    actual: &Ty,
    bindings: &mut std::collections::HashMap<InferenceVar, Ty>,
) {
    match (formal, actual) {
        (Ty::Variable(TypeVar::Inference(name), _), ty)
            if ty.kind() == Kind::Ref
                && !matches!(ty, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)) =>
        {
            bindings.entry(*name).or_insert_with(|| ty.clone());
        }
        (Ty::Array(t), Ty::Array(u))
        | (Ty::Extends(t), Ty::Extends(u))
        | (Ty::Super(t), Ty::Super(u)) => constrain_result(t, u, bindings),
        (Ty::Applied(n, formals), Ty::Applied(m, args)) if n == m => {
            for (f, a) in formals.iter().zip(args) {
                constrain_result(f, a, bindings);
            }
        }
        _ => (),
    }
}
