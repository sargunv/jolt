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

//! Shared result variables (JLS §§18.2.1, 18.4, 18.5.2.2).
//! A lambda's returned expression supplies a lower bound on T even
//! with invariant `Supplier<T>`. A value of type `Supplier<String>`
//! supplied as an ordinary argument fixes T by equality instead.

use super::{
    Body, Choice, HashMap, Node, Required, Result, Shape, Symbols, Ty, functional_operand,
};
use crate::types::{InferenceVar, TypeVar};
use jolt_java_syntax::Expression as E;
use std::collections::HashSet;

#[derive(Clone, Copy)]
struct Producer {
    index: usize,
    slot: usize,
    arity: usize,
}

struct Constraints {
    fixed: Option<Ty>,
    lower: Vec<Ty>,
    upper: Option<Ty>,
}

#[derive(Default)]
struct Bounds {
    ordinary: Vec<usize>,
    projected: Vec<(usize, usize)>,
    producers: Vec<Producer>,
    thrown: Vec<(usize, usize)>,
    inputs: Vec<(usize, usize)>,
    dependent: bool,
    dependencies: Vec<InferenceVar>,
}

impl Bounds {
    /// A deferred producer cannot constrain an input whose resolution it
    /// needs itself. Follow edges from outputs to inputs, once per vertex.
    fn cyclic(&self, name: &InferenceVar, groups: &HashMap<InferenceVar, Self>) -> bool {
        let mut pending: Vec<_> = self.dependencies.iter().collect();
        let mut seen = HashSet::new();
        while let Some(input) = pending.pop() {
            if input == name {
                return true;
            }
            if seen.insert(input)
                && let Some(group) = groups.get(input)
            {
                pending.extend(&group.dependencies);
            }
        }
        false
    }
}

impl Choice {
    fn bind_producers(
        &mut self,
        producers: &[Producer],
        name: InferenceVar,
        ty: Ty,
        at: Node<'_>,
    ) -> Result<()> {
        let formals = &self.generic.as_ref().at(at)?.params;
        for &Producer { index, slot, .. } in producers {
            if let Ty::Applied(_, args) = &mut self.params[index] {
                for (i, (arg, formal)) in
                    args.iter_mut().zip(formals[index].arguments()).enumerate()
                {
                    if i == slot
                        || matches!(formal, Ty::Variable(TypeVar::Inference(var), _) if var == &name)
                    {
                        arg.clone_from(&ty);
                    }
                }
            }
            if let Some(result) = self.results.get_mut(index) {
                *result = None;
            }
        }
        self.inputs.insert(name, ty);
        Ok(())
    }
}

impl<'s> Body<'s, '_, '_> {
    /// Resolve shared output variables before emitting invokedynamic.
    /// Implicitly typed SAM inputs stay with the ordered solver.
    pub(super) fn shared_results(
        &mut self,
        choice: &mut Choice,
        expressions: &[E<'s>],
        prior: &[Ty],
        shapes: &[Shape],
        target: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let alternatives =
            |e: &E<'_>| matches!(e, E::ConditionalExpression(_) | E::SwitchExpression(_));
        let Some(sig) = choice.generic.as_ref().filter(|_| !choice.spread) else {
            return Ok(());
        };
        self.nested_results(
            sig,
            &mut choice.params,
            &mut choice.inputs,
            expressions,
            shapes,
        )?;
        if expressions.len() == 1 && !alternatives(&expressions[0]) {
            return Ok(());
        }
        let mut equalities = sig.equalities(target);
        let groups = self.symbols.result_groups(&sig.params, expressions, at);
        'group: for (name, group) in &groups {
            let count = group.ordinary.len() + group.producers.len() + group.projected.len();
            if count == 0 {
                if !equalities.contains_key(name) {
                    self.shared_throws(choice, name, group, expressions, shapes, at)?;
                }
                continue;
            }
            if group.dependent && group.cyclic(name, &groups)
                || !group.dependent
                    && (group.producers.is_empty()
                        || count < 2 && !alternatives(&expressions[group.producers[0].index]))
            {
                continue;
            }
            // Infer.InferenceStep.EQ. A written lambda parameter, an
            // invariant argument or an assignment to List<T> can fix T.
            // Leave dependent SAM inputs with the ordered solver.
            let mut fixed = equalities.remove(name);
            for &(i, slot) in &group.inputs {
                // A method reference's parameter supplies an upper bound,
                // not an equality. The same variable can also be its result.
                if matches!(expressions[i], E::MethodReferenceExpression(_))
                    && group.producers.iter().any(|p| p.index == i)
                    && choice.inputs.contains_key(name)
                {
                    continue;
                }
                if group.dependent && !group.producers.iter().any(|p| p.index == i) {
                    continue;
                }
                let E::LambdaExpression(lambda) = expressions[i] else {
                    continue 'group;
                };
                let params = self.lambda_bindings(lambda)?;
                let Some((_, Some(ty))) = params.get(slot) else {
                    continue 'group;
                };
                if fixed.as_ref().is_some_and(|t| t != ty) {
                    continue 'group;
                }
                fixed = Some(ty.clone());
            }
            let formals = &choice.generic.as_ref().at(at)?.params;
            let Some(lower) = self.lower_bounds(group, formals, expressions, prior, shapes) else {
                continue;
            };
            let mut constraints = Constraints {
                fixed,
                lower,
                upper: None,
            };
            if !self.projected_bounds(group, formals, expressions, prior, &mut constraints, at)? {
                continue;
            }
            let Constraints {
                fixed,
                lower,
                upper,
            } = constraints;
            // An unbound reference on a generic class can have a known
            // result erasure, while its type arguments depend on the SAM
            // input. Let attribution substitute those arguments once.
            if fixed.is_none()
                && let Some(Ty::Class(owner)) = lower.first()
                && lower.iter().all(|ty| ty == &lower[0])
                && self.symbols.raw_receiver(owner, &[], at)?
            {
                for &Producer { index, slot, .. } in &group.producers {
                    if choice.results.len() <= index {
                        choice.results.resize(index + 1, None);
                    }
                    choice.results[index] = Some(slot);
                }
                continue;
            }
            let Some(ty) = self.solve_lower(lower, fixed, upper, at)? else {
                continue;
            };
            if !group.inputs.is_empty()
                && let Some(upper) = choice.inputs.get(name)
                && !self.symbols.assignable(&ty, upper, at)?
            {
                continue;
            }
            choice.bind_producers(&group.producers, *name, ty, at)?;
        }
        Ok(())
    }

    /// Attr.checkExConstraints contributes checked exceptions as lower
    /// bounds before Infer.InferenceStep.THROWS defaults a free variable.
    fn shared_throws(
        &mut self,
        choice: &mut Choice,
        name: &InferenceVar,
        group: &Bounds,
        expressions: &[E<'s>],
        shapes: &[Shape],
        at: Node<'_>,
    ) -> Result<()> {
        let &[(index, slot)] = group.thrown.as_slice() else {
            return Ok(());
        };
        if group.inputs.is_empty() || group.inputs.iter().any(|&(i, _)| i == index) {
            return Ok(());
        }
        let Some(upper @ Ty::Class(_)) = choice.params[index].arguments().get(slot) else {
            return Ok(());
        };
        if !upper.exception_bound() {
            return Ok(());
        }
        // A reference contributes an upper bound, while an explicitly
        // typed lambda parameter fixes the variable by equality.
        if let Some(binding) = choice.inputs.get(name)
            && (binding != upper
                || group
                    .inputs
                    .iter()
                    .any(|&(i, _)| !matches!(expressions[i], E::MethodReferenceExpression(_))))
        {
            return Ok(());
        }
        let provisional = Ty::Extends(Box::new(upper.clone()));
        if group.inputs.iter().all(|&(i, _)| i > index) {
            // The ordered solver can attribute the producer first.
            choice.inputs.remove(name);
            if let Ty::Applied(_, args) = &mut choice.params[index] {
                args[slot] = provisional;
            }
        } else if let E::MethodReferenceExpression(_) = expressions[index] {
            // An earlier input is stuck. Reduce an exact reference's
            // throws constraint without evaluating its receiver.
            let probed;
            let shape = if let Some(shape) = shapes.get(index) {
                shape
            } else {
                probed = self.argument_shape(expressions[index], &[])?;
                &probed
            };
            let mut target = choice.params[index].clone();
            if let Some(thrown) = shape.reference_throws()
                && let Ty::Applied(_, args) = &mut target
            {
                args[slot] = provisional;
                let sam = self.symbols.functional(&target, at)?;
                let mut refined = None;
                if let Some((_, _, ty)) =
                    self.refine_throws(&target, &sam, &thrown, &mut refined, at)?
                    && self.symbols.assignable(ty, upper, at)?
                {
                    choice.inputs.insert(*name, ty.clone());
                }
            }
        }
        Ok(())
    }

    fn nested_results(
        &mut self,
        sig: &super::OpenMethod,
        params: &mut [Ty],
        inputs: &mut HashMap<InferenceVar, Ty>,
        expressions: &[E<'s>],
        shapes: &[Shape],
    ) -> Result<()> {
        // Generate equality constraints from proper lambda returns before
        // checking poly returns against the same descriptor (JLS §18.5.2.2).
        for (index, (param, &expr)) in params.iter_mut().zip(expressions).enumerate() {
            if let Ty::Applied(_, args) = param
                && let Some(slot) = args
                    .iter()
                    .position(|arg| matches!(arg, Ty::Extends(t) if t.has_open_argument()))
                && let Some(formal) = sig.params.get(index)
                && let Some(pattern @ Ty::Applied(..)) = formal.arguments().get(slot)
                && let E::LambdaExpression(lambda) = expr
            {
                let probed;
                let shape = if let Some(shape) = shapes.get(index) {
                    shape
                } else {
                    probed = self.argument_shape(E::LambdaExpression(lambda), &[])?;
                    &probed
                };
                if let Shape::Lambda { returns, .. } = shape {
                    for result in returns {
                        if let Shape::Argument(Some(ty)) = result {
                            super::shape::constrain_result(pattern, ty, inputs);
                        }
                    }
                }
                let mut bound = args[slot].clone().read_type();
                bound.substitute_functional(pattern, Some(inputs));
                if !bound.has_open_argument() {
                    args[slot] = bound;
                }
            }
        }
        Ok(())
    }

    fn projected_bounds(
        &mut self,
        group: &Bounds,
        formals: &[Ty],
        expressions: &[E<'s>],
        prior: &[Ty],
        constraints: &mut Constraints,
        at: Node<'_>,
    ) -> Result<bool> {
        let Constraints {
            fixed,
            lower,
            upper,
        } = constraints;
        for &(i, slot) in &group.projected {
            let Some(owner) = formals[i].class_name() else {
                return Ok(false);
            };
            let Some(ty) = self.projected_bound(expressions[i], prior.get(i), owner, slot, at)?
            else {
                return Ok(false);
            };
            if matches!(formals[i].arguments()[slot], Ty::Extends(_)) {
                lower.push(ty.read_type());
            } else if matches!(formals[i].arguments()[slot], Ty::Super(_)) {
                if let Some(previous) = upper {
                    if self.symbols.assignable(previous, &ty, at)? {
                        continue;
                    }
                    if !self.symbols.assignable(&ty, previous, at)? {
                        return Ok(false);
                    }
                }
                *upper = Some(ty);
            } else if fixed.as_ref().is_some_and(|t| *t != ty)
                || matches!(ty, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_))
            {
                return Ok(false);
            } else {
                *fixed = Some(ty);
            }
        }
        Ok(true)
    }

    fn projected_bound(
        &mut self,
        expression: E<'s>,
        prior: Option<&Ty>,
        owner: &str,
        slot: usize,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let actual;
        let value = if let Some(value) = prior {
            value
        } else if let E::ClassLiteralExpression(literal) = expression {
            return Ok(Some(
                self.symbols
                    .class_literal(self.class.unit, literal)?
                    .class_literal_argument(),
            ));
        } else if let Ok(Some(value)) = self.ordinary_bound(expression) {
            actual = value;
            &actual
        } else {
            return Ok(None);
        };
        let projected = self.symbols.supertype_arguments(value, owner, at)?;
        Ok(projected.get(slot).cloned())
    }

    fn lower_bounds(
        &mut self,
        group: &Bounds,
        formals: &[Ty],
        expressions: &[E<'s>],
        prior: &[Ty],
        shapes: &[Shape],
    ) -> Option<Vec<Ty>> {
        let mut lower = Vec::with_capacity(group.ordinary.len() + group.producers.len());
        for &i in &group.ordinary {
            let value = if let Some(value) = prior.get(i) {
                value.clone()
            } else if let E::MethodInvocationExpression(call) = expressions[i] {
                self.argument_result(call, None).ok()?.known()?
            } else if let Shape::Argument(value) = self.argument_shape(expressions[i], &[]).ok()? {
                value?
            } else {
                return None;
            };
            lower.push(value);
        }
        for producer in &group.producers {
            let i = producer.index;
            if group.dependent
                && let E::LambdaExpression(lambda) = expressions[i]
                && let Some((id, value)) = self.lambda_result_bound(lambda, &formals[i]).ok()?
                && matches!(formals[i].arguments().get(producer.slot), Some(Ty::Variable(TypeVar::Inference(v),_)) if *v == id)
            {
                lower.push(value);
                continue;
            }
            let probed;
            let shape = if let Some(shape) = shapes.get(i) {
                shape
            } else {
                probed = self.argument_shape(expressions[i], &[]).ok()?;
                &probed
            };
            shape.result_bounds(producer.arity, &mut lower)?;
        }
        Some(lower)
    }

    /// Infer.InferenceStep.LOWER uses the least upper bound of proper
    /// lower bounds. Ignore null and box primitive expressions first.
    fn solve_lower(
        &mut self,
        lower: Vec<Ty>,
        fixed: Option<Ty>,
        upper: Option<Ty>,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let mut inferred = None;
        for ty in lower {
            if ty == Ty::Null {
                continue;
            }
            if ty == Ty::Void
                || matches!(&ty, Ty::Class(n) if self.symbols.raw_receiver(n, &[], at)?)
            {
                return Ok(None);
            }
            let ty = ty.wrapper().map_or(ty, |n| Ty::Class(n.into()));
            if let Some(exact) = &fixed {
                if !self.symbols.assignable(&ty, exact, at)? {
                    return Ok(None);
                }
            } else {
                inferred = Some(match inferred {
                    Some(prev) => self.symbols.join_reference(&prev, &ty, at)?,
                    None => ty,
                });
            }
        }
        Ok(fixed.or(inferred).or(upper))
    }
}

impl Symbols<'_> {
    fn result_groups(
        &mut self,
        formals: &[Ty],
        expressions: &[E<'_>],
        at: Node<'_>,
    ) -> HashMap<InferenceVar, Bounds> {
        let mut groups = HashMap::<InferenceVar, Bounds>::new();
        for (i, (formal, &expr)) in formals.iter().zip(expressions).enumerate() {
            if let Ty::Variable(TypeVar::Inference(name), _) = formal {
                groups.entry(*name).or_default().ordinary.push(i);
            } else if functional_operand(expr) {
                if !formal.arguments().iter().any(|arg| {
                    matches!(arg, Ty::Variable(TypeVar::Inference(_), _) | Ty::Extends(_))
                }) {
                    continue;
                }
                let Ok(sam) = self.functional(formal, at) else {
                    continue;
                };
                for thrown in &sam.throws {
                    if let Ty::Variable(TypeVar::Inference(name), _) = thrown
                        && thrown.exception_bound()
                        && let Some(slot) = formal.arguments().iter().position(|arg| arg == thrown)
                    {
                        groups.entry(*name).or_default().thrown.push((i, slot));
                    }
                }
                for (slot, input) in sam.parameters.iter().enumerate() {
                    if let Ty::Variable(TypeVar::Inference(name), _) = input {
                        let group = groups.entry(*name).or_default();
                        group.inputs.push((i, slot));
                        group.dependent |= matches!(sam.result, Ty::Applied(..))
                            && sam
                                .result
                                .any_variable(|n| matches!(n,TypeVar::Inference(id) if id == name));
                    }
                }
                if let Ty::Variable(TypeVar::Inference(name), _) = &sam.result
                    && let Some(slot) = formal.arguments().iter().position(|a| {
                        a == &sam.result || matches!(a, Ty::Extends(t) if t.as_ref() == &sam.result)
                    })
                {
                    let group = groups.entry(*name).or_default();
                    for param in &sam.parameters {
                        if let Ty::Variable(TypeVar::Inference(input), _) = param {
                            group.dependencies.push(*input);
                        }
                    }
                    group.producers.push(Producer {
                        index: i,
                        slot,
                        arity: sam.parameters.len(),
                    });
                }
            } else {
                for (slot, arg) in formal.arguments().iter().enumerate() {
                    let nested = match arg {
                        Ty::Extends(t) | Ty::Super(t) => t.as_ref(),
                        _ => arg,
                    };
                    if let Ty::Variable(TypeVar::Inference(name), _) = nested {
                        groups.entry(*name).or_default().projected.push((i, slot));
                    }
                }
            }
        }
        for group in groups.values_mut() {
            // An upper bound can resolve a stuck input. It cannot act
            // as a lower bound for an independent producer.
            if !group.dependent {
                group
                    .projected
                    .retain(|&(i, slot)| !matches!(formals[i].arguments()[slot], Ty::Super(_)));
            }
        }
        groups
    }
}
