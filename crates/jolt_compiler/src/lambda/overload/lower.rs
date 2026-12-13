//! Shared result variables (JLS §§18.2.1, 18.4, 18.5.2.2).
//! A lambda's returned expression supplies a lower bound on T even
//! with invariant `Supplier<T>`. A value of type `Supplier<String>`
//! supplied as an ordinary argument fixes T by equality instead.

use super::{Body, Choice, HashMap, Node, Result, Shape, Symbols, Ty, functional_operand};
use jolt_java_syntax::Expression as E;

struct Producer {
    index: usize,
    slot: usize,
    arity: usize,
}

#[derive(Default)]
struct Bounds {
    ordinary: Vec<usize>,
    projected: Vec<(usize, usize)>,
    producers: Vec<Producer>,
    inputs: Vec<(usize, usize)>,
}

impl Choice {
    fn bind_producers(&mut self, producers: Vec<Producer>, formals: &[Ty], name: String, ty: Ty) {
        for Producer { index, slot, .. } in producers {
            if let Ty::Applied(_, args) = &mut self.params[index] {
                for (i, (arg, formal)) in
                    args.iter_mut().zip(formals[index].arguments()).enumerate()
                {
                    if i == slot || matches!(formal, Ty::Variable(var, _) if var == &name) {
                        arg.clone_from(&ty);
                    }
                }
            }
            if let Some(result) = self.results.get_mut(index) {
                *result = None;
            }
        }
        self.inputs.insert(name, ty);
    }
}

impl<'s> Body<'s, '_, '_> {
    /// Resolve shared output variables before emitting invokedynamic.
    /// Implicitly typed SAM inputs stay with the ordered solver.
    pub(super) fn shared_results(
        &mut self,
        choice: &mut Choice,
        expressions: &[E<'s>],
        prior: &[Ty],
        shapes: &[Shape],
        target: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let alternatives =
            |e: &E<'_>| matches!(e, E::ConditionalExpression(_) | E::SwitchExpression(_));
        let Some(sig) = choice.generic.as_deref().filter(|_| {
            (expressions.len() > 1 || expressions.first().is_some_and(alternatives))
                && !choice.spread
        }) else {
            return Ok(());
        };
        let mut equalities = HashMap::new();
        let Some(formals) = Symbols::functional_formals(sig, target, &mut equalities) else {
            return Ok(());
        };
        let groups = self.symbols.result_groups(&formals, expressions, at);
        'group: for (name, group) in groups {
            if group.producers.is_empty()
                || group.ordinary.len() + group.producers.len() + group.projected.len() < 2
                    && !alternatives(&expressions[group.producers[0].index])
            {
                continue;
            }
            // Infer.InferenceStep.EQ. A written lambda parameter, an
            // invariant argument or an assignment to List<T> can fix T.
            // Leave dependent SAM inputs with the ordered solver.
            let mut fixed = equalities.remove(&name);
            for &(i, slot) in &group.inputs {
                // A method reference's parameter supplies an upper bound,
                // not an equality. The same variable can also be its result.
                if matches!(expressions[i], E::MethodReferenceExpression(_))
                    && group.producers.iter().any(|p| p.index == i)
                    && choice.inputs.contains_key(&name)
                {
                    continue;
                }
                let E::LambdaExpression(lambda) = expressions[i] else {
                    continue 'group;
                };
                let params = self.lambda_bindings(lambda)?;
                let Some((_, Some(ty))) = params.get(slot) else {
                    continue 'group;
                };
                if fixed.as_ref().is_some_and(|t| t != ty) {
                    continue 'group;
                }
                fixed = Some(ty.clone());
            }
            let Some(mut lower) = self.lower_bounds(&group, expressions, prior, shapes) else {
                continue;
            };
            for &(i, slot) in &group.projected {
                let Some(owner) = formals[i].class_name() else {
                    continue 'group;
                };
                let Some(ty) =
                    self.projected_bound(expressions[i], prior.get(i), owner, slot, at)?
                else {
                    continue 'group;
                };
                if matches!(formals[i].arguments()[slot], Ty::Extends(_)) {
                    lower.push(ty.read_type());
                } else if fixed.as_ref().is_some_and(|t| *t != ty)
                    || matches!(ty, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_))
                {
                    continue 'group;
                } else {
                    fixed = Some(ty);
                }
            }
            // An unbound reference on a generic class can have a known
            // result erasure, while its type arguments depend on the SAM
            // input. Let attribution substitute those arguments once.
            if fixed.is_none()
                && let Some(Ty::Class(owner)) = lower.first()
                && lower.iter().all(|ty| ty == &lower[0])
                && self.symbols.raw_receiver(owner, &[], at)?
            {
                for Producer { index, slot, .. } in group.producers {
                    if choice.results.len() <= index {
                        choice.results.resize(index + 1, None);
                    }
                    choice.results[index] = Some(slot);
                }
                continue;
            }
            let Some(ty) = self.solve_lower(lower, fixed, at)? else {
                continue;
            };
            if !group.inputs.is_empty()
                && let Some(upper) = choice.inputs.get(&name)
                && !self.symbols.assignable(&ty, upper, at)?
            {
                continue;
            }
            choice.bind_producers(group.producers, &formals, name, ty);
        }
        Ok(())
    }

    fn projected_bound(
        &mut self,
        expression: E<'s>,
        prior: Option<&Ty>,
        owner: &str,
        slot: usize,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let actual;
        let value = if let Some(value) = prior {
            value
        } else if let E::ClassLiteralExpression(literal) = expression {
            return Ok(Some(
                self.symbols
                    .class_literal(self.class.unit, literal)?
                    .class_literal_argument(),
            ));
        } else if let Ok(Some(value)) = self.ordinary_bound(expression) {
            actual = value;
            &actual
        } else {
            return Ok(None);
        };
        let projected = self.symbols.supertype_arguments(value, owner, at)?;
        Ok(projected.get(slot).cloned())
    }

    fn lower_bounds(
        &mut self,
        group: &Bounds,
        expressions: &[E<'s>],
        prior: &[Ty],
        shapes: &[Shape],
    ) -> Option<Vec<Ty>> {
        let mut lower = Vec::with_capacity(group.ordinary.len() + group.producers.len());
        for &i in &group.ordinary {
            let value = if let Some(value) = prior.get(i) {
                value.clone()
            } else if let E::MethodInvocationExpression(call) = expressions[i] {
                self.argument_result(call, None).ok()?.known()?
            } else if let Shape::Argument(value) = self.argument_shape(expressions[i], &[]).ok()? {
                value?
            } else {
                return None;
            };
            lower.push(value);
        }
        for producer in &group.producers {
            let i = producer.index;
            let probed;
            let shape = if let Some(shape) = shapes.get(i) {
                shape
            } else {
                probed = self.argument_shape(expressions[i], &[]).ok()?;
                &probed
            };
            shape.result_bounds(producer.arity, &mut lower)?;
        }
        Some(lower)
    }

    /// Infer.InferenceStep.LOWER uses the least upper bound of proper
    /// lower bounds. Ignore null and box primitive expressions first.
    fn solve_lower(
        &mut self,
        lower: Vec<Ty>,
        fixed: Option<Ty>,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let mut inferred = None;
        for ty in lower {
            if ty == Ty::Null {
                continue;
            }
            if ty == Ty::Void
                || matches!(&ty, Ty::Class(n) if self.symbols.raw_receiver(n, &[], at)?)
            {
                return Ok(None);
            }
            let ty = ty.wrapper().map_or(ty, |n| Ty::Class(n.into()));
            if let Some(exact) = &fixed {
                if !self.symbols.assignable(&ty, exact, at)? {
                    return Ok(None);
                }
            } else {
                inferred = Some(match inferred {
                    Some(prev) => self.symbols.join_reference(&prev, &ty, at)?,
                    None => ty,
                });
            }
        }
        Ok(fixed.or(inferred))
    }
}

impl Symbols<'_> {
    fn result_groups(
        &mut self,
        formals: &[Ty],
        expressions: &[E<'_>],
        at: Node<'_>,
    ) -> HashMap<String, Bounds> {
        let mut groups = HashMap::<String, Bounds>::new();
        for (i, (formal, &expr)) in formals.iter().zip(expressions).enumerate() {
            if let Ty::Variable(name, _) = formal {
                groups.entry(name.clone()).or_default().ordinary.push(i);
            } else if functional_operand(expr) {
                if !formal
                    .arguments()
                    .iter()
                    .any(|arg| matches!(arg, Ty::Variable(..) | Ty::Extends(_)))
                {
                    continue;
                }
                let Ok(sam) = self.functional(formal, at) else {
                    continue;
                };
                for (slot, input) in sam.parameters.iter().enumerate() {
                    if let Ty::Variable(name, _) = input {
                        groups
                            .entry(name.clone())
                            .or_default()
                            .inputs
                            .push((i, slot));
                    }
                }
                if let Ty::Variable(name, _) = &sam.result
                    && let Some(slot) = formal.arguments().iter().position(|a| {
                        a == &sam.result || matches!(a, Ty::Extends(t) if t.as_ref() == &sam.result)
                    })
                {
                    groups
                        .entry(name.clone())
                        .or_default()
                        .producers
                        .push(Producer {
                            index: i,
                            slot,
                            arity: sam.parameters.len(),
                        });
                }
            } else {
                for (slot, arg) in formal.arguments().iter().enumerate() {
                    let nested = match arg {
                        Ty::Extends(t) => t.as_ref(),
                        _ => arg,
                    };
                    if let Ty::Variable(name, _) = nested {
                        groups
                            .entry(name.clone())
                            .or_default()
                            .projected
                            .push((i, slot));
                    }
                }
            }
        }
        groups
    }
}
