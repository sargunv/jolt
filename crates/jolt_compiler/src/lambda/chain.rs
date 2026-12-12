//! Chains of calls through zero-argument functions. A direct return
//! projection transports one type up the chain. A fully typed lambda
//! without local captures can be emitted after its caller returns.
use super::Functional;
use crate::{
    Required, Result,
    body::{Body, LambdaContext},
    declarations::{Implementation, Method},
    expression::Receiver,
    item,
    symbols::{MethodLookup, Symbols},
    types::Ty,
};
use jolt_classfile::access;
use jolt_java_syntax::{self as j, Expression as E};
use jolt_syntax::AstNode;

pub(super) struct Child<'s> {
    method: Method<'s>,
    depth: usize,
}

fn unqualified(
    call: j::MethodInvocationExpression<'_>,
) -> Option<j::UnqualifiedMethodInvocation<'_>> {
    let j::MethodInvocationFormSyntax::UnqualifiedMethodInvocation(m) = call.form()? else {
        return None;
    };
    m.type_arguments().is_none().then_some(m)
}

fn supplier_body(l: j::LambdaExpression<'_>) -> Option<E<'_>> {
    if l.parameters()?.elements().next().is_some() {
        return None;
    }
    E::cast(l.body()?.syntax())
}

impl<'s> Body<'s, '_, '_> {
    /// Every overload must project the same invariant parameter, e.g.
    /// `<T> T invoke(Key key, Factory<T> factory)`. No sibling argument
    /// can constrain T. Applicability and bounds are still checked at
    /// each call once the result of its lambda is available.
    fn supplier_type(
        &mut self,
        name: &str,
        arity: usize,
        at: crate::Node<'s>,
    ) -> Result<Option<String>> {
        let owner = &self.class.name;
        if !matches!(
            self.symbols
                .lexical_method(self.class.unit, owner, name, at)?,
            Receiver::Implicit
        ) {
            return Ok(None);
        }
        let mut factory = None;
        for candidate in self
            .symbols
            .candidates(MethodLookup::Type(owner), name, at)?
        {
            let member = candidate.member;
            if member.access & access::VARARGS != 0 {
                return Ok(None);
            }
            if Ty::method(&member.descriptor, at)?.0.len() != arity {
                continue;
            }
            let Some(param) = member
                .signature
                .as_deref()
                .and_then(|s| Symbols::projected_parameter(s, arity))
            else {
                return Ok(None);
            };
            let Some(interface) = param.class_name() else {
                return Ok(None);
            };
            if let Some(previous) = &factory {
                if previous != interface {
                    return Ok(None);
                }
            } else {
                let Ok(sam) = self.symbols.functional(&param, at) else {
                    return Ok(None);
                };
                if !sam.parameters.is_empty()
                    || sam.result != param.arguments()[0]
                    || !sam.bounds.is_empty()
                {
                    return Ok(None);
                }
                factory = Some(interface.to_owned());
            }
        }
        Ok(factory)
    }

    /// Follow only the final argument and never descend into a second
    /// branch. Cache the same concrete lower bound at all visited calls.
    pub(super) fn supplier_result(
        &mut self,
        mut call: j::MethodInvocationExpression<'s>,
    ) -> Result<Option<Ty>> {
        let mut nodes = vec![];
        let result = loop {
            let at = call.syntax();
            if let Some(ty) = self.lambdas.projections.get(&at.id()) {
                break ty.clone();
            }
            if nodes.len() == super::MAX_LAMBDA_DEPTH {
                return Ok(None);
            }
            let Some(m) = unqualified(call) else {
                return Ok(None);
            };
            let name = self
                .class
                .unit
                .text(m.name().at(at)?.element().first_token().at(at)?);
            let Some(args) = m.arguments().and_then(j::ArgumentList::arguments) else {
                return Ok(None);
            };
            let Some((index, tail)) = args.elements().filter_map(item).enumerate().last() else {
                return Ok(None);
            };
            let Some(factory) = self.supplier_type(name, index + 1, at)? else {
                return Ok(None);
            };
            nodes.push(at.id());
            if let E::LambdaExpression(l) = tail {
                let Some(value) = supplier_body(l) else {
                    return Ok(None);
                };
                if let E::MethodInvocationExpression(next) = value {
                    call = next;
                    continue;
                }
                let Some(ty @ Ty::Class(_)) = self.ordinary_bound(value)? else {
                    return Ok(None);
                };
                break ty;
            }
            let Some(ty) = self.ordinary_bound(tail)? else {
                return Ok(None);
            };
            let [element @ Ty::Class(_)] = ty.arguments() else {
                return Ok(None);
            };
            if ty.class_name() != Some(&factory) {
                return Ok(None);
            }
            break element.clone();
        };
        for node in nodes {
            self.lambdas.projections.insert(node, result.clone());
        }
        Ok(Some(result))
    }

    /// Reserve the single pending slot only for a tail lambda. Its
    /// parent cannot need another body or derive a signature from it
    /// before returning. Keep serializable and early receivers eager.
    pub(super) fn independent_child(
        &mut self,
        expr: j::LambdaExpression<'s>,
        sam: &Functional,
        target: &Ty,
    ) -> Result<Option<Ty>> {
        if self.early_receiver()
            || sam.serializable
            || !sam.parameters.is_empty()
            || self.symbols.local_types.has_bindings()
            || self.lambdas.pending.is_some()
        {
            return Ok(None);
        }
        let Implementation::Lambda(parent) = self.method.body else {
            return Ok(None);
        };
        let Some(E::MethodInvocationExpression(parent)) = supplier_body(parent) else {
            return Ok(None);
        };
        let Some(E::LambdaExpression(tail)) = unqualified(parent)
            .and_then(j::UnqualifiedMethodInvocation::arguments)
            .and_then(j::ArgumentList::arguments)
            .and_then(|l| l.elements().filter_map(item).last())
        else {
            return Ok(None);
        };
        if tail.syntax() != expr.syntax() {
            return Ok(None);
        }
        let Some(E::MethodInvocationExpression(call)) = supplier_body(expr) else {
            return Ok(None);
        };
        let Some(m) = unqualified(call) else {
            return Ok(None);
        };
        let at = expr.syntax();
        if self
            .symbols
            .lambda_throws_slot(target, &sam.method, at)?
            .is_some()
        {
            return Ok(None);
        }
        // Receiver capture normally depends on the generated code. Here
        // every possible target must agree that the receiver is needed.
        if !self.is_static() {
            let name = self
                .class
                .unit
                .text(m.name().at(at)?.element().first_token().at(at)?);
            let methods =
                self.symbols
                    .candidates(MethodLookup::Type(&self.class.name), name, at)?;
            if methods.is_empty()
                || methods
                    .iter()
                    .any(|m| m.member.access & access::STATIC != 0)
            {
                return Ok(None);
            }
        }
        if !sam.result.infer_lambda_result(target) {
            return Ok(Some(target.clone()));
        }
        let Some(result) = self.lambdas.projections.get(&call.syntax().id()) else {
            return Ok(None);
        };
        self.symbols
            .refine_lambda_result(target, &sam.method, result.clone(), at)
    }

    pub(super) fn queue_child(
        &mut self,
        sam: Functional,
        method: Method<'s>,
        name: String,
    ) -> Result<()> {
        let at = method.node;
        let captures = if self.is_static() {
            String::new()
        } else {
            self.load_this(at)?;
            format!("L{};", self.class.name)
        };
        self.bind_lambda(sam, &method, name, &captures)?;
        self.lambdas.pending = Some(Box::new(Child {
            method,
            depth: self.lambdas.depth + 1,
        }));
        Ok(())
    }

    pub(super) fn finish_children(&mut self) -> Result<()> {
        let start = self.lambdas.methods.len();
        while let Some(child) = self.lambdas.pending.take() {
            let prev = std::mem::replace(&mut self.lambdas.depth, child.depth);
            let method = child.method;
            let result = Body::compile(
                self.class,
                &method,
                self.symbols,
                self.lambdas,
                self.initializing,
                Some(LambdaContext {
                    captures: &[],
                    constants: &[],
                    enclosing: &self.locals,
                    parent: self.lambda_context.as_ref(),
                    infer_result: false,
                    finals: self.lambda_context.map_or(&self.finals, |c| c.finals),
                    early: false,
                }),
            );
            self.lambdas.depth = prev;
            self.lambdas
                .methods
                .push((method.member, result?.0.at(method.node)?, vec![]));
        }
        // An iterative tail chain visits parents first. Restore recursive
        // completion order before the class emits the synthetic methods.
        self.lambdas.methods[start..].reverse();
        Ok(())
    }
}
