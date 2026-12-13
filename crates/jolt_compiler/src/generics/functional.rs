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
// Modified for Jolt on 2026-12-12. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Functional operands contribute constraints after overload selection (JLS §18.2.1).
use super::{FunctionalOperand, Inference, ReadMode, Signature, Variables};
use crate::{Node, Required, Result, symbols::Symbols, types::Ty};
use std::collections::{HashMap, HashSet};

impl<'a> Signature<'a> {
    /// A nested generic call can have an input `S<R>` and direct result `R`.
    /// Its assignment target bounds `R` from above, so preserve `S<? extends R>`
    /// for the inner invocation instead of imposing equality (§18.5.2.1).
    pub(super) fn nested_upper(&mut self, site: Inference<'_>) {
        if site.functional != FunctionalOperand::None
            || !site.explicit.is_empty()
            || !site.prior.is_empty()
            || !site.hints.is_empty()
            || !matches!(site.target, Some(Ty::Applied(..)))
        {
            return;
        }
        let mut formal = Self::new(self.rest);
        formal.mode = ReadMode::Preserve;
        if let Some(Ty::Applied(_, args)) = formal.read(None, 0)
            && formal.eat(')')
            && let Some(result @ Ty::Variable(..)) = formal.read(None, 0)
            && args.contains(&result)
            && let Ty::Variable(name, _) = result
            && let Some(binding) = self.bindings.get_mut(&name)
            && Some(&*binding) == site.target
        {
            *binding = Ty::Extends(Box::new(binding.clone()));
        }
    }

    fn upper_variable(
        inputs: &'a str,
        site: Inference<'_>,
        bindings: &HashMap<String, Ty>,
    ) -> Option<String> {
        let output = inputs.split_once(')')?.1;
        if let Some((name, _)) = output.strip_prefix('T').and_then(|s| s.split_once(';')) {
            return match bindings.get(name)? {
                Ty::Class(_) | Ty::Applied(..)
                    if site.functional == FunctionalOperand::Reference
                        || site.prior.is_empty() && site.hints.is_empty() =>
                {
                    Some(name.to_owned())
                }
                _ => None,
            };
        }
        let target = site.target?;
        if site.functional != FunctionalOperand::Reference
            || !target
                .arguments()
                .iter()
                .any(|t| matches!(t, Ty::Extends(_)))
        {
            return None;
        }
        let mut reader = Self::new(output);
        reader.mode = ReadMode::Target(Vec::new());
        reader.read(Some(target), 0)?;
        let ReadMode::Target(ranges) = reader.mode else {
            return None;
        };
        let (name, _) = ranges
            .iter()
            .find(|(n, t)| matches!(t, Ty::Extends(_)) && !reader.bindings.contains_key(n))?;
        Some(name.clone())
    }

    /// The target and earlier arguments can supply equality constraints
    /// for a dependent bound. Preserve a variable if an invariant use in a
    /// later operand can still constrain it (§18.5.2.2). Do not replace
    /// unresolved recursive bounds with Object.
    fn dependent_bounds<'s>(
        &self,
        signature: &'s str,
        variables: &Variables<'_>,
    ) -> Option<Variables<'s>> {
        let mut closed = Signature::new(signature);
        closed.bindings.clone_from(&self.bindings);
        closed.mode = ReadMode::Closed;
        let mut later = Self::new(self.rest);
        later.read(None, 0)?;
        if !later.rest.starts_with(')') {
            later.open_variables(variables, |_| true);
            while !later.eat(')') {
                let next = later.read(None, 0)?;
                for arg in next.arguments() {
                    if let Ty::Variable(key, _) = arg
                        && let Some(name) = key.strip_prefix("#inv:")
                    {
                        closed
                            .bindings
                            .entry(name.into())
                            .or_insert_with(|| arg.clone());
                    }
                }
            }
        }
        closed.declarations()
    }

    /// Direct bounds U <: T induce both an upper bound of U and a lower
    /// bound of T. Solving an input visits the whole connected component
    /// of open variables (Infer.GraphSolver). Visit each edge at most twice.
    fn input_dependency(&self, sig: &str, result: &Ty, inputs: &[Ty]) -> bool {
        if result.shares_variable(inputs) {
            return true;
        }
        if self.bindings.len() < 2 {
            return false;
        }
        let mut reader = Signature::new(sig);
        reader.mode = ReadMode::Preserve;
        reader.bindings.clone_from(&self.bindings);
        let Some(declarations) = reader.declarations() else {
            return false;
        };
        let mut edges = HashMap::<_, Vec<_>>::new();
        for (name, bounds) in &declarations {
            if let Some(Ty::Variable(from, _)) = reader.bindings.get(*name) {
                for bound in bounds {
                    if let Ty::Variable(to, _) = bound {
                        edges.entry(from).or_default().push(to);
                        edges.entry(to).or_default().push(from);
                    }
                }
            }
        }
        let mut pending: Vec<_> = edges
            .keys()
            .copied()
            .filter(|&name| result.any_variable(|n| n == name))
            .collect();
        let mut seen = HashSet::new();
        while let Some(name) = pending.pop() {
            if seen.insert(name) {
                if inputs.iter().any(|ty| ty.any_variable(|n| n == name)) {
                    return true;
                }
                pending.extend(&edges[name]);
            }
        }
        false
    }

    fn open_variables(&mut self, variables: &Variables<'_>, open: impl Fn(&str) -> bool) {
        for (name, bounds) in variables {
            if let [bound] = &bounds[..]
                && let Some(owner) = bound.class_name()
                && open(name)
            {
                self.bindings.insert(
                    (*name).into(),
                    Ty::Variable(format!("#inv:{name}"), owner.into()),
                );
            }
        }
    }
}

/// A return variable left open in a functional target (JLS §18.2.1).
pub(super) struct OpenResult {
    pub index: usize,
    pub provisional: Ty,
    /// A unique producer, or one whose result must be resolved for a later SAM.
    pub instantiate: bool,
}

/// Information about a functional parameter before inference replaces
/// method variables with their upper bounds. A fixed wildcard and an
/// unresolved return variable can otherwise both look like ? extends Object.
#[derive(Clone, Copy, Default)]
pub(crate) struct FunctionalContext<'a> {
    pub formal: Option<&'a Ty>,
    /// Index of the result argument fixed by the time we lower this operand.
    pub result: Option<usize>,
    throws: &'a [Ty],
}

impl FunctionalContext<'_> {
    /// A supplier of E can determine the enclosing invocation's throws E,
    /// even though the supplier itself declares no exceptions.
    pub(crate) fn throws_result(self) -> bool {
        let Some(slot) = self.result.and_then(|i| self.formal?.arguments().get(i)) else {
            return false;
        };
        self.throws.contains(match slot {
            Ty::Extends(bound) => bound.as_ref(),
            ty => ty,
        })
    }
}

/// Keep the selected overload fixed. A lambda result can still constrain
/// inputs of later operands, e.g. `compose(x -> x.items(), s -> s.count())`.
/// Walk each parameter once, without re-attributing any expression.
pub(crate) struct FunctionalTargets {
    params: Vec<Ty>,
    results: Vec<Option<usize>>,
    formals: Vec<Ty>,
    throws: Vec<Ty>,
    /// Inferred value and the operand that supplied it. Keep the latter
    /// to distinguish a result target from a later operand's equality.
    bindings: HashMap<String, (Ty, usize)>,
}

impl FunctionalTargets {
    pub(crate) fn new(params: Vec<Ty>, sig: Option<String>, results: Vec<Option<usize>>) -> Self {
        let mut formals = vec![];
        let mut throws = vec![];
        // A lone direct producer needs no propagation table. An exception
        // bound needs its formal to distinguish an inferred throws variable
        // from a wildcard written in the declaration.
        let shared = |(i, ty): (usize, &Ty)| {
            let later = i + 1 < params.len();
            ty.arguments()
                .iter()
                .any(|arg| matches!(arg, Ty::Extends(t) if later || t.has_open_argument() || t.exception_bound()))
        };
        if let Some(sig) = sig
            && params.iter().enumerate().any(shared)
        {
            let mut reader = Signature::new(&sig);
            if let Some(vars) = reader.declarations()
                && reader.eat('(')
            {
                reader.open_variables(&vars, |_| true);
                if let Some(inputs) = reader.inputs(ReadMode::Infer) {
                    formals = inputs;
                    if !results.is_empty() && reader.read(None, 0).is_some() {
                        while reader.eat('^') {
                            if let Some(var @ Ty::Variable(..)) = reader.read(None, 0) {
                                throws.push(var);
                            }
                        }
                    }
                }
            }
        }
        Self {
            params,
            results,
            formals,
            throws,
            bindings: HashMap::new(),
        }
    }

    pub(crate) fn target(&self, i: usize) -> (Ty, FunctionalContext<'_>) {
        let mut target = self.params[i].clone();
        self.apply(i, &mut target);
        (
            target,
            FunctionalContext {
                formal: self.formals.get(i),
                result: self.results.get(i).copied().flatten(),
                throws: &self.throws,
            },
        )
    }

    fn result_upper(&self, producer: usize) -> Option<&Ty> {
        let slot = self.results.get(producer).copied().flatten()?;
        match self.params[producer].arguments().get(slot)? {
            Ty::Extends(upper) => Some(upper),
            _ => None,
        }
    }

    fn apply(&self, i: usize, target: &mut Ty) {
        if self.bindings.is_empty() {
            return;
        }
        if let (Some(formal), Ty::Applied(_, args)) = (self.formals.get(i), target) {
            for (arg, pattern) in args.iter_mut().zip(formal.arguments()) {
                if let Ty::Variable(name, bound) = pattern
                    && let Some((ty, producer)) = self.bindings.get(name)
                    && (matches!(arg, Ty::Class(owner) if owner == bound)
                        || self.result_upper(*producer) == Some(arg))
                {
                    arg.clone_from(ty);
                }
            }
        }
    }

    pub(crate) fn refine(&mut self, i: usize, actual: &Ty) {
        let Some(formal) = self.formals.get(i) else {
            return;
        };
        for ((pattern, original), value) in formal
            .arguments()
            .iter()
            .zip(self.params[i].arguments())
            .zip(actual.arguments())
        {
            if !matches!(original, Ty::Extends(_)) || *value == Ty::Null {
                continue;
            }
            match pattern {
                Ty::Variable(name, _) => {
                    self.bindings
                        .entry(name.clone())
                        .or_insert_with(|| (value.clone(), i));
                }
                Ty::Applied(owner, nested) if value.class_name() == Some(owner) => {
                    for (key, val) in nested.iter().zip(value.arguments()) {
                        if let Ty::Variable(name, _) = key {
                            self.bindings
                                .entry(name.clone())
                                .or_insert_with(|| (val.clone(), i));
                        }
                    }
                }
                _ => (),
            }
        }
    }
}

impl Symbols<'_> {
    /// Equality constraints on an invocation result are fixed before
    /// solving lower bounds. A direct return T adds an upper bound only.
    pub(crate) fn functional_formals(
        sig: &str,
        target: Option<&Ty>,
        equalities: &mut HashMap<String, Ty>,
    ) -> Option<Vec<Ty>> {
        let mut reader = Signature::new(sig);
        let vars = reader.declarations()?;
        if !reader.eat('(') {
            return None;
        }
        reader.open_variables(&vars, |_| true);
        let params = reader.inputs(ReadMode::Infer)?;
        if let Some(target @ Ty::Applied(..)) = target
            && reader.rest.starts_with('L')
        {
            let mut result = Signature::new(reader.rest);
            result.mode = ReadMode::Target(Vec::new());
            result.read(Some(target), 0)?;
            for (name, ty) in result.bindings {
                equalities.insert(format!("#inv:{name}"), ty);
            }
        }
        Some(params)
    }

    /// Keep a single free result variable open when examining the
    /// arguments of a nested invocation (JLS §18.5.2.1).
    pub(crate) fn free_inputs(sig: &str) -> Option<Vec<Ty>> {
        let mut reader = Signature::new(sig);
        let vars = reader.declarations()?;
        let [(name, bounds)] = vars.as_slice() else {
            return None;
        };
        if !matches!(bounds.as_slice(), [Ty::Class(n)] if n == "java/lang/Object")
            || !reader.eat('(')
        {
            return None;
        }
        reader.open_variables(&vars, |_| true);
        let inputs = reader.inputs(ReadMode::Infer)?;
        let result = reader.rest.strip_prefix('T')?.split_once(';')?.0;
        (result == *name).then_some(inputs)
    }

    /// A diamond with no constructor constraints can propagate its
    /// declaration bounds to the enclosing inference context. Only do
    /// this for a variable projected unchanged through the supertype.
    pub(crate) fn projected_bounds(
        &mut self,
        owner: &str,
        formal: &Ty,
        at: Node<'_>,
    ) -> Result<Option<Vec<Ty>>> {
        let [Ty::Variable(..)] = formal.arguments() else {
            return Ok(None);
        };
        let declaration = self.generic_declaration(owner, at)?;
        let projected = self.supertype_arguments(&declaration, formal.class_name().at(at)?, at)?;
        let [arg] = projected.as_slice() else {
            return Ok(None);
        };
        let Some(index) = declaration.arguments().iter().position(|v| v == arg) else {
            return Ok(None);
        };
        let sig = self.get(owner, at)?.signature.as_deref().at(at)?;
        let mut bounds = Signature::new(sig)
            .declarations()
            .at(at)?
            .swap_remove(index)
            .1;
        if !bounds.iter().all(|b| matches!(b, Ty::Class(_))) {
            return Ok(None);
        }
        bounds.retain(|b| b.class_name() != Some("java/lang/Object"));
        Ok(Some(bounds))
    }

    /// A single method variable occurs as the sole invariant type argument
    /// of the last parameter and as the method result. Read earlier inputs
    /// in closed mode so that none can impose a competing constraint.
    pub(crate) fn projected_parameter(sig: &str, arity: usize) -> Option<Ty> {
        let mut reader = Signature::new(sig);
        reader.mode = super::ReadMode::Closed;
        let variables = reader.declarations()?;
        if variables.len() != 1 || !reader.eat('(') {
            return None;
        }
        for _ in 1..arity {
            reader.read(None, 0)?;
        }
        reader.open_variables(&variables, |_| true);
        let formal = reader.read(None, 0)?;
        if !reader.eat(')') {
            return None;
        }
        let result = reader.read(None, 0)?;
        (matches!(result, Ty::Variable(..)) && formal.arguments() == [result]).then_some(formal)
    }

    /// A SAM input depending on an earlier output forces resolution of
    /// that output before attributing the later operand (§18.5.2.2).
    /// Two independent suppliers of the same variable can still widen it.
    fn consumes_result(
        &mut self,
        reader: &mut Signature<'_>,
        result: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        while !reader.eat(')') {
            let param = reader.read(None, 0).at(at)?;
            if param.arguments().contains(result) {
                return Ok(self.functional_input(&param, result, at));
            }
        }
        Ok(false)
    }

    pub(super) fn open_result(
        &mut self,
        owner: &str,
        sig: &str,
        reader: &Signature<'_>,
        variables: &Variables<'_>,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Option<OpenResult>> {
        if site.functional == FunctionalOperand::None || !site.explicit.is_empty() {
            return Ok(None);
        }
        let (signature, resolved);
        let mut vars = variables;
        if site.functional == FunctionalOperand::Reference {
            // Class variables left open by diamond participate in inference
            // alongside method variables (§15.9.3).
            if site.diamond
                && variables.is_empty()
                && site.receiver.contains(&Ty::Wildcard)
                && let Some(sig) = self.get(owner, at)?.signature.as_deref()
            {
                signature = sig.to_owned();
                resolved = Signature::new(&signature).declarations().at(at)?;
                vars = &resolved;
            } else if variables.len() > 1
                && let Some(bounds) = reader.dependent_bounds(sig, variables)
            {
                resolved = bounds;
                vars = &resolved;
            }
        }
        self.functional_result(reader.rest, sig, vars, &reader.bindings, site, at)
    }

    fn descriptor_result(
        &mut self,
        owner: &str,
        at: Node<'_>,
    ) -> Result<Option<(usize, &jolt_classpath::Member)>> {
        let class = self.get(owner, at)?;
        let Some(signature) = class.signature.as_deref() else {
            return Ok(None);
        };
        Ok(class
            .methods
            .iter()
            .filter(|m| m.access & jolt_classfile::access::ABSTRACT != 0)
            .find_map(|m| Signature::new(signature).result_slot(m).map(|i| (i, m))))
    }

    /// Open the SAM result alone. For `Function<A, Supplier<R>>`, the
    /// result has type Supplier<? extends Object> until a return
    /// expression supplies R. Its input A keeps its exact binding.
    fn functional_result(
        &mut self,
        parameter: &str,
        sig: &str,
        variables: &Variables<'_>,
        bindings: &HashMap<String, Ty>,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Option<OpenResult>> {
        if variables.is_empty() || !parameter.starts_with('L') {
            return Ok(None);
        }
        let (_, inputs) = sig.split_once('(').at(at)?;
        let mut reader = Signature::new(parameter);
        // A direct invocation result R gives R <: target. The target
        // guides diamond inference, but a supplier can still narrow R.
        let upper = Signature::upper_variable(inputs, site, bindings);
        if upper.is_none()
            && variables
                .iter()
                .all(|(name, _)| bindings.contains_key(*name))
        {
            return Ok(None);
        }
        reader.open_variables(variables, |name| {
            !bindings.contains_key(name) || upper.as_deref() == Some(name)
        });
        let formal = reader.read(None, 0).at(at)?;
        let Ty::Applied(owner, args) = &formal else {
            return Ok(None);
        };
        let Some((index, method)) = self.descriptor_result(owner, at)? else {
            return Ok(None);
        };
        let Some(result) = args.get(index) else {
            return Ok(None);
        };
        let later = reader.rest.split_once(')').at(at)?.0;
        let shared = |name: &str| later.contains(&format!("T{name};"));
        // Both Function<A,R> and Function<A,? extends R> can infer R
        // from the boxed body result. Only a free variable can do so.
        let nested_result = match result {
            Ty::Extends(inner) => inner.as_ref(),
            other => other,
        };
        let operands = inputs.split_once(')').at(at)?.0;
        // In IntFunction<T[]> the descriptor depends on the inferred
        // component type. Preserve its array rank during attribution.
        if let Ty::Array(component) = nested_result
            && let Ty::Variable(name, bound) = &**component
            && let Some(var) = name.strip_prefix("#inv:")
            && !bindings.contains_key(var)
            && operands.matches(&format!("T{var};")).nth(1).is_none()
        {
            let array = Ty::Array(Box::new(Ty::Class(bound.clone())));
            return Ok(Some(OpenResult {
                index,
                provisional: Ty::Extends(Box::new(array)),
                instantiate: true,
            }));
        }
        if let Ty::Variable(name, bound) = nested_result
            && let Some(var) = name.strip_prefix("#inv:")
            && (site.functional == FunctionalOperand::Reference
                || bound == "java/lang/Object"
                || nested_result.exception_bound()
                || result == nested_result && shared(var))
            && args.iter().filter(|arg| *arg == result).count() == 1
        {
            let consumed = shared(var) && self.consumes_result(&mut reader, nested_result, at)?;
            let variable = format!("T{var};");
            let unique = operands.matches(&variable).nth(1).is_none();
            let provisional = match bindings.get(var) {
                Some(ty) if unique => ty.clone(),
                Some(ty @ Ty::Applied(..)) if consumed => ty.clone(),
                Some(_) => return Ok(None),
                None if site.functional == FunctionalOperand::Reference => variables
                    .iter()
                    .find(|(n, _)| *n == var)
                    .and_then(|(_, bounds)| bounds.first())
                    .at(at)?
                    .clone(),
                None => Ty::Class(bound.clone()),
            };
            return Ok(Some(OpenResult {
                index,
                provisional: Ty::Extends(Box::new(provisional)),
                instantiate: consumed || unique,
            }));
        }
        // DeferredAttr.CheckStuckPolicy defers a lambda until its
        // descriptor inputs are proper. A variable shared with an input
        // cannot be solved by checking that same lambda's return value.
        if let Ty::Applied(container, nested) = nested_result
            && let [Ty::Variable(name, bound)] = &nested[..]
            && bound == "java/lang/Object"
            && name
                .strip_prefix("#inv:")
                .is_some_and(|n| !bindings.contains_key(n) && !shared(n))
        {
            let method = method.clone();
            let descriptor = self.function_type(&formal, &method, at)?;
            if reader.input_dependency(sig, nested_result, &descriptor.parameters) {
                return Ok(None);
            }
            let slot = Ty::Extends(Box::new(Ty::Class(bound.clone())));
            let open = Ty::Applied(container.clone(), vec![slot]);
            return Ok(Some(OpenResult {
                index,
                provisional: Ty::Extends(Box::new(open)),
                instantiate: false,
            }));
        }
        Ok(None)
    }
}
