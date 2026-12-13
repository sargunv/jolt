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

//! Collect and solve invocation constraints, then check the specialized signature.
use super::{Bounds, Inference, InferenceContext, Operands, ReadMode, Signature, Variables};
use crate::{Node, Required, Result, error, symbols::Symbols, types::Ty, unsupported};
use jolt_classpath::Member;
use std::collections::HashMap;

/// Retain the instantiated formals for `TransTypes.visitApply`. A caller
/// interested only in the result can supply an empty output slice.
pub(super) struct Parameters<'a> {
    pub types: &'a mut [Ty],
    pub spread: &'a mut Option<(usize, Ty)>,
}

fn charge_substitution(budget: &mut usize, value: &Ty, at: Node<'_>) -> Result<()> {
    *budget = budget
        .checked_sub(value.signature().len())
        .ok_or_else(|| unsupported(at, "generic bound substitution too large"))?;
    Ok(())
}

impl InferenceContext<'_> {
    /// Resolve the remaining diamond arguments after incorporating
    /// equalities from the full invocation, before checking the bounds.
    fn resolve_dependent_arguments(&mut self, at: Node<'_>) -> Result<()> {
        let mut budget = 4096_usize;
        let mut resolved = Vec::new();
        for (name, ty) in &self.bindings {
            for (i, arg) in ty.arguments().iter().enumerate() {
                if let Ty::Variable(key, _) = arg
                    && let Some(key) = key.strip_prefix("#inv:")
                    && let Some(value) = self.bindings.get(key)
                {
                    charge_substitution(&mut budget, value, at)?;
                    resolved.push((name.clone(), i, value.clone()));
                }
            }
        }
        for (name, i, value) in resolved {
            if let Some(Ty::Applied(_, args)) = self.bindings.get_mut(&name) {
                args[i] = value;
            }
        }
        Ok(())
    }
}

impl Symbols<'_> {
    /// With no equality or lower bound, a throws variable defaults to
    /// `RuntimeException` if its proper upper bounds allow it (JLS §18.4).
    /// An argument of type `Class<? super E>` and a target for a result E
    /// both contribute upper bounds. An invariant `Class<E>` fixes E instead.
    pub(super) fn defaults_to_runtime(
        &mut self,
        sig: &str,
        name: &str,
        bounds: &[Ty],
        upper: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<bool> {
        if !sig.contains('^')
            || !bounds
                .iter()
                .all(|b| b.exception_bound() || b.class_name() == Some("java/lang/Object"))
            || !sig.contains(&format!("^T{name};"))
        {
            return Ok(false);
        }
        match upper {
            Some(upper) => {
                self.assignable(&Ty::Class("java/lang/RuntimeException".into()), upper, at)
            }
            None => Ok(true),
        }
    }

    /// Infer.InferenceStep gives equality priority over joined lower
    /// bounds. An upper bound supplies the solution only in their absence.
    pub(super) fn solve_bounds(
        &mut self,
        context: &mut InferenceContext<'_>,
        class_variables: Variables<'_>,
        Bounds {
            mut equal,
            lower,
            upper,
        }: Bounds,
        declarations: &Variables<'_>,
        nested: bool,
        at: Node<'_>,
    ) -> Result<()> {
        let mut variables = std::borrow::Cow::Borrowed(&context.variables);
        if !class_variables.is_empty() {
            variables.to_mut().extend(class_variables);
        }
        let variables = variables.as_ref();
        // A target such as Box<Object> can be a provisional erasure of
        // Box<T> in the enclosing call. A nested result T may instead
        // be fixed to Box<?> by an invariant argument or lower bound.
        // The enclosing invocation checks the resulting type.
        let lowers = lower.iter().map(|(n, t)| (n.as_str(), t));
        for (name, arg) in lowers
            .clone()
            .chain(equal.iter().map(|(n, t)| (n.as_str(), t)))
        {
            if let Some(target) = context.bindings.get(name)
                && (!target.arguments().is_empty() || matches!(target, Ty::Array(_)))
                && variables.iter().any(|(key, _)| *key == name)
                && !self.assignable(arg, target, at)?
            {
                context.bindings.remove(name);
            }
        }
        let mut inferred: HashMap<String, Ty> = HashMap::new();
        for (name, arg) in lowers {
            if equal.contains_key(name) {
                continue;
            }
            let ty = if let Some(previous) = inferred.remove(name) {
                self.join_reference(&previous, arg, at)?
            } else {
                arg.clone()
            };
            inferred.insert(name.to_owned(), ty);
        }
        self.incorporate(
            declarations,
            &context.bindings,
            &upper,
            &mut equal,
            &mut inferred,
            at,
        )?;
        // The same equality constraints apply to direct and propagated
        // lower bounds, including those introduced by S extends T.
        inferred
            .retain(|name, _| !equal.contains_key(name) && !context.bindings.contains_key(name));
        // Infer.instantiateMethod propagates the constructor's variables
        // into the outer context. Here ? super L carries L <: T through
        // projection onto the constructor, where L joins its other bounds.
        for (name, ty) in inferred {
            let ty = if nested { Ty::Super(Box::new(ty)) } else { ty };
            equal.insert(name, ty);
        }
        self.constrain_upper(context, variables, upper, &mut equal, at)?;
        for (name, _) in variables {
            if let Some(actual) = equal.remove(*name) {
                if let Some(target) = context.bindings.get(*name)
                    && !self.assignable(&actual, target, at)?
                {
                    continue;
                }
                context.bindings.insert((*name).into(), actual);
            }
        }
        Ok(())
    }

    /// Incorporation (§18.3.1). A change to either a lower bound or
    /// an equality can supply evidence for a dependent variable. Revisit
    /// that declaration even when its first set of bounds was empty.
    /// Bound both edge visits and the total size of new substitutions.
    fn incorporate(
        &mut self,
        declarations: &Variables<'_>,
        targets: &HashMap<String, Ty>,
        upper: &[(String, Ty)],
        equal: &mut HashMap<String, Ty>,
        lower: &mut HashMap<String, Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        if declarations.is_empty()
            || equal.is_empty() && lower.is_empty() && targets.is_empty() && upper.is_empty()
        {
            return Ok(());
        }
        let indices: HashMap<_, _> = declarations
            .iter()
            .enumerate()
            .map(|(i, (name, _))| (*name, i))
            .collect();
        let mut queued = vec![true; declarations.len()];
        let mut queue: std::collections::VecDeque<_> = (0..declarations.len()).collect();
        let mut budget = 4096;
        let mut visits = 0;
        while let Some(i) = queue.pop_front() {
            queued[i] = false;
            let (name, bounds) = &declarations[i];
            let mut enqueue = |next: usize| {
                if !std::mem::replace(&mut queued[next], true) {
                    queue.push_back(next);
                }
            };
            for bound in bounds {
                visits += 1;
                if visits > 65_536 {
                    return Err(unsupported(at, "generic bound incorporation too large"));
                }
                let witness = equal.get(*name).or_else(|| lower.get(*name));
                if let Ty::Variable(key, _) = bound {
                    // A <: S and S <: T imply A <: T. A target S <: B
                    // alone does not imply B <: T.
                    if let Some(&next) = indices.get(key.as_str())
                        && !equal.contains_key(key)
                        && let Some(ty) = witness
                    {
                        let value = match lower.get(key) {
                            Some(previous) if previous == ty => continue,
                            Some(previous) => self.join_reference(previous, ty, at)?,
                            None => ty.clone(),
                        };
                        if lower.get(key) != Some(&value) {
                            lower.insert(key.clone(), value);
                            enqueue(next);
                        }
                    }
                    continue;
                }
                // For T <: G<U> and T <: H, the matching supertype of H
                // can fix U by equality. The same reduction applies to
                // a proper subtype of T, including a recursive G<T>.
                if !bound.any_variable(|n| indices.contains_key(n) && !equal.contains_key(n)) {
                    continue;
                }
                let Some(ty) = witness
                    .or_else(|| targets.get(*name))
                    .or_else(|| upper.iter().find(|(n, _)| n == name).map(|(_, t)| t))
                else {
                    continue;
                };
                let Some(projected) = self.supertype(ty, bound.class_name().at(at)?, at)? else {
                    continue;
                };
                let mut implied = Bounds::default();
                implied.argument(bound, &projected);
                // Schedule simultaneous discoveries in declaration order,
                // independent of the hash table's iteration order.
                let mut discovered = Vec::new();
                for (key, value) in implied.equal {
                    if let Some(&next) = indices.get(key.as_str())
                        && !matches!(&value, Ty::Variable(name, _) if name.starts_with("#inv:"))
                        && !equal.contains_key(&key)
                    {
                        charge_substitution(&mut budget, &value, at)?;
                        equal.insert(key, value);
                        discovered.push(next);
                    }
                }
                discovered.sort_unstable();
                for next in discovered {
                    enqueue(next);
                }
            }
        }
        Ok(())
    }

    // A non-generic class (including an anonymous one) may fix the
    // arguments of an inherited interface. A generic subclass may
    // even reorder them. Infer from the matching supertype (§18.2.3).
    pub(super) fn project_constraint(
        &mut self,
        pattern: &Ty,
        actual: &Ty,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        if pattern.arguments().is_empty() || actual.class_name().is_none() {
            return Ok(None);
        }
        let nested = pattern
            .arguments()
            .iter()
            .any(|t| matches!(t, Ty::Extends(b) if !b.arguments().is_empty()));
        if !nested && pattern.class_name() == actual.class_name() {
            return Ok(None);
        }
        let owner = pattern.class_name().at(at)?;
        let mut slots = self.supertype_arguments(actual, owner, at)?;
        // For ? extends F<T>, reduce CAP <: F<T> using the
        // captured upper bound. Invariant slots keep CAP itself.
        for (slot, pattern) in slots.iter_mut().zip(pattern.arguments()) {
            if let Ty::Extends(bound) = pattern
                && !bound.arguments().is_empty()
                && self.read_bounds(slot).is_some()
                && let Some(projected) = self.supertype(slot, bound.class_name().at(at)?, at)?
            {
                *slot = projected;
            }
        }
        Ok(Some(Ty::Applied(owner.into(), slots)))
    }

    fn constrain_upper(
        &mut self,
        context: &InferenceContext<'_>,
        variables: &Variables<'_>,
        upper: Vec<(String, Ty)>,
        bindings: &mut HashMap<String, Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let mut candidates = HashMap::new();
        for (name, ty) in upper {
            if bindings.contains_key(&name) {
                continue;
            }
            // A compatible result target already satisfies this upper
            // bound. Replacing it with a capture loses invariant types
            // such as Comparator<Object> in comparing(String::valueOf).
            if let Some(target) = context.bindings.get(&name)
                && self.assignable(target, &ty, at)?
            {
                continue;
            }
            let ty = if let Some(previous) = candidates.remove(&name) {
                self.common_upper(previous, ty, at)?
            } else {
                ty
            };
            candidates.insert(name, ty);
        }
        for (name, bounds) in variables {
            let Some(mut candidate) = candidates.remove(*name) else {
                continue;
            };
            if !context.bindings.contains_key(*name)
                && self.defaults_to_runtime(
                    context.method.throws,
                    name,
                    bounds,
                    Some(&candidate),
                    at,
                )?
            {
                candidate = Ty::Class("java/lang/RuntimeException".into());
            }
            // A declared upper bound also constrains the solution (JLS
            // §18.4), even when wildcard containment gave a proper class
            // instead of a capture. Ignore the implicit Object bound.
            for bound in bounds {
                if matches!(candidate, Ty::Class(_) | Ty::Variable(..))
                    && matches!(bound, Ty::Class(_) | Ty::Variable(..))
                    && !matches!(bound, Ty::Class(name) if name == "java/lang/Object")
                {
                    candidate = self.common_upper(candidate, bound.clone(), at)?;
                }
            }
            bindings.insert((*name).into(), candidate);
        }
        Ok(())
    }

    // Two captures of ? super String are distinct. String itself is
    // admissible under both, even when one also accepts CharSequence.
    fn common_upper(&mut self, left: Ty, right: Ty, at: Node<'_>) -> Result<Ty> {
        if self.assignable(&left, &right, at)? {
            return Ok(left);
        }
        if self.assignable(&right, &left, at)? {
            return Ok(right);
        }
        for (capture, other) in [(&left, &right), (&right, &left)] {
            if let Ty::Variable(name, _) = capture
                && let Some(lower) = self.captures.lower_bound(name).cloned()
                && self.assignable(&lower, other, at)?
            {
                return Ok(lower);
            }
        }
        // A variable and an independent interface can constrain the
        // same unknown, e.g. sinks of T and Cloneable admit T & Cloneable.
        // Reject contradictory bounds before creating that intersection.
        let first = match (&left, &right) {
            (Ty::Variable(..), Ty::Class(interface)) | (Ty::Class(interface), Ty::Variable(..))
                if self.get(interface, at)?.access & jolt_classfile::access::INTERFACE != 0 =>
            {
                self.check_cast(&left, &right, at)?;
                if matches!(left, Ty::Variable(..)) {
                    vec![left, right]
                } else {
                    vec![right, left]
                }
            }
            // The argument check will report the incompatible constraint.
            _ => return Ok(left),
        };
        let (variable, interface) = (&first[0], &first[1]);
        if self.raw_receiver(interface.class_name().at(at)?, &[], at)? {
            return Ok(variable.clone());
        }
        self.intersection_contracts(
            vec![
                Ty::Class(variable.class_name().at(at)?.into()),
                interface.clone(),
            ],
            false,
            at,
        )?;
        Ok(self.intersection(first))
    }

    /// JLS §5.1.9. A raw-to-parameterized conversion requires a warning
    /// unless every type argument is an unbounded wildcard. The caller has
    /// already established that the assignment or invocation is allowed.
    pub(crate) fn unchecked_conversion(
        &mut self,
        source: &Ty,
        target: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        Ok(matches!(source, Ty::Class(_) | Ty::Array(_))
            && !target.reifiable()
            && !self.is_subtype(source, target, at)?)
    }

    /// A raw subsignature can satisfy a generic method only after
    /// erasing its result (JLS §8.4.5). Retain the method variables when
    /// checking the actual result. A generic throws clause is independent.
    pub(crate) fn unchecked_generic_override(
        &mut self,
        receiver: &Ty,
        inherited: &Member,
        result: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        let signature = inherited.signature.as_deref().at(at)?;
        let mut reader = self.member_reader(receiver.class_name().at(at)?, signature);
        self.bind_enclosing(&mut reader, Some(receiver), at)?;
        reader.positional_parameters(at)?;
        reader.rest = reader.rest.split_once(')').at(at)?.1;
        let expected = reader.read().at(at)?;
        Ok(!expected.reifiable() && !self.is_subtype(result, &expected, at)?)
    }

    fn require_argument(
        &mut self,
        index: usize,
        actual: &Ty,
        required: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        // The erased overload may already have required loose invocation
        // conversion, e.g. List.get(Integer) unboxes its index (JLS §5.3).
        if !self.convertible(actual, required, at)? {
            return Err(
                error(at, format!("expected {required}, got {actual}")).with_detail(
                    crate::diagnostic::Detail::ArgumentMismatch {
                        index,
                        required: required.clone(),
                    },
                ),
            );
        }
        self.unchecked_conversion(actual, required, at)
    }

    /// Tie recursive and mutually recursive upper bounds without
    /// expanding them. Each free variable gets a stable identity before
    /// reading any right-hand sides (JLS §18.4).
    pub(super) fn close_parameterized_bounds(
        &mut self,
        sig: &str,
        bindings: &mut HashMap<String, Ty>,
        free: &[String],
        at: Node<'_>,
    ) -> Result<()> {
        let mut input = Signature::new(sig);
        input.mode = ReadMode::References {
            names: std::collections::HashSet::new(),
            dependent: false,
        };
        let declarations = input.declarations().at(at)?;
        let ReadMode::References {
            names: references, ..
        } = std::mem::replace(&mut input.mode, ReadMode::Erase)
        else {
            unreachable!()
        };
        let mut slots: HashMap<_, _> = free.iter().map(|s| (s.as_str(), None)).collect();
        for (name, bounds) in declarations {
            if let Some(slot) = slots.get_mut(name)
                && let Some(first) = bounds.first()
                && bounds.iter().any(|bound| !bound.arguments().is_empty())
                && references.contains(name)
            {
                let id = self.captures.fresh();
                bindings.insert(
                    name.into(),
                    Ty::Variable(id.clone(), first.class_name().at(at)?.to_owned()),
                );
                *slot = Some(id);
            }
        }
        input.rest = sig;
        input.bindings = std::mem::take(bindings);
        let declarations = input.declarations().at(at)?;
        *bindings = input.bindings;
        for (name, bounds) in declarations {
            if let Some(slot) = slots.remove(name) {
                if let Some(id) = slot {
                    self.captures.wildcard_bounds.insert(id, bounds.into());
                } else if (bounds.len() > 1
                    || bounds.iter().any(|bound| !bound.arguments().is_empty()))
                    && bounds.iter().all(|bound| bound.class_name().is_some())
                {
                    bindings.insert(name.into(), self.intersection(bounds));
                }
            }
        }
        Ok(())
    }

    /// `Infer.CheckBounds` compares an equality from an explicit lambda
    /// parameter to the method variable's upper bounds. This can require
    /// unchecked conversion before the grounded descriptor is validated.
    pub(crate) fn unchecked_input_bounds(
        &mut self,
        sig: &str,
        parameters: &[Ty],
        inputs: &HashMap<String, Ty>,
        at: Node<'_>,
    ) -> Result<bool> {
        if sig
            .split_once('(')
            .is_none_or(|(vars, _)| vars.matches('<').nth(1).is_none())
        {
            return Ok(false);
        }
        let mut reader = Signature::new(sig);
        // Only parameter equalities constrain the method variable here.
        // A provisional result from a constructor reference can still
        // acquire arguments during target typing.
        for parameter in parameters {
            if let Ty::Variable(key, _) = parameter
                && let Some(name) = key.strip_prefix("#inv:")
                && let Some(actual) = inputs.get(key)
            {
                reader.bindings.insert(name.to_owned(), actual.clone());
            }
        }
        for (name, bounds) in reader.declarations().at(at)? {
            if let Some(actual) = reader.bindings.get(name) {
                for bound in bounds {
                    if self.unchecked_conversion(actual, &bound, at)?
                        && self.assignable(actual, &bound, at)?
                    {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    fn instantiate_variables(
        &mut self,
        context: &mut InferenceContext<'_>,
        sig: &str,
        target: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let mut variables = std::mem::take(&mut context.variables);
        let result_name = match &context.method.result {
            Ty::Variable(name, _) => Some(name.as_str()),
            _ => None,
        };
        if let Some(wrapper) = target.and_then(Ty::wrapper)
            && let Some(name) = result_name
            && variables.iter().any(|(n, _)| *n == name)
        {
            context
                .bindings
                .entry(name.into())
                .or_insert_with(|| Ty::Class(wrapper.into()));
        }
        // The receiver or a different argument can have fixed C after
        // the first read of <C, K extends C>. Resolve that dependency
        // before defaulting K to Object in an applicability check.
        if variables.len() > 1
            && variables
                .iter()
                .any(|(name, _)| !context.bindings.contains_key(*name))
            && !context.bindings.is_empty()
        {
            let mut declaration = Signature::new(sig);
            declaration.bindings = std::mem::take(&mut context.bindings);
            variables = declaration.declarations().at(at)?;
            context.bindings = declaration.bindings;
        }
        let mut free = Vec::new();
        let parameterized = sig
            .split_once('(')
            .is_some_and(|(header, _)| header.matches('<').nth(1).is_some());
        for (name, bounds) in variables {
            if context.bindings.contains_key(name) {
                continue;
            }
            let result_target = target.filter(|_| result_name == Some(name));
            if self.defaults_to_runtime(context.method.throws, name, &bounds, result_target, at)? {
                context.bindings.insert(
                    name.to_owned(),
                    Ty::Class("java/lang/RuntimeException".into()),
                );
            } else if !parameterized
                && let Some(target @ Ty::Class(_)) = result_target
                && let [declared @ Ty::Class(_)] = &bounds[..]
            {
                let result = self.result_intersection(target, declared, at)?;
                context.bindings.insert(name.to_owned(), result);
            } else if bounds.len() > 1 && bounds.iter().all(|b| b.class_name().is_some()) {
                if parameterized {
                    free.push(name.to_owned());
                }
                context
                    .bindings
                    .insert(name.to_owned(), self.intersection(bounds));
            } else if let Some(first) = bounds.into_iter().next() {
                if parameterized {
                    free.push(name.to_owned());
                }
                context.bindings.insert(name.to_owned(), first);
            }
        }
        if !free.is_empty() {
            self.close_parameterized_bounds(sig, &mut context.bindings, &free, at)?;
        }
        Ok(())
    }

    /// Explicit and inferred arguments both need the final substitution
    /// in recursive and dependent bounds (JLS §15.12.2.2, §18.4).
    pub(super) fn unsatisfied_bound<'m>(
        &mut self,
        reader: &mut Signature<'m>,
        sig: &'m str,
        at: Node<'_>,
    ) -> Result<Option<(Ty, Ty)>> {
        let rest = std::mem::replace(&mut reader.rest, sig);
        let variables = reader
            .declarations()
            .ok_or_else(|| unsupported(at, "method bounds"))?;
        reader.rest = rest;
        for (name, bounds) in variables {
            if let Some(actual) = reader.bindings.get(name) {
                for bound in bounds {
                    if !self.assignable(actual, &bound, at)? {
                        return Ok(Some((actual.clone(), bound)));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Check the substituted parameter list and keep it for invocation
    /// conversions. A variable-arity argument uses the instantiated component.
    fn instantiate_parameters(
        &mut self,
        formals: Vec<Ty>,
        bindings: &HashMap<String, Ty>,
        args: &[Ty],
        Parameters { types, spread }: Parameters<'_>,
        at: Node<'_>,
    ) -> Result<bool> {
        let (fixed_args, tail) = args.split_at(spread.as_ref().map_or(args.len(), |(n, _)| *n));
        let mut unchecked = false;
        let mut formals = formals.into_iter();
        for (index, arg) in fixed_args.iter().enumerate() {
            let mut required = formals.next().at(at)?;
            required.instantiate(bindings, (*arg != Ty::Null).then_some(arg));
            unchecked |= self.require_argument(index, arg, &required, at)?;
            if let Some(formal) = types.get_mut(index) {
                *formal = required;
            }
        }
        if let Some((_, component)) = spread {
            let mut required = formals.next().at(at)?;
            required.instantiate(bindings, None);
            let Ty::Array(required) = required else {
                return Err(error(at, "invalid generic variable-arity parameter"));
            };
            for (offset, arg) in tail.iter().enumerate() {
                unchecked |=
                    self.require_argument(fixed_args.len() + offset, arg, &required, at)?;
            }
            *component = required.read_type();
            if let Some(varargs) = types.get_mut(fixed_args.len()..) {
                varargs.fill(component.clone());
            }
        }
        if formals.next().is_some() {
            return Err(error(at, "invalid generic method signature"));
        }
        Ok(unchecked)
    }

    pub(super) fn specialize_to(
        &mut self,
        owner: &str,
        member: &Member,
        site: Inference<'_>,
        args: &[Ty],
        Parameters { types, spread }: Parameters<'_>,
        at: Node<'_>,
    ) -> Result<(Option<Ty>, Vec<Ty>, bool)> {
        let Some(sig) = member.signature.as_deref() else {
            return Ok((None, Vec::new(), false));
        };
        if member.access & jolt_classfile::access::STATIC == 0
            && self.raw_member(owner, site.receiver, site.enclosing, at)?
        {
            return Ok((None, Vec::new(), erased_parameters(member, sig, at)?));
        }
        let mut context = self.infer_candidate(
            owner,
            sig,
            site,
            Operands::Complete {
                args,
                spread: spread.as_ref().map(|(n, _)| *n),
            },
            at,
        )?;
        let has_variables = !context.variables.is_empty();
        let target = site.target.filter(|_| !context.unchecked);
        self.instantiate_variables(&mut context, sig, target, at)?;
        context.unchecked |= self.instantiate_parameters(
            std::mem::take(&mut context.method.params),
            &context.bindings,
            args,
            Parameters { types, spread },
            at,
        )?;
        context.resolve_dependent_arguments(at)?;
        let InferenceContext {
            method,
            bindings,
            unchecked,
            ..
        } = context;
        let mut reader = Signature::new(method.throws);
        reader.bindings = bindings;
        if has_variables
            && let Some((actual, bound)) = self.unsatisfied_bound(&mut reader, sig, at)?
        {
            return Err(error(
                at,
                format!("type argument {actual} violates bound {bound}"),
            ));
        }
        let mut ret = method.result;
        ret.instantiate(&reader.bindings, None);
        let ret = match ret {
            Ty::Wildcard | Ty::Super(_) => {
                let (_, descriptor) = member.descriptor.split_once(')').at(at)?;
                Ty::parse(descriptor, at)?
            }
            other => other.read_type(),
        };
        let exceptions = Self::read_exceptions(&mut reader, member, at)?;
        let result = if site.diamond {
            self.complete_diamond(owner, site.receiver, &reader.bindings, at)?
        } else if unchecked {
            ret.erasure().into_owned()
        } else {
            ret
        };
        Ok((Some(result), exceptions, unchecked))
    }
}

/// Attr.checkMethod (JLS §4.8). Erasing only a return or throws type is
/// harmless. The VM may prepend enclosing parameters to a constructor.
fn erased_parameters(member: &Member, sig: &str, at: Node<'_>) -> Result<bool> {
    let (_, signature) = sig.split_once('(').at(at)?;
    let (inputs, _) = signature.split_once(')').at(at)?;
    let (erased, _) = member.descriptor.split_once(')').at(at)?;
    Ok(if member.name == "<init>" {
        !erased.ends_with(inputs)
    } else {
        erased.strip_prefix('(') != Some(inputs)
    })
}
