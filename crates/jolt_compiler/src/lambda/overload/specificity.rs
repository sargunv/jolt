//! JLS §§15.12.2.5 and 18.5.4. Only the rival invocation's variables
//! are inferred. Its generic SAM parameters are universally quantified
//! and must never escape into an invocation-level binding.
use super::Functional;
use crate::types::{InferenceVar, TypeVar};
use crate::{Node, Result, symbols::Symbols, types::Ty, unsupported};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Constraints {
    equal: HashMap<InferenceVar, Ty>,
}

fn descriptor(ty: &Ty) -> bool {
    ty.any_variable(|v| matches!(v, TypeVar::Descriptor(_)))
}

fn inferred(ty: &Ty) -> bool {
    ty.any_variable(|v| matches!(v, TypeVar::Inference(_)))
}

impl Constraints {
    pub(super) fn inputs(
        &mut self,
        symbols: &mut Symbols<'_>,
        captured: &Functional,
        left: &Functional,
        right: &Functional,
        at: Node<'_>,
    ) -> Result<bool> {
        if left.bounds.len() != right.bounds.len()
            || captured.bounds != left.bounds
            || left.parameters.len() != right.parameters.len()
        {
            return Ok(false);
        }
        for (a, b) in left.bounds.iter().zip(&right.bounds) {
            if a.len() != b.len()
                || a.iter().any(descriptor) && b.iter().any(inferred)
                || !self.same_bounds(a, b)
            {
                return Ok(false);
            }
        }
        for ((a, b), bound) in left
            .parameters
            .iter()
            .zip(&right.parameters)
            .zip(&captured.parameters)
        {
            if descriptor(bound) && inferred(b)
                || !self.equate(a, b)
                || a != bound && !symbols.assignable(a, bound, at)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Reordering interfaces can change a variable's erasure, but leaves
    /// the bound set unchanged. Each erasure occurs at most once (§4.4).
    fn same_bounds(&mut self, left: &[Ty], right: &[Ty]) -> bool {
        if left.len() <= 1 || left == right {
            return left.iter().zip(right).all(|(a, b)| self.equate(a, b));
        }
        let mut by_erasure: HashMap<_, _> = right.iter().map(|t| (t.class_name(), t)).collect();
        left.iter().all(|a| {
            by_erasure
                .remove(&a.class_name())
                .is_some_and(|b| self.equate(a, b))
        })
    }

    fn equate(&mut self, left: &Ty, right: &Ty) -> bool {
        if let Ty::Variable(TypeVar::Inference(name), _) = right {
            return self.equal.entry(*name).or_insert_with(|| left.clone()) == left;
        }
        if left == right {
            return true;
        }
        match (left, right) {
            (Ty::Variable(x, _), Ty::Variable(y, _)) => {
                x == y && matches!(x, TypeVar::Descriptor(_))
            }
            (Ty::Array(x), Ty::Array(y))
            | (Ty::Extends(x), Ty::Extends(y))
            | (Ty::Super(x), Ty::Super(y)) => self.equate(x, y),
            (Ty::Applied(n, x), Ty::Applied(m, y)) => {
                n == m && x.len() == y.len() && x.iter().zip(y).all(|(x, y)| self.equate(x, y))
            }
            (Ty::Inner(n, x), Ty::Inner(m, y)) => {
                n == m
                    && self.equate(&x.owner, &y.owner)
                    && x.arguments.len() == y.arguments.len()
                    && x.arguments
                        .iter()
                        .zip(&y.arguments)
                        .all(|(x, y)| self.equate(x, y))
            }
            _ => false,
        }
    }

    pub(super) fn result(
        &self,
        symbols: &mut Symbols<'_>,
        a: &Ty,
        b: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        if !inferred(b) {
            return symbols.assignable(a, b, at);
        }
        if descriptor(a) {
            return Ok(false);
        }
        if let Ty::Variable(TypeVar::Inference(name), _) = b {
            return match self.equal.get(name) {
                Some(ty) => symbols.assignable(a, ty, at),
                None => Ok(true),
            };
        }
        Err(unsupported(
            at,
            "nested generic functional result inference",
        ))
    }
}
