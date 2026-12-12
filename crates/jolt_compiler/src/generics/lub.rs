//! Least upper bounds of reference types (JLS §4.10.4).
use crate::{Node, Required, Result, symbols::Symbols, types::Ty, unsupported};
use jolt_classfile::{Kind, access};
use std::collections::HashSet;

impl Symbols<'_> {
    /// A repeated lower bound in method inference and the arms of a
    /// standalone conditional both require a common reference type.
    pub(crate) fn join_reference(&mut self, left: &Ty, right: &Ty, at: Node<'_>) -> Result<Ty> {
        if self.widening(left, right, at, false)? {
            return Ok(right.clone());
        }
        if self.widening(right, left, at, false)? {
            return Ok(left.clone());
        }
        if let (Ty::Array(x), Ty::Array(y)) = (left, right)
            && x.kind() == Kind::Ref
            && y.kind() == Kind::Ref
        {
            return Ok(Ty::Array(Box::new(self.join_reference(x, y, at)?)));
        }

        // Compute the minimal erased candidates before projecting any
        // arguments. Every ancestor of a common candidate is also common,
        // so removing direct parents once eliminates all nonminimal ones.
        let mut common = self.ancestors(left, at)?;
        let other = self.ancestors(right, at)?;
        common.retain(|name| other.contains(name));
        let mut parents = HashSet::new();
        for name in &common {
            let c = self.get(name, at)?;
            parents.extend(c.super_name.iter().chain(&c.interfaces).cloned());
        }
        let mut candidates = vec![];
        for name in common.difference(&parents) {
            let c = self.get(name, at)?;
            candidates.push((c.access & access::INTERFACE != 0, name));
        }
        // The class bound, if present, is the erasure. Keep the order of
        // interface bounds deterministic across operands and compilations.
        candidates.sort_unstable();
        let mut bounds = Vec::with_capacity(candidates.len());
        for (_, name) in candidates {
            let bound = self.common_parameterization(left, right, name, at)?;
            bounds.push(bound);
        }
        if bounds.is_empty() {
            return Err(unsupported(at, "no common reference type"));
        }
        Ok(self.intersection(bounds))
    }

    fn ancestors(&mut self, ty: &Ty, at: Node<'_>) -> Result<HashSet<String>> {
        let mut pending = if let Some(bounds) = self.read_bounds(ty) {
            bounds
                .iter()
                .map(|t| t.class_name().at(at).map(str::to_owned))
                .collect::<Result<Vec<_>>>()?
        } else if matches!(ty, Ty::Array(_)) {
            vec!["java/lang/Cloneable".into(), "java/io/Serializable".into()]
        } else {
            vec![ty.class_name().at(at)?.to_owned()]
        };
        let mut seen = HashSet::new();
        while let Some(name) = pending.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if seen.len() > 4096 {
                return Err(unsupported(at, "common type hierarchy too large"));
            }
            let class = self.get(&name, at)?;
            pending.extend(class.super_name.iter().chain(&class.interfaces).cloned());
        }
        Ok(seen)
    }

    fn common_parameterization(
        &mut self,
        left: &Ty,
        right: &Ty,
        name: &str,
        at: Node<'_>,
    ) -> Result<Ty> {
        if !self
            .get(name, at)?
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
        {
            return Ok(Ty::Class(name.into()));
        }
        let a = self.supertype_arguments(left, name, at)?;
        let b = self.supertype_arguments(right, name, at)?;
        if a.is_empty() || b.is_empty() {
            return Ok(Ty::Class(name.into()));
        }
        // Preserve equal arguments. For differing arguments use an
        // unbounded wildcard rather than expanding recursive supertypes
        // indefinitely (Integer and Long both implement Comparable<Self>).
        let args = a
            .into_iter()
            .zip(b)
            .map(|(x, y)| if x == y { x } else { Ty::Wildcard })
            .collect();
        Ok(Ty::Applied(name.into(), args))
    }
}
