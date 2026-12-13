//! Reference conversions, reference equality and instanceof (JLS §§4.5,
//! 5.1.6, 5.5, 15.20.2, 15.21.3).
use super::{Node, Result, Symbols, Ty, error, unsupported};
use jolt_classfile::{Kind, access};
use std::collections::{HashMap, HashSet};

impl Symbols<'_> {
    pub(crate) fn check_cast(&mut self, from: &Ty, to: &Ty, at: Node<'_>) -> Result<()> {
        if self.castable(from, to, at)? {
            Ok(())
        } else {
            Err(error(at, format!("incompatible types {from} and {to}")))
        }
    }

    pub(crate) fn castable(&mut self, from: &Ty, to: &Ty, at: Node<'_>) -> Result<bool> {
        // Each pair of upper bounds may expose more common supertypes.
        // Bound this expansion independently of signature parsing limits.
        let mut check = Overlap {
            symbols: self,
            at,
            remaining: 256,
        };
        Ok(from.kind() == Kind::Ref && to.kind() == Kind::Ref && check.possible(from, to, 0)?)
    }
}

struct Overlap<'a, 's, 'p> {
    symbols: &'a mut Symbols<'p>,
    at: Node<'s>,
    remaining: usize,
}

impl Overlap<'_, '_, '_> {
    fn possible(&mut self, mut left: &Ty, mut right: &Ty, depth: usize) -> Result<bool> {
        let at = self.at;
        if depth >= 32 || self.remaining == 0 {
            return Err(unsupported(at, "complex generic cast"));
        }
        self.remaining -= 1;
        while let (Ty::Array(a), Ty::Array(b)) = (left, right) {
            left = a;
            right = b;
        }
        if left == right {
            return Ok(true);
        }
        if left.kind() != Kind::Ref || right.kind() != Kind::Ref {
            return Ok(false);
        }
        if self.symbols.assignable(left, right, at)? || self.symbols.assignable(right, left, at)? {
            return Ok(true);
        }
        if let Ty::Variable(_, bound) = left {
            return self.possible(&Ty::Class(bound.clone()), right, depth + 1);
        }
        if let Ty::Variable(_, bound) = right {
            return self.possible(left, &Ty::Class(bound.clone()), depth + 1);
        }
        let (Some(a), Some(b)) = (left.class_name(), right.class_name()) else {
            return Ok(false);
        };
        if a == b {
            if let (Some(x), Some(y)) = (left.enclosing_type(), right.enclosing_type())
                && !self.possible(x, y, depth + 1)?
            {
                return Ok(false);
            }
            return self.arguments(left.arguments(), right.arguments(), depth);
        }
        if self.symbols.hierarchy(a, at, |c| c.name == b)? {
            let args = self.symbols.supertype_arguments(left, b, at)?;
            return self.arguments(&args, right.arguments(), depth);
        }
        if self.symbols.hierarchy(b, at, |c| c.name == a)? {
            let args = self.symbols.supertype_arguments(right, a, at)?;
            return self.arguments(left.arguments(), &args, depth);
        }
        let flags = self.symbols.get(a, at)?.access | self.symbols.get(b, at)?.access;
        if flags & access::INTERFACE == 0
            || flags & access::FINAL != 0
            || !crate::sealed::can_overlap(self.symbols, a, b, at)?
        {
            return Ok(false);
        }
        // Raw types erase the constraints along their inheritance path.
        if self.symbols.raw_receiver(a, left.arguments(), at)?
            || self.symbols.raw_receiver(b, right.arguments(), at)?
        {
            return Ok(true);
        }
        // Even unrelated interfaces cannot inherit distinct invocations of
        // the same generic ancestor, e.g. List<Integer> and Set<Number>.
        let mut ancestors = HashSet::new();
        self.symbols.hierarchy(a, at, |c| {
            if c.signature.as_deref().is_some_and(|s| s.starts_with('<')) {
                ancestors.insert(c.name.clone());
            }
            false
        })?;
        if ancestors.is_empty() {
            return Ok(true);
        }
        let mut common = vec![];
        self.symbols.hierarchy(b, at, |c| {
            if ancestors.contains(&c.name) {
                common.push(c.name.clone());
            }
            false
        })?;
        for name in common {
            self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or_else(|| unsupported(at, "complex generic cast"))?;
            let x = self.symbols.supertype_arguments(left, &name, at)?;
            let y = self.symbols.supertype_arguments(right, &name, at)?;
            if !self.arguments(&x, &y, depth)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn lower_fits(&mut self, lower: &Ty, upper: &Ty, depth: usize) -> Result<bool> {
        if let Ty::Variable(_, bound) = lower {
            self.possible(&Ty::Class(bound.clone()), upper, depth + 1)
        } else if lower.class_name() == upper.class_name()
            && upper
                .arguments()
                .iter()
                .any(|t| matches!(t, Ty::Variable(..)))
        {
            // B<X> may overlap B<A> for some X even though neither is
            // assignment-compatible with the other (JLS §4.5).
            self.possible(lower, upper, depth + 1)
        } else {
            self.symbols.assignable(lower, upper, self.at)
        }
    }

    fn arguments(&mut self, left: &[Ty], right: &[Ty], depth: usize) -> Result<bool> {
        // A raw projection imposes no constraint on its argument list.
        for (x, y) in left.iter().zip(right) {
            if x == y || unbounded(x) || unbounded(y) {
                continue;
            }
            let compatible = match (range(x), range(y)) {
                (Range::Upper(a), Range::Upper(b)) => self.possible(&a, &b, depth + 1)?,
                (Range::Upper(upper), Range::Exact(lower) | Range::Lower(lower))
                | (Range::Exact(lower) | Range::Lower(lower), Range::Upper(upper)) => {
                    self.lower_fits(lower, &upper, depth)?
                }
                (Range::Lower(_), Range::Lower(_)) => true,
                (Range::Lower(lower), Range::Exact(upper))
                | (Range::Exact(upper), Range::Lower(lower)) => {
                    self.lower_fits(lower, upper, depth)?
                }
                (Range::Exact(a), Range::Exact(b)) => equivalent(a, b),
            };
            if !compatible {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

enum Range<'a> {
    Exact(&'a Ty),
    Lower(&'a Ty),
    Upper(Ty),
}

fn range(arg: &Ty) -> Range<'_> {
    match arg {
        Ty::Super(bound) => Range::Lower(bound),
        Ty::Extends(bound) => match bound.as_ref().clone().read_type() {
            Ty::Variable(_, owner) => Range::Upper(Ty::Class(owner)),
            ty => Range::Upper(ty),
        },
        Ty::Variable(_, bound) => Range::Upper(Ty::Class(bound.clone())),
        other => Range::Exact(other),
    }
}

fn unbounded(arg: &Ty) -> bool {
    matches!(arg, Ty::Wildcard)
        || matches!(arg, Ty::Extends(upper) if matches!(&**upper, Ty::Wildcard)
            || upper.class_name() == Some("java/lang/Object") && !matches!(&**upper, Ty::Variable(..)))
}

/// Nested type arguments stay invariant. The spellings ? and ? extends
/// Object still denote the same type, including after substitution.
fn equivalent(left: &Ty, right: &Ty) -> bool {
    match (left, right) {
        (Ty::Array(a), Ty::Array(b)) | (Ty::Super(a), Ty::Super(b)) => equivalent(a, b),
        (Ty::Applied(a, x), Ty::Applied(b, y)) => {
            a == b && x.len() == y.len() && x.iter().zip(y).all(|(x, y)| equivalent(x, y))
        }
        _ => left == right || unbounded(left) && unbounded(right),
    }
}

impl Symbols<'_> {
    /// The VM can test an erasure, but it cannot test the arguments of a
    /// parameterized type. The source must already guarantee them (JLS §15.20.2).
    pub(crate) fn checked_test(
        &mut self,
        mut source: &Ty,
        mut target: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        while let (Ty::Array(a), Ty::Array(b)) = (source, target) {
            source = a;
            target = b;
        }
        if source == target || target.reifiable() {
            return Ok(true);
        }
        let (Some(a), Some(b)) = (source.class_name(), target.class_name()) else {
            return Ok(false);
        };
        if matches!(target, Ty::Variable(..)) {
            return Ok(false);
        }
        if self.widening(source, target, at, false)? {
            // A raw receiver can lack the entire enclosing instantiation.
            return Ok(target.enclosing_type().is_none_or(Ty::reifiable)
                || self
                    .supertype(source, b, at)?
                    .is_some_and(|t| t.enclosing_type().is_some()));
        }
        let Some(projected) = self.supertype(target, a, at)? else {
            return Ok(false);
        };
        if projected.reifiable() || !self.widening(source, &projected, at, false)? {
            return Ok(false);
        }

        // Include the parameters of every enclosing type. An inner class
        // may pass them to a supertype directly, nested in a type argument,
        // or through the supertype's enclosing instance. Each non-wildcard
        // argument must survive projection to the source (JLS §5.1.6.2).
        let mut markers = target.clone();
        let mut constrained = vec![];
        let mut cursor = &mut markers;
        loop {
            let (args, owner) = match cursor {
                Ty::Applied(_, args) => (args, None),
                Ty::Inner(_, inner) => (&mut inner.arguments, Some(&mut inner.owner)),
                _ => break,
            };
            for arg in args {
                let index = constrained.len();
                constrained.push(unbounded(arg));
                *arg = Ty::Variable(index.to_string(), String::new());
            }
            let Some(next) = owner else { break };
            cursor = next;
        }
        let Some(projected) = self.supertype(&markers, a, at)? else {
            return Ok(false);
        };
        let mut pending = vec![&projected];
        while let Some(ty) = pending.pop() {
            match ty {
                Ty::Variable(name, _) => {
                    if let Some(slot) = name
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| constrained.get_mut(i))
                    {
                        *slot = true;
                    }
                }
                Ty::Array(inner) | Ty::Extends(inner) | Ty::Super(inner) => pending.push(inner),
                _ => {
                    pending.extend(ty.arguments());
                    pending.extend(ty.enclosing_type());
                }
            }
        }
        Ok(constrained.into_iter().all(|seen| seen))
    }

    /// A multi-catch variable has the least upper bound of the alternatives
    /// (JLS §§4.10.4, 14.20). For each shared generic interface, equal
    /// arguments are invariant. Distinct arguments imply an upper wildcard
    /// bounded by all their common erased supertypes.
    pub(crate) fn check_catch_cast(
        &mut self,
        alternatives: &[Ty],
        target: &Ty,
        at: Node<'_>,
    ) -> Result<()> {
        let Some(owner) = target.class_name() else {
            return Ok(());
        };
        // Each alternative can project every argument into a different
        // type hierarchy. Bound the product before allocating projections.
        if alternatives.len().saturating_mul(target.arguments().len()) > 256 {
            return Err(unsupported(at, "complex multi-catch cast"));
        }
        let mut projections = Vec::with_capacity(alternatives.len());
        for ty in alternatives {
            let args = self.supertype_arguments(ty, owner, at)?;
            if args.len() != target.arguments().len() {
                return Ok(());
            }
            projections.push(args);
        }
        let Some(first) = projections.first() else {
            return Ok(());
        };
        for (index, arg) in target.arguments().iter().enumerate() {
            let initial = &first[index];
            if projections.iter().all(|args| args[index] == *initial) {
                let mut check = Overlap {
                    symbols: self,
                    at,
                    remaining: 256,
                };
                if !check.arguments(std::slice::from_ref(initial), std::slice::from_ref(arg), 0)? {
                    return Err(error(at, "incompatible multi-catch cast"));
                }
            } else if let (Some(name), Range::Exact(required) | Range::Lower(required)) =
                (initial.class_name(), range(arg))
            {
                // Count each ancestor at most once per alternative. Walk
                // each hierarchy once, even for diamond inheritance.
                let mut upper = HashMap::new();
                self.hierarchy(name, at, |c| {
                    upper.insert(c.name.clone(), 1);
                    false
                })?;
                for other in &projections[1..] {
                    let Some(name) = other[index].class_name() else {
                        break;
                    };
                    self.hierarchy(name, at, |c| {
                        if let Some(count) = upper.get_mut(&c.name) {
                            *count += 1;
                        }
                        false
                    })?;
                }
                if let Some(name) = required.class_name() {
                    self.hierarchy(name, at, |c| {
                        upper.remove(&c.name);
                        false
                    })?;
                } else if matches!(required, Ty::Array(_)) {
                    upper.remove("java/lang/Object");
                    upper.remove("java/lang/Cloneable");
                    upper.remove("java/io/Serializable");
                }
                if upper.values().any(|count| *count == projections.len()) {
                    return Err(error(
                        at,
                        format!("incompatible multi-catch cast to {target}"),
                    ));
                }
            }
        }
        Ok(())
    }
}

impl Ty {
    /// The runtime retains all information needed to test this type (JLS §4.7).
    pub(crate) fn reifiable(&self) -> bool {
        let mut ty = self;
        while let Ty::Array(t) = ty {
            ty = t;
        }
        !matches!(ty, Ty::Variable(..))
            && ty.arguments().iter().all(unbounded)
            && ty.enclosing_type().is_none_or(Self::reifiable)
    }
}
