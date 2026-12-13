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
use super::{Inference, ReadMode, Signature, Variables};
use crate::{Node, Required, Result, error, symbols::Symbols, types::Ty, unsupported};
use jolt_classfile::Kind;
use jolt_classpath::Member;
use std::collections::HashMap;

/// Retain the instantiated formals for `TransTypes.visitApply`. A caller
/// interested only in the result can supply an empty output slice.
pub(super) struct Parameters<'a> {
    pub types: &'a mut [Ty],
    pub spread: &'a mut Option<(usize, Ty)>,
}

/// A nested diamond shares the enclosing invocation's inference variables.
/// Preserve lower bounds until the constructor constraints are available.
pub(super) enum ArgumentContext {
    Invocation,
    NestedDiamond,
    Constructor(Vec<(String, Ty)>),
}

fn charge_substitution(budget: &mut usize, value: &Ty, at: Node<'_>) -> Result<()> {
    *budget = budget
        .checked_sub(value.signature().len())
        .ok_or_else(|| unsupported(at, "generic bound substitution too large"))?;
    Ok(())
}

impl Signature<'_> {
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

    /// Read the formals once. Keep direct lower bounds separate from
    /// equalities contributed by invariant type arguments.
    fn collect_arguments<'sig, 'arg>(
        &mut self,
        input: &mut Signature<'sig>,
        args: impl Iterator<Item = &'arg Ty>,
        at: Node<'_>,
    ) -> Result<Vec<(&'sig str, &'arg Ty)>> {
        let mut direct = Vec::new();
        for arg in args {
            let mut formal = input.rest;
            let mut actual = arg;
            while let (Some(component), Ty::Array(element)) = (formal.strip_prefix('['), actual) {
                formal = component;
                actual = element;
            }
            if let Some((name, _)) = formal.strip_prefix('T').and_then(|s| s.split_once(';'))
                && *actual != Ty::Null
                && actual.kind() == Kind::Ref
            {
                direct.push((name, actual));
            }
            let projected =
                self.project_constraint(formal, actual, input.rest.len() - formal.len(), at)?;
            let hint = projected
                .as_ref()
                .or_else(|| formal.starts_with('L').then_some(arg));
            input.read(hint, 0).at(at)?;
        }
        Ok(direct)
    }

    // Class<T> fixes T by equality and Class<? super T> can narrow
    // its upper bound. Class<? extends T> contributes only a lower bound,
    // which can determine a more precise result than the assignment target.
    pub(super) fn constrain_arguments<'a>(
        &mut self,
        reader: &mut Signature<'_>,
        variables: &Variables<'_>,
        args: impl Iterator<Item = &'a Ty>,
        signature: &str,
        context: ArgumentContext,
        at: Node<'_>,
    ) -> Result<()> {
        let nested = matches!(context, ArgumentContext::NestedDiamond);
        let mut lower = match context {
            ArgumentContext::Constructor(lower) => lower,
            _ => Vec::new(),
        };
        if let ReadMode::ResultLower(result) = &mut reader.mode {
            lower.append(result);
            reader.mode = ReadMode::Infer;
        }
        if lower.is_empty()
            && !reader.rest.split_once(')').is_some_and(|(params, _)| {
                params.contains('<')
                    || (args.size_hint().0 > 1 && params.matches('T').nth(1).is_some())
                    || (params.starts_with('T') && !reader.bindings.is_empty())
            })
        {
            return Ok(());
        }
        let mut input = Signature::new(reader.rest);
        input.mode = ReadMode::Constraints {
            upper: Vec::new(),
            lower,
        };
        let direct = self.collect_arguments(&mut input, args, at)?;
        // Equality M = TreeMap<K,V> also fixes the invariant arguments
        // of a bound M extends Map<A,B>, before solving lower bounds.
        let header = signature.split_once('(').map_or(signature, |(h, _)| h);
        if header.matches('<').nth(1).is_some() {
            self.incorporate_bounds(&mut input, variables, signature, at)?;
        }
        let ReadMode::Constraints { upper, lower } = input.mode else {
            unreachable!("argument constraints");
        };
        // A target such as Box<Object> can be a provisional erasure of
        // Box<T> in the enclosing call. A nested result T may instead
        // be fixed to Box<?> by an invariant argument or lower bound.
        // The enclosing invocation checks the resulting type.
        let lowers = direct
            .iter()
            .copied()
            .chain(lower.iter().map(|(n, t)| (n.as_str(), t)));
        for (name, arg) in lowers
            .clone()
            .chain(input.bindings.iter().map(|(n, t)| (n.as_str(), t)))
        {
            if let Some(target) = reader.bindings.get(name)
                && (!target.arguments().is_empty() || matches!(target, Ty::Array(_)))
                && variables.iter().any(|(key, _)| *key == name)
                && !self.assignable(arg, target, at)?
            {
                reader.bindings.remove(name);
            }
        }
        // Infer.InferenceStep.LOWER solves a direct result T from its
        // argument bounds. The result target constrains T from above,
        // unlike an invariant result such as List<T>, which fixes T.
        // A prefix alone cannot determine the target for a later lambda.
        let result = input
            .rest
            .strip_prefix(")T")
            .and_then(|ty| ty.split_once(';'))
            .map(|(name, _)| name);
        let mut inferred: HashMap<String, Ty> = HashMap::new();
        for (name, arg) in lowers {
            if input.bindings.contains_key(name) {
                continue;
            }
            let ty = if let Some(previous) = inferred.remove(name) {
                self.join_reference(&previous, arg, at)?
            } else {
                arg.clone()
            };
            inferred.insert(name.to_owned(), ty);
        }
        if variables.len() > 1 && header.contains(":T") {
            self.propagate_lowers(header, &input.bindings, &mut inferred, at)?;
        }
        // The same equality constraints apply to direct and propagated
        // lower bounds, including those introduced by S extends T.
        inferred
            .retain(|name, _| result == Some(name.as_str()) || !reader.bindings.contains_key(name));
        // Infer.instantiateMethod propagates the constructor's variables
        // into the outer context. Here ? super L carries L <: T through
        // projection onto the constructor, where L joins its other bounds.
        for (name, ty) in inferred {
            let ty = if nested && !reader.bindings.contains_key(&name) {
                Ty::Super(Box::new(ty))
            } else {
                ty
            };
            input.bindings.insert(name, ty);
        }
        self.constrain_upper(reader, variables, upper, &mut input.bindings, at)?;
        for (name, _) in variables {
            if let Some(actual) = input.bindings.remove(*name) {
                if let Some(target) = reader.bindings.get(*name)
                    && !self.assignable(&actual, target, at)?
                {
                    continue;
                }
                reader.bindings.insert((*name).into(), actual);
            }
        }
        Ok(())
    }

    /// Incorporate A <: S and S <: T as A <: T (JLS §18.3.1).
    /// Each variable can have at most one direct variable bound. Process
    /// leaves first so a chain of n variables needs at most n - 1 joins.
    fn propagate_lowers(
        &mut self,
        header: &str,
        equalities: &HashMap<String, Ty>,
        inferred: &mut HashMap<String, Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let mut reader = Signature::new(header);
        reader.mode = ReadMode::Preserve;
        let variables = reader.declarations().at(at)?;
        let indices: HashMap<_, _> = variables
            .iter()
            .enumerate()
            .map(|(i, (name, _))| (*name, i))
            .collect();
        let mut parents = vec![None; variables.len()];
        let mut pending = vec![0usize; variables.len()];
        for (i, (_, bounds)) in variables.iter().enumerate() {
            if let [Ty::Variable(parent, _)] = bounds.as_slice()
                && let Some(&key) = indices.get(parent.as_str())
            {
                parents[i] = Some(key);
                pending[key] += 1;
            }
        }
        let mut ready: Vec<_> = (0..variables.len()).filter(|&i| pending[i] == 0).collect();
        while let Some(i) = ready.pop() {
            let Some(parent) = parents[i] else { continue };
            let child = variables[i].0;
            let name = variables[parent].0;
            if !equalities.contains_key(name)
                && let Some(ty) = equalities.get(child).or_else(|| inferred.get(child))
            {
                let bound = match inferred.get(name) {
                    Some(previous) => self.join_reference(previous, ty, at)?,
                    None => ty.clone(),
                };
                inferred.insert(name.to_owned(), bound);
            }
            pending[parent] -= 1;
            if pending[parent] == 0 {
                ready.push(parent);
            }
        }
        if pending.iter().any(|&n| n != 0) {
            return Err(error(at, "cyclic type variable bounds"));
        }
        Ok(())
    }

    // A non-generic class (including an anonymous one) may fix the
    // arguments of an inherited interface. A generic subclass may
    // even reorder them. Infer from the matching supertype (§18.2.3).
    fn project_constraint(
        &mut self,
        formal: &str,
        actual: &Ty,
        rank: usize,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        if !formal.starts_with('L') || actual.class_name().is_none() {
            return Ok(None);
        }
        let pattern = Signature::new(formal).read(None, 0).at(at)?;
        let nested = pattern
            .arguments()
            .iter()
            .any(|t| matches!(t, Ty::Extends(b) if !b.arguments().is_empty()));
        if pattern.arguments().is_empty()
            || (!nested && pattern.class_name() == actual.class_name())
        {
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
        Ok(Some(Ty::Applied(owner.into(), slots).array(rank, at)?))
    }

    fn constrain_upper(
        &mut self,
        reader: &Signature<'_>,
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
            if let Some(target) = reader.bindings.get(&name)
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
            if !reader.bindings.contains_key(*name)
                && self.defaults_to_runtime(reader.rest, name, bounds, Some(&candidate), at)?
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
        let expected = reader.read(None, 0).at(at)?;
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

    /// Propagate direct dependencies before defaulting unbound method
    /// variables to erasures (JLS §18.3). For `E extends List<T>`, knowing
    /// `E = ArrayList<String>` also determines `T = String`. Follow each
    /// variable once, keeping the final substituted bound check separate.
    pub(super) fn incorporate_bounds(
        &mut self,
        reader: &mut Signature<'_>,
        variables: &Variables<'_>,
        sig: &str,
        at: Node<'_>,
    ) -> Result<()> {
        if variables.len() < 2
            || reader.bindings.is_empty()
            || variables
                .iter()
                .all(|(n, _)| reader.bindings.contains_key(*n))
        {
            return Ok(());
        }
        let mut open = HashMap::new();
        let mut queue = Vec::new();
        let mut source = Signature::new(sig);
        for (index, &(name, _)) in variables.iter().enumerate() {
            if reader.bindings.contains_key(name) {
                queue.push(index);
            } else {
                open.insert(name, index);
                source.bindings.insert(
                    name.into(),
                    Ty::Variable(name.into(), "java/lang/Object".into()),
                );
            }
        }
        if queue.is_empty() {
            return Ok(());
        }
        let declarations = source.declarations().at(at)?;
        let mut budget = 4096_usize;
        while let Some(index) = queue.pop() {
            if open.is_empty() {
                break;
            }
            let (name, bounds) = &declarations[index];
            let actual = reader.bindings[*name].clone();
            for bound in bounds {
                // S <: T <: A<T> implies S <: A<T>. The matching
                // supertype supplies T, which need not be S itself.
                let mut lower = None;
                if let Ty::Variable(key, _) = bound
                    && let Some(&next) = open.get(key.as_str())
                {
                    for upper in &declarations[next].1 {
                        if let Some(slot) = upper.arguments().iter().position(|t| t == bound) {
                            lower = self
                                .supertype_arguments(&actual, upper.class_name().at(at)?, at)?
                                .into_iter()
                                .nth(slot);
                            break;
                        }
                    }
                }
                let mut bind = |formal: &Ty, value: &Ty| -> Result<()> {
                    if let Ty::Variable(key, _) = formal
                        && !matches!(value, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_))
                        && !matches!(value, Ty::Variable(name, _) if name.starts_with("#inv:"))
                        && let Some(next) = open.remove(key.as_str())
                    {
                        charge_substitution(&mut budget, value, at)?;
                        reader.bindings.insert(key.clone(), value.clone());
                        queue.push(next);
                    }
                    Ok(())
                };
                if let Ty::Variable(..) = bound {
                    // A plain dependency contributes a lower bound during
                    // inference. Only a recursive projection fixes a type.
                    if lower.is_some() || !matches!(reader.mode, ReadMode::Constraints { .. }) {
                        bind(bound, lower.as_ref().unwrap_or(&actual))?;
                    }
                } else if !bound.arguments().is_empty() {
                    let projected =
                        self.supertype_arguments(&actual, bound.class_name().at(at)?, at)?;
                    for (formal, value) in bound.arguments().iter().zip(&projected) {
                        bind(formal, value)?;
                    }
                }
            }
        }
        Ok(())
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
        } = std::mem::replace(&mut input.mode, ReadMode::Infer)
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

    fn check_method_bounds<'m>(
        &mut self,
        reader: &mut Signature<'m>,
        variables: Variables<'m>,
        sig: &'m str,
        target: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let has_variables = !variables.is_empty();
        // Primitive targets constrain a free result variable through its
        // wrapper. Arguments take precedence, since unboxing may widen.
        if let Some(wrapper) = target.and_then(Ty::wrapper)
            && let Some((name, _)) = reader
                .rest
                .strip_prefix('T')
                .and_then(|s| s.split_once(';'))
            && variables.iter().any(|(n, _)| *n == name)
        {
            reader
                .bindings
                .entry(name.into())
                .or_insert_with(|| Ty::Class(wrapper.into()));
        }
        self.incorporate_bounds(reader, &variables, sig, at)?;
        // The receiver or a different argument can have fixed C after
        // the first read of <C, K extends C>. Resolve that dependency
        // before defaulting K to Object in an applicability check.
        let mut variables = variables;
        if variables.len() > 1
            && variables
                .iter()
                .any(|(name, _)| !reader.bindings.contains_key(*name))
            && !reader.bindings.is_empty()
        {
            let saved = std::mem::replace(&mut reader.rest, sig);
            variables = reader.declarations().at(at)?;
            reader.rest = saved;
        }
        let mut free = Vec::new();
        let parameterized = sig
            .split_once('(')
            .is_some_and(|(header, _)| header.matches('<').nth(1).is_some());
        let result_name = reader
            .rest
            .strip_prefix('T')
            .and_then(|s| s.split_once(';'))
            .map(|(name, _)| name);
        for (name, bounds) in variables {
            if reader.bindings.contains_key(name) {
                continue;
            }
            let result_target = target.filter(|_| result_name == Some(name));
            if self.defaults_to_runtime(reader.rest, name, &bounds, result_target, at)? {
                reader.bindings.insert(
                    name.to_owned(),
                    Ty::Class("java/lang/RuntimeException".into()),
                );
            } else if !parameterized
                && let Some(target @ Ty::Class(_)) = result_target
                && let [declared @ Ty::Class(_)] = &bounds[..]
            {
                let result = self.result_intersection(target, declared, at)?;
                reader.bindings.insert(name.to_owned(), result);
            } else if bounds.len() > 1 && bounds.iter().all(|b| b.class_name().is_some()) {
                if parameterized {
                    free.push(name.to_owned());
                }
                reader
                    .bindings
                    .insert(name.to_owned(), self.intersection(bounds));
            } else if let Some(first) = bounds.into_iter().next() {
                if parameterized {
                    free.push(name.to_owned());
                }
                reader.bindings.insert(name.to_owned(), first);
            }
        }
        if !free.is_empty() {
            self.close_parameterized_bounds(sig, &mut reader.bindings, &free, at)?;
        }
        if parameterized {
            reader.resolve_dependent_arguments(at)?;
        }
        if has_variables && let Some((actual, bound)) = self.unsatisfied_bound(reader, sig, at)? {
            return Err(error(
                at,
                format!("type argument {actual} violates bound {bound}"),
            ));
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

    fn spread_hint(&mut self, tail: &[Ty], component: &Ty, at: Node<'_>) -> Result<Ty> {
        // At the signature boundary a spread call has a single array
        // parameter, including when no trailing arguments were supplied.
        let mut elements = tail.iter().filter(|arg| **arg != Ty::Null);
        let mut element = elements.next().unwrap_or(component).clone();
        for arg in elements {
            if element != *arg {
                if element.kind() != Kind::Ref || arg.kind() != Kind::Ref {
                    element = component.clone();
                    break;
                }
                element = self.join_reference(&element, arg, at)?;
            }
        }
        Ok(Ty::Array(Box::new(element)))
    }

    /// Check the substituted parameter list and keep it for invocation
    /// conversions. A variable-arity argument uses the instantiated component.
    fn instantiate_parameters(
        &mut self,
        reader: &mut Signature<'_>,
        fixed_args: &[Ty],
        tail: &[Ty],
        hint: Option<&Ty>,
        Parameters { types, spread }: Parameters<'_>,
        at: Node<'_>,
    ) -> Result<bool> {
        let mut unchecked = false;
        for (index, arg) in fixed_args.iter().enumerate() {
            let required = reader
                .read(Some(arg), 0)
                .ok_or_else(|| unsupported(at, "wildcard method signature"))?;
            unchecked |= self.require_argument(index, arg, &required, at)?;
            if let Some(formal) = types.get_mut(index) {
                *formal = required;
            }
        }
        if let Some((_, component)) = spread {
            let Some(Ty::Array(required)) = reader.read(hint, 0) else {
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
        if !reader.eat(')') {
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
        let mut unchecked = site.unchecked
            || self.unchecked_invocation(sig, args, spread.as_ref().map(|(n, _)| *n), at)?;
        // Unchecked applicability disables target-type inference (§18.5.2).
        // Argument constraints still contribute to the inferred erasure.
        let site = Inference {
            target: site.target.filter(|_| !unchecked),
            ..site
        };
        let (mut reader, variables) = self.method_signature(owner, sig, site, at)?;
        let fixed = spread.as_ref().map_or(args.len(), |(n, _)| *n);
        let (fixed_args, tail) = args.split_at(fixed);
        // Variable arity contributes one array constraint, including
        // when the same T appears in both (T head, T... rest).
        let hint = if let Some((_, component)) = spread {
            Some(self.spread_hint(tail, component, at)?)
        } else {
            None
        };
        let operands = fixed_args
            .iter()
            .chain(hint.as_ref().filter(|_| !tail.is_empty() && fixed > 0));
        if site.explicit.is_empty() && !variables.is_empty() {
            self.constrain_arguments(
                &mut reader,
                &variables,
                operands.clone(),
                sig,
                ArgumentContext::Invocation,
                at,
            )?;
        }
        // A target Box<? super X> contributes a lower bound alongside
        // constructor arguments. An invariant nested argument can instead
        // fix the type by equality. The enclosing assignment checks X.
        if site.diamond
            && site
                .receiver
                .iter()
                .any(|t| matches!(t, Ty::Wildcard | Ty::Super(_) | Ty::Extends(_)))
        {
            let class_sig = self.get(owner, at)?.signature.as_ref().at(at)?.clone();
            let mut class_vars = Signature::new(&class_sig).declarations().at(at)?;
            let lower = class_vars
                .iter()
                .zip(site.receiver)
                .filter_map(|((name, _), arg)| {
                    if let Ty::Super(t) = arg
                        && !variables.iter().any(|(n, _)| n == name)
                    {
                        Some(((*name).to_owned(), *t.clone()))
                    } else {
                        None
                    }
                })
                .collect();
            // A concrete subclass can fix an argument of its generic
            // superclass. Project the operand before reading constructor
            // formals, preserving any variables fixed by the target.
            class_vars.retain(|(name, _)| {
                !reader.bindings.contains_key(*name) && !variables.iter().any(|(n, _)| n == name)
            });
            self.constrain_arguments(
                &mut reader,
                &class_vars,
                operands,
                &class_sig,
                ArgumentContext::Constructor(lower),
                at,
            )?;
        }
        unchecked |= self.instantiate_parameters(
            &mut reader,
            fixed_args,
            tail,
            hint.as_ref(),
            Parameters { types, spread },
            at,
        )?;
        self.check_method_bounds(&mut reader, variables, sig, site.target, at)?;
        let ret = reader
            .read(None, 0)
            .ok_or_else(|| unsupported(at, "wildcard result type"))?;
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

    /// An unchecked argument conversion erases the invocation result
    /// (§15.12.2.6). A parameter with only unbounded wildcards needs no
    /// unchecked conversion, nor does an inherited concrete parameterization.
    fn unchecked_invocation(
        &mut self,
        sig: &str,
        args: &[Ty],
        spread: Option<usize>,
        at: Node<'_>,
    ) -> Result<bool> {
        let Some((_, params)) = sig.split_once('(') else {
            return Ok(false);
        };
        if !params.split_once(')').is_some_and(|(p, _)| p.contains('<'))
            || !args
                .iter()
                .any(|a| matches!(a, Ty::Class(_) | Ty::Array(_)))
        {
            return Ok(false);
        }
        let mut reader = Signature::new(params);
        reader.mode = ReadMode::Preserve;
        let mut spread_element = None;
        for (index, actual) in args.iter().enumerate() {
            let formal;
            let mut required = if let Some(t) = &spread_element {
                t
            } else {
                formal = reader.read(None, 0).at(at)?;
                if spread == Some(index) {
                    let Ty::Array(component) = formal else {
                        return Err(error(at, "invalid variable-arity signature"));
                    };
                    spread_element.insert(*component)
                } else {
                    &formal
                }
            };
            let mut source = actual;
            while let (Ty::Array(a), Ty::Array(b)) = (source, required) {
                source = a;
                required = b;
            }
            if let Ty::Class(_) = source
                && !required.arguments().is_empty()
                && !required.reifiable()
                && self
                    .supertype_arguments(source, required.class_name().at(at)?, at)?
                    .is_empty()
            {
                return Ok(true);
            }
        }
        Ok(false)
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
