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

//! Reference patterns in switches (JLS §§14.11, 14.30). Dispatch runs
//! independently of the arm bodies so colon groups retain fall-through.
use std::collections::{HashMap, HashSet};

use jolt_classfile::{Bootstrap, BootstrapArg, Kind, Label, access};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

use super::{Arm, Cases, LabelTest};
use crate::{
    Node, Required, Result,
    body::{Body, verification_type},
    error, feature, item,
    patterns::{Component, Restriction},
    symbols::Symbols,
    types::Ty,
};

mod exhaustiveness;

/// A binding on a trailing label has no uses. `TransPatterns` skips its
/// assignment when the preceding colon label can complete normally.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Emit,
    Trailing,
    Forbidden,
}

/// Unguarded patterns indexed by array rank and erased class. Testing a
/// candidate walks its ancestors once, regardless of the number of labels.
#[derive(Default)]
struct Coverage {
    classes: HashMap<usize, HashSet<String>>,
    primitives: HashSet<String>,
    // Deconstruction can cover every component without being an
    // unconditional type pattern. A following default is still legal.
    records: HashSet<String>,
    enums: HashSet<String>,
    partial: HashMap<Ty, Vec<Vec<Component>>>,
    comparisons: usize,
}

impl Coverage {
    fn add(&mut self, ty: &Ty) {
        let mut component = ty;
        let mut rank = 0;
        while let Ty::Array(inner) = component {
            rank += 1;
            component = inner;
        }
        if let Some(name) = component.class_name() {
            self.classes
                .entry(rank)
                .or_default()
                .insert(name.to_owned());
        } else {
            self.primitives.insert(ty.descriptor());
        }
    }

    fn include(
        &mut self,
        symbols: &mut Symbols<'_>,
        selector: &Ty,
        ty: Ty,
        record: Option<Vec<Component>>,
        at: Node<'_>,
    ) -> Result<()> {
        match record {
            None if *selector == Ty::Null && self.covers(symbols, selector, at)? => {
                return Err(error(at, "duplicate unconditional pattern"));
            }
            None => self.add(&ty),
            Some(fields) if fields.iter().all(|c| c.restriction == Restriction::Any) => {
                self.records.insert(ty.class_name().at(at)?.to_owned());
            }
            Some(fields) => self.partial.entry(ty).or_default().push(fields),
        }
        Ok(())
    }

    fn covers(&self, symbols: &mut Symbols<'_>, ty: &Ty, at: Node<'_>) -> Result<bool> {
        // The null type is a subtype of every reference type. Only a
        // case null label actually matches a null value at run time.
        if *ty == Ty::Null {
            return Ok(!self.classes.is_empty() || !self.primitives.is_empty());
        }
        let mut component = ty;
        let mut rank = 0;
        while let Ty::Array(inner) = component {
            if let Some(names) = self.classes.get(&rank)
                && [
                    "java/lang/Object",
                    "java/lang/Cloneable",
                    "java/io/Serializable",
                ]
                .iter()
                .any(|&n| names.contains(n))
            {
                return Ok(true);
            }
            rank += 1;
            component = inner;
        }
        let Some(name) = component.class_name() else {
            return Ok(self.primitives.contains(&ty.descriptor()));
        };
        let Some(covered) = self.classes.get(&rank) else {
            return Ok(false);
        };
        symbols.hierarchy(name, at, |class| covered.contains(&class.name))
    }

    /// Starting from an uncovered selector, expand only abstract sealed
    /// nodes. Concrete classes have possible direct instances. A visited
    /// set keeps multiple inheritance from expanding a diamond repeatedly.
    fn covers_permitted(
        &self,
        symbols: &mut Symbols<'_>,
        selector: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        let Some(name) = selector.class_name() else {
            return Ok(false);
        };
        let mut pending = vec![name.to_owned()];
        let mut seen = HashSet::new();
        while let Some(name) = pending.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if self.records.contains(&name)
                || self.enums.contains(&name)
                || self.covers(symbols, &Ty::Class(name.clone()), at)?
            {
                continue;
            }
            let class = symbols.get(&name, at)?;
            if class.access & access::ABSTRACT == 0 || class.permitted_subclasses.is_empty() {
                return Ok(false);
            }
            pending.extend(class.permitted_subclasses.iter().cloned());
        }
        Ok(true)
    }
}

/// A switch bootstrap tests the primary type or constant. The selected
/// arm then binds variables, tests record components and evaluates guards.
pub(super) enum Check<'s> {
    Constant(Option<String>, Node<'s>),
    Pattern {
        patterns: Vec<(j::Pattern<'s>, Ty)>,
        guard: Option<j::Expression<'s>>,
        next: i32,
    },
}

impl Check<'_> {
    pub(super) fn has_guard(&self) -> bool {
        matches!(self, Self::Pattern { patterns, guard, .. } if guard.is_some() ||
            patterns.iter().any(|(pattern, _)| matches!(pattern, j::Pattern::RecordPattern(_))))
    }
}

pub(super) struct Dispatch<'a> {
    selector: &'a Ty,
    slot: u16,
    index: u16,
    top: Label,
    coverage: Coverage,
    retries: bool,
}

#[derive(Default)]
struct Table {
    arguments: Vec<BootstrapArg>,
    keys: Vec<(i32, Label)>,
    default: Option<Label>,
}

impl Table {
    fn add(&mut self, value: BootstrapArg, label: Label, at: Node<'_>) -> Result<()> {
        let index = self.next(at)?;
        self.keys.push((index, label));
        self.arguments.push(value);
        Ok(())
    }

    fn next(&self, at: Node<'_>) -> Result<i32> {
        i32::try_from(self.arguments.len()).map_err(|_| error(at, "too many switch labels"))
    }

    fn emit(
        self,
        code: &mut jolt_classfile::Code,
        selector: &Ty,
        enum_selector: bool,
        fallback: Label,
    ) {
        let name = if enum_selector {
            "enumSwitch"
        } else {
            "typeSwitch"
        };
        code.invoke_dynamic(
            name,
            &format!("({}I)I", selector.descriptor()),
            Bootstrap {
                owner: "java/lang/runtime/SwitchBootstraps".into(),
                name: name.into(),
                descriptor: concat!(
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;",
                    "Ljava/lang/invoke/MethodType;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;"
                )
                .into(),
                arguments: self.arguments,
            },
        );
        code.switch(self.keys, fallback);
    }
}

impl<'s> Body<'s, '_, '_> {
    /// TransPatterns.handleSwitch keeps the evaluated selector and the
    /// next bootstrap argument in locals across guard failures.
    pub(super) fn pattern_dispatch<'a>(
        &mut self,
        selector: &'a Ty,
        cases: Cases<'s>,
        entries: &mut [Arm<'s>],
        at: Node<'_>,
    ) -> Result<Dispatch<'a>> {
        let mut table = Table {
            default: cases.default,
            ..Default::default()
        };
        if let Some(null) = cases.null {
            table.keys.push((-1, null));
        }
        // A switch can have integer or string constants, never both.
        // The duplicate-checking maps preserve their source order.
        let mut constants = cases
            .names
            .into_keys()
            .map(BootstrapArg::Utf16)
            .chain(cases.integers.into_keys().map(BootstrapArg::Int));
        let count = entries.len();
        for (i, test) in cases.tests {
            let arm = &mut entries[i];
            match test {
                LabelTest::Pattern(case) => {
                    self.collect_patterns(selector, case, arm, &mut table, i + 1 == count)?;
                }
                LabelTest::Constant(site) => {
                    table.add(constants.next().at(site)?, arm.label, site)?;
                    arm.checks.push(Check::Constant(None, site));
                }
                LabelTest::Variant { owner, name, at } => {
                    let arg = if cases.enum_selector {
                        BootstrapArg::String(name.into())
                    } else {
                        BootstrapArg::EnumDesc {
                            owner: owner.clone(),
                            name: name.into(),
                        }
                    };
                    table.add(arg, arm.label, at)?;
                    arm.checks.push(Check::Constant(Some(owner), at));
                }
            }
        }
        let mut coverage = Coverage::default();
        for (owner, labels) in cases.enums {
            if labels.complete() {
                coverage.enums.insert(owner);
            }
        }

        let slot = self.temp(selector, at)?;
        let index = self.temp(&Ty::Int, at)?;
        if cases.null.is_none() {
            crate::inner::check_qualifier(&mut self.code, None);
        }
        self.code.reference_local(
            slot,
            verification_type(selector).unwrap_or_else(|| "java/lang/Object".into()),
        );
        self.code.store(Kind::Ref, slot);
        self.code.int(0);
        self.code.store(Kind::Int, index);
        let top = self.code.label();
        self.code.bind(top);
        self.code.entry_point();
        self.code.load(Kind::Ref, slot);
        self.code.load(Kind::Int, index);
        let unmatched = table.default.is_none().then(|| self.code.label());
        let fallback = table.default.or(unmatched).at(at)?;
        table.emit(&mut self.code, selector, cases.enum_selector, fallback);
        if let Some(label) = unmatched {
            self.unmatched_switch(label);
        }
        Ok(Dispatch {
            selector,
            slot,
            index,
            top,
            coverage,
            retries: false,
        })
    }

    fn collect_patterns(
        &mut self,
        selector: &Ty,
        case: j::SwitchLabel<'s>,
        arm: &mut Arm<'s>,
        table: &mut Table,
        last: bool,
    ) -> Result<()> {
        let at = case.syntax();
        let guard = match case.guard() {
            Some(j::SwitchGuardSyntax::Guard(g)) => Some(g.condition().at(at)?),
            Some(_) => return Err(feature(at)),
            None => None,
        };
        let first_key = table.keys.len();
        let mut patterns = Vec::new();
        let mut total = false;
        for part in case.items().at(at)?.elements().filter_map(item) {
            let j::SwitchLabelItem::CasePattern(p) = part else {
                return Err(error(at, "mixed patterns and constants"));
            };
            let pattern = p.pattern().at(at)?;
            let ty = self.switch_pattern_type(selector, pattern)?;
            // TransPatterns.toLoadableConstant narrows a supertype label
            // to the selector. The null type uses Object as its indy site.
            let supertype = *selector != Ty::Null && self.symbols.assignable(selector, &ty, at)?;
            let principal = if supertype { selector } else { &ty };
            let name = verification_type(principal).at(at)?;
            table.add(BootstrapArg::Class(name), arm.label, at)?;
            total = matches!(pattern, j::Pattern::TypePattern(_))
                && (supertype || *selector == Ty::Null);
            patterns.push((pattern, ty));
        }
        // The last unconditional pattern supplies the default offset,
        // but remains in the static bootstrap argument list.
        if last
            && total
            && table.default.is_none()
            && match guard {
                None => true,
                Some(expr) => self.constant_boolean(expr)? == Some(true),
            }
        {
            table.default = Some(arm.label);
            table.keys.truncate(first_key);
        }
        arm.checks.push(Check::Pattern {
            patterns,
            guard,
            next: table.next(at)?,
        });
        Ok(())
    }

    pub(super) fn finish_dispatch(
        &mut self,
        mut plan: Dispatch<'_>,
        default: bool,
        at: Node<'_>,
    ) -> Result<()> {
        // Gen.handleSwitch resolves continues before the pending breaks.
        if plan.retries {
            self.code.resolve_pending();
        }
        if plan.coverage.covers(self.symbols, plan.selector, at)? {
            if default {
                return Err(error(
                    at,
                    "unconditional pattern and default label in switch",
                ));
            }
        } else if !default && !plan.coverage.exhaustive(self.symbols, plan.selector, at)? {
            return Err(error(at, "non-exhaustive switch"));
        }
        Ok(())
    }

    pub(super) fn case_checks(
        &mut self,
        plan: &mut Dispatch<'_>,
        arm: Arm<'s>,
        falls: bool,
    ) -> Result<()> {
        let at = arm.entry.syntax();
        let trailing = matches!(arm.entry, j::SwitchEntrySyntax::SwitchBlockStatementGroup(g)
            if g.statements().is_none_or(|s| s.elements().next().is_none()));
        let binding = match (falls, trailing) {
            (false, _) => Binding::Emit,
            (true, true) => Binding::Trailing,
            (true, false) => Binding::Forbidden,
        };
        let base = self.locals.len();
        for check in arm.checks {
            match check {
                Check::Constant(owner, site) => {
                    let ty = owner.map(Ty::Class);
                    if plan.coverage.covers(
                        self.symbols,
                        ty.as_ref().unwrap_or(plan.selector),
                        site,
                    )? {
                        return Err(error(site, "constant dominated by an earlier case"));
                    }
                }
                Check::Pattern {
                    patterns,
                    guard,
                    next,
                } => {
                    self.pattern_label(plan, patterns, guard, next, binding, at)?;
                    if arm.empty_label && !trailing && self.locals.len() != base {
                        return Err(error(
                            at,
                            "cannot share a switch arm with a pattern binding",
                        ));
                    }
                    if trailing {
                        self.locals.truncate(base);
                    }
                }
            }
        }
        Ok(())
    }

    fn pattern_label(
        &mut self,
        plan: &mut Dispatch<'_>,
        patterns: Vec<(j::Pattern<'s>, Ty)>,
        guard: Option<j::Expression<'s>>,
        next_index: i32,
        binding: Binding,
        site: Node<'_>,
    ) -> Result<()> {
        let (first, primary) = patterns.first().at(site)?;
        let at = first.syntax();
        let base = self.locals.len();
        let miss = self.code.label();
        let matched = self.code.label();
        let skip = binding != Binding::Emit;
        let retest = !skip
            && patterns
                .iter()
                .skip(1)
                .any(|(_, ty)| ty.erasure() != primary.erasure());
        if retest {
            self.line(at);
        }
        let mut failed_test = retest;
        let mut alternatives = Coverage::default();
        let coverage = &mut plan.coverage;
        let mut comparisons = coverage.comparisons;
        let mut unconditional = guard.is_none();
        let count = patterns.len();
        for (i, (pattern, ty)) in patterns.into_iter().enumerate() {
            let more = i + 1 < count;
            let next = if more { self.code.label() } else { miss };
            let record = if skip && let j::Pattern::TypePattern(p) = pattern {
                let id = self.class.unit.text(p.name().at(at)?);
                self.local_modifiers(p.modifiers())?;
                self.check_local_name(id, pattern.syntax())?;
                if id != "_" && (count > 1 || binding == Binding::Forbidden) {
                    return Err(error(at, "cannot fall through into a pattern binding"));
                }
                None
            } else {
                self.bind_switch_pattern(plan.selector, plan.slot, pattern, &ty, next, retest)?
            };
            failed_test |= record.is_some();
            if count > 1 && self.locals.len() != base {
                return Err(error(
                    at,
                    "cannot share a switch arm with a pattern binding",
                ));
            }
            let mut dominated_by = |prior: &Coverage| {
                prior.dominates(
                    self.symbols,
                    &ty,
                    record.as_deref(),
                    pattern.syntax(),
                    &mut comparisons,
                )
            };
            if dominated_by(coverage)? || !unconditional && i != 0 && dominated_by(&alternatives)? {
                return Err(error(
                    pattern.syntax(),
                    "pattern dominated by an earlier case",
                ));
            }
            if i == 0
                && let Some(expr) = guard
            {
                unconditional = match self.constant_boolean(expr)? {
                    Some(false) => return Err(error(expr.syntax(), "guard is always false")),
                    Some(true) => true,
                    None => false,
                };
            }
            if unconditional {
                coverage.include(self.symbols, plan.selector, ty, record, at)?;
            } else if more {
                alternatives.include(self.symbols, plan.selector, ty, record, at)?;
            }
            if more && !skip {
                self.code.goto(matched);
                self.code.bind(next);
            }
        }
        coverage.comparisons = comparisons;
        self.code.bind(matched);
        if !unconditional || failed_test {
            let success = self.code.label();
            if let Some(expr) = guard.filter(|_| !unconditional) {
                self.guard_condition(expr, success)?;
            } else {
                self.code.goto(success);
            }
            self.code.bind(miss);
            self.line(at);
            self.code.int(next_index);
            self.code.store(Kind::Int, plan.index);
            self.code.loop_back(plan.top);
            self.code.bind(success);
            plan.retries = true;
        }
        Ok(())
    }
}
