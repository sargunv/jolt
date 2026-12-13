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

//! Argument evaluation and conversion. Lower a trailing chain of implicit
//! calls iteratively. Each call evaluates its earlier arguments in source
//! order, supplies the final argument's target, then resumes in reverse
//! order for overload selection. The parser bounds pending calls to its
//! expression nesting limit, independently of the Rust worker stack.

use super::{Receiver, functional_operand};
use crate::{
    Node, Required, Result,
    body::Body,
    constants::{self, Immediate},
    diagnostic::applicability::{self, Actual, Context},
    error,
    generics::{ArgumentPlan, ArgumentWork, FunctionalOperand, Inference, PartialInvocation},
    item,
    lambda::FunctionalSelection,
    symbols::{Invocation, MethodLookup, MethodSearch, Phase, Resolved},
    types::Ty,
};
use jolt_classfile::{Code, Op, access};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

/// Invocation conversions are known only after overload resolution.
enum Fragment<'s> {
    Code(Code, Option<super::Erasure>, Node<'s>),
    Immediate(Immediate, Node<'s>),
}

impl<'s> Fragment<'s> {
    fn site(&self) -> Node<'s> {
        let mut node = match self {
            Self::Code(_, _, at) | Self::Immediate(_, at) => *at,
        };
        // The overload probes see through parentheses. Lower and
        // diagnostics use the source argument including parentheses.
        while let Some(p) = node.parent().and_then(j::ParenthesizedExpression::cast) {
            node = p.syntax();
        }
        node
    }

    fn load(self, from: &Ty, to: &Ty, code: &mut Code, source: &crate::declarations::Lexical) {
        let at = self.site();
        let item = match self {
            Self::Code(fragment, _, _) => {
                code.append(fragment);
                None
            }
            Self::Immediate(item, _) => Some(item),
        };
        from.adapt_item(item, to, code, source, at);
    }
}

/// Reassemble evaluated fragments in source order after overload resolution
/// has supplied the invocation conversions and the varargs component type.
fn convert_arguments(
    source: &crate::declarations::Lexical,
    fragments: Vec<Fragment<'_>>,
    types: Vec<Ty>,
    params: Vec<Ty>,
    spread: Option<(usize, Ty)>,
    at: Node<'_>,
) -> Result<Code> {
    let mut code = Code::new();
    let fixed = spread.as_ref().map_or(types.len(), |(start, _)| *start);
    let mut values = fragments.into_iter().zip(types).zip(params);
    for ((fragment, from), to) in values.by_ref().take(fixed) {
        fragment.load(&from, &to, &mut code, source);
    }
    if let Some((_, component)) = spread {
        let length = i32::try_from(values.len()).map_err(|_| error(at, "too many arguments"))?;
        code.int(length);
        code.new_array(&component.descriptor());
        for (i, ((fragment, from), to)) in (0..length).zip(values) {
            code.emit(Op::Dup);
            code.int(i);
            fragment.load(&from, &to, &mut code, source);
            code.emit(component.array_ops().1);
        }
    }
    Ok(code)
}

struct Arguments<'s> {
    types: Vec<Ty>,
    fragments: Vec<Fragment<'s>>,
    phase: Phase,
    unchecked: bool,
    rejected: Option<Box<RejectedLambda>>,
}

/// Delay rendering until the trailing arguments have types. Keep only
/// indices for the failed candidates until the diagnostic needs their types.
struct RejectedLambda {
    argument: usize,
    method: usize,
    wrong_arity: Vec<usize>,
    deferred: bool,
    failure: crate::Error,
}

struct Implicit<'s> {
    name: &'s str,
    args: Option<j::ArgumentList<'s>>,
    at: Node<'s>,
}

type Tail<'s> = Option<(Implicit<'s>, Option<Ty>)>;

fn expressions(args: Option<j::ArgumentList<'_>>) -> Result<Vec<j::Expression<'_>>> {
    args.and_then(j::ArgumentList::arguments)
        .into_iter()
        .flat_map(j::ExpressionList::elements)
        .filter_map(item)
        .map(crate::operators::unparenthesized)
        .collect()
}

/// Substitution can double the size of a type at each call, e.g. when
/// T becomes Pair<T, T>. Bound each type passed to the next step in
/// either direction, independently of the call chain's source depth.
fn check_chain_type(ty: &Ty, at: Node<'_>) -> Result<()> {
    fn fits(mut ty: &Ty, depth: usize, mut dimensions: u8, remaining: &mut usize) -> bool {
        // Each [] consumes a type node. Count array dimensions separately
        // from generic nesting so a legal rank-255 descriptor fits.
        while let Ty::Array(inner) = ty {
            if dimensions == 0 || *remaining == 0 {
                return false;
            }
            dimensions -= 1;
            *remaining -= 1;
            ty = inner;
        }
        if depth == 0 || *remaining == 0 {
            return false;
        }
        *remaining -= 1;
        match ty {
            Ty::Super(inner) | Ty::Extends(inner) => fits(inner, depth - 1, dimensions, remaining),
            Ty::Applied(..) | Ty::Inner(..) => ty
                .enclosing_type()
                .into_iter()
                .chain(ty.arguments())
                .all(|child| fits(child, depth - 1, dimensions, remaining)),
            _ => true,
        }
    }
    if fits(ty, 64, 255, &mut 4096) {
        Ok(())
    } else {
        Err(crate::unsupported(
            at,
            "nested invocation type expansion exceeds compiler limit",
        ))
    }
}

impl<'s> Body<'s, '_, '_> {
    /// For a nested call with a free result variable, select the outer
    /// overload before instantiating the result. The null type is the
    /// lower bound of every reference type. Check the selected target
    /// against the upper bounds propagated from nested constructors.
    pub(super) fn deferred_target(
        &mut self,
        search: &MethodSearch<'_>,
        receiver: &[Ty],
        upper: &[Ty],
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        // Primitive arguments depend on the inferred wrapper and can
        // require unboxing. Defer that choice until attribution.
        for c in &search.methods {
            let (params, _) = Ty::method(&c.member.descriptor, at)?;
            if let [ty] = params.as_slice()
                && ty.kind() != jolt_classfile::Kind::Ref
            {
                return Ok(None);
            }
        }
        let mut call = self.symbols.resolve_overload(
            &self.class.name,
            search.clone(),
            Invocation {
                args: &[Ty::Null],
                receiver,
                enclosing: None,
                explicit: &[],
                diamond: false,
                source: None,
                first: Phase::Strict,
            },
            at,
        )?;
        if let Some(target) = call.params.last() {
            for bound in upper {
                if !self.symbols.assignable(target, bound, at)? {
                    return Ok(None);
                }
            }
        }
        Ok(call.params.pop())
    }

    fn implicit_invocation(&mut self, arg: j::Expression<'s>) -> Result<Option<Implicit<'s>>> {
        let j::Expression::MethodInvocationExpression(call) = arg else {
            return Ok(None);
        };
        let at = call.syntax();
        let Some(j::MethodInvocationFormSyntax::UnqualifiedMethodInvocation(u)) = call.form()
        else {
            return Ok(None);
        };
        if u.type_arguments().is_some() {
            return Ok(None);
        }
        let name = self
            .class
            .unit
            .text(u.name().at(at)?.element().first_token().at(at)?);
        if !matches!(
            self.symbols
                .lexical_method(self.class.unit, &self.class.name, name, at)?,
            Receiver::Implicit
        ) {
            return Ok(None);
        }
        Ok(Some(Implicit {
            name,
            args: u.arguments(),
            at,
        }))
    }

    /// Collect applicability constraints once. No receiver, argument or
    /// lambda body is emitted while an enclosing method is still open.
    fn partial_arguments(
        &mut self,
        search: &MethodSearch<'_>,
        expressions: &[j::Expression<'s>],
        site: Inference<'_>,
        at: Node<'s>,
    ) -> Option<ArgumentPlan> {
        let [method] = search.methods.as_slice() else {
            return None;
        };
        if search.name == "<init>"
            || !site.explicit.is_empty()
            || expressions.len() < 2
            || !expressions.iter().any(|arg| {
                matches!(
                    arg,
                    j::Expression::MethodInvocationExpression(_)
                        | j::Expression::ObjectCreationExpression(_)
                        | j::Expression::ConditionalExpression(_)
                        | j::Expression::SwitchExpression(_)
                )
            })
        {
            return None;
        }
        let mut partial = self
            .symbols
            .partial_invocation(method, expressions.len(), search.scope(0), at)
            .ok()??;
        let mut work = ArgumentWork::new();
        for (i, &expr) in expressions.iter().enumerate() {
            self.collect_argument(&mut partial, i, expr, &mut work)
                .ok()?;
        }
        let diamond = expressions.iter().copied().any(super::diamond_operand);
        let plan = partial
            .prepare(
                self.symbols,
                search.lookup.owner(at).ok()?,
                method,
                Inference {
                    nested_diamond: diamond,
                    ..site
                },
                at,
            )
            .ok()??;
        self.argument_captures.extend(work.captures);
        Some(plan)
    }

    fn collect_argument(
        &mut self,
        partial: &mut PartialInvocation,
        index: usize,
        expr: j::Expression<'s>,
        work: &mut ArgumentWork,
    ) -> Result<()> {
        use j::Expression as E;
        let at = expr.syntax();
        if !partial.depends_on_input(index) {
            return Ok(());
        }
        work.visit(at)?;
        let actual = match expr {
            _ if matches!(expr, E::MethodInvocationExpression(_))
                || super::diamond_operand(expr) =>
            {
                if let Some(inner) =
                    self.nested_expression(at, |body| body.partial_call(expr, work))?
                {
                    return partial.connect(self.symbols, index, &inner, work, at);
                }
                let value = if super::diamond_operand(expr) {
                    None
                } else {
                    self.ordinary_bound(expr)?
                };
                if value.is_none() {
                    partial.unresolved(index);
                }
                value
            }
            E::LambdaExpression(l) => {
                if let Some((var, ty)) =
                    self.lambda_result_bound(l, &partial.open_parameter(index))?
                {
                    partial.lambda_result(var, ty);
                }
                return Ok(());
            }
            E::MethodReferenceExpression(r) => {
                return self.reference_inputs(r, index, partial);
            }
            _ => self.ordinary_bound(expr)?,
        };
        if let Some(mut actual) = actual {
            if actual.arguments().iter().any(Ty::is_wildcard) {
                let id = at.id();
                if let Some((original, captured)) = self.argument_captures.get(&id)
                    && original == &actual
                {
                    actual.clone_from(captured);
                } else {
                    let original = actual.clone();
                    self.symbols
                        .capture_arguments(std::slice::from_mut(&mut actual), at)?;
                    work.captures.insert(id, (original, actual.clone()));
                }
            }
            partial.argument(self.symbols, index, &actual, at)?;
        }
        Ok(())
    }

    fn partial_call(
        &mut self,
        expr: j::Expression<'s>,
        work: &mut ArgumentWork,
    ) -> Result<Option<PartialInvocation>> {
        use j::{Expression as E, MethodInvocationFormSyntax as Form};
        let at = expr.syntax();
        let (owner, name, list) = match expr {
            E::ObjectCreationExpression(o)
                if o.qualifier().is_none()
                    && o.body().is_none()
                    && o.constructor_type_arguments().is_none() =>
            {
                let ty = j::Type::cast(o.r#type().at(at)?.syntax()).at(at)?;
                let allocated = self.symbols.ty(self.class.unit, ty)?;
                (
                    allocated.class_name().at(at)?.to_owned(),
                    "<init>",
                    o.arguments(),
                )
            }
            E::MethodInvocationExpression(call) => match call.form().at(at)? {
                Form::UnqualifiedMethodInvocation(_) => {
                    let Some(inner) = self.implicit_invocation(expr)? else {
                        return Ok(None);
                    };
                    (self.class.name.clone(), inner.name, inner.args)
                }
                Form::QualifiedMethodInvocation(q) if q.type_arguments().is_none() => {
                    let Some((Ty::Class(owner), true)) =
                        self.probe_receiver(q.receiver().at(at)?.syntax(), &[])?
                    else {
                        return Ok(None);
                    };
                    (
                        owner,
                        self.class
                            .unit
                            .text(q.name().at(at)?.element().first_token().at(at)?),
                        q.arguments(),
                    )
                }
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        let arguments = expressions(list)?;
        let search = self.symbols.search(MethodLookup::Type(&owner), name, at)?;
        let selected;
        let (candidate, scope) =
            if let Some(index) = self.symbols.unique_arity(&search, arguments.len(), at)? {
                (&search.methods[index], search.scope(index))
            } else {
                // Overloaded calls need an applicability decision. Only proper
                // arguments can be checked here without another target.
                let mut types = Vec::with_capacity(arguments.len());
                for &arg in &arguments {
                    if super::diamond_operand(arg) {
                        return Ok(None);
                    }
                    let Some(ty) = self.standalone(arg, &[])? else {
                        return Ok(None);
                    };
                    types.push(ty);
                }
                selected = self.symbols.resolve_overload(
                    &self.class.name,
                    search,
                    Invocation {
                        args: &types,
                        receiver: &[],
                        enclosing: None,
                        explicit: &[],
                        diamond: name == "<init>",
                        source: None,
                        first: Phase::Strict,
                    },
                    at,
                )?;
                (&selected.method, selected.deferred_scope)
            };
        let Some(mut inner) =
            self.symbols
                .partial_invocation(candidate, arguments.len(), scope, at)?
        else {
            return Ok(None);
        };
        for (i, expr) in arguments.into_iter().enumerate() {
            self.collect_argument(&mut inner, i, expr, work)?;
        }
        Ok(Some(inner))
    }

    pub(crate) fn arguments(
        &mut self,
        lookup: MethodLookup<'_>,
        name: &str,
        args: Option<j::ArgumentList<'s>>,
        site: Inference<'_>,
        at: Node<'s>,
    ) -> Result<(Resolved, Code, Ty)> {
        let search = self.symbols.search(lookup, name, at)?;
        let (mut operands, tail) = self.evaluate_arguments(&search, args, site, at)?;
        if tail.is_some() {
            self.trailing_calls(tail, &mut operands)?;
        }
        self.finish_arguments(search, operands, site, at)
    }

    fn trailing_calls(&mut self, mut tail: Tail<'s>, outer: &mut Arguments<'s>) -> Result<()> {
        let owner = &self.class.name;
        let lookup = MethodLookup::Type(owner);
        let receiver = self.symbols.implicit_arguments(owner);
        let enclosing = self.symbols.implicit_owner(owner);
        let context = Inference {
            receiver: &receiver,
            enclosing: enclosing.as_ref(),
            ..Inference::default()
        };
        let mut pending = Vec::new();
        while let Some((call, target)) = tail {
            if let Some(ty) = &target {
                check_chain_type(ty, call.at)?;
            }
            let site = Inference {
                target: target.as_ref(),
                ..context
            };
            let search = self.symbols.search(lookup, call.name, call.at)?;
            let (arguments, next) = self.evaluate_arguments(&search, call.args, site, call.at)?;
            pending.push((call, target, search, arguments));
            tail = next;
        }
        while let Some((call, target, search, arguments)) = pending.pop() {
            let site = Inference {
                target: target.as_ref(),
                ..context
            };
            let resolved = self.finish_arguments(search, arguments, site, call.at)?;
            let previous = std::mem::take(&mut self.code);
            let result =
                self.emit_call(&Receiver::Implicit, lookup, resolved, call.args, call.at)?;
            check_chain_type(&result.ty, call.at)?;
            let parent = pending
                .last_mut()
                .map_or(&mut *outer, |(_, _, _, args)| args);
            parent.types.push(result.ty);
            parent.fragments.push(Fragment::Code(
                std::mem::replace(&mut self.code, previous),
                result.erased,
                call.at,
            ));
        }
        Ok(())
    }

    fn functional_value(
        &mut self,
        arg: j::Expression<'s>,
        index: usize,
        selection: &mut FunctionalSelection,
        rejected: &mut Option<Box<RejectedLambda>>,
    ) -> Result<(Ty, bool)> {
        let selected = &mut selection.targets;
        let (target, context) = selected.target(index);
        // DeferredAttr leaves subsequent functional operands unexamined
        // once the candidate has failed. Their positions still appear in
        // the argument list, but their bodies have no target to check.
        if rejected.is_some() {
            return Ok((target, false));
        }
        match self.functional_argument(arg, target, context, selection.recovered) {
            Ok((actual, raw)) => {
                selected.refine(index, &actual);
                Ok((actual, raw))
            }
            Err(failure) => {
                let Some(deferred) =
                    crate::lambda::argument_failure(arg, &failure, selection.inferred_inputs)
                else {
                    return Err(failure);
                };
                *rejected = Some(Box::new(RejectedLambda {
                    argument: index,
                    method: selection.method,
                    wrong_arity: std::mem::take(&mut selection.wrong_arity),
                    deferred,
                    failure,
                }));
                Ok((selected.target(index).0, false))
            }
        }
    }

    fn evaluate_arguments(
        &mut self,
        search: &MethodSearch<'_>,
        args: Option<j::ArgumentList<'s>>,
        site: Inference<'_>,
        at: Node<'s>,
    ) -> Result<(Arguments<'s>, Tail<'s>)> {
        let expressions = expressions(args)?;
        let plan = self.partial_arguments(search, &expressions, site, at);

        let mut types = Vec::with_capacity(expressions.len());
        let mut fragments = Vec::with_capacity(expressions.len());
        let mut targets = None;
        let mut rejected = None;
        let mut phase = Phase::Strict;
        let mut tail = None;
        let mut unchecked = false;
        for &arg in &expressions {
            if let Some(item) = constants::immediate(self, arg)? {
                types.push(item.ty.clone());
                fragments.push(Fragment::Immediate(item, arg.syntax()));
                continue;
            }
            let outer = std::mem::take(&mut self.code);
            let nested = Inference {
                plan: plan.as_ref(),
                prior: &types,
                ..site
            };
            let value = if functional_operand(arg) {
                let selected = match &mut targets {
                    Some(targets) => targets,
                    None => targets.insert(self.functional_targets(
                        search,
                        &expressions,
                        &types,
                        Inference {
                            functional: FunctionalOperand::Lambda,
                            plan: plan.as_ref(),
                            ..site
                        },
                        at,
                    )?),
                };
                let (actual, raw) =
                    self.functional_value(arg, types.len(), selected, &mut rejected)?;
                unchecked |= raw;
                super::Operand::plain(actual)
            } else if let j::Expression::MethodInvocationExpression(call) = arg
                && let Some(j::MethodInvocationFormSyntax::QualifiedMethodInvocation(q)) =
                    call.form()
            {
                // The receiver is standalone. Evaluate it once before using
                // the called method's result class to eliminate incompatible
                // outer overloads (§15.12.2).
                self.nested_expression(call.syntax(), |body| {
                    body.qualified_call(q, call.syntax(), |body, receiver| {
                        body.argument_target(search, &expressions, Some(receiver), nested, at)
                    })
                })?
            } else if matches!(
                arg,
                j::Expression::MethodInvocationExpression(_)
                    | j::Expression::ObjectCreationExpression(_)
                    | j::Expression::ConditionalExpression(_)
                    | j::Expression::SwitchExpression(_)
            ) {
                let target = self.argument_target(search, &expressions, None, nested, at)?;
                if types.len() + 1 == expressions.len()
                    && let Some(call) = self.implicit_invocation(arg)?
                {
                    self.code = outer;
                    tail = Some((call, target));
                    break;
                }
                let (value, first) = self.poly_argument(arg, target)?;
                phase = phase.max(first);
                value
            } else {
                self.dynamic_operand(arg)?
            };
            let mut ty = value.ty;
            if !self.argument_captures.is_empty()
                && let Some((original, captured)) =
                    self.argument_captures.remove(&arg.syntax().id())
                && original == ty
            {
                ty = captured;
            }
            types.push(ty);
            fragments.push(Fragment::Code(
                std::mem::replace(&mut self.code, outer),
                value.erased,
                arg.syntax(),
            ));
        }
        Ok((
            Arguments {
                types,
                fragments,
                phase,
                unchecked,
                rejected,
            },
            tail,
        ))
    }

    #[cold]
    fn rejected_lambda(
        &mut self,
        search: &MethodSearch<'_>,
        arguments: &Arguments<'s>,
        rejected: RejectedLambda,
        site: Inference<'_>,
        at: Node<'s>,
    ) -> Result<crate::Error> {
        let owner = search.lookup.owner(at)?;
        let methods = &search.methods;
        let mut indices = rejected.wrong_arity;
        if rejected.deferred {
            indices.clear();
        }
        let position = indices.partition_point(|&i| i < rejected.method);
        indices.insert(position, rejected.method);
        methods.get(*indices.last().at(at)?).at(at)?;
        let indices = crate::symbols::rejected_methods(indices, |i| &methods[i], at, self.symbols)?;
        let mut candidates = Vec::with_capacity(indices.len());
        for i in indices {
            let method = &methods[i];
            let formals = self
                .symbols
                .diagnostic_member_parameters(owner, site, method, at)?;
            candidates.push(applicability::FunctionalCandidate {
                method,
                formals,
                wrong_arity: i != rejected.method,
            });
        }
        let actuals: Vec<_> = arguments
            .fragments
            .iter()
            .zip(&arguments.types)
            .map(|(fragment, ty)| {
                let node = fragment.site();
                if j::Expression::cast(node).is_some_and(functional_operand) {
                    Actual::Deferred(node.text_range().start())
                } else {
                    Actual::Typed(ty)
                }
            })
            .collect();
        Ok(applicability::functional(
            rejected.failure,
            at,
            candidates,
            &actuals,
            self.symbols,
            Context {
                source: self.class.unit.source,
                deferred: rejected.deferred,
                explicit: !site.explicit.is_empty(),
                argument: rejected.argument,
            },
        ))
    }

    fn resolve_arguments(
        &mut self,
        search: MethodSearch<'_>,
        arguments: &mut Arguments<'s>,
        site: Inference<'_>,
        at: Node<'s>,
    ) -> Result<(crate::symbols::Call, Vec<Ty>)> {
        let owner = search.lookup.owner(at)?;
        if let Some(rejected) = arguments.rejected.take() {
            return Err(self.rejected_lambda(&search, arguments, *rejected, site, at)?);
        }
        let types = &arguments.types;
        let site = Inference {
            unchecked: arguments.unchecked,
            ..site
        };
        let invocation = Invocation {
            args: types,
            receiver: site.receiver,
            enclosing: site.enclosing,
            explicit: site.explicit,
            diamond: site.diamond,
            source: Some(self.class.unit.source),
            first: arguments.phase,
        };
        self.symbols.with_argument_bounds(
            self.class.unit,
            types.iter().chain(site.target),
            at,
            |symbols| {
                let mut call =
                    symbols.resolve_overload(&self.class.name, search, invocation, at)?;
                let thrown = symbols
                    .specialize_call(owner, &mut call, site, types, at)
                    .map_err(|e| {
                        applicability::specialization(e, at, &call, types, site, symbols, owner)
                    })?;
                // Resolve.varargsAccessible runs in CHECK mode. Rejecting a
                // candidate earlier could pick a less specific overload.
                if let Some((_, element)) = &call.spread
                    && let Err(e) = symbols.check_reference_access(self.class.unit, element, at)
                {
                    if !matches!(
                        e.detail.as_deref(),
                        Some(crate::diagnostic::Detail::Access(_))
                    ) {
                        return Err(e);
                    }
                    return Err(applicability::inaccessible_varargs(
                        at,
                        owner,
                        &call,
                        types,
                        site,
                        symbols,
                        &self.class.name,
                    )?);
                }
                Ok((call, thrown))
            },
        )
    }

    fn finish_arguments(
        &mut self,
        search: MethodSearch<'_>,
        mut arguments: Arguments<'s>,
        site: Inference<'_>,
        at: Node<'s>,
    ) -> Result<(Resolved, Code, Ty)> {
        let owner = search.lookup.owner(at)?;
        let (call, thrown) = self.resolve_arguments(search, &mut arguments, site, at)?;
        let Arguments {
            types,
            mut fragments,
            ..
        } = arguments;
        // Candidate applicability also specializes signatures. Only
        // the selected invocation contributes an unchecked operation.
        if call.unchecked {
            crate::diagnostic::lint::unchecked(self.class, self.symbols, at, &self.locals);
        }
        let crate::symbols::Call {
            method,
            params,
            ret,
            spread,
            ..
        } = call;
        if method.recovered {
            return Ok((method, Code::default(), ret));
        }
        if !method.member.exceptions.is_empty() || !thrown.is_empty() {
            let receiver = site.receiver_type(owner);
            for exception in self.symbols.effective_throws(
                &receiver,
                &method.owner,
                &method.member,
                thrown,
                at,
            )? {
                self.check_throw(&exception, at)?;
            }
        }
        // TransTypes.visitApply uses instantiated formal parameter types.
        // Signature-polymorphic calls link the actual argument types.
        // JVMS §2.9.3. Overload resolution and checked exceptions still
        // use the declaration. The instruction instead links the original
        // operand types, with neither boxing nor a synthetic varargs array.
        let flags = access::NATIVE | access::VARARGS;
        let polymorphic = method.member.access & flags == flags
            && matches!(
                method.owner.as_str(),
                "java/lang/invoke/MethodHandle" | "java/lang/invoke/VarHandle"
            )
            && method
                .member
                .descriptor
                .starts_with("([Ljava/lang/Object;)");
        let targets = if polymorphic { &types } else { &params };
        for ((fragment, from), to) in fragments.iter_mut().zip(&types).zip(targets) {
            if let Fragment::Code(code, Some(erased), argument) = fragment
                && let Some(name) = self.coercion(from, &erased.ty, to, *argument)?
            {
                erased.checkcast(code, &name);
            }
        }
        if polymorphic {
            return self.polymorphic_call(method, ret, &types, fragments, at);
        }
        if spread.is_none()
            && method.member.access & access::VARARGS != 0
            && let (Some(actual), Some(formal @ Ty::Array(element))) = (types.last(), params.last())
            && actual.erasure() != formal.erasure()
            && self.symbols.assignable(actual, element, at)?
            && let Some(last) = fragments.last().and_then(|f| j::Expression::cast(f.site()))
        {
            // Check.checkMethod warns when a fixed-arity call's final
            // argument could also stand for one element of the array.
            crate::diagnostic::lint::inexact_call(
                self.class.unit.source,
                self.symbols,
                last,
                element,
            );
        }
        let code = convert_arguments(
            self.class.unit.lexical,
            fragments,
            types,
            params,
            spread,
            at,
        )?;
        Ok((method, code, ret))
    }

    // JVMS §2.9.3. Signature-polymorphic invocation uses a descriptor
    // formed from the actual arguments and the calling context.
    fn polymorphic_call(
        &mut self,
        mut method: Resolved,
        mut ret: Ty,
        types: &[Ty],
        fragments: Vec<Fragment<'s>>,
        at: Node<'s>,
    ) -> Result<(Resolved, Code, Ty)> {
        if ret.class_name() == Some("java/lang/Object") {
            ret = self.polymorphic_result(at)?;
        }
        let mut descriptor = String::from("(");
        let mut code = Code::new();
        let mut slots = 1;
        for (arg, fragment) in types.iter().zip(fragments) {
            slots += if arg.wide() { 2 } else { 1 };
            if slots > 255 {
                return Err(crate::error(
                    at,
                    "too many argument slots for method handle",
                ));
            }
            if *arg == Ty::Null {
                descriptor.push_str("Ljava/lang/Void;");
            } else {
                descriptor.push_str(&arg.descriptor());
            }
            fragment.load(arg, arg, &mut code, self.class.unit.lexical);
        }
        descriptor.push(')');
        descriptor.push_str(&ret.descriptor());
        method.member.descriptor = descriptor;
        Ok((method, code, ret))
    }

    /// Only a cast or statement context changes the Object result of
    /// a signature-polymorphic invocation (JLS §§15.12.3, 15.12.4.2).
    fn polymorphic_result(&mut self, at: Node<'s>) -> Result<Ty> {
        let mut context = at.parent();
        while let Some(node) = context {
            if j::ParenthesizedExpression::cast(node).is_some() {
                context = node.parent();
            } else if let Some(cast) = j::CastExpression::cast(node) {
                let ty = cast.r#type().at(at)?;
                if !matches!(ty, j::Type::IntersectionType(_)) {
                    return self.symbols.ty(self.class.unit, ty);
                }
                break;
            } else if j::ExpressionStatement::cast(node).is_some()
                || j::StatementExpressionList::cast(node).is_some()
            {
                return Ok(Ty::Void);
            } else {
                break;
            }
        }
        Ok(Ty::Class("java/lang/Object".into()))
    }
}
