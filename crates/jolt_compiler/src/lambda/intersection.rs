//! JLS §§4.9, 9.8, 9.9 and 15.16. An intersection induces one interface.
//! Its abstract contract can depend on defaults supplied by another bound.
use super::Functional;
use crate::{
    Node, Required, Result,
    body::Body,
    error,
    expression::functional_operand,
    item,
    symbols::Symbols,
    types::Ty,
    unsupported,
    validate::{erased_parameters, same_parameters},
};
use jolt_classfile::{Kind, TypeTarget, access};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::HashSet;

impl<'s> Body<'s, '_, '_> {
    pub(crate) fn intersection_cast(
        &mut self,
        types: j::IntersectionType<'s>,
        mut operand: j::Expression<'s>,
        at: Node<'s>,
    ) -> Result<Ty> {
        let mut syntax = vec![types.first_type().at(at)?];
        syntax.extend(types.remaining_types().at(at)?.elements().filter_map(item));
        let mut bounds = Vec::with_capacity(syntax.len());
        let mut seen = HashSet::new();
        for &ty in &syntax {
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
        let target = self.symbols.intersection(bounds.clone());
        while let j::Expression::ParenthesizedExpression(p) = operand {
            operand = p.expression().at(at)?;
        }
        let functional = functional_operand(operand);
        if functional {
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
        } else {
            self.symbols
                .intersection_contracts(bounds.clone(), false, at)?;
            let from = self.expr(operand)?;
            let source = self.cast_bound(&from, at)?;
            for bound in &bounds {
                self.check_catch_cast(operand, bound, at)?;
                if source.kind() == Kind::Ref {
                    self.symbols.check_cast(&source, bound, at)?;
                } else if !self.symbols.convertible(&source, bound, at)? {
                    return Err(error(at, format!("invalid cast from {from} to {bound}")));
                }
            }
            from.adapt(&target, &mut self.code);
            // Check the secondary interfaces first, leaving the erased
            // first bound on the stack for the verifier.
            for bound in &bounds[1..] {
                self.code.checkcast(bound.class_name().at(at)?);
            }
        }
        let annotated = self.class.unit.lexical.annotated.contains(&at.id());
        if annotated {
            for (index, ty) in syntax.into_iter().enumerate() {
                self.annotate_type(at, ty, TypeTarget::Cast(index))?;
            }
        }
        // The metafactory implements every interface by construction.
        if !functional || annotated {
            self.code.checkcast(target.class_name().at(at)?);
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
        if bounds.len() > 1 && bounds.iter().any(|t| !t.arguments().is_empty()) {
            let declarations = bounds
                .iter()
                .map(|ty| Ok(self.implicit_type(ty.class_name().at(at)?)))
                .collect::<Result<Vec<_>>>()?;
            self.intersection_contracts(declarations, true, at)?;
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
        interfaces.retain(|name| *name != sam.interface);
        sam.markers = interfaces;
        let mut seen = HashSet::new();
        seen.insert(sam.method.descriptor.clone());
        sam.bridges = descriptors
            .into_iter()
            .filter(|d| seen.insert(d.clone()))
            .collect();
        Ok(sam)
    }
}
