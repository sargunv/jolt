/*
 * Copyright (c) 2015, 2024, Oracle and/or its affiliates. All rights reserved.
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

//! `ArgumentAttr` and `Infer.PartiallyInferredMethodType`. A nested invocation
//! contributes bounds to its enclosing candidate before it has a target.
//! Only constraints reachable through its return type cross that boundary.
use super::{
    Bounds, Inference, MethodType, Operands, ProvisionalBindings, Signature, Unbound,
    functional::open_variables,
};
use crate::{
    Node, Result,
    symbols::{Resolved, Symbols},
    types::{InferenceScope, InferenceVar, Ty, TypeVar},
};
use jolt_classfile::access;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// Bound the work shared by the entire speculative argument tree. Account
/// for every substitution and propagated edge, including repeated variables
/// in a single result. Exhaustion abandons the whole speculative context.
pub(crate) struct ArgumentWork {
    expressions: usize,
    remaining: usize,
    pub(crate) captures: HashMap<jolt_syntax::NodeId, (Ty, Ty)>,
}

impl ArgumentWork {
    pub(crate) fn new() -> Self {
        Self {
            expressions: 256,
            remaining: 65_536,
            captures: HashMap::new(),
        }
    }

    pub(crate) fn visit(&mut self, at: Node<'_>) -> Result<()> {
        self.expressions = self
            .expressions
            .checked_sub(1)
            .ok_or_else(|| crate::unsupported(at, "too many deferred arguments"))?;
        Ok(())
    }

    fn charge(&mut self, ty: &Ty, at: Node<'_>) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(ty.signature().len())
            .ok_or_else(|| crate::unsupported(at, "deferred bounds too large"))?;
        Ok(())
    }

    fn substitute(
        &mut self,
        ty: &mut Ty,
        bindings: &HashMap<String, Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let mut status = Ok(());
        ty.any_parameter(|key| {
            if let Some(value) = bindings.get(key) {
                status = self.charge(value, at);
            }
            status.is_err()
        });
        status?;
        ty.substitute(bindings, None, Unbound::Preserve);
        Ok(())
    }
}

/// A selected candidate's targets, shared by all its deferred operands.
pub(crate) struct ArgumentPlan {
    method: Arc<MethodType>,
    spread: Option<usize>,
    bindings: ProvisionalBindings,
    inputs: Vec<InferenceVar>,
}

impl ArgumentPlan {
    pub(crate) fn target(&self, index: usize, diamond: bool) -> Option<Ty> {
        let ty = self
            .bindings
            .instantiate(parameter(&self.method, self.spread, index), diamond);
        (!matches!(&ty, Ty::Class(name) if name == "java/lang/Object")).then_some(ty)
    }

    pub(crate) fn inputs(&self) -> HashMap<InferenceVar, Ty> {
        self.inputs
            .iter()
            .filter_map(|&id| {
                let (name, _) = &self.method.variables[id.slot];
                self.bindings.direct.get(name).map(|ty| (id, ty.clone()))
            })
            .collect()
    }
}

fn parameter(method: &MethodType, spread: Option<usize>, index: usize) -> &Ty {
    if let Some(start) = spread
        && index >= start
        && let Ty::Array(component) = &method.params[start]
    {
        component
    } else {
        &method.params[index]
    }
}

pub(crate) struct PartialInvocation {
    method: Arc<MethodType>,
    bounds: Bounds,
    scope: InferenceScope,
    open: Option<HashMap<String, Ty>>,
    spread: Option<usize>,
    pending: HashSet<String>,
}

impl Symbols<'_> {
    pub(crate) fn partial_invocation(
        &mut self,
        candidate: &Resolved,
        arity: usize,
        scope: InferenceScope,
        at: Node<'_>,
    ) -> Result<Option<PartialInvocation>> {
        let method = if candidate.member.name == "<init>" {
            // Resolve.findDiamond uses the class variables followed by the
            // constructor variables and returns the parameterized class.
            let Some(class) = self.get(&candidate.owner, at)?.signature.as_deref() else {
                return Ok(None);
            };
            let Some(mut variables) = Signature::new(class).symbolic_variables() else {
                return Ok(None);
            };
            if variables.is_empty() {
                return Ok(None);
            }
            let result = self.generic_declaration(&candidate.owner, at)?;
            let sig = candidate
                .member
                .signature
                .as_ref()
                .unwrap_or(&candidate.member.descriptor);
            let constructor = self.method_type(sig, at)?;
            if variables
                .iter()
                .any(|(name, _)| constructor.variables.iter().any(|(local, _)| local == name))
            {
                // A single symbolic signature cannot bind both declarations.
                return Ok(None);
            }
            variables.extend_from_slice(&constructor.variables);
            Arc::new(MethodType {
                variables,
                params: constructor.params.clone(),
                result,
                throws: constructor.throws.clone(),
            })
        } else {
            let Some(sig) = candidate
                .member
                .signature
                .as_deref()
                .filter(|s| s.starts_with('<'))
            else {
                return Ok(None);
            };
            self.method_type(sig, at)?
        };
        let count = method.params.len();
        let spread = if candidate.member.access & access::VARARGS != 0 {
            // Fixed arity can still win when the last argument is an array.
            if !matches!(method.params.last(), Some(Ty::Array(_)))
                || arity == count
                || arity < count - 1
            {
                return Ok(None);
            }
            Some(count - 1)
        } else if arity == count {
            None
        } else {
            return Ok(None);
        };
        Ok(Some(PartialInvocation {
            method,
            bounds: Bounds::default(),
            scope,
            open: None,
            spread,
            pending: HashSet::new(),
        }))
    }
}

impl PartialInvocation {
    /// A bound A <: T cannot fix T while another argument R <: T
    /// has free variables in R. A proper upper bound or equality can
    /// still constrain both calls.
    pub(crate) fn unresolved(&mut self, index: usize) {
        if let Ty::Variable(TypeVar::Signature(name), _) = self.parameter(index) {
            self.pending.insert(name.clone());
        }
    }

    pub(crate) fn prepare(
        mut self,
        symbols: &mut Symbols<'_>,
        owner: &str,
        candidate: &Resolved,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Option<ArgumentPlan>> {
        if self.pending.is_empty()
            && self.bounds.equal.is_empty()
            && self.bounds.lower.is_empty()
            && self.bounds.upper.is_empty()
        {
            return Ok(None);
        }
        self.bounds
            .lower
            .retain(|(name, _)| !self.pending.contains(name));
        let Some(member) = symbols.invocation_member(owner, candidate, site, at)? else {
            return Ok(None);
        };
        let site = member.site(Inference {
            deferred_scope: Some(self.scope),
            ..site
        });
        let inputs = self
            .method
            .variables
            .iter()
            .enumerate()
            .filter_map(|(slot, (name, _))| {
                (self.bounds.equal.contains_key(name)
                    || self.bounds.lower.iter().any(|(key, _)| key == name))
                .then_some(InferenceVar {
                    scope: self.scope,
                    slot,
                })
            })
            .collect();
        let mut context = symbols.infer_candidate(
            &candidate.owner,
            &self.method,
            site,
            Operands::Partial(self.bounds),
            at,
        )?;
        if context.variables.len() > 1 {
            context.variables = self.method.bounds(&context.bindings);
        }
        Ok(Some(ArgumentPlan {
            bindings: symbols.provisional_bindings(context, site, at)?,
            method: self.method,
            spread: self.spread,
            inputs,
        }))
    }

    fn parameter(&self, index: usize) -> &Ty {
        parameter(&self.method, self.spread, index)
    }

    pub(crate) fn depends_on_input(&self, index: usize) -> bool {
        self.parameter(index)
            .any_parameter(|name| self.method.variables.iter().any(|(n, _)| n == name))
    }

    pub(crate) fn open_parameter(&mut self, index: usize) -> Ty {
        let mut parameter = self.parameter(index).clone();
        let open = self.open.get_or_insert_with(|| {
            open_variables(self.scope, &self.method.bounds(&HashMap::new()), |_| true)
        });
        parameter.instantiate(open, None);
        parameter
    }

    fn variable(&self, id: InferenceVar) -> Option<&str> {
        if id.scope != self.scope {
            return None;
        }
        Some(&self.method.variables.get(id.slot)?.0)
    }

    pub(crate) fn lambda_result(&mut self, id: InferenceVar, ty: Ty) {
        if let Some(name) = self.variable(id) {
            self.bounds.lower.push((name.into(), ty));
        }
    }

    pub(crate) fn reference_input(&mut self, id: InferenceVar, ty: Ty) {
        if let Some(name) = self.variable(id) {
            if let Some(wrapper) = ty.wrapper() {
                self.bounds
                    .equal
                    .entry(name.into())
                    .or_insert_with(|| Ty::Class(wrapper.into()));
            } else {
                self.bounds.upper.push((name.into(), ty));
            }
        }
    }

    pub(crate) fn argument(
        &mut self,
        symbols: &mut Symbols<'_>,
        index: usize,
        actual: &Ty,
        at: Node<'_>,
    ) -> Result<()> {
        let formal = parameter(&self.method, self.spread, index);
        self.bounds.argument_at(symbols, formal, actual, at)
    }

    /// A direct return variable passes each lower bound on to the outer
    /// formal. If the result instead mentions it in an invariant position,
    /// both variable slots have the same bounds (JLS §§18.2.3, 18.5.2.1).
    pub(crate) fn connect(
        &mut self,
        symbols: &mut Symbols<'_>,
        index: usize,
        inner: &Self,
        work: &mut ArgumentWork,
        at: Node<'_>,
    ) -> Result<()> {
        let mut result = inner.method.result.clone();
        work.substitute(&mut result, &inner.bounds.equal, at)?;
        if let Ty::Variable(TypeVar::Signature(name), _) = &result {
            if inner.pending.contains(name) {
                self.unresolved(index);
            }
            for (key, value) in &inner.bounds.lower {
                if key == name {
                    work.charge(value, at)?;
                    self.argument(symbols, index, value, at)?;
                }
            }
            return Ok(());
        }
        if result.any_parameter(|_| true) && matches!(self.parameter(index), Ty::Variable(..)) {
            // A standalone lower bound for the enclosing variable is
            // available when all slots in the nested result have evidence.
            let mut lower = HashMap::new();
            for (key, ty) in &inner.bounds.lower {
                let joined = match lower.get(key) {
                    None => ty.clone(),
                    Some(prev) => symbols.join_reference(prev, ty, at)?,
                };
                lower.insert(key.clone(), joined);
            }
            work.substitute(&mut result, &lower, at)?;
            if result.any_parameter(|_| true) {
                self.unresolved(index);
            }
        }
        let formal = self.parameter(index);
        let mut links = Bounds::default();
        links.argument_at(symbols, formal, &result, at)?;
        self.bounds
            .incorporate_result(links, &inner.bounds, work, at)
    }
}

impl Bounds {
    fn incorporate_result(
        &mut self,
        links: Self,
        inner: &Self,
        work: &mut ArgumentWork,
        at: Node<'_>,
    ) -> Result<()> {
        // Equality imports both directions. Subtyping imports just one.
        // Coalesce repeated edges before traversing the inner bounds.
        let mut lower = links.lower;
        let mut upper = links.upper;
        for (name, value) in links.equal {
            if matches!(value, Ty::Variable(TypeVar::Signature(_), _)) {
                lower.push((name.clone(), value.clone()));
                upper.push((name, value));
            } else if !value.any_parameter(|_| true) {
                self.equal.entry(name).or_insert(value);
            }
        }
        for (target, source, edges) in [
            (&mut self.lower, &inner.lower, lower),
            (&mut self.upper, &inner.upper, upper),
        ] {
            let mut seen = HashSet::new();
            for (name, value) in &edges {
                if let Ty::Variable(TypeVar::Signature(key), _) = value {
                    if seen.insert((name, key)) {
                        for (var, ty) in source {
                            if key == var {
                                work.charge(ty, at)?;
                                target.push((name.clone(), ty.clone()));
                            }
                        }
                    }
                } else if !value.any_parameter(|_| true) {
                    work.charge(value, at)?;
                    target.push((name.clone(), value.clone()));
                }
            }
        }
        Ok(())
    }
}
