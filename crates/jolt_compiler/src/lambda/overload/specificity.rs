//! JLS §§15.12.2.5 and 18.5.4. Only the rival invocation's variables
//! are inferred. Its generic SAM parameters are universally quantified
//! and must never escape into an invocation-level binding.
use super::Functional;
use crate::{Node, Result, symbols::Symbols, types::Ty, unsupported};
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Constraints {
    equal: HashMap<String, Ty>,
}

fn mentions(ty: &Ty, prefix: &str) -> bool {
    match ty {
        Ty::Variable(name, _) => name.starts_with(prefix),
        Ty::Array(t) | Ty::Extends(t) | Ty::Super(t) => mentions(t, prefix),
        _ => {
            ty.arguments().iter().any(|t| mentions(t, prefix))
                || ty.enclosing_type().is_some_and(|t| mentions(t, prefix))
        }
    }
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
                || a.iter().any(|t| mentions(t, "#sam:")) && b.iter().any(|t| mentions(t, "#inv:"))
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
            if mentions(bound, "#sam:") && mentions(b, "#inv:")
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
        if let Ty::Variable(name, _) = right
            && name.starts_with("#inv:")
        {
            return self
                .equal
                .entry(name.clone())
                .or_insert_with(|| left.clone())
                == left;
        }
        if left == right {
            return true;
        }
        match (left, right) {
            (Ty::Variable(x, _), Ty::Variable(y, _)) => x == y && x.starts_with("#sam:"),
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
        if !mentions(b, "#inv:") {
            return symbols.assignable(a, b, at);
        }
        if mentions(a, "#sam:") {
            return Ok(false);
        }
        if let Ty::Variable(name, _) = b {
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
