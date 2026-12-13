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
// Modified for Jolt on 2026-12-12. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Reduction of invocation constraints (JLS §§18.2–18.4). A formal type
//! belongs to the declaration. Only occurrences in that type can name
//! variables in this inference context. Actual types are never rebound.
use super::{FunctionalOperand, Inference, ReadMode, Signature, Variables};
use crate::{Node, Required, Result, symbols::Symbols, types::Ty};
use jolt_classfile::Kind;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Bounds {
    pub equal: HashMap<String, Ty>,
    pub lower: Vec<(String, Ty)>,
    pub upper: Vec<(String, Ty)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Relation {
    Argument,
    Result,
    Equal,
    Contained,
}

impl Bounds {
    pub(super) fn argument(&mut self, formal: &Ty, actual: &Ty) {
        self.reduce(formal, actual, Relation::Argument);
    }

    /// Reduce the invocation result against its target. A bare return
    /// variable receives an upper bound. Invariant type arguments instead
    /// give equalities, except where the target contains a wildcard.
    pub(super) fn result(formal: &Ty, target: &Ty) -> Self {
        let mut bounds = Self::default();
        bounds.reduce(formal, target, Relation::Result);
        bounds
    }

    /// The same containment rules apply to an input type and a target
    /// type, with opposite subtype directions. The formal comes from a
    /// signature whose nesting depth is bounded by the decoder.
    fn reduce(&mut self, formal: &Ty, actual: &Ty, relation: Relation) {
        if *actual == Ty::Null || actual.kind() != Kind::Ref {
            return;
        }
        let result = matches!(relation, Relation::Result | Relation::Contained);
        match formal {
            Ty::Variable(name, _) => match actual {
                Ty::Wildcard => {}
                Ty::Extends(upper) if result => {
                    if !matches!(upper.as_ref(), Ty::Class(n) if n == "java/lang/Object") {
                        self.upper.push((name.clone(), *upper.clone()));
                    }
                }
                Ty::Super(lower) if result => self.lower.push((name.clone(), *lower.clone())),
                _ if relation == Relation::Argument => {
                    self.lower.push((name.clone(), actual.clone()));
                }
                _ if relation == Relation::Result => {
                    self.upper.push((name.clone(), actual.clone()));
                }
                _ => {
                    let ty = match actual {
                        Ty::Extends(t) | Ty::Super(t) => t.as_ref(),
                        t => t,
                    };
                    self.equal.entry(name.clone()).or_insert_with(|| ty.clone());
                }
            },
            Ty::Array(element) => {
                if let Ty::Array(value) = actual {
                    self.reduce(element, value, relation);
                }
            }
            Ty::Extends(bound) if !result => {
                if let Ty::Variable(name, _) = &**bound {
                    self.lower.push((name.clone(), actual.clone().read_type()));
                } else {
                    self.reduce(bound, actual, Relation::Equal);
                }
            }
            Ty::Super(bound) if !result => {
                let mut value = actual;
                while let Ty::Super(lower) = value {
                    value = lower;
                }
                if !matches!(value, Ty::Null | Ty::Wildcard | Ty::Extends(_)) {
                    if let Ty::Variable(name, _) = &**bound {
                        self.upper.push((name.clone(), value.clone()));
                    } else {
                        self.reduce(bound, value, Relation::Equal);
                    }
                }
            }
            Ty::Super(bound) | Ty::Extends(bound) => self.reduce(bound, actual, relation),
            Ty::Applied(..) | Ty::Inner(..) => {
                let actual = match actual {
                    Ty::Extends(t) if t.class_name() == formal.class_name() => t.as_ref(),
                    Ty::Super(t) if result && t.class_name() == formal.class_name() => t.as_ref(),
                    _ => actual,
                };
                let inner = if result {
                    Relation::Contained
                } else {
                    Relation::Equal
                };
                if let (Some(owner), Some(value)) =
                    (formal.enclosing_type(), actual.enclosing_type())
                {
                    self.reduce(owner, value, inner);
                }
                for (arg, value) in formal.arguments().iter().zip(actual.arguments()) {
                    self.reduce(arg, value, inner);
                }
            }
            _ => {}
        }
    }
}

/// A deferred operand asks for a provisional target. Only a complete
/// invocation can commit a lower bound as the type of a result variable.
#[derive(Clone, Copy)]
pub(super) enum Operands<'a> {
    Deferred(&'a [Ty]),
    Complete {
        args: &'a [Ty],
        spread: Option<usize>,
    },
}

pub(super) struct MethodType<'a> {
    pub params: Vec<Ty>,
    pub result: Ty,
    pub throws: &'a str,
}

impl<'a> MethodType<'a> {
    /// An input and a result within the same functional interface
    /// can be correlated just like two separate operands.
    pub(super) fn repeated(&self, name: &str) -> bool {
        let mut uses = 0;
        self.params.iter().any(|ty| {
            ty.any_variable(|key| {
                uses += usize::from(key == name);
                uses == 2
            })
        })
    }

    fn decode(parameters: &'a str, at: Node<'_>) -> Result<Self> {
        let mut reader = Signature::new(parameters);
        let params = reader.inputs(ReadMode::Preserve).at(at)?;
        let result = reader.read().at(at)?;
        Ok(Self {
            params,
            result,
            throws: reader.rest,
        })
    }
}

/// The substitution belongs to a single attempt to instantiate one
/// candidate. It is never shared with another overload or invocation.
pub(super) struct InferenceContext<'a> {
    pub bindings: HashMap<String, Ty>,
    pub unchecked: bool,
    pub variables: Variables<'a>,
    pub method: MethodType<'a>,
}

impl Symbols<'_> {
    pub(super) fn infer_candidate<'a>(
        &mut self,
        owner: &str,
        sig: &'a str,
        site: Inference<'_>,
        operands: Operands<'_>,
        at: Node<'_>,
    ) -> Result<InferenceContext<'a>> {
        let (reader, mut variables) = self.declared_method(owner, sig, site, at)?;
        let mut declared = if variables
            .iter()
            .any(|(_, b)| b.iter().any(|t| t.any_variable(|_| true)))
        {
            variables.clone()
        } else {
            Vec::new()
        };
        Self::provisional_bounds(&reader, &mut variables);
        let method = MethodType::decode(reader.rest, at)?;
        let mut context = InferenceContext {
            bindings: reader.bindings,
            method,
            variables,
            unchecked: site.unchecked,
        };
        let infer = site.explicit.is_empty() && (!context.variables.is_empty() || site.diamond);
        let mut bounds = self.reduce_arguments(&mut context, operands, infer, at)?;
        if !infer {
            return Ok(context);
        }
        // Unchecked applicability disables target inference (JLS §18.5.2).
        let mut target = if context.unchecked {
            Bounds::default()
        } else {
            self.constrain_result(&context.variables, &context.method, site, at)?
        };
        context.bindings.extend(target.equal);
        // Resolve constructs a synthetic generic constructor for diamond.
        // Its variables come from both declarations. Filter the class
        // slots by receiver substitution and method shadowing.
        let class_sig;
        let mut class_variables = Vec::new();
        if site.diamond && site.receiver.iter().any(Ty::is_wildcard) {
            class_sig = self.get(owner, at)?.signature.as_ref().at(at)?.clone();
            let mut class = Signature::new(&class_sig);
            class.mode = ReadMode::Preserve;
            let class_vars = class.declarations().at(at)?;
            for ((name, bounds), arg) in class_vars.into_iter().zip(site.receiver) {
                if !arg.is_wildcard() || context.variables.iter().any(|(n, _)| *n == name) {
                    continue;
                }
                if let Ty::Super(t) = arg {
                    target.lower.push((name.into(), *t.clone()));
                }
                declared.push((name, bounds.clone()));
                class_variables.push((name, bounds));
            }
        }
        if !context.variables.is_empty() || !class_variables.is_empty() {
            // Preserve a target lower bound through a nested expression.
            // Its operand can still supply an independent lower bound.
            let open = matches!(operands, Operands::Deferred([]))
                && site.functional == FunctionalOperand::None;
            if open {
                for (name, ty) in target.lower {
                    context
                        .bindings
                        .entry(name)
                        .or_insert_with(|| Ty::Super(Box::new(ty)));
                }
            } else {
                bounds.lower.append(&mut target.lower);
            }
            // A deferred operand may need a target before all lower
            // bounds are available. In a complete invocation the target
            // competes with other upper bounds only after EQ and LOWER.
            if matches!(operands, Operands::Deferred(_)) {
                context.bindings.extend(target.upper);
            } else {
                bounds.upper.append(&mut target.upper);
            }
            self.solve_bounds(
                &mut context,
                class_variables,
                bounds,
                &declared,
                site.nested_diamond,
                at,
            )?;
        }
        Ok(context)
    }

    fn reduce_arguments(
        &mut self,
        context: &mut InferenceContext<'_>,
        operands: Operands<'_>,
        infer: bool,
        at: Node<'_>,
    ) -> Result<Bounds> {
        let (args, spread, deferred) = match operands {
            Operands::Deferred(known) => (known, None, true),
            Operands::Complete { args, spread } => (args, spread, false),
        };
        let mut bounds = Bounds::default();
        // The same operand/formal pairs determine applicability, unchecked
        // conversion and input constraints. Each expanded argument has its
        // own constraint on the component, including mixed array ranks.
        for (index, mut actual) in args.iter().enumerate() {
            let mut formal = if let Some(start) = spread
                && index >= start
            {
                let Ty::Array(element) = context.method.params.get(start).at(at)? else {
                    return Err(crate::error(at, "invalid variable-arity signature"));
                };
                element.as_ref()
            } else if let Some(formal) = context.method.params.get(index) {
                formal
            } else if deferred {
                break;
            } else {
                return Err(crate::error(at, "invalid generic method signature"));
            };
            while let (Ty::Array(component), Ty::Array(element)) = (formal, actual) {
                formal = component;
                actual = element;
            }
            if !deferred
                && !context.unchecked
                && matches!(actual, Ty::Class(_))
                && !formal.arguments().is_empty()
                && !formal.reifiable()
                && self
                    .supertype_arguments(actual, formal.class_name().at(at)?, at)?
                    .is_empty()
            {
                context.unchecked = true;
            }
            if infer {
                let projected = self.project_constraint(formal, actual, at)?;
                bounds.argument(formal, projected.as_ref().unwrap_or(actual));
            }
        }
        Ok(bounds)
    }
}

impl Ty {
    /// Instantiate a declaration type once. A substitution is a type in
    /// the caller's scope, even if it uses the same variable spelling.
    pub(super) fn instantiate(&mut self, bindings: &HashMap<String, Ty>, actual: Option<&Ty>) {
        match self {
            Ty::Variable(name, _) => {
                *self = match actual {
                    Some(Ty::Null) => Ty::Null,
                    _ => bindings
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| Ty::Class("java/lang/Object".into())),
                };
            }
            Ty::Array(inner) => inner.instantiate(
                bindings,
                match actual {
                    Some(Ty::Array(a)) => Some(a),
                    _ => None,
                },
            ),
            Ty::Super(inner) | Ty::Extends(inner) => {
                inner.instantiate(bindings, actual);
                if let Ty::Super(t) = self
                    && let Ty::Extends(bound) | Ty::Super(bound) = &**t
                {
                    *self = Ty::Super(bound.clone());
                }
            }
            Ty::Inner(_, inner) => {
                inner
                    .owner
                    .instantiate(bindings, actual.and_then(Ty::enclosing_type));
                Self::instantiate_args(&mut inner.arguments, bindings, actual);
            }
            Ty::Applied(_, args) => Self::instantiate_args(args, bindings, actual),
            _ => {}
        }
    }

    fn instantiate_args(args: &mut [Ty], bindings: &HashMap<String, Ty>, actual: Option<&Ty>) {
        for (i, arg) in args.iter_mut().enumerate() {
            arg.instantiate(bindings, actual.and_then(|a| a.arguments().get(i)));
        }
    }
}
