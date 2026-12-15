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
// Modified for Jolt on 2026-12-12. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Control transfers involving more than one statement. Keep a stack of
//! lexical destinations so a switch nested in a loop intercepts break but
//! leaves continue targeting the loop.

mod completion;
mod enums;
mod exceptions;
mod patterns;
mod resources;

pub(super) use exceptions::ExceptionIssue;
use exceptions::{Catch, Effects};

use indexmap::IndexMap;
use std::collections::HashMap;

use jolt_classfile::{Code, Condition, Constant, Invoke, Kind, Label, Op};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

use crate::{
    Node, Required, Result,
    body::{Assignment, Body, Liveness},
    constants, error,
    expression::Operand,
    feature, item,
    types::Ty,
    unsupported,
};

#[derive(Default)]
pub(super) struct Control<'s> {
    targets: Vec<Target<'s>>,
    expressions: Vec<SwitchValue>,
    cleanups: Vec<Cleanup>,
    exceptions: Option<Effects<'s>>,
    uncaught: Vec<(Ty, Node<'s>)>,
    pub(super) lambda: crate::body::LambdaInference,
    pub(super) catches: Vec<Catch<'s>>,
    protected: Vec<Vec<Assignment>>,
    pub(super) loop_writes: Vec<Vec<Option<jolt_syntax::TextSize>>>,
}

pub(super) struct Target<'s> {
    // Only labeled statements have a name. A label on a loop precedes
    // that loop's own target, which carries its update/condition edge.
    name: Option<&'s str>,
    labels_loop: bool,
    exit: Label,
    next: Option<Label>,
    cleanup_depth: usize,
    pub(super) breaks: Option<Vec<Assignment>>,
    pub(super) continues: Option<Vec<Assignment>>,
}

struct Arm<'s> {
    entry: j::SwitchEntrySyntax<'s>,
    label: Label,
    empty_label: bool,
    span: usize,
    checks: Vec<patterns::Check<'s>>,
}

enum LabelTest<'s> {
    Pattern(j::SwitchLabel<'s>),
    Constant(Node<'s>),
    Variant {
        owner: String,
        name: &'s str,
        at: Node<'s>,
    },
}

#[derive(Default)]
struct Cases<'s> {
    tests: Vec<(usize, LabelTest<'s>)>,
    enhanced: bool,
    default: Option<Label>,
    null: Option<Label>,
    integers: IndexMap<i32, Label>,
    names: IndexMap<Vec<u16>, (i32, Label)>,
    enum_selector: bool,
    enums: HashMap<String, enums::EnumLabels>,
}

impl Cases<'_> {
    fn requires_pattern_dispatch(&self) -> bool {
        self.enhanced
            || self.null.is_some()
            || self
                .tests
                .iter()
                .any(|(_, test)| matches!(test, LabelTest::Pattern(_)))
    }
}

/// The target of a switch result expression (§15.28). Invocation
/// conversion excludes the narrowing of integer constant expressions.
pub(super) enum SwitchResult {
    Standalone,
    Assignment(Ty),
    Argument(Ty),
}

/// Lower.visitTry tests for source statements before translating the
/// block. An empty statement still counts, even though it emits no code.
fn has_statements(block: j::Block<'_>) -> bool {
    block
        .statements()
        .is_some_and(|list| list.elements().next().is_some())
}

fn has_cleanup(
    catches: Option<j::CatchClauseList<'_>>,
    finally: Option<j::FinallyClause<'_>>,
) -> bool {
    catches.is_some_and(|list| list.elements().next().is_some())
        || finally
            .and_then(j::FinallyClause::body)
            .is_some_and(has_statements)
}

/// Gen.hasTry scans the lowered switch for handlers in this method.
/// Follow only the block that survives Lower.visitTry when it removes
/// a try. Local classes and lambdas generate separate methods.
fn has_handlers(block: Node<'_>) -> bool {
    use j::JavaSyntaxKind as K;
    let mut pending = vec![block];
    while let Some(node) = pending.pop() {
        if let Some(stmt) = j::TryStatement::cast(node) {
            if let Some(body) = stmt.body().filter(|b| has_statements(*b)) {
                if has_cleanup(stmt.catches(), stmt.finally()) {
                    return true;
                }
                pending.push(body.syntax());
            } else if let Some(clause) = stmt.finally() {
                pending.push(clause.syntax());
            }
            continue;
        }
        match K::from_raw(node.kind()) {
            K::TryWithResourcesStatement | K::SynchronizedStatement => return true,
            K::LocalClassOrInterfaceDeclaration | K::ClassBody | K::LambdaExpression => (),
            _ => pending.extend(
                node.children()
                    .filter_map(jolt_syntax::SyntaxElement::as_node),
            ),
        }
    }
    false
}

struct Outcomes {
    sense: bool,
    target: Label,
    edges: [Option<Vec<Assignment>>; 2],
}

struct SwitchValue {
    cleanup_depth: usize,
    prefix: Option<Box<Code>>,
    saved: Option<Label>,
    outcomes: Option<Box<Outcomes>>,
    has_value: bool,
    result: SwitchResult,
    exit: Label,
    scope: usize,
    values: Vec<(Ty, Option<constants::Immediate>)>,
    operands: Vec<Ty>,
    assigned: Option<Vec<Assignment>>,
}

struct Cleanup {
    start: Label,
    kind: Finalizer,
    pending: Vec<Pending>,
}

#[derive(Clone)]
enum Finalizer {
    None,
    Block,
    Resource(resources::Resource),
    Monitor(u16),
}

struct Handler {
    ty: Ty,
    offset: jolt_syntax::TextSize,
    already_caught: bool,
    catchable: Vec<Ty>,
    precise: Vec<Ty>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Transfer {
    Return,
    Jump { target: usize, is_continue: bool },
    Yield,
    BooleanYield(bool),
}

struct Pending {
    transfer: Transfer,
    assigned: Vec<Assignment>,
}

impl Control<'_> {
    /// A failed expression may leave an unfinished switch on the yield
    /// stack. Such a failure must propagate out of the enclosing method.
    pub(super) fn switch_depth(&self) -> usize {
        self.expressions.len()
    }

    /// Attr.addBindings2Scope excludes patterns when a break can
    /// bypass their match through an immediately enclosing label.
    pub(super) fn breaks_enclosing_label(&self, mut statement: Node<'_>) -> bool {
        for target in self.targets.iter().rev() {
            let Some(label) = statement.parent().and_then(j::LabeledStatement::cast) else {
                break;
            };
            if target.breaks.is_some() {
                return true;
            }
            statement = label.syntax();
        }
        false
    }

    /// An assignment in a protected region can precede an abrupt exit.
    /// A catch or finally cannot assume this variable is still blank.
    pub(super) fn wrote(&mut self, index: usize, before: Assignment, at: Node<'_>) {
        if before == Assignment::Never {
            for writes in &mut self.loop_writes {
                if let Some(wrote) = writes.get_mut(index) {
                    wrote.get_or_insert_with(|| crate::diagnostic::variable_position(at));
                }
            }
        }
        for state in &mut self.protected {
            if let Some(assignment) = state.get_mut(index) {
                assignment.merge(Assignment::Always);
            }
        }
    }

    pub(super) fn enter(&mut self, exit: Label, next: Option<Label>) {
        self.targets.push(Target {
            name: None,
            labels_loop: false,
            exit,
            next,
            cleanup_depth: self.cleanups.len(),
            breaks: None,
            continues: None,
        });
    }
}

pub(super) fn intersect(previous: &mut Option<Vec<Assignment>>, incoming: Vec<Assignment>) {
    match previous {
        Some(assigned) => merge_edge(assigned, incoming),
        None => *previous = Some(incoming),
    }
}

fn merge_edge(assigned: &mut Vec<Assignment>, incoming: Vec<Assignment>) {
    assigned.truncate(incoming.len());
    for (old, flag) in assigned.iter_mut().zip(incoming) {
        old.merge(flag);
    }
}

fn after_finally(assigned: &mut [Assignment], cleanup: &[Assignment]) {
    for (normal, &after) in assigned.iter_mut().zip(cleanup) {
        if after == Assignment::Always || *normal == Assignment::Never {
            *normal = after;
        }
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn leave(&mut self, at: Node<'_>, falls: bool) -> Result<Target<'s>> {
        let target = self.control.targets.pop().at(at)?;
        if let Some(continues) = &target.continues {
            if falls {
                self.merge(continues);
            } else {
                self.restore(continues);
            }
        }
        Ok(target)
    }

    pub(super) fn labeled(
        &mut self,
        stmt: j::LabeledStatement<'s>,
        live: Liveness,
    ) -> Result<Liveness> {
        use j::Statement as S;
        let at = stmt.syntax();
        let name = self.class.unit.text(stmt.label().at(at)?);
        if self.control.targets.iter().any(|t| t.name == Some(name)) {
            return Err(error(at, format!("duplicate label {name}")));
        }
        let body = stmt.body().at(at)?;
        let exit = self.code.label();
        self.control.enter(exit, None);
        let label = self.control.targets.last_mut().at(at)?;
        label.name = Some(name);
        label.labels_loop = matches!(
            body,
            S::ForStatement(_) | S::WhileStatement(_) | S::DoStatement(_)
        );
        let completion = self.statement(body, live)?;
        let state = self.leave(at, completion.completes())?;
        self.code.bind(exit);
        if let Some(breaks) = state.breaks {
            self.merge_assignments(&breaks, completion.completes());
            return Ok(Liveness::Alive);
        }
        Ok(completion)
    }

    pub(super) fn branch(
        &mut self,
        is_continue: bool,
        name: Option<&str>,
        at: Node<'_>,
    ) -> Result<bool> {
        let scope = self.control.expressions.last().map_or(0, |s| s.scope);
        let targets = &self.control.targets[scope..];
        let target = if let Some(name) = name {
            let index = targets
                .iter()
                .rposition(|t| t.name == Some(name))
                .ok_or_else(|| error(at, format!("unknown label {name}")))?;
            if is_continue && !targets[index].labels_loop {
                return Err(error(at, format!("{name} does not label a loop")));
            }
            index + usize::from(is_continue)
        } else {
            targets
                .iter()
                .rposition(|t| t.name.is_none() && (!is_continue || t.next.is_some()))
                .ok_or_else(|| {
                    error(
                        at,
                        if is_continue {
                            "continue outside loop"
                        } else {
                            "break outside loop or switch"
                        },
                    )
                })?
        };
        self.transfer(
            Transfer::Jump {
                target: scope + target,
                is_continue,
            },
            self.assigned(),
            at,
        )?;
        Ok(false)
    }

    fn cleanup_depth(&self, transfer: Transfer, at: Node<'_>) -> Result<usize> {
        Ok(match transfer {
            Transfer::Return => 0,
            Transfer::Yield | Transfer::BooleanYield(_) => {
                self.control.expressions.last().at(at)?.cleanup_depth
            }
            Transfer::Jump { target, .. } => self.control.targets.get(target).at(at)?.cleanup_depth,
        })
    }

    /// Flow keeps pending exits until it knows whether each enclosing
    /// finally can complete normally (JLS §14.22).
    fn record_transfer(
        &mut self,
        transfer: Transfer,
        assigned: Vec<Assignment>,
        at: Node<'_>,
    ) -> Result<()> {
        let depth = self.cleanup_depth(transfer, at)?;
        if let Some(cleanup) = self.control.cleanups[depth..]
            .iter_mut()
            .rev()
            .find(|c| matches!(c.kind, Finalizer::Block))
        {
            if let Some(edge) = cleanup.pending.iter_mut().find(|p| p.transfer == transfer) {
                merge_edge(&mut edge.assigned, assigned);
            } else {
                cleanup.pending.push(Pending { transfer, assigned });
            }
            return Ok(());
        }
        match transfer {
            Transfer::Return => self.check_finals(Some(&assigned), Some(at.text_range().start())),
            Transfer::BooleanYield(truth) => {
                let target = self.control.expressions.last_mut().at(at)?;
                let outcomes = target.outcomes.as_mut().at(at)?;
                intersect(&mut outcomes.edges[usize::from(truth)], assigned);
            }
            Transfer::Yield => {
                let target = self.control.expressions.last_mut().at(at)?;
                intersect(&mut target.assigned, assigned);
            }
            Transfer::Jump {
                target,
                is_continue,
            } => {
                let target = self.control.targets.get_mut(target).at(at)?;
                intersect(
                    if is_continue {
                        &mut target.continues
                    } else {
                        &mut target.breaks
                    },
                    assigned,
                );
            }
        }
        Ok(())
    }

    /// Gen.unwind emits every crossed finalizer in lexical order. The
    /// transfer itself stays outside all the corresponding catch ranges.
    fn transfer(
        &mut self,
        transfer: Transfer,
        assigned: Vec<Assignment>,
        at: Node<'_>,
    ) -> Result<()> {
        self.record_transfer(transfer, assigned, at)?;
        let depth = self.cleanup_depth(transfer, at)?;
        let limit = self.next_slot;
        let mut resume = None;
        if depth < self.control.cleanups.len() {
            let end = self.code.label();
            resume = Some(end);
            if transfer == Transfer::Return
                && self.method.ret != Ty::Void
                && self.control.cleanups[depth..]
                    .iter()
                    .any(|c| matches!(c.kind, Finalizer::Block | Finalizer::Resource(_)))
            {
                // Gen.visitReturn saves the value in a temporary with
                // the declared return type while finalizers execute.
                let slot = self.temp(&self.method.ret, at)?;
                if let Some(name) = crate::body::verification_type(&self.method.ret) {
                    self.code.reference_local(slot, name);
                }
                self.code.store(self.method.ret.kind(), slot);
            }
            for i in (depth..self.control.cleanups.len()).rev() {
                let scope = &self.control.cleanups[i];
                if let Finalizer::Monitor(slot) = scope.kind {
                    self.code.load(Kind::Ref, slot);
                    self.code.emit(Op::MonitorExit);
                }
                self.code.unwind(scope.start, end, self.next_slot);
                if let Finalizer::Resource(resource) = scope.kind.clone() {
                    self.release(&resource);
                }
            }
        }
        // Gen.visitReturn saves the position before generating the value.
        // Gen.visitYield calls unwindBreak after storing the result, so
        // the yield's pending position has already been consumed.
        if transfer == Transfer::Return
            || resume.is_some() && matches!(transfer, Transfer::Jump { .. })
        {
            self.line(at);
        }
        match transfer {
            Transfer::Return => {
                let kind = self.method.ret.kind();
                if self.next_slot > limit {
                    self.code.load(kind, limit);
                }
                self.code.return_value(kind);
            }
            Transfer::BooleanYield(truth) => {
                let target = self.control.expressions.last().at(at)?;
                let outcomes = target.outcomes.as_ref().at(at)?;
                if let Some(saved) = target.saved {
                    self.code.restore_stack(saved);
                }
                self.code.goto(if truth == outcomes.sense {
                    outcomes.target
                } else {
                    target.exit
                });
            }
            Transfer::Yield => {
                let target = self.control.expressions.last().at(at)?;
                // Gen.visitYield reloads the result after unwinding, on
                // each surviving exit. Conversion zero is that shared load.
                if let Some(saved) = target.saved {
                    self.code.restore_stack(saved);
                    self.code.defer_conversion(0);
                }
                self.code.goto(target.exit);
            }
            Transfer::Jump {
                target,
                is_continue,
            } => {
                let target = self.control.targets.get(target).at(at)?;
                self.code.goto(if is_continue {
                    target.next.at(at)?
                } else {
                    target.exit
                });
            }
        }
        if let Some(end) = resume {
            self.code.bind(end);
            self.end_scopes(limit);
        }
        Ok(())
    }

    pub(super) fn return_stmt(&mut self, r: j::ReturnStatement<'s>) -> Result<bool> {
        let at = r.syntax();
        if j::CompactConstructorDeclaration::cast(self.method.node).is_some() {
            return Err(error(at, "return in compact constructor"));
        }
        if self.before_super {
            return Err(error(at, "cannot return before constructor invocation"));
        }
        if !self.control.expressions.is_empty() {
            return Err(error(at, "return inside switch expression"));
        }
        match (r.expression(), &self.method.ret) {
            (None, Ty::Void) => (),
            (None, _) | (_, Ty::Void) => return Err(error(at, "incompatible return value")),
            (Some(expr), _)
                if matches!(
                    self.method.body,
                    crate::declarations::Implementation::Lambda(_)
                ) =>
            {
                self.lambda_return(expr)?;
            }
            (Some(expr), ret) => {
                let value = self.expect(expr, ret);
                self.check_value(value)?;
            }
        }
        // A finally block may still initialize blank final fields, or
        // discard the return. Check only paths that reach the actual exit.
        self.transfer(Transfer::Return, self.finals.assigned.clone(), at)?;
        Ok(false)
    }

    pub(super) fn switch_expr(
        &mut self,
        expr: j::SwitchExpression<'s>,
        result: SwitchResult,
    ) -> Result<Ty> {
        let at = expr.syntax();
        self.switch(
            expr.selector().at(at)?,
            expr.body().at(at)?,
            Some(result),
            None,
        )?
        .1
        .at(at)
    }

    pub(super) fn switch_stmt(&mut self, stmt: j::SwitchStatement<'s>) -> Result<Liveness> {
        let at = stmt.syntax();
        Ok(self
            .switch(stmt.selector().at(at)?, stmt.body().at(at)?, None, None)?
            .0)
    }

    /// Gen.visitYield keeps the true and false jump chains separate.
    /// Each reaches its destination with its own definite assignment
    /// facts and verifier locals, even across a finally block.
    pub(super) fn switch_condition(
        &mut self,
        expr: j::SwitchExpression<'s>,
        sense: bool,
        target: Label,
    ) -> Result<Vec<Assignment>> {
        let at = expr.syntax();
        let mut outcomes = Outcomes {
            sense,
            target,
            edges: [None, None],
        };
        self.switch(
            expr.selector().at(at)?,
            expr.body().at(at)?,
            Some(SwitchResult::Assignment(Ty::Boolean)),
            Some(&mut outcomes),
        )?;
        let count = self.finals.assigned.len() + self.locals.len();
        if let Some(flags) = &outcomes.edges[usize::from(!sense)] {
            self.restore(flags);
        } else {
            self.impossible();
        }
        let mut taken = outcomes.edges[usize::from(sense)]
            .take()
            .unwrap_or_else(|| vec![Assignment::Vacuous; count]);
        taken.truncate(count);
        Ok(taken)
    }

    pub(super) fn yield_value(&mut self, expr: j::Expression<'s>) -> Result<bool> {
        let at = expr.syntax();
        let target = self
            .control
            .expressions
            .last_mut()
            .ok_or_else(|| error(at, "yield outside switch expression"))?;
        target.has_value = true;
        if target.outcomes.is_some() {
            let no = self.code.label();
            let base = self.locals.len();
            let negative = self.condition(expr, false, no)?;
            self.locals.truncate(base);
            self.transfer(Transfer::BooleanYield(true), self.assigned(), at)?;
            self.code.bind(no);
            self.transfer(Transfer::BooleanYield(false), negative.assigned, at)?;
            return Ok(false);
        }
        let standalone = matches!(target.result, SwitchResult::Standalone);
        let (ty, immediate) = match &target.result {
            SwitchResult::Standalone => {
                let (value, item) =
                    self.deferred_operand(expr, None, crate::diagnostic::Conversion::Assignment)?;
                self.retype(&value, &value.ty, at)?;
                let ty = value.ty;
                if ty == Ty::Void {
                    return Err(error(at, "yield requires a value"));
                }
                (ty, item)
            }
            SwitchResult::Assignment(ty) | SwitchResult::Argument(ty) => {
                let ty = ty.clone();
                let argument = matches!(target.result, SwitchResult::Argument(_));
                let (value, item) =
                    self.deferred_operand(expr, Some(&ty), crate::diagnostic::Conversion::Switch)?;
                // TransTypes.visitYield first converts the expression to
                // its own erasure, then the switch result type. The second
                // conversion can require a secondary interface bound.
                self.retype(&value, &value.ty, at)?;
                let result = Operand::plain(value.ty);
                let cast = self.retype(&result, &ty, at)?;
                let from = if argument {
                    let from = result.ty;
                    if !self.assignment_compatible(&from, &ty, at)? {
                        return Err(error(at, format!("cannot convert {from} to {ty}")));
                    }
                    from.adapt_item(item, &ty, &mut self.code, self.class.unit.lexical, at);
                    from
                } else {
                    self.assign_value(
                        result.ty,
                        item,
                        &ty,
                        at,
                        crate::diagnostic::Conversion::Switch,
                    )?
                };
                // A checkcast or narrowing before boxing leaves the
                // target type. Otherwise retain the actual stack operand.
                let operand = if cast || ty.kind() != Kind::Ref || ty.primitive().is_some() {
                    ty
                } else if let Some(wrapper) = from.wrapper() {
                    Ty::Class(wrapper.into())
                } else {
                    from
                };
                (operand, None)
            }
        };
        let target = self.control.expressions.last_mut().at(at)?;
        if standalone || target.saved.is_some() {
            // Gen.genExpr coerces immediates before loading them. Keep
            // the conversion at the yield, including inside a try range.
            self.code.defer_conversion(1 + target.values.len());
            target.values.push((ty, immediate));
        } else if ty.kind() == Kind::Ref && ty != Ty::Null {
            target.operands.push(ty);
        }
        self.transfer(Transfer::Yield, self.assigned(), at)?;
        Ok(false)
    }

    fn switch(
        &mut self,
        selector: j::Expression<'s>,
        block: j::SwitchBlock<'s>,
        result: Option<SwitchResult>,
        outcomes: Option<&mut Outcomes>,
    ) -> Result<(Liveness, Option<Ty>)> {
        let at = block.syntax();
        let expression = result.is_some();
        let protected = expression && has_handlers(at);
        let switch_slot = self.next_slot;
        let prefix = (protected || matches!(result, Some(SwitchResult::Standalone))).then(|| {
            let region = self.code.scoped_region(switch_slot);
            Box::new(std::mem::replace(&mut self.code, region))
        });
        let saved = protected.then(|| self.code.label());
        let conditional = outcomes.as_ref().map(|edges| {
            Box::new(Outcomes {
                sense: edges.sense,
                target: edges.target,
                edges: [None, None],
            })
        });
        let (selector_ty, selector_code) = self.fragment(selector)?;
        let exit = self.code.label();
        let (mut entries, cases) = self.switch_labels(block, &selector_ty)?;
        let typed = cases.requires_pattern_dispatch();
        // Lower replaces enum and string switches with new trees that
        // have the position of the switch keyword and no closing position.
        let replaced =
            !typed && (cases.enum_selector || selector_ty.class_name() == Some("java/lang/String"));
        let default = cases.default;
        let mut dispatch = if typed {
            self.code.append(selector_code);
            Some(self.pattern_dispatch(&selector_ty, cases, &mut entries, at, expression, saved)?)
        } else {
            let unmatched = (expression && default.is_none()).then(|| self.code.label());
            if unmatched.is_some()
                && !(cases.enum_selector && cases.enums.values().all(enums::EnumLabels::complete))
            {
                return Err(error(at, "non-exhaustive switch"));
            }
            let fallback = default.or(unmatched).unwrap_or(exit);
            self.dispatch(
                (&selector_ty, selector_code),
                cases,
                &entries,
                fallback,
                saved,
                at,
            )?;
            if let Some(label) = unmatched {
                self.unmatched_switch(label);
            }
            None
        };
        if let Some(result) = result {
            self.control.expressions.push(SwitchValue {
                cleanup_depth: self.control.cleanups.len(),
                prefix,
                saved,
                has_value: false,
                outcomes: conditional,
                result,
                exit,
                scope: self.control.targets.len(),
                values: vec![],
                operands: vec![],
                assigned: None,
            });
        } else {
            self.control.enter(exit, None);
        }
        let before = self.assigned();
        let locals = self.locals.len();
        // Lower.visitStringSwitch puts the hash switch and its two
        // temporaries in a LetExpr outside the protected switch.
        let result_slot = self.next_slot;
        let selector_locals = result_slot > switch_slot;
        let empty = entries.is_empty();
        let live = self.switch_entries(entries, expression, &before, exit, dispatch.as_mut())?;
        if let Some(plan) = dispatch {
            self.finish_dispatch(plan, default.is_some(), at)?;
        }
        // Each case starts with the selector's state. Only variables with
        // open ranges in the last case can resolve a pending break here.
        let initialized = selector_locals
            || self.locals[locals..]
                .iter()
                .any(|local| local.constant.is_none() && local.assigned.is_assigned());
        self.locals.truncate(locals);
        if expression {
            if live == Liveness::Alive {
                return Err(error(at, "switch expression may complete without a value"));
            }
            let ty = self.finish_switch_value(at, exit, outcomes, result_slot)?;
            self.end_scopes(switch_slot);
            if let Some(start) = saved {
                self.code.end_spill(start, result_slot);
            }
            // Gen.handleSwitch leaves TreeInfo.endPos pending at the join.
            if replaced {
                self.line(at.parent().at(at)?);
            } else {
                self.line_at(block.close_brace().at(at)?.text_range().start());
            }
            return Ok((Liveness::Alive, Some(ty)));
        }
        let unmatched = (!typed && default.is_none()).then_some(before);
        let completion = self.switch_exits(at, exit, live, unmatched, empty)?;
        self.end_scope_ranges(switch_slot, initialized);
        Ok((completion, None))
    }

    fn switch_exits(
        &mut self,
        at: Node<'_>,
        exit: Label,
        live: Liveness,
        unmatched: Option<Vec<Assignment>>,
        empty: bool,
    ) -> Result<Liveness> {
        let mut state = self.leave(at, live.completes())?;
        self.code.bind(exit);
        if let Some(before) = unmatched {
            intersect(&mut state.breaks, before);
            if !empty {
                // Gen.handleSwitch fixes the default offset after resolving
                // breaks, before a surrounding loop can absorb them.
                self.code.resolve_pending();
            }
        }
        if let Some(breaks) = state.breaks {
            self.merge_assignments(&breaks, live.completes());
            return Ok(Liveness::Alive);
        }
        Ok(live)
    }

    fn unmatched_switch(&mut self, label: Label) {
        // Separately compiled enum and sealed hierarchies can grow.
        self.code.bind(label);
        self.code.new_object("java/lang/MatchException");
        self.code.emit(Op::Dup);
        self.code.emit(Op::AConstNull);
        self.code.emit(Op::AConstNull);
        self.code.invoke(
            Invoke::Special,
            "java/lang/MatchException",
            "<init>",
            "(Ljava/lang/String;Ljava/lang/Throwable;)V",
        );
        self.code.emit(Op::AThrow);
    }

    fn switch_labels(
        &mut self,
        block: j::SwitchBlock<'s>,
        selector: &Ty,
    ) -> Result<(Vec<Arm<'s>>, Cases<'s>)> {
        let mut cases = Cases::default();
        let mut entries = Vec::new();
        let at = block.syntax();
        let unboxed = selector.primitive();
        let ty = unboxed.as_ref().unwrap_or(selector);
        if let Some(name) = ty.class_name() {
            if name != "java/lang/String" {
                let class = self.symbols.get(name, at)?;
                if class.access & jolt_classfile::access::ENUM == 0 {
                    cases.enhanced = true;
                } else {
                    cases.enum_selector = true;
                    cases
                        .enums
                        .insert(name.to_owned(), enums::EnumLabels::new(class));
                }
            }
        } else if !ty.integral() || *ty == Ty::Long {
            if selector.kind() != Kind::Ref {
                return Err(unsupported(at, "switch selector type"));
            }
            cases.enhanced = true;
        }
        let mut arrow = None;
        for entry in block.entries().at(at)?.items() {
            let rule = matches!(entry, j::SwitchEntrySyntax::SwitchRule(_));
            if arrow.replace(rule).is_some_and(|prior| prior != rule) {
                return Err(error(entry.syntax(), "mixed switch label styles"));
            }
            // Each colon label has its own dispatch target, even if its
            // statements are shared with the next label.
            let mut add = |case, empty_label| -> Result<()> {
                let label = self.code.label();
                self.switch_label(case, label, entries.len(), selector, ty, &mut cases)?;
                entries.push(Arm {
                    entry,
                    label,
                    empty_label,
                    span: 1,
                    checks: Vec::new(),
                });
                Ok(())
            };
            match entry {
                j::SwitchEntrySyntax::SwitchRule(r) => add(r.label().at(at)?, false)?,
                j::SwitchEntrySyntax::SwitchBlockStatementGroup(g) => {
                    let mut labels = g.labels().at(at)?.elements().filter_map(item).peekable();
                    while let Some(case) = labels.next() {
                        add(case, labels.peek().is_some())?;
                    }
                }
                j::SwitchEntrySyntax::Bogus(_) => return Err(feature(at)),
            }
        }
        Ok((entries, cases))
    }

    fn switch_label(
        &mut self,
        case: j::SwitchLabel<'s>,
        label: Label,
        arm: usize,
        selector: &Ty,
        ty: &Ty,
        cases: &mut Cases<'s>,
    ) -> Result<()> {
        let at = case.syntax();
        if j::lexical_text(case.keyword().at(at)?) == "default" {
            if cases.default.replace(label).is_some() {
                return Err(error(at, "duplicate default label"));
            }
            return Ok(());
        }
        if matches!(
            case.items().at(at)?.elements().find_map(item),
            Some(j::SwitchLabelItem::CasePattern(_))
        ) {
            if cases.default.is_some() {
                return Err(error(at, "pattern dominated by default"));
            }
            if selector.kind() != Kind::Ref {
                return Err(unsupported(at, "primitive switch patterns"));
            }
            cases.tests.push((arm, LabelTest::Pattern(case)));
            return Ok(());
        }
        if case.guard().is_some() {
            return Err(feature(at));
        }
        let mut null = false;
        for (i, part) in case.items().at(at)?.elements().filter_map(item).enumerate() {
            let expr = match part {
                j::SwitchLabelItem::CaseConstant(c) => c.expression().at(at)?,
                j::SwitchLabelItem::Token(token)
                    if i == 1 && null && j::lexical_text(token) == "default" =>
                {
                    if cases.default.replace(label).is_some() {
                        return Err(error(at, "duplicate default label"));
                    }
                    continue;
                }
                j::SwitchLabelItem::Token(_) => return Err(error(at, "unexpected default label")),
                j::SwitchLabelItem::CasePattern(pattern) => {
                    return Err(error(pattern.syntax(), "mixed patterns and constants"));
                }
                j::SwitchLabelItem::Bogus(_) => return Err(feature(at)),
            };
            if null {
                return Err(error(at, "only default can follow case null"));
            }
            if matches!(expr,j::Expression::LiteralExpression(l) if l.literal().is_some_and(|t|j::lexical_text(t)=="null"))
            {
                if cases.default.is_some()
                    || selector.kind() != Kind::Ref
                    || i != 0
                    || cases.null.replace(label).is_some()
                {
                    return Err(error(at, "invalid or duplicate case null"));
                }
                null = true;
                continue;
            }
            if cases.enum_selector || cases.enhanced {
                self.switch_variant(expr, selector, cases, arm)?;
            } else {
                self.switch_constant(expr, ty, cases, label)?;
                if selector.kind() == Kind::Ref {
                    cases.tests.push((arm, LabelTest::Constant(expr.syntax())));
                }
            }
        }
        Ok(())
    }

    fn switch_constant(
        &mut self,
        expr: j::Expression<'s>,
        ty: &Ty,
        cases: &mut Cases<'s>,
        label: Label,
    ) -> Result<()> {
        use jolt_classpath::Constant as C;
        let at = expr.syntax();
        let key = {
            let value = constants::expression(self, expr)?;
            match value {
                Some((_, C::String(s))) if ty.class_name() == Some("java/lang/String") => {
                    s.encode_utf16().collect()
                }
                Some((_, C::Utf16(s))) if ty.class_name() == Some("java/lang/String") => s,
                Some((kind, C::Integer(n))) if ty.integral() && kind != Ty::Boolean => {
                    let valid = match ty {
                        Ty::Byte => i8::try_from(n).is_ok(),
                        Ty::Short => i16::try_from(n).is_ok(),
                        Ty::Char => u16::try_from(n).is_ok(),
                        _ => true,
                    };
                    if !valid {
                        return Err(error(at, "case value outside selector range"));
                    }
                    if cases.integers.insert(n, label).is_some() {
                        return Err(error(at, "duplicate case label"));
                    }
                    return Ok(());
                }
                _ => return Err(error(at, "expected compatible case constant")),
            }
        };
        // Lower expands comma-separated labels and counts the default
        // arm when assigning each constant its position.
        let index = i32::try_from(cases.names.len() + usize::from(cases.default.is_some()))
            .map_err(|_| error(at, "too many switch labels"))?;
        if cases.names.insert(key, (index, label)).is_some() {
            return Err(error(at, "duplicate case label"));
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        (ty, selector): (&Ty, Code),
        cases: Cases<'s>,
        entries: &[Arm<'s>],
        default: Label,
        saved: Option<Label>,
        at: Node<'_>,
    ) -> Result<()> {
        // String switches first evaluate a hash switch outside the
        // protected expression. Only the position switch needs a spill.
        let string = ty.class_name() == Some("java/lang/String");
        if !string && let Some(start) = saved {
            self.code.spill_stack(start);
        }
        if cases.enum_selector {
            self.enum_dispatch(
                (ty.class_name().at(at)?, selector),
                &cases,
                entries,
                default,
                at.parent().unwrap_or(at),
            );
            return Ok(());
        }
        self.code.append(selector);
        if string {
            let names = cases.names;
            if names.is_empty() && cases.default.is_none() {
                crate::inner::check_qualifier(&mut self.code, None);
                self.code.emit(Op::Pop);
                return Ok(());
            }
            let selector = self.temp(&Ty::string(), at)?;
            let position = self.temp(&Ty::Int, at)?;
            string_dispatch(&mut self.code, selector, position, names, default, saved);
            return Ok(());
        }
        ty.unbox(&mut self.code);
        if cases.integers.is_empty() && cases.default.is_none() {
            self.code.emit(Op::Pop);
        } else {
            self.code
                .switch(cases.integers.into_iter().collect(), default);
        }
        Ok(())
    }

    fn enter_case(&mut self, arm: &Arm<'_>, before: &[Assignment], falls: bool) -> Option<Label> {
        // Fall-through enters the statements directly. Only the
        // dispatch edge evaluates pattern components and guards.
        let skip = (falls && arm.checks.iter().any(patterns::Check::has_guard)).then(|| {
            let target = self.code.label();
            self.code.goto(target);
            target
        });
        // Code.entryPoint fixes the case offset before its statements
        // are generated. Even an empty case separates adjacent breaks.
        // Lower discards switches in constant-dead arms before Gen
        // visits them, so their labels cannot fix an enclosing jump.
        if !self.symbols.outer_cache.pruned {
            self.code.entry_point();
            self.code.resolve_pending();
        }
        self.code.bind(arm.label);
        if falls {
            self.merge(before);
        } else {
            self.restore(before);
        }
        let local_count = before.len() - self.finals.assigned.len();
        for local in &mut self.locals[local_count..] {
            if falls {
                local.assigned.merge(Assignment::Never);
            } else {
                local.assigned = Assignment::Never;
            }
        }
        skip
    }

    fn switch_entries(
        &mut self,
        entries: Vec<Arm<'s>>,
        expression: bool,
        before: &[Assignment],
        exit: Label,
        mut dispatch: Option<&mut patterns::Dispatch<'_>>,
    ) -> Result<Liveness> {
        let mut live = Liveness::Dead;
        let mut entries = entries.into_iter();
        while let Some(arm) = entries.next() {
            let entry = arm.entry;
            let at = entry.syntax();
            let empty_label = arm.empty_label;
            let falls = live.completes();
            let skip = self.enter_case(&arm, before, falls);
            if arm.span > 1 {
                let span = arm.span;
                let arms = std::iter::once(arm).chain(entries.by_ref().take(span - 1));
                live = if self.shared_cases(
                    dispatch.as_deref_mut().at(at)?,
                    arms,
                    expression,
                    exit,
                    before,
                    skip,
                )? {
                    Liveness::Alive
                } else {
                    Liveness::Dead
                };
                continue;
            }
            let start = self.locals.len();
            if let Some(plan) = &mut dispatch {
                self.case_checks(plan, arm, falls && skip.is_none())?;
            }
            let end = self.locals.len();
            if falls && start != end {
                return Err(error(at, "cannot fall through into a pattern binding"));
            }
            if let Some(target) = skip {
                self.code.bind(target);
            }
            if empty_label {
                live = Liveness::Alive;
                continue;
            }
            live = self.switch_body(entry, expression, exit)?;
            self.locals.drain(start..end);
        }
        // TransPatterns.appendBreakIfNeeded also terminates a normally
        // completing final colon group. Even a break compacted by
        // Code.resolve can cause Gen to emit the pending case frame.
        if dispatch.is_some() && !expression && live.completes() {
            self.code.goto(exit);
        }
        Ok(live)
    }

    fn switch_body(
        &mut self,
        entry: j::SwitchEntrySyntax<'s>,
        expression: bool,
        exit: Label,
    ) -> Result<Liveness> {
        let at = entry.syntax();
        let mut live;
        match entry {
            j::SwitchEntrySyntax::SwitchBlockStatementGroup(g) => {
                live = Liveness::Alive;
                for stmt in g
                    .statements()
                    .into_iter()
                    .flat_map(j::BlockStatementList::elements)
                    .filter_map(item)
                {
                    live = self.block_statement(stmt, live)?;
                }
            }
            j::SwitchEntrySyntax::SwitchRule(rule) => {
                let completes = match rule.body().at(at)? {
                    j::SwitchRuleBody::Expression(e) => {
                        self.line(e.syntax());
                        if expression {
                            self.yield_value(e)?
                        } else {
                            self.discard(e)?;
                            true
                        }
                    }
                    j::SwitchRuleBody::ThrowStatement(t) => {
                        self.line(t.syntax());
                        self.throw_stmt(t)?
                    }
                    j::SwitchRuleBody::Block(b) => {
                        let end = self.block_flow(b, Liveness::Alive)?;
                        // Recovery takes a statement's implicit break
                        // without producing a missing-yield error.
                        let completes = if expression {
                            end == Liveness::Alive
                        } else {
                            end.completes()
                        };
                        // Lower.handleSwitch synthesizes a break at
                        // TreeInfo.endPos of a normally completing rule.
                        if completes {
                            self.line_at(b.close_brace().at(at)?.text_range().start());
                        }
                        completes
                    }
                };
                if completes {
                    if expression {
                        return Err(error(at, "switch rule must yield or throw"));
                    }
                    let assigned = self.assigned();
                    intersect(
                        &mut self.control.targets.last_mut().at(at)?.breaks,
                        assigned,
                    );
                    self.code.goto(exit);
                }
                live = Liveness::Dead;
            }
            j::SwitchEntrySyntax::Bogus(_) => return Err(feature(at)),
        }
        Ok(live)
    }

    fn finish_switch_value(
        &mut self,
        at: Node<'_>,
        exit: Label,
        outcomes: Option<&mut Outcomes>,
        slot: u16,
    ) -> Result<Ty> {
        let value = self.control.expressions.pop().at(at)?;
        let missing = || error(at, "switch has no result expression");
        if !value.has_value {
            return Err(missing());
        }
        let ty = match value.result {
            SwitchResult::Assignment(ty) | SwitchResult::Argument(ty) => ty,
            SwitchResult::Standalone => {
                let mut ty = value.values.first().ok_or_else(missing)?.0.clone();
                for (next, _) in value.values.iter().skip(1) {
                    ty = self.join_type(&ty, next, at)?;
                }
                ty
            }
        };
        let mut reload = Code::new();
        if value.saved.is_some() {
            // Gen.doHandleSwitchExpression reserves a result even for
            // conditional switches. Standalone switches reveal the width
            // only after all yields have been attributed.
            let width = 1 + u16::from(ty.wide());
            self.code
                .insert_local(slot, width)
                .map_err(|_| error(at, "too many local variables"))?;
            self.temp(&ty, at)?;
            if let Some(name) = crate::body::verification_type(&ty) {
                self.code.reference_local(slot, name);
            }
            reload.load(ty.kind(), slot);
        }
        if !value.values.is_empty() {
            let conversions = value.values.into_iter().map(|(from, item)| {
                let mut code = Code::new();
                let adapt = item.is_none() || ty.kind() == Kind::Ref;
                if let Some(item) = item {
                    item.coerce(&ty).load(&mut code);
                }
                if adapt {
                    from.adapt(&ty, &mut code);
                }
                if value.saved.is_some() {
                    code.store(ty.kind(), slot);
                }
                code
            });
            self.code
                .insert_conversions(std::iter::once(reload).chain(conversions));
        }
        // Code.resolve joins the pending yields from last to first.
        // A protected switch reloads its declared result local instead.
        let mut operands = value.operands.into_iter().rev();
        if let Some(mut frame) = operands.next() {
            for operand in operands {
                if frame != operand {
                    frame = self.symbols.frame_join(&frame, &operand, at)?;
                }
            }
            self.bind_result(exit, &frame);
        } else {
            self.bind_result(exit, &ty);
        }
        if let Some(prefix) = value.prefix {
            self.end_region(*prefix);
        }
        if let Some(outcomes) = outcomes {
            *outcomes = *value.outcomes.at(at)?;
        } else if let Some(assigned) = value.assigned {
            self.restore(&assigned);
        } else {
            // Every yield was superseded by an abrupt finally.
            self.impossible();
        }
        Ok(ty)
    }
}

impl<'s> Body<'s, '_, '_> {
    fn catch_types(
        &mut self,
        clause: j::CatchClause<'s>,
        declared: &mut Vec<Handler>,
    ) -> Result<(usize, Ty)> {
        let at = clause.syntax();
        let param = clause.parameter().at(at)?;
        if param.dimensions().is_some() {
            return Err(error(at, "catch type cannot be an array"));
        }
        let alternatives = match param.types().and_then(j::CatchTypeList::types).at(at)? {
            j::CatchParameterTypes::ClassType(t) => vec![j::Type::ClassType(t)],
            j::CatchParameterTypes::UnionType(union) => {
                let mut all = vec![union.first_type().at(at)?];
                all.extend(union.remaining_types().at(at)?.elements().filter_map(item));
                all
            }
            j::CatchParameterTypes::Bogus(_) => return Err(feature(at)),
        };
        let first = declared.len();
        let union = alternatives.len() > 1;
        for t in alternatives {
            let ty = self.symbols.ty(self.class.unit, t)?;
            if matches!(ty, Ty::Variable(..)) {
                return Err(error(t.syntax(), "cannot catch a type variable"));
            }
            if !self
                .symbols
                .assignable(&ty, &Ty::Class("java/lang/Throwable".into()), at)?
            {
                return Err(error(at, "catch type must be a Throwable"));
            }
            let mut already_caught = false;
            for (i, earlier) in declared.iter().enumerate() {
                let narrower = self.symbols.assignable(&ty, &earlier.ty, at)?;
                if i < first {
                    already_caught |= narrower;
                } else if narrower || self.symbols.assignable(&earlier.ty, &ty, at)? {
                    let (sub, sup) = if narrower {
                        (&ty, &earlier.ty)
                    } else {
                        (&earlier.ty, &ty)
                    };
                    return Err(self.related_alternatives(t.syntax(), sub, sup)?);
                }
            }
            declared.push(Handler {
                ty,
                offset: if union {
                    crate::diagnostic::lint::use_position(t.syntax())
                } else {
                    at.text_range().start()
                },
                already_caught,
                catchable: Vec::new(),
                precise: Vec::new(),
            });
        }
        // A union catch variable has the least upper bound of the
        // alternatives (§14.20). The first bound supplies the verifier's
        // superclass while shared interfaces stay available for lookup.
        let mut common = declared[first].ty.clone();
        for other in &declared[first + 1..] {
            common = self.symbols.join_reference(&common, &other.ty, at)?;
        }
        Ok((declared.len() - first, common))
    }

    fn catch_body(
        &mut self,
        clause: j::CatchClause<'s>,
        alternatives: &[Handler],
        ty: Ty,
        ranges: &[(Label, Label)],
    ) -> Result<Liveness> {
        let node = clause.syntax();
        let target = self.code.label();
        self.annotate_catch(clause.parameter().at(node)?)?;
        self.check_caught_types(node, alternatives)?;
        for &(start, end) in ranges {
            for handler in alternatives {
                self.code
                    .gen_catch(start, end, target, Some(handler.ty.class_name().at(node)?));
            }
        }
        self.bind_result(target, &ty);
        let param = clause.parameter().at(node)?;
        let is_final =
            crate::declarations::final_modifier(param.modifiers())? || alternatives.len() > 1;
        let slot = self.declare(param.name().at(node)?, ty, is_final, true, node)?;
        self.line(node);
        self.code.store(Kind::Ref, slot);
        let body = clause.body().at(node)?;
        let name = self.class.unit.text(param.name().at(node)?);
        self.enter_catch(name, alternatives, is_final, body);
        let completion = self.block_flow(body, Liveness::Alive)?;
        self.control.catches.pop();
        self.end_scopes(slot);
        // Gen.genCatchBlock leaves the close brace as the pending
        // position for a following branch, including a loop back edge.
        if completion.completes() {
            self.line_at(body.close_brace().at(node)?.text_range().start());
        }
        self.locals.pop();
        Ok(completion)
    }

    pub(super) fn try_stmt(
        &mut self,
        body: j::Block<'s>,
        catches: Option<j::CatchClauseList<'s>>,
        finally: Option<j::FinallyClause<'s>>,
        resources: Option<j::ResourceSpecification<'s>>,
        live: Liveness,
    ) -> Result<Liveness> {
        // Lower.visitTry drops the enclosing try when only the body
        // remains. A resource still has its own synthetic handlers.
        if !has_cleanup(catches, finally) {
            return if let Some(spec) = resources {
                self.resources(spec, body, live)
            } else {
                self.try_body(body, live)
            };
        }
        let mut groups = Vec::new();
        let mut declared = Vec::new();
        for clause in catches
            .into_iter()
            .flat_map(j::CatchClauseList::elements)
            .filter_map(item)
        {
            let (count, ty) = self.catch_types(clause, &mut declared)?;
            groups.push((clause, count, ty));
        }
        self.gen_try(body, groups, &mut declared, finally, resources, live)
    }

    fn gen_try(
        &mut self,
        body: j::Block<'s>,
        groups: Vec<(j::CatchClause<'s>, usize, Ty)>,
        declared: &mut [Handler],
        finally: Option<j::FinallyClause<'s>>,
        resources: Option<j::ResourceSpecification<'s>>,
        live: Liveness,
    ) -> Result<Liveness> {
        let at = body.syntax();
        let limit = self.next_slot;
        // Gen.genTry attributes branches past the handlers to the end of
        // the whole try statement, including the last catch or finally.
        let exit = finally
            .and_then(j::FinallyClause::body)
            .or_else(|| groups.last()?.0.body())
            .unwrap_or(body)
            .close_brace()
            .at(at)?
            .text_range()
            .start();
        let outer = self.control.exceptions.replace(Effects::default());
        let parent = self.begin_region();
        self.control.protected.push(self.assigned());
        let start = self.code.label();
        let end = self.code.label();
        let done = self.code.label();
        let mut success = None;
        self.code.bind(start);
        self.control.cleanups.push(Cleanup {
            start,
            kind: if finally.is_some() {
                Finalizer::Block
            } else {
                Finalizer::None
            },
            pending: Vec::new(),
        });
        let mut completion = if let Some(spec) = resources {
            self.resources(spec, body, live)?
        } else {
            self.try_body(body, live)?
        };
        self.code.bind(end);
        let ranges = self.code.protected_ranges(start, end);
        let has_body = !ranges.is_empty();
        if completion.completes() {
            intersect(&mut success, self.assigned());
            // Gen.genTry emits the finalizer even for an empty body,
            // but there are no handlers to jump over in that case.
            self.normal_exit(start, has_body.then_some(done), exit);
        }
        let before = self.control.protected.pop().at(at)?;
        if finally.is_some() {
            self.control.protected.push(before.clone());
        }
        // A catch cannot intercept an exception thrown by another catch.
        // Both escaping sets are subject to the same finally clause.
        let thrown = self.control.exceptions.replace(Effects::default()).at(at)?;
        self.distribute(thrown, declared)?;
        // Empty try bodies still require attribution of every catch.
        // Gen omits the handlers, including their locals and annotations.
        let discarded = (!has_body && !groups.is_empty()).then(|| self.begin_region());
        let mut handlers: &[Handler] = declared;
        for (catch, count, ty) in groups {
            self.restore(&before);
            let (group, rest) = handlers.split_at(count);
            let caught = self.catch_body(catch, group, ty, &ranges)?;
            completion = completion.or(caught);
            if caught.completes() {
                intersect(&mut success, self.assigned());
                if !rest.is_empty() || finally.is_some() {
                    self.normal_exit(start, Some(done), exit);
                }
            }
            handlers = rest;
        }
        if let Some(parent) = discarded {
            self.code = *parent;
        }
        let escaping = std::mem::replace(&mut self.control.exceptions, outer).at(at)?;
        let scope = self.control.cleanups.pop().at(at)?;
        let completes = if let Some(clause) = finally {
            self.finish_finally(scope, clause.body().at(at)?, has_body, &mut success)?
        } else {
            self.code
                .expand_finalizer(start, limit, &Code::new(), true)
                .map_err(|_| error(at, "method too large"))?;
            true
        };
        self.code.bind(done);
        self.end_scopes(limit);
        self.end_region(*parent);
        if !completes {
            return Ok(Liveness::Dead);
        }
        self.propagate(escaping)?;
        if let Some(flags) = success {
            self.restore(&flags);
        }
        Ok(completion)
    }

    /// Attribute the finalizer once. A local class or a lambda declared
    /// here has one identity across all its invocations.
    fn finish_finally(
        &mut self,
        scope: Cleanup,
        block: j::Block<'s>,
        has_body: bool,
        success: &mut Option<Vec<Assignment>>,
    ) -> Result<bool> {
        let at = block.syntax();
        let limit = self.next_slot;
        let cleanup = self.control.protected.pop().at(at)?;
        self.restore(&cleanup);
        let template = self.code.scoped_region(limit);
        let caller = Box::new(std::mem::replace(&mut self.code, template));
        let completes = self.block(block)?;
        let template = std::mem::replace(&mut self.code, *caller);
        if completes {
            let flags = self.assigned();
            if let Some(normal) = success {
                after_finally(normal, &flags);
            }
            for Pending {
                transfer,
                mut assigned,
            } in scope.pending
            {
                after_finally(&mut assigned, &flags);
                self.record_transfer(transfer, assigned, at)?;
            }
        }
        if has_body {
            self.catch_all(scope.start, block, None, template, completes)?;
        } else {
            self.code
                .expand_finalizer(scope.start, limit, &template, completes)
                .map_err(|_| error(at, "method too large"))?;
        }
        Ok(completes)
    }

    fn begin_region(&mut self) -> Box<Code> {
        let region = self.code.region();
        Box::new(std::mem::replace(&mut self.code, region))
    }

    fn end_region(&mut self, parent: Code) {
        let region = std::mem::replace(&mut self.code, parent);
        self.code.append(region);
    }

    fn normal_exit(&mut self, start: Label, done: Option<Label>, exit: jolt_syntax::TextSize) {
        let resume = self.code.label();
        self.code.unwind(start, resume, self.next_slot);
        if let Some(done) = done {
            self.line_at(exit);
            self.code.goto(done);
        }
        self.code.bind(resume);
    }

    /// Gen.genTry starts a new register segment for the exceptional
    /// copy. The last protected range includes its exception store.
    fn catch_all(
        &mut self,
        start: Label,
        block: j::Block<'s>,
        monitor: Option<u16>,
        mut template: Code,
        completes: bool,
    ) -> Result<()> {
        let at = block.syntax();
        let limit = self.next_slot;
        let exit = block.close_brace().at(at)?.text_range().start();
        let first = block
            .statements()
            .into_iter()
            .flat_map(j::BlockStatementList::elements)
            .find_map(item);
        if let Some(stmt) = first
            && monitor.is_none()
        {
            self.line(stmt.syntax());
        } else {
            self.line_at(exit);
        }
        let handler = self.code.label();
        self.code.bind(handler);
        let exception = self.temp(&Ty::Null, at)?;
        self.code.store_exception(exception);
        if let Some(slot) = monitor {
            self.code.load(Kind::Ref, slot);
            self.code.emit(Op::MonitorExit);
        }
        let end = self.code.label();
        self.code.bind(end);
        // Gen registers the last catch-all segment after generating the
        // exceptional copy, including any handlers inside that copy.
        let mut ranges = self.code.protected_ranges(start, end);
        let last = ranges.pop().at(at)?;
        for (from, to) in ranges {
            self.code.gen_catch(from, to, handler, None);
        }
        self.code
            .expand_finalizer(start, limit, &template, completes)
            .map_err(|_| error(at, "method too large"))?;
        if monitor.is_none() {
            template
                .insert_local(limit, self.next_slot - limit)
                .map_err(|_| error(at, "too many local variables"))?;
            self.code.append(template);
        }
        self.code.gen_catch(last.0, last.1, handler, None);
        if completes {
            self.line_at(exit);
            self.code.load(Kind::Ref, exception);
            self.code.emit(Op::AThrow);
        }
        // Gen.genTry resolves the exit chain before retiring the synthetic
        // exception slot. Both callers end the scope after binding done.
        Ok(())
    }

    /// Gen.visitSynchronized protects the monitor release itself, but
    /// only after monitorenter has succeeded.
    pub(super) fn synchronized(
        &mut self,
        stmt: j::SynchronizedStatement<'s>,
        live: Liveness,
    ) -> Result<Liveness> {
        let at = stmt.syntax();
        // Gen.visitSynchronized reserves an Object before evaluating
        // the expression, even when the lock has a more specific type.
        let slot = self.temp(&Ty::Null, at)?;
        self.code.reference_local(slot, "java/lang/Object".into());
        let monitor = self.expr(stmt.expression().at(at)?)?;
        if monitor.kind() != Kind::Ref || monitor == Ty::Null {
            return Err(error(at, "synchronized requires a reference type"));
        }
        self.code.emit(Op::Dup);
        self.code.store(Kind::Ref, slot);
        self.code.emit(Op::MonitorEnter);
        let parent = self.begin_region();
        let start = self.code.label();
        let done = self.code.label();
        self.code.bind(start);
        self.control.cleanups.push(Cleanup {
            start,
            kind: Finalizer::Monitor(slot),
            pending: Vec::new(),
        });
        let block = stmt.body().at(at)?;
        let normal = self.block_flow(block, live)?;
        self.control.cleanups.pop();
        if normal.completes() {
            let exit = block.close_brace().at(at)?.text_range().start();
            self.line_at(exit);
            self.code.load(Kind::Ref, slot);
            self.code.emit(Op::MonitorExit);
            self.normal_exit(start, Some(done), exit);
        }
        self.catch_all(start, block, Some(slot), Code::new(), true)?;
        self.code.bind(done);
        self.end_region(*parent);
        self.end_scopes(slot);
        Ok(normal)
    }
}

pub(super) fn string_hash(units: impl Iterator<Item = u16>) -> u32 {
    units.fold(0_u32, |h, c| h.wrapping_mul(31).wrapping_add(u32::from(c)))
}

/// Lower.visitStringSwitch maps the selector to a source label index,
/// then lets Gen emit the original switch with integer labels. Hash
/// buckets follow first use. Building the nested ifs from the inside
/// out tests colliding strings in reverse source order.
pub(super) fn string_dispatch(
    code: &mut Code,
    selector: u16,
    position: u16,
    names: IndexMap<Vec<u16>, (i32, Label)>,
    default: Label,
    saved: Option<Label>,
) {
    code.store(Kind::Ref, selector);
    code.int(-1);
    code.store(Kind::Int, position);
    code.load(Kind::Ref, selector);
    code.invoke(Invoke::Virtual, "java/lang/String", "hashCode", "()I");
    let mut groups = IndexMap::new();
    let mut indices = Vec::with_capacity(names.len());
    for (name, (index, target)) in names {
        indices.push((index, target));
        let hash = string_hash(name.iter().copied()).cast_signed();
        let (_, group) = groups
            .entry(hash)
            .or_insert_with(|| (code.label(), Vec::new()));
        group.push((name, index));
    }
    let dispatch = code.label();
    if groups.is_empty() {
        code.emit(Op::Pop);
    } else {
        let keys = groups
            .iter()
            .map(|(&hash, (label, _))| (hash, *label))
            .collect();
        code.switch(keys, dispatch);
    }
    for (label, group) in groups.into_values() {
        code.bind(label);
        let mut group = group.into_iter().rev().peekable();
        while let Some((name, index)) = group.next() {
            let next = group.peek().map(|_| code.label());
            code.load(Kind::Ref, selector);
            code.constant(Constant::Utf16(name));
            code.invoke(
                Invoke::Virtual,
                "java/lang/String",
                "equals",
                "(Ljava/lang/Object;)Z",
            );
            code.jump(Condition::Eq, next.unwrap_or(dispatch));
            code.int(index);
            code.store(Kind::Int, position);
            code.goto(dispatch);
            if let Some(label) = next {
                code.bind(label);
            }
        }
    }
    code.bind(dispatch);
    if let Some(start) = saved {
        code.spill_stack(start);
    }
    code.load(Kind::Int, position);
    code.switch(indices, default);
}
