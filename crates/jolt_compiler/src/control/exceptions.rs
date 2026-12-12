//! Checked exception flow (JLS §§11.2.2, 11.2.3). Collect a try body's
//! exceptions before attributing its catches. Only propagate the uncaught
//! types if the finally block can complete normally.

use super::Handler;
use crate::{
    Node, Required, Result,
    body::Body,
    error,
    symbols::{MethodLookup, Symbols},
    types::Ty,
    unsupported,
};
use jolt_classfile::access;
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::HashSet;

/// Keep the first throw site per type in evaluation order. Repeated rethrows
/// of one catch parameter must not multiply the flow set at each nesting.
#[derive(Default)]
pub(super) struct Effects<'s> {
    seen: HashSet<String>,
    thrown: Vec<(Ty, Node<'s>)>,
}

pub(crate) struct Catch<'s> {
    pub name: &'s str,
    /// Extra intersection constraints for casts of a multi-catch variable.
    pub alternatives: Vec<Ty>,
    /// None for a parameter assigned anywhere in the catch body. An empty
    /// set means a rethrow can propagate only unchecked exceptions.
    precise: Option<Vec<Ty>>,
}

impl<'s> Body<'s, '_, '_> {
    pub(crate) fn throw_stmt(&mut self, t: j::ThrowStatement<'s>) -> Result<bool> {
        let at = t.syntax();
        let mut expr = t.expression().at(at)?;
        let ty = self.expr(expr)?;
        if !self
            .symbols
            .assignable(&ty, &Ty::Class("java/lang/Throwable".into()), at)?
        {
            return Err(error(at, "throw requires a Throwable"));
        }
        while let j::Expression::ParenthesizedExpression(p) = expr {
            expr = p.expression().at(at)?;
        }
        if let j::Expression::NameExpression(n) = expr
            && let name = self.class.unit.text(n.identifier().at(at)?)
            && let Some(catch) = self.control.catches.iter().find(|catch| catch.name == name)
            && let Some(precise) = catch.precise.clone()
        {
            for exception in precise {
                self.escape(exception, at)?;
            }
        } else {
            self.check_throw(&ty, at)?;
        }
        self.code.emit(jolt_classfile::Op::AThrow);
        Ok(false)
    }

    pub(crate) fn unchecked(&mut self, ty: &Ty, at: Node<'_>) -> Result<bool> {
        Ok(*ty == Ty::Null
            || self
                .symbols
                .assignable(ty, &Ty::Class("java/lang/RuntimeException".into()), at)?
            || self
                .symbols
                .assignable(ty, &Ty::Class("java/lang/Error".into()), at)?)
    }

    pub(crate) fn check_throw(&mut self, ty: &Ty, at: Node<'s>) -> Result<()> {
        if !self.unchecked(ty, at)? {
            self.escape(ty.clone(), at)?;
        }
        Ok(())
    }

    fn escape(&mut self, ty: Ty, at: Node<'s>) -> Result<()> {
        if let Some(effects) = &mut self.control.exceptions {
            if effects.seen.insert(ty.signature()) {
                effects.thrown.push((ty, at));
            }
            return Ok(());
        }
        for (i, declared) in self.method.member.exceptions.iter().enumerate() {
            let erased;
            let allowed = if let Some(typed) = self.method.generic_throws.get(i) {
                typed
            } else {
                erased = Ty::Class(declared.clone());
                &erased
            };
            if self.symbols.assignable(&ty, allowed, at)? {
                if matches!(
                    self.method.body,
                    crate::declarations::Implementation::Lambda(_)
                ) {
                    self.control.lambda.thrown.push(ty);
                }
                return Ok(());
            }
        }
        Err(error(at, format!("unreported exception {ty}")))
    }

    /// `AutoCloseable` can be a secondary bound of a resource type, as
    /// in `T extends Readable & AutoCloseable`. Check the whole intersection.
    pub(super) fn check_close(&mut self, ty: Ty, at: Node<'s>) -> Result<()> {
        let auto = Ty::Class("java/lang/AutoCloseable".into());
        let mut bounds = vec![ty];
        let mut visited = HashSet::new();
        let mut thrown: Option<Vec<Ty>> = None;
        let mut budget = 4096;
        while let Some(ty) = bounds.pop() {
            if let Ty::Variable(name, _) = &ty
                && let Some(list) =
                    crate::generics::variable(name, at).and_then(j::TypeParameter::bounds)
                && visited.insert(name.clone())
            {
                for bound in crate::generics::bounds(list)? {
                    bounds.push(self.symbols.ty(self.class.unit, bound)?);
                }
                continue;
            }
            if ty == Ty::Null || !self.symbols.assignable(&ty, &auto, at)? {
                continue;
            }
            let close = self
                .symbols
                .method(&self.class.name, ty.class_name().at(at)?, "close", &[], at)?
                .method;
            let allowed =
                self.symbols
                    .effective_throws(&ty, &close.owner, &close.member, vec![], at)?;
            thrown = Some(match thrown {
                None => allowed,
                Some(types) => self
                    .symbols
                    .intersect_throws(&types, &allowed, &mut budget, at)?,
            });
        }
        for exception in thrown.ok_or_else(|| error(at, "resource must be AutoCloseable"))? {
            self.check_throw(&exception, at)?;
        }
        Ok(())
    }

    pub(super) fn propagate(&mut self, effects: Effects<'s>) -> Result<()> {
        for (ty, at) in effects.thrown {
            self.escape(ty, at)?;
        }
        Ok(())
    }

    pub(super) fn distribute(
        &mut self,
        effects: Effects<'s>,
        handlers: &mut [Handler],
    ) -> Result<()> {
        for (ty, at) in effects.thrown {
            let mut caught = false;
            for h in &mut *handlers {
                if self.symbols.assignable(&ty, &h.ty, at)? {
                    // A later, broader handler is legal (javac warns). The
                    // narrower handler alone can rethrow this exact type.
                    h.used = true;
                    if !caught {
                        h.precise.push(ty.clone());
                        caught = true;
                    }
                } else if !caught && self.symbols.assignable(&h.ty, &ty, at)? {
                    // A thrown supertype may reach this catch and still
                    // escape it. The parameter narrows to the caught type.
                    h.used = true;
                    if !self.unchecked(&h.ty, at)? {
                        h.precise.push(h.ty.clone());
                    }
                }
            }
            if !caught {
                self.escape(ty, at)?;
            }
        }
        Ok(())
    }

    pub(super) fn enter_catch(
        &mut self,
        name: &'s str,
        handlers: &[Handler],
        is_final: bool,
        body: j::Block<'s>,
    ) {
        // Effective finality covers the whole body, including assignments
        // after a conditional rethrow. A catch parameter cannot be shadowed
        // by another local in that scope. Nested classes have a new scope.
        let precise = (is_final || !self.writes_parameter(body, name)).then(|| {
            handlers
                .iter()
                .flat_map(|h| h.precise.iter().cloned())
                .collect()
        });
        self.control.catches.push(Catch {
            name,
            alternatives: handlers.iter().map(|h| h.ty.clone()).collect(),
            precise,
        });
    }

    fn writes_parameter(&self, body: j::Block<'s>, name: &str) -> bool {
        let mut stack = vec![body.syntax()];
        while let Some(node) = stack.pop() {
            if j::ClassBody::cast(node).is_some() {
                continue;
            }
            if let Some(assignment) = j::AssignmentExpression::cast(node)
                && let Some(left) = assignment.left()
            {
                let mut lhs = left.syntax();
                while let Some(inner) = j::ParenthesizedExpression::cast(lhs)
                    .and_then(j::ParenthesizedExpression::expression)
                {
                    lhs = inner.syntax();
                }
                if let Some(token) =
                    j::NameExpression::cast(lhs).and_then(j::NameExpression::identifier)
                    && self.class.unit.text(token) == name
                {
                    return true;
                }
            }
            stack.extend(
                node.children()
                    .filter_map(jolt_syntax::SyntaxElement::as_node),
            );
        }
        false
    }
}

impl Symbols<'_> {
    /// The throws clause of inherited abstract methods is the intersection
    /// of the declarations, after substitution (JLS §§9.9, 15.12.2.5).
    /// Each pair contributes its narrower type when the types are related.
    pub(crate) fn effective_throws(
        &mut self,
        receiver: &Ty,
        owner: &str,
        method: &Member,
        specialized: Vec<Ty>,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        let mut thrown = if specialized.is_empty() {
            self.member_exceptions(receiver, owner, method, at)?
        } else {
            specialized
        };
        if thrown.is_empty()
            || method.access & access::ABSTRACT == 0
            || receiver.class_name() == Some(owner)
        {
            return Ok(thrown);
        }
        let lookup = MethodLookup::Type(receiver.class_name().at(at)?);
        let mut budget = 4096usize;
        for other in self.candidates(lookup, &method.name, at)? {
            if other.owner == owner
                || other.member.access & access::ABSTRACT == 0
                || crate::validate::key(&other.member) != crate::validate::key(method)
            {
                continue;
            }
            let allowed = self.member_exceptions(receiver, &other.owner, &other.member, at)?;
            thrown = self.intersect_throws(&thrown, &allowed, &mut budget, at)?;
            if thrown.is_empty() {
                break;
            }
        }
        Ok(thrown)
    }

    pub(crate) fn intersect_throws(
        &mut self,
        thrown: &[Ty],
        allowed: &[Ty],
        budget: &mut usize,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        *budget = budget
            .checked_sub(thrown.len().saturating_mul(allowed.len()))
            .ok_or_else(|| unsupported(at, "complex inherited throws clause"))?;
        let mut intersection = vec![];
        let mut seen = HashSet::new();
        for a in thrown {
            for b in allowed {
                let narrower = if self.assignable(a, b, at)? {
                    a
                } else if self.assignable(b, a, at)? {
                    b
                } else {
                    continue;
                };
                if seen.insert(narrower.signature()) {
                    intersection.push(narrower.clone());
                }
            }
        }
        Ok(intersection)
    }
}
