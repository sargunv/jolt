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

//! TransPatterns.processCases. Consecutive non-null tests of the same
//! accessor become one switch. Its default continues the enclosing switch.
use jolt_classfile::{BootstrapArg, Label};
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, TextSize};

use super::{Arm, Check, Dispatch, Pattern, State, Table};
use crate::{
    Required, Result,
    body::{Assignment, Body, Local, verification_type},
    control::completion,
    error,
    patterns::Record,
};

impl<'s> Arm<'s> {
    pub(super) fn record(&self) -> Option<&Record<'s>> {
        let [Check::Pattern { patterns, .. }] = self.checks.as_slice() else {
            return None;
        };
        let [pattern] = patterns.as_slice() else {
            return None;
        };
        pattern.record.as_deref()
    }
}

impl Table {
    /// Compact the source-order labels and the restart indices together.
    /// A colon group before a guarded case inherits its successor's
    /// statements (patchCompletingNormallyCases), so it cannot fall into
    /// the successor's checks.
    pub(super) fn group_records(&mut self, arms: &mut [Arm<'_>], expression: bool) -> Result<()> {
        if !arms.iter().any(|a| a.record().is_some()) {
            return Ok(());
        }
        let mut omitted = vec![false; self.arguments.len()];
        let mut previous = None;
        let mut removed = 0;
        for i in 0..arms.len() {
            let arm = &arms[i];
            let at = arm.entry.syntax();
            let mut start = i;
            if let Some(record) = arm.record()
                && !arm.empty_label
                && (matches!(
                    arm.entry,
                    j::SwitchEntrySyntax::SwitchBlockStatementGroup(_)
                ) && arms
                    .get(i + 1)
                    .is_some_and(|a| a.checks.iter().any(Check::has_guard))
                    || !completion::completes(arm.entry, expression))
            {
                if let Some(prev) = previous
                    && let Some(other) = arms[i - 1].record()
                    && other.shares(record, 0)
                {
                    start = prev;
                }
                previous = Some(start);
            } else {
                previous = None;
            }
            if let [Check::Pattern { next, .. }] = arms[i].checks.as_mut_slice() {
                if start != i {
                    let n = usize::try_from(*next - 1).ok().at(at)?;
                    omitted[n] = true;
                    removed += 1;
                }
                *next -= removed;
            }
            arms[start].span = i - start + 1;
        }
        if removed != 0 {
            let mut i = 0;
            self.arguments.retain(|_| {
                let keep = !omitted[i];
                i += 1;
                keep
            });
            let mut next = 0;
            self.keys.retain_mut(|(key, _)| {
                if let Ok(index) = usize::try_from(*key) {
                    if omitted[index] {
                        return false;
                    }
                    *key = next;
                    next += 1;
                }
                true
            });
        }
        Ok(())
    }
}

struct Row<'s> {
    record: Box<Record<'s>>,
    common: usize,
    bindings: Vec<Local<'s>>,
    guard: Option<j::Expression<'s>>,
    entry: j::SwitchEntrySyntax<'s>,
}

struct Cases<'a> {
    expression: bool,
    exit: Label,
    before: &'a [Assignment],
    position: TextSize,
    skip: Option<Label>,
}

impl<'s> Body<'s, '_, '_> {
    pub(in crate::control) fn shared_cases(
        &mut self,
        plan: &mut Dispatch<'_>,
        arms: impl Iterator<Item = Arm<'s>>,
        expression: bool,
        exit: Label,
        before: &[Assignment],
        skip: Option<Label>,
    ) -> Result<bool> {
        let mut rows: Vec<Row<'s>> = Vec::new();
        let mut restart = 0;
        let base = self.locals.len();
        let mut arms = arms.peekable();
        while let Some(mut arm) = arms.next() {
            let at = arm.entry.syntax();
            let Check::Pattern {
                mut patterns,
                mut guard,
                next,
            } = arm.checks.pop().at(at)?
            else {
                return Err(crate::feature(at));
            };
            let Pattern { ty, record, .. } = patterns.pop().at(at)?;
            let mut record = record.at(at)?;
            restart = next;
            let mut common = 0;
            let shared = if let Some(last) = rows.last() {
                common = last
                    .record
                    .common_prefix(&record, arms.peek().and_then(Arm::record));
                &last.record.steps[..common]
            } else {
                &[][..]
            };
            self.reserve_record(&mut record, shared, false)?;
            if let Some(expr) = guard {
                self.reserve_guard_bindings(expr)?;
            }
            if let Some(expr) = guard
                && let Some(value) = self.constant_boolean(expr)?
            {
                if !value {
                    return Err(error(expr.syntax(), "guard is always false"));
                }
                guard = None;
            }
            let fields = std::mem::take(&mut record.fields);
            let coverage = &mut plan.coverage;
            let mut comparisons = coverage.comparisons;
            if coverage.dominates(self.symbols, &ty, Some(&fields), at, &mut comparisons)? {
                return Err(error(at, "pattern dominated by an earlier case"));
            }
            coverage.comparisons = comparisons;
            if guard.is_none() {
                coverage.include(self.symbols, plan.selector, ty, Some(fields), at)?;
            }
            let bindings = self.locals.split_off(base);
            if rows.is_empty() && skip.is_some() && !bindings.is_empty() {
                return Err(error(at, "cannot fall through into a pattern binding"));
            }
            rows.push(Row {
                entry: arm.entry,
                bindings,
                guard,
                record,
                common,
            });
        }
        let mut cases = Cases {
            expression,
            exit,
            before,
            position: plan.position,
            skip,
        };
        self.assign_step(&rows[0].record.steps[0], plan.selector, plan.state.slot)?;
        self.nested_cases(&mut cases, &mut rows, 1, plan.state, restart, plan.position)?;
        plan.retries = true;
        if let Some(next) = cases.skip {
            self.code.bind(next);
            return Ok(true);
        }
        Ok(false)
    }

    fn nested_cases(
        &mut self,
        cases: &mut Cases<'_>,
        rows: &mut [Row<'s>],
        depth: usize,
        parent: State,
        restart: i32,
        pos: TextSize,
    ) -> Result<()> {
        let record = &rows[0].record;
        let at = record.steps[depth - 1].pattern.syntax();
        let selector = record.steps[depth].read.as_ref().at(at)?.value.clone();
        let fallback = self.code.label();
        let mut table = Table {
            default: Some(fallback),
            ..Default::default()
        };
        // A matching primitive binding is unconditional, so javac
        // joins its last label with null instead of joining the default.
        let null = if selector.kind() == jolt_classfile::Kind::Ref {
            fallback
        } else {
            self.code.label()
        };
        table.keys.push((-1, null));
        let mut groups = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            if i == 0 || row.common <= depth {
                let label = self.code.label();
                let ty = &row.record.steps[depth].ty;
                let principal = if self.symbols.assignable(&selector, ty, at)? {
                    &selector
                } else {
                    ty
                };
                let arg = if let Some(name) = verification_type(principal) {
                    BootstrapArg::Class(name)
                } else {
                    BootstrapArg::PrimitiveClass(principal.descriptor())
                };
                table.add(arg, label, at)?;
                groups.push((i, label, table.next(at)?));
            }
        }
        let first = self.next_slot;
        // The synthetic switch takes its position from TreeMaker
        // during processCases. Accessor calls keep their record position.
        self.line_at(pos);
        self.read_component(record, depth)?;
        let is_enum = if let Some(name) = selector.class_name() {
            self.symbols.get(name, at)?.access & jolt_classfile::access::ENUM != 0
        } else {
            false
        };
        let state = self.start_dispatch(&selector, table, is_enum, false, Some(pos), at)?;
        let rows_len = rows.len();
        for (index, &(start, label, next)) in groups.iter().enumerate() {
            let end = groups.get(index + 1).map_or(rows.len(), |g| g.0);
            let members = &mut rows[start..end];
            self.code.entry_point();
            self.code.resolve_pending();
            self.code.bind(label);
            if end == rows_len && null != fallback {
                self.code.bind(null);
            }
            self.restore(cases.before);
            let step = &members[0].record.steps[depth];
            self.assign_step(step, &selector, state.slot)?;
            if members.len() > 1 {
                self.nested_expression(at, |body| {
                    body.nested_cases(
                        cases,
                        members,
                        depth + 1,
                        state,
                        next,
                        at.text_range().start(),
                    )
                })?;
            } else {
                self.record_body(cases, &mut members[0], depth, state, next)?;
            }
        }
        self.code.entry_point();
        self.code.resolve_pending();
        self.code.bind(fallback);
        self.line_at(parent.position.unwrap_or(cases.position));
        self.code.int(restart);
        self.code.store(jolt_classfile::Kind::Int, parent.index);
        self.line_at(pos);
        self.code.loop_back(parent.top);
        self.pattern_position(cases.position);
        self.end_scopes(first);
        Ok(())
    }

    fn record_body(
        &mut self,
        cases: &mut Cases<'_>,
        row: &mut Row<'s>,
        depth: usize,
        state: State,
        next: i32,
    ) -> Result<()> {
        let base = self.locals.len();
        let at = row.record.steps[depth].pattern.syntax();
        self.locals.append(&mut row.bindings);
        let miss = self.code.label();
        if self.component_checks(&row.record, depth + 1, miss)? || row.guard.is_some() {
            self.retry(state, row.guard, miss, next, at)?;
        }
        if let Some(skip) = cases.skip.take() {
            self.code.bind(skip);
        }
        let end = self.locals.len();
        if self
            .switch_body(row.entry, cases.expression, cases.exit)?
            .completes()
        {
            let target = self.code.label();
            self.code.goto(target);
            cases.skip = Some(target);
        }
        self.locals.drain(base..end);
        Ok(())
    }
}
