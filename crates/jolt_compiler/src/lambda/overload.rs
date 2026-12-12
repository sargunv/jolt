//! Potential compatibility and functional specificity (JLS §§15.12.2.1–5).
//! Resolve all functional operands together, without speculative lowering.
//! In particular a probe must never capture a variable, emit an anonymous
//! class, or evaluate a receiver a second time.
mod shape;
mod specificity;

use super::Functional;
use crate::{
    Node, Required, Result,
    body::Body,
    error,
    expression::functional_operand,
    generics::{FunctionalTargets, Inference},
    symbols::{MethodLookup, Phase, Symbols},
    types::Ty,
    unsupported,
};
use jolt_classfile::{Kind, access};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::HashMap;

use shape::Shape;

struct Choice {
    params: Vec<Ty>,
    results: Vec<Option<usize>>,
    result: Ty,
    spread: bool,
    can_spread: bool,
    generic: Option<String>,
    inputs: HashMap<String, Ty>,
}

impl Choice {
    /// Exact inputs constrain every occurrence of a method variable, including
    /// a supplier or implicitly typed lambda elsewhere in the same invocation.
    fn targets(mut self) -> FunctionalTargets {
        let Some(sig) = self.generic.as_deref().filter(|_| !self.inputs.is_empty()) else {
            return FunctionalTargets::new(self.params, self.generic, self.results);
        };
        for (i, param) in self.params.iter_mut().enumerate() {
            let Some(formal) = Symbols::functional_formal(sig, i) else {
                continue;
            };
            param.substitute_functional(&formal, Some(&self.inputs));
        }
        FunctionalTargets::new(self.params, self.generic, self.results)
    }
}

struct FunctionTypes {
    ground: Functional,
    declared: Option<Functional>,
}

struct Applicable {
    choice: Choice,
    sams: Vec<Option<FunctionTypes>>,
    phase: Phase,
}

impl Symbols<'_> {
    fn potential_targets(
        &mut self,
        caller: &str,
        lookup: MethodLookup<'_>,
        name: &str,
        expressions: &[j::Expression<'_>],
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Vec<Choice>> {
        let owner = lookup.owner(at)?;
        let arity = expressions.len();
        let mut choices = vec![];
        for method in self.candidates(lookup, name, at)? {
            if !site.explicit.is_empty()
                && let Some((n, _)) = method
                    .member
                    .signature
                    .as_deref()
                    .and_then(crate::generics::parameter_shape)
                && n != 0
                && n != site.explicit.len()
            {
                continue;
            }
            if !self.accessible(lookup.caller(caller), &method, at)? {
                continue;
            }
            let (mut params, result) =
                self.source_parameters(&method.owner, name, &method.member.descriptor, at)?;
            let varargs = method.member.access & access::VARARGS != 0;
            // A lambda cannot itself be the array argument of a fixed
            // arity call. Each trailing operand targets the component.
            let spread = varargs
                && (params.len() != arity
                    || expressions.last().is_some_and(|&e| functional_operand(e)));
            if spread {
                if params.len() > arity + 1 {
                    continue;
                }
            } else if params.len() != arity {
                continue;
            }
            let mut results = Vec::new();
            for i in 0..params.len() {
                if expressions.get(i).is_some_and(|&e| {
                    functional_operand(e) || matches!(e, j::Expression::ClassLiteralExpression(_))
                }) || spread && i + 1 == params.len()
                {
                    // An already evaluated class literal fixes Class<E> by
                    // equality. Test applicability with that binding before
                    // comparing a later lambda against competing overloads.
                    let context = if i < site.prior.len() && !spread {
                        Inference {
                            hints: site.prior,
                            ..site
                        }
                    } else {
                        site
                    };
                    let (param, result_slot) =
                        self.contextual_parameter(owner, &method, i, &params, context, at)?;
                    params[i] = param;
                    if let Some(slot) = result_slot {
                        results.resize(i + 1, None);
                        results[i] = Some(slot);
                    }
                }
            }
            if spread {
                let Some(Ty::Array(element)) = params.pop() else {
                    return Err(unsupported(at, "functional varargs signature"));
                };
                params.resize(arity, *element);
            }
            if expressions
                .iter()
                .zip(&params)
                .any(|(&e, t)| functional_operand(e) && t.kind() != Kind::Ref)
            {
                continue;
            }
            choices.push(Choice {
                params,
                results,
                result,
                spread,
                can_spread: varargs && !spread,
                inputs: HashMap::new(),
                generic: self.functional_signature(owner, method.member.signature, site, at)?,
            });
        }
        Ok(choices)
    }
}

impl<'s> Body<'s, '_, '_> {
    // A unique target needs no overload probes. Infer its inputs before
    // lowering the first functional expression, regardless of source order.
    fn unique_target(
        &mut self,
        mut choice: Choice,
        expressions: &[j::Expression<'s>],
        first: usize,
        at: Node<'_>,
    ) -> Result<FunctionalTargets> {
        if let Some(sig) = &choice.generic {
            let mut lower = HashMap::new();
            for (i, (ty, &expr)) in choice.params.iter_mut().zip(expressions).enumerate() {
                let formal = if first > 0
                    && matches!(expr, j::Expression::MethodReferenceExpression(_))
                    && ty.arguments().iter().any(|arg| arg.primitive().is_some())
                {
                    Symbols::functional_formal(sig, i).filter(|p| p.class_name() == ty.class_name())
                } else {
                    Symbols::open_functional_parameter(sig, i, ty)
                };
                let Some(open) = formal else {
                    continue;
                };
                // Class<T> pins T by equality even if its class literal
                // follows a lambda whose return type depends on T.
                if let j::Expression::ClassLiteralExpression(literal) = expr
                    && open.class_name() == Some("java/lang/Class")
                    && let [Ty::Variable(name, _)] = open.arguments()
                {
                    let actual = self
                        .symbols
                        .class_literal(self.class.unit, literal)?
                        .class_literal_argument();
                    choice.inputs.insert(name.clone(), actual);
                } else if let Ty::Variable(name, _) = open {
                    // g(Consumer<T>, T) may need the later T before an
                    // inexact reference in the first argument can resolve.
                    if i > first
                        && let Some(actual) = self.ordinary_bound(expr)?
                    {
                        let bound = match lower.get(&name) {
                            Some(prev) => self.symbols.join_reference(prev, &actual, at)?,
                            None => actual,
                        };
                        lower.insert(name, bound);
                    }
                } else if functional_operand(expr)
                    && let Some(inputs) = self.exact_inputs(expr, &open, &mut choice.inputs)?
                {
                    let inferred =
                        self.symbols
                            .infer_inputs(inputs, &open, ty, &mut choice.inputs, at)?;
                    if let Some(sam) = inferred
                        && self.symbols.unchecked_input_bounds(
                            sig,
                            &sam.parameters,
                            &choice.inputs,
                            at,
                        )?
                    {
                        crate::diagnostic::lint::unchecked(
                            self.class,
                            self.symbols,
                            at,
                            &self.locals,
                        );
                    }
                }
            }
            if !lower.is_empty() {
                self.later_inputs(&mut choice, expressions, lower, at)?;
            }
        }
        Ok(choice.targets())
    }

    /// Resolve input variables in source order (§18.5.2.2). A variable
    /// first encountered as an output can still widen when that lambda
    /// is checked, e.g. R in (Function<T,R>, Function<R,T>, R).
    fn later_inputs(
        &mut self,
        choice: &mut Choice,
        expressions: &[j::Expression<'s>],
        mut lower: HashMap<String, Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let sig = choice.generic.as_deref().at(at)?;
        for (i, (ty, &expr)) in choice.params.iter().zip(expressions).enumerate() {
            if !functional_operand(expr) || !matches!(ty, Ty::Applied(..)) {
                continue;
            }
            let Some(formal) =
                Symbols::functional_formal(sig, i).filter(|p| p.class_name() == ty.class_name())
            else {
                continue;
            };
            let sam = self.symbols.functional(&formal, at)?;
            for input in sam.parameters {
                if let Ty::Variable(name, _) = input
                    && let Some(actual) = lower.remove(&name)
                {
                    choice.inputs.entry(name).or_insert(actual);
                }
            }
            if let Ty::Variable(name, _) = sam.result {
                lower.remove(&name);
            }
            if lower.is_empty() {
                break;
            }
        }
        Ok(())
    }

    pub(crate) fn functional_targets(
        &mut self,
        lookup: MethodLookup<'_>,
        name: &str,
        expressions: &[j::Expression<'s>],
        prior: &[Ty],
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<FunctionalTargets> {
        let mut choices = self.symbols.potential_targets(
            &self.class.name,
            lookup,
            name,
            expressions,
            Inference { prior, ..site },
            at,
        )?;
        if choices.len() == 1 {
            return self.unique_target(choices.pop().at(at)?, expressions, prior.len(), at);
        }
        let mut shapes = vec![];
        for (i, &expr) in expressions.iter().enumerate() {
            shapes.push(if let Some(ty) = prior.get(i) {
                Shape::Argument(Some(ty.clone()))
            } else {
                self.argument_shape(expr, &[])?
            });
        }
        Ok(self
            .symbols
            .select_functional(
                name,
                choices,
                &shapes,
                expressions[prior.len()].syntax(),
                at,
            )?
            .targets())
    }
}

impl Symbols<'_> {
    fn select_functional(
        &mut self,
        name: &str,
        choices: Vec<Choice>,
        shapes: &[Shape],
        operand: Node<'_>,
        at: Node<'_>,
    ) -> Result<Choice> {
        let mut applicable = vec![];
        for choice in choices {
            if let Some(candidate) = self.compatible(choice, shapes, at)? {
                applicable.push(candidate);
            }
        }
        let phase = applicable.iter().map(|c| c.phase).min().ok_or_else(|| {
            error(
                operand,
                format!("no applicable method {name} for functional argument"),
            )
        })?;
        applicable.retain(|c| c.phase == phase);
        // An unknown later argument may still eliminate an overload. Do
        // not commit to a target using only the earlier arguments.
        for (i, shape) in shapes.iter().enumerate() {
            if matches!(shape, Shape::Argument(None))
                && applicable
                    .iter()
                    .any(|c| c.choice.params[i] != applicable[0].choice.params[i])
            {
                return Err(unsupported(
                    at,
                    "overload depends on a later poly expression",
                ));
            }
        }
        // Linear tournament, followed by a proof against every rival.
        // No declaration-order tie break for unrelated interfaces.
        let mut best = 0;
        for i in 1..applicable.len() {
            if self.prefers(&applicable[i], &applicable[best], shapes, at)? {
                best = i;
            }
        }
        for (i, other) in applicable.iter().enumerate() {
            if i == best || other.choice.params == applicable[best].choice.params {
                continue;
            }
            if !self.prefers(&applicable[best], other, shapes, at)?
                || self.prefers(other, &applicable[best], shapes, at)?
            {
                if shapes.iter().any(Shape::unresolved) {
                    return Err(unsupported(
                        at,
                        "functional overload needs additional type constraints",
                    ));
                }
                return Err(error(at, format!("ambiguous call to {name}")));
            }
        }
        Ok(applicable.swap_remove(best).choice)
    }
    /// Direct equality constraints only. The invocation's ordinary
    /// specialization validates all uses of the variable and its bounds.
    fn infer_inputs(
        &mut self,
        inputs: Vec<Ty>,
        open: &Ty,
        target: &mut Ty,
        bindings: &mut HashMap<String, Ty>,
        at: Node<'_>,
    ) -> Result<Option<Functional>> {
        let Ty::Applied(_, args) = target else {
            return Ok(None);
        };
        let sam = self.functional(open, at)?;
        if sam.parameters.len() != inputs.len() {
            return Ok(None);
        }
        let mut inferred = false;
        for (formal, actual) in sam.parameters.iter().zip(inputs) {
            let Ty::Variable(name, bound) = formal else {
                continue;
            };
            // For an inference variable, compatibility with a primitive
            // input is reduced to its wrapper (§18.2.2). Widening after
            // unboxing is available only once the target is fixed.
            let primitive = actual.wrapper();
            let actual = primitive.map_or(actual, |w| Ty::Class(w.into()));
            for (arg, source) in args.iter_mut().zip(open.arguments()) {
                let (source, arg) = match (source, arg) {
                    (Ty::Super(s), Ty::Super(a)) => (&**s, &mut **a),
                    pair => pair,
                };
                // An exact reference may narrow the declared input bound.
                // A method accepting a wider receiver provides no new bound.
                if source == formal
                    && (primitive.is_some() || matches!(arg, Ty::Class(n) if n == bound))
                    && (bound == "java/lang/Object" || self.assignable(&actual, arg, at)?)
                {
                    arg.clone_from(&actual);
                    bindings
                        .entry(name.clone())
                        .or_insert_with(|| actual.clone());
                    inferred = true;
                }
            }
        }
        Ok((inferred || !sam.bounds.is_empty()).then_some(sam))
    }

    fn compatible(
        &mut self,
        mut choice: Choice,
        shapes: &[Shape],
        at: Node<'_>,
    ) -> Result<Option<Applicable>> {
        // A final ordinary operand can supply one vararg even when the
        // argument and parameter counts match (§15.12.2.4). Prefer an
        // array argument whenever fixed-arity invocation applies.
        if choice.can_spread
            && let Some(Shape::Argument(Some(actual))) = shapes.last()
            && let Some(last) = choice.params.last_mut()
            && !self.convertible(actual, last, at)?
            && let Ty::Array(element) = last
        {
            *last = (**element).clone();
            choice.spread = true;
        }
        let mut phase = if choice.spread {
            Phase::Varargs
        } else {
            Phase::Strict
        };
        let mut sams = vec![];
        for (i, (shape, target)) in shapes.iter().zip(&mut choice.params).enumerate() {
            if let Shape::Argument(actual) = shape {
                if let Some(actual) = actual
                    && !self.assignable(actual, target, at)?
                {
                    if !self.convertible(actual, target, at)? {
                        return Ok(None);
                    }
                    if !choice.spread {
                        phase = Phase::Loose;
                    }
                }
                sams.push(None);
                continue;
            }
            let declared = if let Some(sig) = &choice.generic
                && let Some(inputs) = shape.inputs()
                && let Some(open) = Self::open_functional_parameter(sig, i, target)
            {
                match self.infer_inputs(inputs, &open, target, &mut choice.inputs, at) {
                    Ok(declared) => declared,
                    Err(e) if e.kind == crate::DiagnosticKind::Error => return Ok(None),
                    Err(e) => return Err(e),
                }
            } else {
                None
            };
            let sam = match self.functional(target, at) {
                Ok(sam) => sam,
                Err(e) if e.kind == crate::DiagnosticKind::Error => return Ok(None),
                Err(e) => return Err(e),
            };
            match shape.accepts(self, &sam, target, choice.generic.is_some(), at) {
                Ok(true) => (),
                Ok(false) => return Ok(None),
                Err(e) if e.kind == crate::DiagnosticKind::Error => return Ok(None),
                Err(e) => return Err(e),
            }
            sams.push(Some(FunctionTypes {
                ground: sam,
                declared,
            }));
        }
        Ok(Some(Applicable {
            choice,
            sams,
            phase,
        }))
    }

    fn prefers(
        &mut self,
        a: &Applicable,
        b: &Applicable,
        shapes: &[Shape],
        at: Node<'_>,
    ) -> Result<bool> {
        let mut constraints = specificity::Constraints::default();
        for (i, shape) in shapes.iter().enumerate() {
            if self.assignable(&a.choice.params[i], &b.choice.params[i], at)? {
                continue;
            }
            let (Some(left), Some(right)) = (&a.sams[i], &b.sams[i]) else {
                return Ok(false);
            };
            // Compare the declaration on the left to the instantiation
            // inferred for the competing candidate (JLS §18.5.4).
            let left = left.declared.as_ref().unwrap_or(&left.ground);
            let right = if right.ground.bounds.is_empty() {
                &right.ground
            } else {
                right.declared.as_ref().unwrap_or(&right.ground)
            };
            if !self.prefers_function(
                shape,
                (&a.choice.params[i], left),
                (&b.choice.params[i], right),
                &mut constraints,
                at,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn prefers_function(
        &mut self,
        shape: &Shape,
        (source, left): (&Ty, &Functional),
        (target, right): (&Ty, &Functional),
        constraints: &mut specificity::Constraints,
        at: Node<'_>,
    ) -> Result<bool> {
        // JLS §15.12.2.5 compares the captured function type of the
        // proposed winner to the grounded rival. Grounding both would
        // equate distinct wildcard arguments with their upper bounds.
        let captured;
        let ground = left;
        let left = if source
            .arguments()
            .iter()
            .any(|t| matches!(t, Ty::Wildcard | Ty::Extends(_)))
        {
            let mut ty = source.clone();
            self.capture_arguments(std::slice::from_mut(&mut ty), at)?;
            captured = self.functional(&ty, at)?;
            &captured
        } else {
            left
        };
        if !shape.exact()
            || self.assignable(target, source, at)?
            || !constraints.inputs(self, left, ground, right, at)?
        {
            return Ok(false);
        }

        if right.result == Ty::Void {
            return Ok(true);
        }
        if left.result == Ty::Void {
            return Ok(false);
        }
        let left_ref = left.result.kind() == Kind::Ref;
        if left_ref != (right.result.kind() == Kind::Ref) {
            return Ok(shape.reference_result() == Some(left_ref));
        }
        if constraints.result(self, &left.result, &right.result, at)? {
            return Ok(true);
        }
        // When neither return type is a subtype, compare their function
        // descriptors against every nested result expression (§15.12.2.5).
        let Shape::Lambda { returns, .. } = shape else {
            return Ok(false);
        };
        if returns.is_empty() || !returns.iter().all(Shape::exact) {
            return Ok(false);
        }
        let l = self.functional(&left.result, at)?;
        let r = self.functional(&right.result, at)?;
        for result in returns {
            if !self.prefers_function(
                result,
                (&left.result, &l),
                (&right.result, &r),
                constraints,
                at,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
