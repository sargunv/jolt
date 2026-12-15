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
// Modified for Jolt on 2026-12-13. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Potential compatibility and functional specificity (JLS §§15.12.2.1–5).
//! Resolve all functional operands together, without speculative lowering.
//! In particular a probe must never capture a variable, emit an anonymous
//! class, or evaluate a receiver a second time.
mod lower;
mod shape;
mod specificity;

use super::Functional;
use crate::types::{InferenceVar, TypeVar};
use crate::{
    Node, Required, Result,
    body::Body,
    error,
    expression::functional_operand,
    generics::{ArgumentPlan, FunctionalOperand, FunctionalTargets, Inference, OpenMethod},
    symbols::{MethodSearch, Phase, Resolved, Selection, Symbols, most_specific, resolution_order},
    types::Ty,
    unsupported,
};
use jolt_classfile::{Kind, access};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::HashMap;

use shape::Shape;

// Keep the declarations separate from their instantiated targets. A
// diagnostic names the original signatures, even after varargs expansion.
struct Choices<'a> {
    methods: &'a [Resolved],
    potential: Vec<Choice>,
    wrong_arity: Vec<usize>,
}

/// Result of overload resolution before lambda bodies are attributed.
pub(crate) struct FunctionalSelection {
    pub method: usize,
    pub wrong_arity: Vec<usize>,
    pub recovered: bool,
    pub inferred_inputs: bool,
    pub targets: FunctionalTargets,
}

struct Choice {
    method: usize,
    recovered: bool,
    arity: usize,
    params: Vec<Ty>,
    results: Vec<Option<usize>>,
    result: Ty,
    spread: bool,
    can_spread: bool,
    generic: Option<OpenMethod>,
    inputs: HashMap<InferenceVar, Ty>,
}

impl Choice {
    /// Exact inputs constrain every occurrence of a method variable, including
    /// a supplier or implicitly typed lambda elsewhere in the same invocation.
    fn select(mut self) -> FunctionalSelection {
        self.params.truncate(self.arity);
        if let Some(sig) = self.generic.as_ref().filter(|_| !self.inputs.is_empty()) {
            for (i, param) in self.params.iter_mut().enumerate() {
                if let Some(formal) = sig.params.get(i) {
                    param.substitute_functional(formal, Some(&self.inputs));
                }
            }
        }
        FunctionalSelection {
            method: self.method,
            wrong_arity: Vec::new(),
            recovered: self.recovered,
            inferred_inputs: !self.inputs.is_empty(),
            targets: FunctionalTargets::new(self.params, self.generic, self.results),
        }
    }
}

struct FunctionTypes {
    ground: Functional,
    declared: Option<Functional>,
}

struct Applicable {
    choice: Choice,
    sams: Vec<Option<FunctionTypes>>,
    phase: Phase,
}

struct Recovery<'a> {
    source: &'a crate::Source,
    owner: &'a str,
    site: Inference<'a>,
}

impl Symbols<'_> {
    fn potential_targets<'a>(
        &mut self,
        caller: &str,
        search: &'a MethodSearch<'_>,
        expressions: &[j::Expression<'_>],
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Choices<'a>> {
        let lookup = search.lookup;
        let name = search.name;
        let owner = lookup.owner(at)?;
        let arity = expressions.len();
        let mut potential = vec![];
        let mut wrong_arity = vec![];
        let methods = &search.methods;
        for (index, method) in methods.iter().enumerate() {
            if !self.accessible(lookup.caller(caller), method, at)? {
                continue;
            }
            let (mut params, result) =
                self.source_parameters(&method.owner, name, &method.member.descriptor, at)?;
            if !site.explicit.is_empty()
                && self
                    .explicit_parameters(owner, site, method, &mut params, at)?
                    .is_some()
            {
                continue;
            }
            let varargs = method.member.access & access::VARARGS != 0;
            // A lambda cannot itself be the array argument of a fixed
            // arity call. Each trailing operand targets the component.
            let spread = varargs
                && (params.len() != arity
                    || expressions.last().is_some_and(|&e| functional_operand(e)));
            let matches_arity = if spread {
                params.len() <= arity + 1
            } else {
                params.len() == arity
            };
            if !matches_arity {
                wrong_arity.push(index);
                continue;
            }
            let count = params.len();
            let slots = (0..count).filter_map(|i| {
                let expr = expressions.get(i).copied();
                if matches!(expr, Some(j::Expression::MethodReferenceExpression(_))) {
                    Some(FunctionalOperand::Reference)
                } else if expr.is_some_and(|e| {
                    functional_operand(e) || matches!(e, j::Expression::ClassLiteralExpression(_))
                }) || spread && i + 1 == count
                {
                    Some(FunctionalOperand::Lambda)
                } else {
                    None
                }
                .map(|kind| (i, kind))
            });
            // An already evaluated class literal supplies Class<E> by
            // equality. A spread operand targets the component, so only
            // fixed parameters contribute to this provisional prefix.
            let mut provisional = Inference {
                deferred_scope: Some(search.scope(index)),
                ..site
            };
            if spread {
                provisional.prior = &site.prior[..site.prior.len().min(count.saturating_sub(1))];
            }
            let results =
                self.contextual_parameters(owner, method, &mut params, slots, provisional, at)?;
            if spread {
                let Some(Ty::Array(element)) = params.pop() else {
                    return Err(unsupported(at, "functional varargs signature"));
                };
                // Resolve.adjustArgs retains an empty vararg's component
                // for the specificity comparison (§15.12.2.5).
                params.resize(arity.max(params.len() + 1), *element);
            }
            if expressions
                .iter()
                .zip(&params)
                .any(|(&e, t)| functional_operand(e) && t.kind() != Kind::Ref)
            {
                continue;
            }
            let signature = method.member.signature.as_deref();
            potential.push(Choice {
                method: index,
                recovered: false,
                arity,
                params,
                results,
                result,
                spread,
                can_spread: varargs && !spread,
                inputs: HashMap::new(),
                generic: self.open_method(owner, signature, provisional, at)?,
            });
        }
        Ok(Choices {
            methods,
            potential,
            wrong_arity,
        })
    }
}

impl<'s> Body<'s, '_, '_> {
    // A unique target needs no overload probes. Infer its inputs before
    // lowering the first functional expression, regardless of source order.
    fn unique_target(
        &mut self,
        mut choice: Choice,
        expressions: &[j::Expression<'s>],
        first: usize,
        plan: Option<&ArgumentPlan>,
        at: Node<'_>,
    ) -> Result<Choice> {
        if let Some(sig) = &choice.generic {
            let mut lower = plan.map(ArgumentPlan::inputs).unwrap_or_default();
            let mut upper = Vec::new();
            for (i, (ty, &expr)) in choice.params.iter_mut().zip(expressions).enumerate() {
                let formal = if first > 0
                    && matches!(expr, j::Expression::MethodReferenceExpression(_))
                    && ty.arguments().iter().any(|arg| arg.primitive().is_some())
                {
                    sig.params
                        .get(i)
                        .cloned()
                        .filter(|p| p.class_name() == ty.class_name())
                } else {
                    sig.parameter(i, ty)
                };
                let Some(open) = formal else {
                    continue;
                };
                // Class<T> pins T by equality even if its class literal
                // follows a lambda whose return type depends on T.
                if let j::Expression::ClassLiteralExpression(literal) = expr
                    && open.class_name() == Some("java/lang/Class")
                    && let [Ty::Variable(TypeVar::Inference(name), _)] = open.arguments()
                {
                    let actual = self
                        .symbols
                        .class_literal(self.class.unit, literal)?
                        .class_literal_argument();
                    choice.inputs.insert(*name, actual);
                } else if let Ty::Variable(TypeVar::Inference(name), _) = open {
                    // g(Consumer<T>, T) may need the later T before an
                    // inexact reference in the first argument can resolve.
                    if i > first
                        && plan.is_none()
                        && let Some(actual) = self.ordinary_bound(expr)?
                    {
                        let bound = match lower.get(&name) {
                            Some(prev) => self.symbols.join_reference(prev, &actual, at)?,
                            None => actual,
                        };
                        lower.insert(name, bound);
                    }
                } else if functional_operand(expr)
                    && let Some(inputs) = self.exact_inputs(expr, &open, &mut choice.inputs)?
                {
                    // Infer.InferenceStep resolves equalities and lower
                    // bounds before upper bounds. A reference parameter
                    // gives an upper bound, while a typed lambda parameter
                    // or an unboxed primitive gives an equality (§18.2.2).
                    if i + 1 < expressions.len()
                        && matches!(expr, j::Expression::MethodReferenceExpression(_))
                        && inputs.iter().all(|ty| ty.wrapper().is_none())
                    {
                        upper.push((i, open, inputs));
                    } else {
                        self.bind_inputs(sig, inputs, &open, ty, &mut choice.inputs, at)?;
                    }
                }
            }
            if !lower.is_empty() {
                self.later_inputs(&mut choice, expressions, lower, at)?;
            }
            for (i, open, inputs) in upper {
                self.bind_inputs(
                    choice.generic.as_ref().at(at)?,
                    inputs,
                    &open,
                    &mut choice.params[i],
                    &mut choice.inputs,
                    at,
                )?;
            }
        }
        Ok(choice)
    }

    fn bind_inputs(
        &mut self,
        sig: &OpenMethod,
        inputs: Vec<Ty>,
        open: &Ty,
        ty: &mut Ty,
        bindings: &mut HashMap<InferenceVar, Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let inferred = self.symbols.infer_inputs(inputs, open, ty, bindings, at)?;
        if let Some(sam) = inferred
            && self
                .symbols
                .unchecked_input_bounds(sig, &sam.parameters, bindings, at)?
        {
            crate::diagnostic::lint::unchecked(self.class, self.symbols, at, &self.locals);
        }
        Ok(())
    }

    /// Resolve input variables in source order (§18.5.2.2). A variable
    /// first encountered as an output can still widen when that lambda
    /// is checked, e.g. R in (Function<T,R>, Function<R,T>, R).
    fn later_inputs(
        &mut self,
        choice: &mut Choice,
        expressions: &[j::Expression<'s>],
        mut lower: HashMap<InferenceVar, Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let sig = choice.generic.as_ref().at(at)?;
        for (i, (ty, &expr)) in choice.params.iter().zip(expressions).enumerate() {
            if !functional_operand(expr) || !matches!(ty, Ty::Applied(..)) {
                continue;
            }
            let Some(formal) = sig
                .params
                .get(i)
                .cloned()
                .filter(|p| p.class_name() == ty.class_name())
            else {
                continue;
            };
            let sam = self.symbols.functional(&formal, at)?;
            // A method reference can itself contribute a lower bound
            // to its input, e.g. BiFunction<U,T,T>. Let shared_results
            // join both producers before fixing the descriptor.
            if matches!(expr, j::Expression::MethodReferenceExpression(_))
                && let Ty::Variable(TypeVar::Inference(name), _) = &sam.result
            {
                lower.remove(name);
            }
            for input in sam.parameters {
                if let Ty::Variable(TypeVar::Inference(name), _) = input
                    && let Some(actual) = lower.remove(&name)
                {
                    choice.inputs.entry(name).or_insert(actual);
                }
            }
            if let Ty::Variable(TypeVar::Inference(name), _) = sam.result {
                lower.remove(&name);
            }
            if lower.is_empty() {
                break;
            }
        }
        Ok(())
    }

    pub(crate) fn functional_targets(
        &mut self,
        search: &MethodSearch<'_>,
        expressions: &[j::Expression<'s>],
        prior: &[Ty],
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<FunctionalSelection> {
        let mut choices = self.symbols.potential_targets(
            &self.class.name,
            search,
            expressions,
            Inference {
                prior,
                plan: None,
                ..site
            },
            at,
        )?;
        if choices.potential.len() == 1 {
            let mut choice = self.unique_target(
                choices.potential.pop().at(at)?,
                expressions,
                prior.len(),
                site.plan,
                at,
            )?;
            self.shared_results(&mut choice, expressions, prior, &[], site.target, at)?;
            let mut selected = choice.select();
            selected.wrong_arity = choices.wrong_arity;
            return Ok(selected);
        }
        let mut shapes = vec![];
        for (i, &expr) in expressions.iter().enumerate() {
            shapes.push(if let Some(ty) = prior.get(i) {
                Shape::Argument(Some(ty.clone()))
            } else {
                self.argument_shape(expr, &[])?
            });
        }
        let mut choice = self.symbols.select_functional(
            search.name,
            choices,
            &shapes,
            expressions[prior.len()].syntax(),
            Some(Recovery {
                source: self.class.unit.source,
                owner: search.lookup.owner(at)?,
                site: Inference { prior, ..site },
            }),
            at,
        )?;
        self.shared_results(&mut choice, expressions, prior, &shapes, site.target, at)?;
        Ok(choice.select())
    }
}

impl Symbols<'_> {
    fn select_functional(
        &mut self,
        name: &str,
        Choices {
            methods, potential, ..
        }: Choices<'_>,
        shapes: &[Shape],
        operand: Node<'_>,
        recovery: Option<Recovery<'_>>,
        at: Node<'_>,
    ) -> Result<Choice> {
        let mut applicable = vec![];
        for choice in potential {
            if let Some(candidate) = self.compatible(choice, shapes, at)? {
                applicable.push(candidate);
            }
        }
        let phase = applicable.iter().map(|c| c.phase).min().ok_or_else(|| {
            error(
                operand,
                format!("no applicable method {name} for functional argument"),
            )
        })?;
        applicable.retain(|c| c.phase == phase);
        if applicable.len() == 1 {
            return Ok(applicable.swap_remove(0).choice);
        }
        // An unknown later argument may still eliminate an overload. Do
        // not commit to a target using only the earlier arguments.
        for (i, shape) in shapes.iter().enumerate() {
            if matches!(shape, Shape::Argument(None))
                && applicable
                    .iter()
                    .any(|c| c.choice.params[i] != applicable[0].choice.params[i])
            {
                return Err(unsupported(
                    at,
                    "overload depends on a later poly expression",
                ));
            }
        }
        let method = |i: usize| &methods[applicable[i].choice.method];
        let mut indices: Vec<_> = (0..applicable.len()).collect();
        resolution_order(&mut indices, method);
        match most_specific(&indices, at, |a, b| {
            // The same target can appear through multiple supertypes.
            // Leave override selection to the ordinary invocation lookup.
            if applicable[a].choice.params == applicable[b].choice.params
                && crate::validate::key(&method(a).member)
                    == crate::validate::key(&method(b).member)
            {
                return Ok(b.cmp(&a));
            }
            let left = self.prefers(&applicable[a], &applicable[b], shapes, at)?;
            let right = self.prefers(&applicable[b], &applicable[a], shapes, at)?;
            Ok(left.cmp(&right))
        })? {
            Selection::Unique(best) => Ok(applicable.swap_remove(best).choice),
            Selection::Ambiguous(..) if shapes.iter().any(Shape::unresolved) => Err(unsupported(
                at,
                "functional overload needs additional type constraints",
            )),
            Selection::Ambiguous(a, b) => {
                let error = crate::diagnostic::ambiguous_method(at, method(a), method(b), self);
                // Resolve.AmbiguityError.access attributes arguments with
                // the first reported method. A speculative result probe
                // must propagate the failure without publishing it.
                let Some(recovery) = recovery else {
                    return Err(error);
                };
                self.log.at(recovery.source, error);
                let mut chosen = applicable.swap_remove(a).choice;
                chosen.recovered = true;
                self.recover_inputs(&methods[chosen.method], &mut chosen, shapes, recovery, at)?;
                Ok(chosen)
            }
        }
    }

    /// Implicit lambdas were not pertinent to applicability. Attribute
    /// them with the recovered method's type arguments, including bounds
    /// contributed by ordinary operands after the lambda (§18.5.2).
    fn recover_inputs(
        &mut self,
        method: &Resolved,
        choice: &mut Choice,
        shapes: &[Shape],
        Recovery { owner, site, .. }: Recovery<'_>,
        at: Node<'_>,
    ) -> Result<()> {
        if choice.generic.is_none() || choice.spread || site.prior.len() + 1 >= shapes.len() {
            return Ok(());
        }
        let hints: Vec<_> = shapes
            .iter()
            .map(|shape| match shape {
                Shape::Argument(Some(ty)) => ty.clone(),
                _ => Ty::Null,
            })
            .collect();
        let slots = shapes.iter().enumerate().filter_map(|(i, shape)| {
            (!matches!(shape, Shape::Argument(_)) && !shape.exact()).then_some((i, site.functional))
        });
        let results = self.contextual_parameters(
            owner,
            method,
            &mut choice.params,
            slots.clone(),
            Inference {
                prior: &hints,
                plan: None,
                deferred_scope: choice.generic.as_ref().map(|method| method.scope),
                ..site
            },
            at,
        )?;
        for (i, _) in slots {
            if let Some(slot) = choice.results.get_mut(i) {
                *slot = results.get(i).copied().flatten();
            }
        }
        Ok(())
    }

    /// Direct equality constraints only. The invocation's ordinary
    /// specialization validates all uses of the variable and its bounds.
    fn infer_inputs(
        &mut self,
        inputs: Vec<Ty>,
        open: &Ty,
        target: &mut Ty,
        bindings: &mut HashMap<InferenceVar, Ty>,
        at: Node<'_>,
    ) -> Result<Option<Functional>> {
        let Ty::Applied(_, args) = target else {
            return Ok(None);
        };
        let sam = self.functional(open, at)?;
        if sam.parameters.len() != inputs.len() {
            return Ok(None);
        }
        let mut inferred = false;
        for (formal, actual) in sam.parameters.iter().zip(inputs) {
            let Ty::Variable(TypeVar::Inference(name), bound) = formal else {
                continue;
            };
            // For an inference variable, compatibility with a primitive
            // input is reduced to its wrapper (§18.2.2). Widening after
            // unboxing is available only once the target is fixed.
            let primitive = actual.wrapper();
            let actual = primitive.map_or(actual, |w| Ty::Class(w.into()));
            for (arg, source) in args.iter_mut().zip(open.arguments()) {
                let (source, arg) = match (source, arg) {
                    (Ty::Super(s), Ty::Super(a)) => (&**s, &mut **a),
                    pair => pair,
                };
                // An exact reference may narrow the declared input bound.
                // A method accepting a wider receiver provides no new bound.
                if source == formal
                    && (primitive.is_some() || matches!(arg, Ty::Class(n) if n == bound))
                    && (bound == "java/lang/Object" || self.assignable(&actual, arg, at)?)
                {
                    // An invariant method reference result can fix a
                    // narrower input than the referenced parameter.
                    let resolved = bindings.entry(*name).or_insert_with(|| actual.clone());
                    arg.clone_from(resolved);
                    inferred = true;
                }
            }
        }
        Ok((inferred || !sam.bounds.is_empty()).then_some(sam))
    }

    fn compatible(
        &mut self,
        mut choice: Choice,
        shapes: &[Shape],
        at: Node<'_>,
    ) -> Result<Option<Applicable>> {
        // A final ordinary operand can supply one vararg even when the
        // argument and parameter counts match (§15.12.2.4). Prefer an
        // array argument whenever fixed-arity invocation applies.
        if choice.can_spread
            && let Some(Shape::Argument(Some(actual))) = shapes.last()
            && let Some(last) = choice.params.last_mut()
            && !self.convertible(actual, last, at)?
            && let Ty::Array(element) = last
        {
            *last = (**element).clone();
            choice.spread = true;
        }
        let mut phase = if choice.spread {
            Phase::Varargs
        } else {
            Phase::Strict
        };
        let mut sams = vec![];
        for (i, (shape, target)) in shapes.iter().zip(&mut choice.params).enumerate() {
            if let Shape::Argument(actual) = shape {
                if let Some(actual) = actual
                    && !self.assignable(actual, target, at)?
                {
                    if !self.convertible(actual, target, at)? {
                        return Ok(None);
                    }
                    if !choice.spread {
                        phase = Phase::Loose;
                    }
                }
                sams.push(None);
                continue;
            }
            let declared = if let Some(sig) = &choice.generic
                && let Some(inputs) = shape.inputs()
                && let Some(open) = sig.parameter(i, target)
            {
                match self.infer_inputs(inputs, &open, target, &mut choice.inputs, at) {
                    Ok(declared) => declared,
                    Err(e) if e.kind == crate::DiagnosticKind::Error => return Ok(None),
                    Err(e) => return Err(e),
                }
            } else {
                None
            };
            let sam = match self.functional(target, at) {
                Ok(sam) => sam,
                Err(e) if e.kind == crate::DiagnosticKind::Error => return Ok(None),
                Err(e) => return Err(e),
            };
            match shape.accepts(self, &sam, target, choice.generic.is_some(), at) {
                Ok(true) => (),
                Ok(false) => return Ok(None),
                Err(e) if e.kind == crate::DiagnosticKind::Error => return Ok(None),
                Err(e) => return Err(e),
            }
            sams.push(Some(FunctionTypes {
                ground: sam,
                declared,
            }));
        }
        Ok(Some(Applicable {
            choice,
            sams,
            phase,
        }))
    }

    fn prefers(
        &mut self,
        a: &Applicable,
        b: &Applicable,
        shapes: &[Shape],
        at: Node<'_>,
    ) -> Result<bool> {
        // With no actual expression in the last varargs slot there is no
        // lambda return type to break a tie. Compare the component types.
        if a.choice.params.len().max(b.choice.params.len()) > shapes.len()
            && !self.assignable(
                a.choice.params.last().at(at)?,
                b.choice.params.last().at(at)?,
                at,
            )?
        {
            return Ok(false);
        }
        let mut constraints = specificity::Constraints::default();
        for (i, shape) in shapes.iter().enumerate() {
            if self.assignable(&a.choice.params[i], &b.choice.params[i], at)? {
                continue;
            }
            let (Some(left), Some(right)) = (&a.sams[i], &b.sams[i]) else {
                return Ok(false);
            };
            // Compare the declaration on the left to the instantiation
            // inferred for the competing candidate (JLS §18.5.4).
            let left = left.declared.as_ref().unwrap_or(&left.ground);
            let right = if right.ground.bounds.is_empty() {
                &right.ground
            } else {
                right.declared.as_ref().unwrap_or(&right.ground)
            };
            if !self.prefers_function(
                shape,
                (&a.choice.params[i], left),
                (&b.choice.params[i], right),
                &mut constraints,
                at,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn prefers_function(
        &mut self,
        shape: &Shape,
        (source, left): (&Ty, &Functional),
        (target, right): (&Ty, &Functional),
        constraints: &mut specificity::Constraints,
        at: Node<'_>,
    ) -> Result<bool> {
        // JLS §15.12.2.5 compares the captured function type of the
        // proposed winner to the grounded rival. Grounding both would
        // equate distinct wildcard arguments with their upper bounds.
        let captured;
        let ground = left;
        let left = if source
            .arguments()
            .iter()
            .any(|t| matches!(t, Ty::Wildcard | Ty::Extends(_)))
        {
            let mut ty = source.clone();
            self.capture_arguments(std::slice::from_mut(&mut ty), at)?;
            captured = self.functional(&ty, at)?;
            &captured
        } else {
            left
        };
        if !shape.exact()
            || self.assignable(target, source, at)?
            || !constraints.inputs(self, left, ground, right, at)?
        {
            return Ok(false);
        }

        if right.result == Ty::Void {
            return Ok(true);
        }
        if left.result == Ty::Void {
            return Ok(false);
        }
        let left_ref = left.result.kind() == Kind::Ref;
        if left_ref != (right.result.kind() == Kind::Ref) {
            return Ok(shape.reference_result() == Some(left_ref));
        }
        if constraints.result(self, &left.result, &right.result, at)? {
            return Ok(true);
        }
        // When neither return type is a subtype, compare their function
        // descriptors against every nested result expression (§15.12.2.5).
        let Shape::Lambda { returns, .. } = shape else {
            return Ok(false);
        };
        if returns.is_empty() || !returns.iter().all(Shape::exact) {
            return Ok(false);
        }
        let l = self.functional(&left.result, at)?;
        let r = self.functional(&right.result, at)?;
        for result in returns {
            if !self.prefers_function(
                result,
                (&left.result, &l),
                (&right.result, &r),
                constraints,
                at,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
