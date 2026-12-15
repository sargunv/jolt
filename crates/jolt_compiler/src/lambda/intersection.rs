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

//! JLS §§4.9, 9.8, 9.9 and 15.16. An intersection induces one interface.
//! Its abstract contract can depend on defaults supplied by another bound.
use super::Functional;
use crate::{
    Node, Required, Result,
    body::Body,
    diagnostic::{self, Detail},
    error,
    expression::functional_operand,
    item,
    symbols::Symbols,
    types::Ty,
    unsupported,
    validate::{erased_parameters, same_parameters},
};
use jolt_classfile::{Kind, TypeTarget, access};
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::HashSet;

/// A generic descriptor can merge several inherited throws clauses.
/// Retain the declarations through overload resolution, once per target.
pub(super) struct MergedThrows {
    declaration: Ty,
    contracts: Vec<(String, Member)>,
}

impl MergedThrows {
    /// Types.mergeDescriptors substitutes the target in the parameters
    /// and result, but retains the throws intersection of the declaration.
    fn declared(
        &self,
        symbols: &mut Symbols<'_>,
        budget: &mut usize,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        let mut contracts = self.contracts.iter();
        let (owner, method) = contracts.next().at(at)?;
        let mut thrown = symbols.member_exceptions(&self.declaration, owner, method, at)?;
        for (owner, method) in contracts {
            if thrown.is_empty() {
                break;
            }
            let allowed = symbols.member_exceptions(&self.declaration, owner, method, at)?;
            thrown = symbols.intersect_throws(&thrown, &allowed, budget, at)?;
        }
        Ok(thrown)
    }
}

/// The final coercions depend on the expected type, which a method
/// reference obtains only after selecting the declaration to invoke.
pub(super) struct IntersectionCast<'s> {
    pub(super) target: Ty,
    erased: Ty,
    syntax: Vec<j::Type<'s>>,
    at: Node<'s>,
}

impl<'s> Body<'s, '_, '_> {
    /// Attr.setFunctionalInfo checks the synthetic implementation only
    /// after overload selection. Probing a candidate cannot issue lints.
    pub(super) fn functional_descriptor(
        &mut self,
        target: &Ty,
        at: Node<'_>,
    ) -> Result<Functional> {
        let mut sam = self.symbols.functional(target, at)?;
        let Some(merged) = sam.merged.take() else {
            return Ok(sam);
        };
        let mut budget = 4096;
        sam.throws = merged.declared(self.symbols, &mut budget, at)?;
        if !sam.throws.iter().any(|ty| matches!(ty, Ty::Variable(..))) {
            return Ok(sam);
        }
        for (owner, method) in merged.contracts {
            let allowed = self
                .symbols
                .member_exceptions(target, &owner, &method, at)?;
            budget = budget
                .checked_sub(sam.throws.len().saturating_mul(allowed.len()))
                .ok_or_else(|| unsupported(at, "complex inherited throws clause"))?;
            for exception in &sam.throws {
                let Ty::Variable(name, _) = exception else {
                    continue;
                };
                if self.unchecked(exception, at)? {
                    continue;
                }
                // Check.checkOverride tests the erased inherited clause
                // first. A target's type variable is distinct from the
                // interface declaration's variable even if named alike.
                let mut erased = false;
                let mut proper = false;
                for ty in &allowed {
                    let upper = Ty::Class(ty.class_name().at(at)?.to_owned());
                    if self.symbols.assignable(exception, &upper, at)? {
                        erased = true;
                        proper |= !matches!(ty, Ty::Variable(..));
                    }
                }
                if !erased {
                    let implementation = diagnostic::append_parameters(
                        sam.method.name.clone(),
                        &sam.method,
                        sam.parameters.iter(),
                    );
                    let (method, owner) =
                        diagnostic::symbol::member_symbol(&owner, &method, at, self.symbols);
                    return Err(error(
                        at,
                        format!("functional implementation cannot throw {name}"),
                    )
                    .with_detail(Detail::FunctionalOverrideThrows(
                        diagnostic::FunctionalOverrideThrows {
                            implementation,
                            host: self.symbols.nest_host(&self.class.name).replace('/', "."),
                            method,
                            owner,
                            exception: name.to_string(),
                        },
                    )));
                }
                if !proper {
                    diagnostic::lint::unchecked(self.class, self.symbols, at, &self.locals);
                }
            }
        }
        Ok(sam)
    }

    fn cast_bounds(&mut self, syntax: &[j::Type<'s>]) -> Result<Vec<Ty>> {
        let mut bounds = Vec::with_capacity(syntax.len());
        let mut seen = HashSet::new();
        for &ty in syntax {
            let bound = self.symbols.ty(self.class.unit, ty)?;
            let site = ty.syntax();
            let Some(name) = bound.class_name() else {
                return Err(error(site, "expected a class or interface bound"));
            };
            if matches!(bound, Ty::Variable(..)) {
                return Err(error(site, "type variable in intersection cast"));
            }
            if !bounds.is_empty() && self.symbols.get(name, site)?.access & access::INTERFACE == 0 {
                return Err(error(site, "expected an interface bound"));
            }
            if !seen.insert(name.to_owned()) {
                return Err(error(site, "repeated interface bound"));
            }
            bounds.push(bound);
        }
        Ok(bounds)
    }

    pub(crate) fn intersection_cast(
        &mut self,
        types: j::IntersectionType<'s>,
        operand: j::Expression<'s>,
        at: Node<'s>,
    ) -> Result<Ty> {
        let cast = self.prepare_intersection_cast(types, operand, at)?;
        self.finish_intersection_cast(cast, None)
    }

    pub(super) fn prepare_intersection_cast(
        &mut self,
        types: j::IntersectionType<'s>,
        operand: j::Expression<'s>,
        at: Node<'s>,
    ) -> Result<IntersectionCast<'s>> {
        let mut syntax = vec![types.first_type().at(at)?];
        syntax.extend(types.remaining_types().at(at)?.elements().filter_map(item));
        let bounds = self.cast_bounds(&syntax)?;
        let target = self.symbols.intersection(bounds.clone());
        let operand = crate::operators::unparenthesized(operand)?;
        let functional = functional_operand(operand);
        let erased = if functional {
            if matches!(
                operand,
                j::Expression::ConditionalExpression(_) | j::Expression::SwitchExpression(_)
            ) {
                return Err(error(
                    operand.syntax(),
                    "cast operand lacks a functional target",
                ));
            }
            self.expect(operand, &target)?;
            Ty::Class(
                self.symbols
                    .functional(&target, operand.syntax())?
                    .interface,
            )
        } else {
            self.symbols
                .intersection_contracts(bounds.clone(), false, at)?;
            let from = self.expr(operand)?;
            let source = self.cast_bound(&from, at)?;
            for bound in &bounds {
                self.check_catch_cast(operand, bound, at)?;
                if source.kind() == Kind::Ref {
                    self.symbols.check_cast(&source, bound, at)?;
                    if from != Ty::Null
                        && !bound.reifiable()
                        && !self.symbols.checked_test(&source, bound, at)?
                    {
                        crate::diagnostic::lint::unchecked(
                            self.class,
                            self.symbols,
                            at,
                            &self.locals,
                        );
                    }
                } else if !self.symbols.convertible(&source, bound, at)? {
                    return Err(error(at, format!("invalid cast from {from} to {bound}")));
                }
            }
            from.adapt(&target, &mut self.code);
            // Lower.boxPrimitive leaves the wrapper on the stack. Gen
            // tests the reference casts against that class.
            from.wrapper().map_or(from, |name| Ty::Class(name.into()))
        };
        Ok(IntersectionCast {
            target,
            erased,
            syntax,
            at,
        })
    }

    pub(super) fn finish_intersection_cast(
        &mut self,
        cast: IntersectionCast<'s>,
        expected: Option<&str>,
    ) -> Result<Ty> {
        let IntersectionCast {
            target,
            mut erased,
            syntax,
            at,
        } = cast;
        // TransTypes.visitTypeCast leaves the target component to the
        // final coercion, after checking the first bound.
        let bounds = self.symbols.intersection_bounds(&target).at(at)?;
        for bound in &bounds[1..] {
            let name = bound.class_name().at(at)?;
            if expected == Some(name) {
                continue;
            }
            let next = Ty::Class(name.to_owned());
            if !self.symbols.assignable(&erased, &next, at)? {
                self.code.checkcast(name);
                erased = next;
            }
        }
        if self.class.unit.lexical.annotated.contains(&at.id()) {
            for (index, ty) in syntax.into_iter().enumerate() {
                self.annotate_type(at, ty, TypeTarget::Cast(index))?;
            }
        }
        let first = target.class_name().at(at)?;
        // Gen.visitTypeCast records annotation positions even when it
        // elides the cast. Null is assignable but has no declared supertype.
        if erased == Ty::Null
            || !self
                .symbols
                .assignable(&erased, &Ty::Class(first.to_owned()), at)?
        {
            self.code.checkcast(first);
        }
        Ok(target)
    }
}

impl Symbols<'_> {
    pub(super) fn intersection_functional(
        &mut self,
        bounds: &[Ty],
        at: Node<'_>,
    ) -> Result<Functional> {
        let mut serializable = false;
        let mut interfaces = vec![];
        for bound in bounds {
            let name = bound.class_name().at(at)?;
            if name == "java/lang/Object" {
                continue;
            }
            let class = self.get(name, at)?;
            if class.access & (access::INTERFACE | access::ANNOTATION) != access::INTERFACE
                || !class.permitted_subclasses.is_empty()
            {
                return Err(error(at, format!("{name} cannot be a functional target")));
            }
            serializable |= self.hierarchy(name, at, |c| c.name == "java/io/Serializable")?;
            if name != "java/io/Serializable" {
                interfaces.push(name.to_owned());
            }
        }
        // The notional interface must be functional before its own
        // parameters are instantiated (JLS §9.8). Two unrelated methods
        // cannot become one solely through the written type arguments.
        let mut merged = None;
        if bounds.iter().any(|t| !t.arguments().is_empty()) {
            let declarations = bounds
                .iter()
                .map(|ty| Ok(self.implicit_type(ty.class_name().at(at)?)))
                .collect::<Result<Vec<_>>>()?;
            let contracts = self.intersection_contracts(declarations, true, at)?;
            if let [target] = bounds
                && contracts.len() > 1
                && contracts
                    .iter()
                    .any(|(_, m)| m.signature.as_deref().is_some_and(|s| s.contains("^T")))
            {
                let declaration = self.implicit_type(target.class_name().at(at)?);
                if !declaration.arguments().is_empty() {
                    merged = Some(Box::new(MergedThrows {
                        declaration,
                        contracts,
                    }));
                }
            }
        }
        let methods = self.intersection_contracts(bounds.to_vec(), true, at)?;
        let mut selected: Option<Functional> = None;
        let mut descriptors = vec![];
        let mut budget = 4096usize;
        for (owner, method) in methods {
            let mut declaring = None;
            for bound in bounds {
                budget = budget
                    .checked_sub(1)
                    .ok_or_else(|| unsupported(at, "complex functional intersection"))?;
                if self.hierarchy(bound.class_name().at(at)?, at, |c| c.name == owner)? {
                    declaring = Some(bound);
                    break;
                }
            }
            let mut candidate =
                self.instantiate_functional(declaring.at(at)?, (owner, method, serializable), at)?;
            descriptors.push(candidate.method.descriptor.clone());
            if let Some(current) = &mut selected {
                let thrown =
                    self.intersect_throws(&current.throws, &candidate.throws, &mut budget, at)?;
                // A raw subsignature overrides a parameterized method.
                // Only compare covariant results among declarations
                // with equivalent parameter types (§9.9).
                let keep = if same_parameters(&current.parameters, &candidate.parameters) {
                    candidate.result == current.result
                        || self.assignable(&current.result, &candidate.result, at)?
                } else {
                    erased_parameters(&current.parameters)
                };
                if keep {
                    current.throws = thrown;
                    continue;
                }
                candidate.throws = thrown;
            }
            selected = Some(candidate);
        }
        let mut sam =
            selected.ok_or_else(|| error(at, "functional target has no abstract method"))?;
        // TransTypes.visitLambda and visitReference erase an intersection
        // to its descriptor declaration, including inherited descriptors.
        if bounds.len() > 1 {
            sam.interface.clone_from(&sam.descriptor_owner);
        }
        interfaces.retain(|name| *name != sam.interface);
        sam.markers = interfaces;
        sam.merged = merged;
        let mut seen = HashSet::new();
        seen.insert(sam.method.descriptor.clone());
        sam.bridges = descriptors
            .into_iter()
            .filter(|d| seen.insert(d.clone()))
            .collect();
        Ok(sam)
    }
}
