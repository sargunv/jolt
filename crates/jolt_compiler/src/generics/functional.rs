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

//! Functional operands contribute constraints after overload selection (JLS §18.2.1).
use super::{
    Bounds, FunctionalOperand, Inference, InferenceContext, MethodType, Signature, Variables,
};
use crate::types::InferenceScope;
use crate::types::{InferenceVar, TypeVar};
use crate::{Node, Required, Result, symbols::Symbols, types::Ty};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

impl InferenceContext<'_> {
    /// A nested generic call can have an input `S<R>` and direct result `R`.
    /// Its assignment target bounds `R` from above, so preserve `S<? extends R>`
    /// for the inner invocation instead of imposing equality (§18.5.2.1).
    pub(super) fn nested_upper(&mut self, index: usize, site: Inference<'_>) {
        let method = &self.method;
        if site.functional != FunctionalOperand::None
            || !site.explicit.is_empty()
            || !site.prior.is_empty()
            || !site.hints.is_empty()
            || !matches!(site.target, Some(Ty::Applied(..)))
        {
            return;
        }
        if let [Ty::Applied(_, args)] = &method.params[index..]
            && let Ty::Variable(TypeVar::Signature(name), _) = &method.result
            && args.contains(&method.result)
            && let Some(binding) = self.bindings.get_mut(name)
            && Some(&*binding) == site.target
        {
            *binding = Ty::Extends(Box::new(binding.clone()));
        }
    }

    fn upper_variable(
        output: &Ty,
        site: Inference<'_>,
        bindings: &HashMap<String, Ty>,
    ) -> Option<String> {
        if let Ty::Variable(TypeVar::Signature(name), _) = output {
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
        let result = Bounds::result(output, target);
        result
            .upper
            .into_iter()
            .map(|(name, _)| name)
            .find(|n| !result.equal.contains_key(n))
    }

    /// The target and earlier arguments can supply equality constraints
    /// for a dependent bound. Preserve a variable if an invariant use in a
    /// later operand can still constrain it (§18.5.2.2). Do not replace
    /// unresolved recursive bounds with Object.
    fn dependent_bounds(&self, later: &[Ty]) -> Option<Variables<'_>> {
        let mut bindings = self.bindings.clone();
        let open = open_variables(self.scope, &self.variables, |_| true);
        for arg in later.iter().flat_map(Ty::arguments) {
            if let Ty::Variable(TypeVar::Signature(name), _) = arg
                && let Some(var) = open.get(name)
            {
                bindings.entry(name.clone()).or_insert_with(|| var.clone());
            }
        }
        for (_, bounds) in &self.method.variables {
            if bounds
                .iter()
                .any(|ty| ty.any_parameter(|name| !bindings.contains_key(name)))
            {
                return None;
            }
        }
        Some(self.method.bounds(&bindings))
    }
}

impl MethodType {
    /// Direct bounds U <: T connect input and output variables in both
    /// directions (Infer.GraphSolver). Visit each edge at most twice.
    fn input_dependency(&self, open: &HashMap<String, Ty>, result: &Ty, inputs: &[Ty]) -> bool {
        if result.shares_variable(inputs) {
            return true;
        }
        if open.len() < 2 {
            return false;
        }
        let mut edges = HashMap::<_, Vec<_>>::new();
        for (name, bounds) in &self.variables {
            if let Some(Ty::Variable(from, _)) = open.get(name) {
                for bound in bounds {
                    if let Ty::Variable(TypeVar::Signature(name), _) = bound
                        && let Some(Ty::Variable(to, _)) = open.get(name)
                    {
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

    /// Keep a single free result variable open when examining the
    /// arguments of a nested invocation (JLS §18.5.2.1).
    pub(crate) fn free_inputs(&self, scope: InferenceScope) -> Option<Vec<Ty>> {
        let [(name, bounds)] = self.variables.as_slice() else {
            return None;
        };
        if !matches!(bounds.as_slice(), [Ty::Class(n)] if n == "java/lang/Object")
            || !matches!(&self.result, Ty::Variable(TypeVar::Signature(n), _) if n == name)
        {
            return None;
        }
        let open = open_variables(scope, &self.bounds(&HashMap::new()), |_| true);
        Some(self.parameters(&open))
    }

    /// A single method variable occurs as the sole invariant type argument
    /// of the last parameter and as the result. Earlier inputs must be closed.
    pub(crate) fn projected_parameter(&self, arity: usize) -> Option<&Ty> {
        let [(name, bounds)] = self.variables.as_slice() else {
            return None;
        };
        let (formal, earlier) = self.params.split_last()?;
        if arity != self.params.len()
            || earlier
                .iter()
                .chain(bounds)
                .any(|ty| ty.any_variable(|_| true))
            || !matches!(&self.result, Ty::Variable(TypeVar::Signature(n), _) if n == name)
            || !matches!(formal.arguments(), [arg] if arg == &self.result)
        {
            return None;
        }
        Some(formal)
    }
}

fn open_variables(
    scope: InferenceScope,
    variables: &Variables<'_>,
    open: impl Fn(&str) -> bool,
) -> HashMap<String, Ty> {
    let mut bindings = HashMap::new();
    for (slot, (name, bounds)) in variables.iter().enumerate() {
        if let [bound] = &bounds[..]
            && let Some(owner) = bound.class_name()
            && open(name)
        {
            bindings.insert(
                (*name).into(),
                Ty::Variable(
                    TypeVar::Inference(InferenceVar { scope, slot }),
                    owner.into(),
                ),
            );
        }
    }
    bindings
}

/// One view of the candidate's formal types with inference variables
/// left open. Input constraints are kept separately on the candidate.
pub(crate) struct OpenMethod {
    pub(super) declaration: Arc<MethodType>,
    pub(crate) scope: InferenceScope,
    pub(crate) params: Vec<Ty>,
    throws: Vec<Ty>,
}

impl OpenMethod {
    pub(crate) fn parameter(&self, index: usize, target: &Ty) -> Option<Ty> {
        if !matches!(target, Ty::Class(_) | Ty::Applied(..) | Ty::Array(_)) {
            return None;
        }
        let mut open = target.clone();
        open.substitute_functional(self.params.get(index)?, None);
        (open != *target).then_some(open)
    }

    /// A direct return T adds an upper bound only. An invariant argument
    /// of the result can supply an equality before lower bounds are solved.
    pub(crate) fn equalities(&self, target: Option<&Ty>) -> HashMap<InferenceVar, Ty> {
        if let Some(target @ Ty::Applied(..)) = target
            && matches!(self.declaration.result, Ty::Applied(..) | Ty::Inner(..))
        {
            let mut equal = Bounds::result(&self.declaration.result, target).equal;
            return self
                .declaration
                .variables
                .iter()
                .enumerate()
                .filter_map(|(slot, (name, _))| {
                    equal.remove(name).map(|ty| {
                        (
                            InferenceVar {
                                scope: self.scope,
                                slot,
                            },
                            ty,
                        )
                    })
                })
                .collect();
        }
        HashMap::new()
    }
}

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
    bindings: HashMap<InferenceVar, (Ty, usize)>,
}

impl FunctionalTargets {
    pub(crate) fn new(
        params: Vec<Ty>,
        method: Option<OpenMethod>,
        results: Vec<Option<usize>>,
    ) -> Self {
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
        if let Some(method) = method
            && params.iter().enumerate().any(shared)
        {
            formals = method.params;
            if !results.is_empty() {
                throws = method.throws;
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
                if let Ty::Variable(TypeVar::Inference(name), bound) = pattern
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
                Ty::Variable(TypeVar::Inference(name), _) => {
                    self.bindings
                        .entry(*name)
                        .or_insert_with(|| (value.clone(), i));
                }
                Ty::Applied(owner, nested) if value.class_name() == Some(owner) => {
                    for (key, val) in nested.iter().zip(value.arguments()) {
                        if let Ty::Variable(TypeVar::Inference(name), _) = key {
                            self.bindings
                                .entry(*name)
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
    /// Diamond opens the declaring class variables for a constructor.
    /// Build a view over the constructor's type without synthesizing a
    /// new JVM signature or mutating the declaration.
    pub(crate) fn open_method(
        &mut self,
        owner: &str,
        signature: Option<&str>,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Option<OpenMethod>> {
        let Some(sig) = signature.filter(|_| site.explicit.is_empty()) else {
            return Ok(None);
        };
        let mut method = self.method_type(sig, at)?;
        if method.variables.is_empty() {
            if !site.diamond || !site.receiver.contains(&Ty::Wildcard) {
                return Ok(None);
            }
            let class = self.get(owner, at)?.signature.as_deref().at(at)?;
            let variables = Signature::new(class).symbolic_variables().at(at)?;
            method = Arc::new(MethodType {
                variables,
                params: method.params.clone(),
                result: method.result.clone(),
                throws: method.throws.clone(),
            });
        }
        let scope = site.deferred_scope.at(at)?;
        let bindings = open_variables(scope, &method.bounds(&HashMap::new()), |_| true);
        let params = method.parameters(&bindings);
        let throws = method
            .throws
            .iter()
            .filter_map(|ty| match ty {
                Ty::Variable(TypeVar::Signature(name), _) => bindings.get(name).cloned(),
                _ => None,
            })
            .collect();
        Ok(Some(OpenMethod {
            declaration: method,
            scope,
            params,
            throws,
        }))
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

    /// A SAM input depending on an earlier output forces resolution of
    /// that output before attributing the later operand (§18.5.2.2).
    /// Two independent suppliers of the same variable can still widen it.
    fn consumes_result(
        &mut self,
        later: &[Ty],
        bindings: &HashMap<String, Ty>,
        result: &Ty,
        at: Node<'_>,
    ) -> bool {
        for param in later {
            let mut param = param.clone();
            param.instantiate(bindings, None);
            if param.arguments().contains(result) {
                return self.functional_input(&param, result, at);
            }
        }
        false
    }

    pub(super) fn open_result(
        &mut self,
        owner: &str,
        context: &InferenceContext<'_>,
        index: usize,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Option<OpenResult>> {
        let variables = &context.variables;
        let method = context.method;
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
                && let Some(bounds) = context.dependent_bounds(&method.params[index + 1..])
            {
                resolved = bounds;
                vars = &resolved;
            }
        }
        self.functional_result(context, index, vars, site, at)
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
        context: &InferenceContext<'_>,
        slot: usize,
        variables: &Variables<'_>,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Option<OpenResult>> {
        let bindings = &context.bindings;
        let inputs = context.method;
        let parameter = &inputs.params[slot];
        if variables.is_empty() || !matches!(parameter, Ty::Applied(..)) {
            return Ok(None);
        }
        // A direct invocation result R gives R <: target. The target
        // guides diamond inference, but a supplier can still narrow R.
        let upper = InferenceContext::upper_variable(&inputs.result, site, bindings);
        if upper.is_none()
            && variables
                .iter()
                .all(|(name, _)| bindings.contains_key(*name))
        {
            return Ok(None);
        }
        let open = open_variables(context.scope, variables, |name| {
            !bindings.contains_key(name) || upper.as_deref() == Some(name)
        });
        let mut formal = parameter.clone();
        formal.instantiate(&open, None);
        let Ty::Applied(owner, args) = &formal else {
            return Ok(None);
        };
        let Some((index, method)) = self.descriptor_result(owner, at)? else {
            return Ok(None);
        };
        let Some(result) = args.get(index) else {
            return Ok(None);
        };
        let later = &inputs.params[slot + 1..];
        let shared = |name: &str| later.iter().any(|t| t.any_parameter(|n| n == name));
        // Both Function<A,R> and Function<A,? extends R> can infer R
        // from the boxed body result. Only a free variable can do so.
        let nested_result = match result {
            Ty::Extends(inner) => inner.as_ref(),
            other => other,
        };
        // In IntFunction<T[]> the descriptor depends on the inferred
        // component type. Preserve its array rank during attribution.
        if let Ty::Array(component) = nested_result
            && let Ty::Variable(TypeVar::Inference(id), bound) = &**component
            && id.scope == context.scope
            && let Some(&(var, _)) = variables.get(id.slot)
            && !bindings.contains_key(var)
            && !inputs.repeated(var)
        {
            let array = Ty::Array(Box::new(Ty::Class(bound.clone())));
            return Ok(Some(OpenResult {
                index,
                provisional: Ty::Extends(Box::new(array)),
                instantiate: true,
            }));
        }
        if let Ty::Variable(TypeVar::Inference(id), bound) = nested_result
            && id.scope == context.scope
            && let Some(&(var, _)) = variables.get(id.slot)
            && (site.functional == FunctionalOperand::Reference
                || bound == "java/lang/Object"
                || nested_result.exception_bound()
                || result == nested_result && shared(var))
            && args.iter().filter(|arg| *arg == result).count() == 1
        {
            let consumed = shared(var) && self.consumes_result(later, &open, nested_result, at);
            let unique = !inputs.repeated(var);
            let provisional = match bindings.get(var) {
                Some(ty) if unique => ty.clone(),
                Some(ty @ Ty::Applied(..)) if consumed => ty.clone(),
                Some(_) => return Ok(None),
                None if site.functional == FunctionalOperand::Reference => {
                    variables[id.slot].1.first().at(at)?.clone()
                }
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
            && let [Ty::Variable(TypeVar::Inference(id), bound)] = &nested[..]
            && bound == "java/lang/Object"
            && id.scope == context.scope
            && let Some(&(var, _)) = variables.get(id.slot)
            && !bindings.contains_key(var)
            && !shared(var)
        {
            let method = method.clone();
            let descriptor = self.function_type(&formal, &method, at)?;
            if inputs.input_dependency(&open, nested_result, &descriptor.parameters) {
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
