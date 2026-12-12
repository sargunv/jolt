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

mod enums;
mod exceptions;
mod patterns;

use exceptions::{Catch, Effects};

use std::collections::{BTreeMap, HashMap};

use jolt_classfile::{Code, Condition, Constant, Invoke, Kind, Label, Op};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

use crate::{
    Node, Required, Result,
    body::{Assignment, Body, Local},
    constants, error, feature, item,
    types::Ty,
    unsupported,
};

#[derive(Default)]
pub(super) struct Control<'s> {
    targets: Vec<Target<'s>>,
    expressions: Vec<SwitchValue>,
    cleanups: Vec<Vec<Pending>>,
    /// Locals already initialized on every entry to the enclosing finally.
    prepared_locals: usize,
    exceptions: Option<Effects<'s>>,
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
    bindings: Vec<Local<'s>>,
}

enum LabelTest<'s> {
    Pattern(j::SwitchLabel<'s>),
    Integer(i32, Node<'s>),
    String(Vec<u16>, Node<'s>),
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
    integers: HashMap<i32, Label>,
    names: BTreeMap<Vec<u16>, Label>,
    enum_selector: bool,
    enums: HashMap<String, enums::EnumLabels>,
}

/// The target of a switch result expression (§15.28). Invocation
/// conversion excludes the narrowing of integer constant expressions.
pub(super) enum SwitchResult {
    Standalone,
    Assignment(Ty),
    Argument(Ty),
}

type Outcomes = [Option<Vec<Assignment>>; 2];

struct SwitchValue {
    cleanup_depth: usize,
    prefix: Option<Box<Code>>,
    outcomes: Option<Box<Outcomes>>,
    has_value: bool,
    result: SwitchResult,
    exit: Label,
    scope: usize,
    values: Vec<(Ty, Label)>,
    assigned: Option<Vec<Assignment>>,
}

#[derive(Clone, Copy)]
enum Cleanup<'s> {
    Block(j::Block<'s>),
    Resource(u16),
    Monitor(u16),
}

struct Handler {
    ty: Ty,
    used: bool,
    precise: Vec<Ty>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Transfer {
    Return,
    Jump { target: usize, is_continue: bool },
    Yield(Label),
    BooleanYield(bool),
}

struct Pending {
    transfer: Transfer,
    label: Label,
    assigned: Vec<Assignment>,
}

impl Control<'_> {
    /// An assignment in a protected region can precede an abrupt exit.
    /// A catch or finally cannot assume this variable is still blank.
    pub(super) fn wrote(&mut self, index: usize, before: Assignment, at: Node<'_>) {
        if before == Assignment::Never {
            for writes in &mut self.loop_writes {
                if let Some(wrote) = writes.get_mut(index) {
                    wrote.get_or_insert(at.text_range().start());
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

    pub(super) fn labeled(&mut self, stmt: j::LabeledStatement<'s>) -> Result<bool> {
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
        let falls = self.statement(body)?;
        let state = self.leave(at, falls)?;
        self.code.bind(exit);
        if let Some(breaks) = state.breaks {
            if falls {
                self.merge(&breaks);
            } else {
                self.restore(&breaks);
            }
            return Ok(true);
        }
        Ok(falls)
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

    /// A jump reaches its target only if every intervening finally can
    /// complete normally (JLS §14.22). Keep the assignment facts on the
    /// pending edge until then, just as we defer the bytecode branch.
    fn transfer(
        &mut self,
        transfer: Transfer,
        assigned: Vec<Assignment>,
        at: Node<'_>,
    ) -> Result<()> {
        let depth = match transfer {
            Transfer::Return => 0,
            Transfer::Yield(_) | Transfer::BooleanYield(_) => {
                self.control.expressions.last().at(at)?.cleanup_depth
            }
            Transfer::Jump { target, .. } => self.control.targets.get(target).at(at)?.cleanup_depth,
        };
        if depth < self.control.cleanups.len()
            && let Some(cleanup) = self.control.cleanups.last_mut()
        {
            let label = if let Some(edge) = cleanup.iter_mut().find(|p| p.transfer == transfer) {
                merge_edge(&mut edge.assigned, assigned);
                edge.label
            } else {
                let label = self.code.label();
                cleanup.push(Pending {
                    transfer,
                    label,
                    assigned,
                });
                label
            };
            self.code.goto(label);
        } else {
            match transfer {
                Transfer::Return => {
                    self.finals.complete_edge(&assigned, at)?;
                    self.code.return_value(self.method.ret.kind());
                }
                Transfer::BooleanYield(truth) => {
                    let target = self.control.expressions.last_mut().at(at)?;
                    let outcomes = target.outcomes.as_mut().at(at)?;
                    intersect(&mut outcomes[usize::from(truth)], assigned);
                    self.code.int(i32::from(truth));
                    self.code.goto(target.exit);
                }
                Transfer::Yield(destination) => {
                    let target = self.control.expressions.last_mut().at(at)?;
                    intersect(&mut target.assigned, assigned);
                    self.code.goto(destination);
                }
                Transfer::Jump {
                    target,
                    is_continue,
                } => {
                    let target = self.control.targets.get_mut(target).at(at)?;
                    if is_continue {
                        intersect(&mut target.continues, assigned);
                        self.code.goto(target.next.at(at)?);
                    } else {
                        intersect(&mut target.breaks, assigned);
                        self.code.goto(target.exit);
                    }
                }
            }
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
        self.line(at);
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

    pub(super) fn switch_stmt(&mut self, stmt: j::SwitchStatement<'s>) -> Result<bool> {
        let at = stmt.syntax();
        Ok(self
            .switch(stmt.selector().at(at)?, stmt.body().at(at)?, None, None)?
            .0)
    }

    /// A boolean switch has a distinct definite assignment join for each
    /// truth value. The JVM joins the values themselves before branching.
    pub(super) fn switch_condition(
        &mut self,
        expr: j::SwitchExpression<'s>,
        sense: bool,
    ) -> Result<Vec<Assignment>> {
        let at = expr.syntax();
        self.prepare_locals();
        let mut outcomes = [None, None];
        self.switch(
            expr.selector().at(at)?,
            expr.body().at(at)?,
            Some(SwitchResult::Assignment(Ty::Boolean)),
            Some(&mut outcomes),
        )?;
        let count = self.finals.assigned.len() + self.locals.len();
        if let Some(flags) = &outcomes[usize::from(!sense)] {
            self.restore(flags);
        } else {
            self.impossible();
        }
        let mut taken = outcomes[usize::from(sense)]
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
            let yes = self.code.label();
            let base = self.locals.len();
            let positive = self.condition(expr, true, yes)?;
            self.locals.truncate(base);
            self.transfer(Transfer::BooleanYield(false), self.assigned(), at)?;
            self.code.bind(yes);
            self.transfer(Transfer::BooleanYield(true), positive.assigned, at)?;
            return Ok(false);
        }
        let standalone = matches!(target.result, SwitchResult::Standalone);
        let ty = match &target.result {
            SwitchResult::Standalone => {
                let ty = self.expr(expr)?;
                if ty == Ty::Void {
                    return Err(error(at, "yield requires a value"));
                }
                ty
            }
            SwitchResult::Assignment(ty) => {
                let ty = ty.clone();
                self.expect(expr, &ty)?;
                ty
            }
            SwitchResult::Argument(ty) => {
                let ty = ty.clone();
                let from = self.operand(expr, Some(&ty))?.ty;
                if !self.symbols.convertible(&from, &ty, at)? {
                    return Err(error(at, format!("cannot convert {from} to {ty}")));
                }
                from.adapt(&ty, &mut self.code);
                ty
            }
        };
        let target = self.control.expressions.last_mut().at(at)?;
        let destination = if target.prefix.is_some() {
            // Convert and save the result here, before leaving the try.
            // In particular, unboxing may throw into a surrounding catch.
            let site = self.code.label();
            self.code.bind(site);
            target.values.push((ty, site));
            target.exit
        } else if standalone {
            // Without protected regions we can do the conversion at exit.
            let label = self.code.label();
            target.values.push((ty, label));
            label
        } else {
            target.exit
        };
        self.transfer(Transfer::Yield(destination), self.assigned(), at)?;
        Ok(false)
    }

    fn switch(
        &mut self,
        selector: j::Expression<'s>,
        block: j::SwitchBlock<'s>,
        result: Option<SwitchResult>,
        outcomes: Option<&mut Outcomes>,
    ) -> Result<(bool, Option<Ty>)> {
        use j::JavaSyntaxKind as K;
        let at = block.syntax();
        let expression = result.is_some();
        // Most switches emit directly into their caller. Only the ones
        // with handlers need a prologue and a saved operand stack.
        let protected = expression
            && at
                .descendants()
                .filter_map(jolt_syntax::SyntaxElement::as_node)
                .any(|n| {
                    matches!(
                        K::from_raw(n.kind()),
                        K::TryStatement | K::TryWithResourcesStatement | K::SynchronizedStatement
                    )
                });
        let switch_slot = self.next_slot;
        let prefix = protected.then(|| Box::new(std::mem::take(&mut self.code)));
        let (selector_ty, selector_code) = self.fragment(selector)?;
        let exit = self.code.label();
        let (mut entries, cases) = self.switch_labels(block, &selector_ty)?;
        let typed = cases.enhanced
            || cases
                .tests
                .iter()
                .any(|(_, test)| !matches!(test, LabelTest::Variant { .. }));
        let exhaustive = expression || cases.null.is_some() || typed;
        let unmatched = (exhaustive && cases.default.is_none()).then(|| self.code.label());
        let default = cases.default.or(unmatched);
        if typed {
            self.code.append(selector_code);
            self.pattern_dispatch(&selector_ty, cases, &mut entries, default.at(at)?, at)?;
        } else {
            if unmatched.is_some()
                && !(cases.enum_selector && cases.enums.values().all(enums::EnumLabels::complete))
            {
                return Err(error(at, "non-exhaustive switch"));
            }
            let fallback = default.unwrap_or(exit);
            if cases.enum_selector {
                self.enum_dispatch(
                    (selector_ty.class_name().at(at)?, selector_code),
                    &cases,
                    &entries,
                    fallback,
                    at.parent().unwrap_or(at),
                )?;
            } else {
                self.code.append(selector_code);
                self.dispatch(&selector_ty, cases, fallback, at)?;
            }
        }
        if let Some(label) = unmatched {
            self.unmatched_switch(label);
        }
        if let Some(result) = result {
            self.control.expressions.push(SwitchValue {
                cleanup_depth: self.control.cleanups.len(),
                prefix,
                has_value: false,
                outcomes: outcomes.is_some().then(|| Box::new([None, None])),
                result,
                exit,
                scope: self.control.targets.len(),
                values: vec![],
                assigned: None,
            });
        } else {
            self.control.enter(exit, None);
        }
        let before = self.assigned();
        let locals = self.locals.len();
        let falls = self.switch_entries(entries, expression, &before, exit)?;
        self.locals.truncate(locals);
        if expression {
            if falls {
                return Err(error(at, "switch expression may complete without a value"));
            }
            let ty = self.finish_switch_value(at, exit, outcomes, switch_slot)?;
            self.end_scopes(switch_slot);
            return Ok((true, Some(ty)));
        }
        self.end_scopes(switch_slot);
        let mut state = self.leave(at, falls)?;
        if default.is_none() {
            intersect(&mut state.breaks, before);
        }
        if falls {
            intersect(&mut state.breaks, self.assigned());
        }
        self.code.bind(exit);
        if let Some(assigned) = state.breaks {
            self.restore(&assigned);
            Ok((true, None))
        } else {
            Ok((false, None))
        }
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
            let label = self.code.label();
            let rule = matches!(entry, j::SwitchEntrySyntax::SwitchRule(_));
            if arrow.replace(rule).is_some_and(|prior| prior != rule) {
                return Err(error(entry.syntax(), "mixed switch label styles"));
            }
            let mut add =
                |case| self.switch_label(case, label, entries.len(), selector, ty, &mut cases);
            match entry {
                j::SwitchEntrySyntax::SwitchRule(r) => add(r.label().at(at)?)?,
                j::SwitchEntrySyntax::SwitchBlockStatementGroup(g) => {
                    for case in g.labels().at(at)?.elements().filter_map(item) {
                        add(case)?;
                    }
                }
                j::SwitchEntrySyntax::Bogus(_) => return Err(feature(at)),
            }
            entries.push(Arm {
                entry,
                label,
                bindings: Vec::new(),
            });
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
                self.switch_constant(expr, ty, cases, arm, label)?;
            }
        }
        Ok(())
    }

    fn switch_constant(
        &mut self,
        expr: j::Expression<'s>,
        ty: &Ty,
        cases: &mut Cases<'s>,
        arm: usize,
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
                    if !cases.tests.is_empty() {
                        cases.tests.push((arm, LabelTest::Integer(n, at)));
                    }
                    if cases.integers.insert(n, label).is_some() {
                        return Err(error(at, "duplicate case label"));
                    }
                    return Ok(());
                }
                _ => return Err(error(at, "expected compatible case constant")),
            }
        };
        if !cases.tests.is_empty() {
            cases.tests.push((arm, LabelTest::String(key.clone(), at)));
        }
        if cases.names.insert(key, label).is_some() {
            return Err(error(at, "duplicate case label"));
        }
        Ok(())
    }

    /// String.hashCode operates on UTF-16 code units. Dispatch by hash, then
    /// test each colliding constant for equality before entering its arm.
    fn dispatch(&mut self, ty: &Ty, cases: Cases<'s>, default: Label, at: Node<'_>) -> Result<()> {
        if let Some(null) = cases.null {
            let slot = self.temp(ty, at)?;
            self.code.store(Kind::Ref, slot);
            self.code.load(Kind::Ref, slot);
            self.code.jump(Condition::Null, null);
            self.code.load(Kind::Ref, slot);
        }
        if ty.unbox(&mut self.code).integral() {
            self.code
                .switch(cases.integers.into_iter().collect(), default);
            return Ok(());
        }
        let slot = self.temp(&Ty::string(), at)?;
        self.code.emit(Op::Dup);
        self.code.store(Kind::Ref, slot);
        self.code
            .invoke(Invoke::Virtual, "java/lang/String", "hashCode", "()I");
        let mut groups = BTreeMap::new();
        for (name, target) in cases.names {
            let hash = name.iter().fold(0_i32, |hash, &c| {
                hash.wrapping_mul(31).wrapping_add(i32::from(c))
            });
            let (_, group) = groups
                .entry(hash)
                .or_insert_with(|| (self.code.label(), Vec::new()));
            group.push((name, target));
        }
        self.code.switch(
            groups
                .iter()
                .map(|(&hash, (label, _))| (hash, *label))
                .collect(),
            default,
        );
        for (label, group) in groups.into_values() {
            self.code.bind(label);
            for (name, target) in group {
                self.code.load(Kind::Ref, slot);
                self.code.constant(Constant::Utf16(name));
                self.code.invoke(
                    Invoke::Virtual,
                    "java/lang/String",
                    "equals",
                    "(Ljava/lang/Object;)Z",
                );
                self.code.jump(Condition::Ne, target);
            }
            self.code.goto(default);
        }
        Ok(())
    }

    fn switch_entries(
        &mut self,
        entries: Vec<Arm<'s>>,
        expression: bool,
        before: &[Assignment],
        exit: Label,
    ) -> Result<bool> {
        let mut falls = false;
        for Arm {
            entry,
            label,
            bindings,
        } in entries
        {
            let at = entry.syntax();
            self.code.bind(label);
            if falls && !bindings.is_empty() {
                return Err(error(at, "cannot fall through into a pattern binding"));
            }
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
            let start = self.locals.len();
            let end = start + bindings.len();
            if !bindings.is_empty()
                && self.locals[local_count..]
                    .iter()
                    .any(|local| bindings.iter().any(|b| local.name == b.name))
            {
                return Err(error(at, "pattern redeclares a switch local"));
            }
            self.locals.extend(bindings);
            match entry {
                j::SwitchEntrySyntax::SwitchBlockStatementGroup(g) => {
                    falls = true;
                    for stmt in g
                        .statements()
                        .into_iter()
                        .flat_map(j::BlockStatementList::elements)
                        .filter_map(item)
                    {
                        falls = self.block_statement(stmt, falls)?;
                    }
                }
                j::SwitchEntrySyntax::SwitchRule(rule) => {
                    let completes = match rule.body().at(at)? {
                        j::SwitchRuleBody::Expression(e) if expression => {
                            self.line(e.syntax());
                            self.yield_value(e)?
                        }
                        j::SwitchRuleBody::Expression(e) => {
                            self.discard(e)?;
                            true
                        }
                        j::SwitchRuleBody::ThrowStatement(t) => self.throw_stmt(t)?,
                        j::SwitchRuleBody::Block(b) => self.block(b)?,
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
                }
                j::SwitchEntrySyntax::Bogus(_) => return Err(feature(at)),
            }
            self.locals.drain(start..end);
        }
        Ok(falls)
    }

    fn finish_switch_value(
        &mut self,
        at: Node<'_>,
        exit: Label,
        outcomes: Option<&mut Outcomes>,
        slot: u16,
    ) -> Result<Ty> {
        let mut value = self.control.expressions.pop().at(at)?;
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
        if let Some(prefix) = &mut value.prefix
            && outcomes.is_none()
        {
            // Gen.doHandleSwitchExpression reserves the result before
            // generating the selector and cases. Standalone switches only
            // reveal its width after all yields have been attributed.
            let width = 1 + u16::from(ty.wide());
            self.code
                .insert_local(slot, width)
                .map_err(|_| error(at, "too many local variables"))?;
            self.next_slot = self
                .next_slot
                .checked_add(width)
                .ok_or_else(|| error(at, "too many local variables"))?;
            Self::default_value(prefix, ty.kind(), slot);
            if let Some(name) = crate::body::verification_type(&ty) {
                self.code.reference_local(slot, name);
            }
            self.code
                .insert_conversions(value.values.into_iter().map(|(from, site)| {
                    let mut code = Code::new();
                    from.adapt(&ty, &mut code);
                    code.store(ty.kind(), slot);
                    (site, code)
                }));
            self.code.bind(exit);
            self.code.load(ty.kind(), slot);
        } else {
            for (from, label) in value.values {
                self.code.bind(label);
                from.adapt(&ty, &mut self.code);
                self.code.goto(exit);
            }
            self.bind_result(exit, &ty);
        }
        if let Some(prefix) = value.prefix {
            let fragment = std::mem::replace(&mut self.code, *prefix);
            let saved = self.code.spill_stack();
            self.code.append(fragment);
            self.code.restore_stack(saved, ty.kind());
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
            for (i, earlier) in declared.iter().enumerate() {
                if self.symbols.assignable(&ty, &earlier.ty, at)? {
                    return Err(error(at, "exception already caught"));
                }
                if i >= first && self.symbols.assignable(&earlier.ty, &ty, at)? {
                    return Err(error(at, "related alternatives in multi-catch"));
                }
            }
            let used = self.unchecked(&ty, at)?
                || matches!(&ty,Ty::Class(c) if c=="java/lang/Exception" || c=="java/lang/Throwable");
            declared.push(Handler {
                ty,
                used,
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
        start: Label,
        end: Label,
    ) -> Result<bool> {
        let node = clause.syntax();
        let target = self.code.label();
        self.annotate_catch(clause.parameter().at(node)?)?;
        for handler in alternatives {
            if !handler.used {
                return Err(error(node, "exception never thrown by try body"));
            }
            self.code
                .catch(start, end, target, Some(handler.ty.class_name().at(node)?));
        }
        self.bind_result(target, &ty);
        let param = clause.parameter().at(node)?;
        let is_final =
            crate::declarations::final_modifier(param.modifiers())? || alternatives.len() > 1;
        let slot = self.declare(
            self.class.unit.text(param.name().at(node)?),
            ty,
            is_final,
            true,
            node,
        )?;
        self.line(node);
        self.code.store(Kind::Ref, slot);
        let body = clause.body().at(node)?;
        let name = self.class.unit.text(param.name().at(node)?);
        self.enter_catch(name, alternatives, is_final, body);
        let completes = self.block(body)?;
        self.control.catches.pop();
        self.end_scopes(slot);
        self.locals.pop();
        Ok(completes)
    }

    pub(super) fn try_stmt(
        &mut self,
        body: j::Block<'s>,
        catches: Option<j::CatchClauseList<'s>>,
        finally: Option<j::FinallyClause<'s>>,
        resources: Option<j::ResourceSpecification<'s>>,
    ) -> Result<bool> {
        let at = body.syntax();
        let limit = self.next_slot;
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
        if finally.is_some() {
            self.prepare_cleanup();
        }
        self.control.protected.push(self.assigned());
        let start = self.code.label();
        let end = self.code.label();
        let done = self.code.label();
        let mut success = None;
        self.code.bind(start);
        let falls = if let Some(spec) = resources {
            self.resources(spec, body)?
        } else {
            self.block(body)?
        };
        self.code.bind(end);
        if falls {
            intersect(&mut success, self.assigned());
            self.line_at(exit);
            self.code.goto(done);
        }
        let before = self.control.protected.pop().at(at)?;
        if finally.is_some() {
            self.control.protected.push(before.clone());
        }
        // A catch cannot intercept an exception thrown by another catch.
        // Both escaping sets are subject to the same finally clause.
        let thrown = self.control.exceptions.replace(Effects::default()).at(at)?;
        self.distribute(thrown, &mut declared)?;
        let mut handlers = declared.as_slice();
        for (catch, count, ty) in groups {
            self.restore(&before);
            let (group, rest) = handlers.split_at(count);
            if self.catch_body(catch, group, ty, start, end)? {
                intersect(&mut success, self.assigned());
                if !rest.is_empty() || finally.is_some() {
                    self.line_at(exit);
                }
                self.code.goto(done);
            }
            handlers = rest;
        }
        let escaping = std::mem::replace(&mut self.control.exceptions, outer).at(at)?;
        if let Some(clause) = finally {
            let cleanup = self.control.protected.pop().at(at)?;
            self.restore(&cleanup);
            if !self.finally(
                Cleanup::Block(clause.body().at(at)?),
                start,
                done,
                success.is_some(),
                at,
            )? {
                self.end_scopes(limit);
                return Ok(false);
            }
            if let Some(flags) = &mut success {
                after_finally(flags, &self.assigned());
            }
        } else {
            self.code.bind(done);
        }
        self.end_scopes(limit);
        self.propagate(escaping)?;
        if let Some(flags) = success {
            self.restore(&flags);
            return Ok(true);
        }
        Ok(false)
    }

    /// Evaluate the monitor once. A failed monitorenter (e.g. a null
    /// reference) must not attempt monitorexit, so start protection only
    /// after acquisition. The same cleanup serves all structured exits.
    pub(super) fn synchronized(&mut self, stmt: j::SynchronizedStatement<'s>) -> Result<bool> {
        let at = stmt.syntax();
        let monitor = self.expr(stmt.expression().at(at)?)?;
        if monitor.kind() != Kind::Ref || monitor == Ty::Null {
            return Err(error(at, "synchronized requires a reference type"));
        }
        let slot = self.temp(&monitor, at)?;
        self.code.store(Kind::Ref, slot);
        self.prepare_cleanup();
        let start = self.code.label();
        let done = self.code.label();
        self.code.load(Kind::Ref, slot);
        self.code.emit(Op::MonitorEnter);
        self.code.bind(start);
        let normal = self.block(stmt.body().at(at)?)?;
        if normal {
            self.code.goto(done);
        }
        self.finally(Cleanup::Monitor(slot), start, done, normal, at)?;
        self.end_scopes(slot);
        Ok(normal)
    }

    fn prepare_cleanup(&mut self) {
        self.prepare_locals();
        self.control.cleanups.push(Vec::new());
    }

    fn prepare_locals(&mut self) {
        // A shared finally joins abrupt paths where a local was still
        // unassigned and normal ones where a subsequent read is legal.
        // Give those slots a verifier type without changing source flow.
        for local in &self.locals[self.control.prepared_locals..] {
            if !local.assigned.is_assigned() {
                Self::default_value(&mut self.code, local.ty.kind(), local.slot);
            }
        }
    }

    fn resources(
        &mut self,
        spec: j::ResourceSpecification<'s>,
        body: j::Block<'s>,
    ) -> Result<bool> {
        let at = spec.syntax();
        let keep = self.locals.len();
        let mut active = Vec::new();
        for resource in spec.resources().at(at)?.elements().filter_map(item) {
            let slot = self.open_resource(resource)?;
            self.prepare_cleanup();
            let start = self.code.label();
            self.code.bind(start);
            active.push((slot, start));
        }
        let falls = self.block(body)?;
        for (slot, start) in active.into_iter().rev() {
            let done = self.code.label();
            if falls {
                self.code.goto(done);
            }
            self.finally(Cleanup::Resource(slot), start, done, falls, at)?;
            self.end_scopes(slot);
        }
        self.locals.truncate(keep);
        Ok(falls)
    }

    fn open_resource(&mut self, resource: j::Resource<'s>) -> Result<u16> {
        let at = resource.syntax();
        let (ty, slot) = match resource.value().at(at)? {
            j::ResourceValueSyntax::ResourceVariableDeclaration(v) => {
                crate::declarations::final_modifier(v.modifiers())?;
                let source = match v.r#type().at(at)? {
                    j::ResourceVariableType::Type(t) => Some(t),
                    j::ResourceVariableType::Token(_) => None,
                };
                let annotations = self.variable_annotations(
                    v.syntax(),
                    v.modifiers(),
                    source,
                    v.dimensions(),
                    jolt_classfile::TypeTarget::Resource(self.next_slot),
                )?;
                self.code.annotate(annotations);
                let name = self.class.unit.text(v.name().at(at)?);
                let init = v.initializer().at(at)?;
                match v.r#type().at(at)? {
                    j::ResourceVariableType::Type(source) => {
                        let ty = self.symbols.ty(self.class.unit, source)?;
                        let slot = self.declare(name, ty.clone(), true, false, at)?;
                        self.locals.last_mut().at(at)?.blank = false;
                        self.initializer(init, &ty)?;
                        self.locals.last_mut().at(at)?.assigned = Assignment::Always;
                        (ty, slot)
                    }
                    j::ResourceVariableType::Token(_) => {
                        let expr = j::Expression::cast(init.value().at(at)?.syntax()).at(at)?;
                        self.inferred_local(name, expr, true, at)?
                    }
                }
            }
            j::ResourceValueSyntax::VariableAccess(v) => {
                let expr = j::Expression::cast(v.expression().at(at)?.syntax()).at(at)?;
                let ty = self.resource_access(expr)?;
                let slot = self.temp(&ty, at)?;
                (ty, slot)
            }
            j::ResourceValueSyntax::Bogus(_) => return Err(feature(at)),
        };
        self.check_close(ty, at)?;
        self.code.store(Kind::Ref, slot);
        Ok(slot)
    }

    /// Close each resource in reverse order. A close failure is suppressed
    /// only when a prior exception is already propagating (JLS §14.20.3).
    fn close_resource(&mut self, slot: u16, primary: u16, at: Node<'_>) -> Result<()> {
        let start = self.code.label();
        let end = self.code.label();
        let catch = self.code.label();
        let rethrow = self.code.label();
        let done = self.code.label();
        self.code.load(Kind::Ref, slot);
        self.code.jump(Condition::Null, done);
        self.code.bind(start);
        self.code.load(Kind::Ref, slot);
        self.code
            .invoke(Invoke::Interface, "java/lang/AutoCloseable", "close", "()V");
        self.code.bind(end);
        self.code.goto(done);
        self.code.catch(start, end, catch, None);
        self.code.bind(catch);
        let failure = self.temp(&Ty::Null, at)?;
        self.code.store(Kind::Ref, failure);
        self.code.load(Kind::Ref, primary);
        self.code.jump(Condition::Null, rethrow);
        self.code.load(Kind::Ref, primary);
        self.code.load(Kind::Ref, failure);
        self.code.invoke(
            Invoke::Virtual,
            "java/lang/Throwable",
            "addSuppressed",
            "(Ljava/lang/Throwable;)V",
        );
        self.code.goto(done);
        self.code.bind(rethrow);
        self.code.load(Kind::Ref, failure);
        self.code.emit(Op::AThrow);
        self.code.bind(done);
        Ok(())
    }

    /// Source flow into a finally block includes exceptional edges. A local
    /// carrying a value on a normal or pending exit can look unassigned.
    /// Nested cleanups may initialize only slots declared inside this block.
    fn finally_block(&mut self, block: j::Block<'s>) -> Result<bool> {
        let outer = std::mem::replace(&mut self.control.prepared_locals, self.locals.len());
        let falls = self.block(block);
        self.control.prepared_locals = outer;
        falls
    }

    /// Route normal completion, exceptional exit, and nonlocal jumps through
    /// one copy of the finally block. Return whether the cleanup itself
    /// can complete normally, even if all protected paths throw or return.
    /// The discriminator is zero for normal
    /// completion, positive for a transfer and negative for rethrow.
    fn finally(
        &mut self,
        cleanup: Cleanup<'s>,
        start: Label,
        done: Label,
        normal: bool,
        at: Node<'_>,
    ) -> Result<bool> {
        let transfers = self.control.cleanups.pop().at(at)?;
        let exception = self.temp(&Ty::Null, at)?;
        let action = self.temp(&Ty::Int, at)?;
        let kind = self.method.ret.kind();
        let result =
            if kind != Kind::Void && transfers.iter().any(|p| p.transfer == Transfer::Return) {
                Some(self.temp(&self.method.ret, at)?)
            } else {
                None
            };
        let handler = self.code.label();
        let enter = self.code.label();
        self.code.catch(start, handler, handler, None);
        self.code.bind(handler);
        self.code.store(Kind::Ref, exception);
        if let Some(slot) = result {
            Self::default_value(&mut self.code, kind, slot);
        }
        self.code.int(-1);
        self.code.goto(enter);
        for (
            i,
            Pending {
                transfer, label, ..
            },
        ) in transfers.iter().enumerate()
        {
            if *transfer == Transfer::Return {
                self.bind_result(*label, &self.method.ret);
            } else {
                self.code.bind(*label);
            }
            if let Some(slot) = result {
                if *transfer == Transfer::Return {
                    self.code.store(kind, slot);
                } else {
                    Self::default_value(&mut self.code, kind, slot);
                }
            }
            Self::default_value(&mut self.code, Kind::Ref, exception);
            self.code
                .int(i32::try_from(i + 1).map_err(|_| error(at, "too many finally exits"))?);
            self.code.goto(enter);
        }
        if normal {
            self.code.bind(done);
            if let Some(slot) = result {
                Self::default_value(&mut self.code, kind, slot);
            }
            Self::default_value(&mut self.code, Kind::Ref, exception);
            self.code.int(0);
        }
        self.code.bind(enter);
        self.code.store(Kind::Int, action);
        match cleanup {
            Cleanup::Block(block) if !self.finally_block(block)? => return Ok(false),
            Cleanup::Block(_) => (),
            Cleanup::Resource(slot) => self.close_resource(slot, exception, at)?,
            Cleanup::Monitor(slot) => {
                self.code.load(Kind::Ref, slot);
                self.code.emit(Op::MonitorExit);
            }
        }
        let exit = self.code.label();
        if normal {
            self.code.load(Kind::Int, action);
            self.code.jump(Condition::Eq, exit);
        }
        let after = (matches!(cleanup, Cleanup::Block(_)) && !transfers.is_empty())
            .then(|| self.assigned());
        for (
            i,
            Pending {
                transfer,
                mut assigned,
                ..
            },
        ) in transfers.into_iter().enumerate()
        {
            let next = self.code.label();
            self.code.load(Kind::Int, action);
            self.code
                .int(i32::try_from(i + 1).map_err(|_| error(at, "too many finally exits"))?);
            self.code.jump(Condition::IntNe, next);
            if transfer == Transfer::Return
                && let Some(slot) = result
            {
                self.code.load(kind, slot);
            }
            if let Some(flags) = &after {
                after_finally(&mut assigned, flags);
            }
            self.transfer(transfer, assigned, at)?;
            self.code.bind(next);
        }
        self.code.load(Kind::Ref, exception);
        self.code.emit(Op::AThrow);
        self.code.bind(exit);
        Ok(true)
    }

    fn default_value(code: &mut Code, kind: Kind, slot: u16) {
        match kind {
            Kind::Ref => code.emit(Op::AConstNull),
            Kind::Int => code.int(0),
            Kind::Float => code.constant(Constant::Float(0.0)),
            Kind::Double => code.constant(Constant::Double(0.0)),
            Kind::Long => code.constant(Constant::Long(0)),
            Kind::Void => return,
        }
        code.store(kind, slot);
    }
}
