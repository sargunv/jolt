//! Reference patterns in switches (JLS §§14.11, 14.30). Dispatch runs
//! independently of the arm bodies so colon groups retain fall-through.
use std::collections::{HashMap, HashSet};

use jolt_classfile::{Condition, Invoke, Kind, Label, Op, access};
use jolt_classpath::Constant;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

use super::{Arm, Cases, LabelTest};
use crate::{
    Node, Required, Result,
    body::Body,
    constants, error, feature, item,
    patterns::{Component, Restriction},
    symbols::Symbols,
    types::Ty,
};

mod exhaustiveness;

/// A binding is harmless in a group of trailing labels because
/// they have no statements in which it could be used.
fn label_group(arm: &Arm<'_>, at: Node<'_>) -> Result<(bool, bool)> {
    let j::SwitchEntrySyntax::SwitchBlockStatementGroup(group) = arm.entry else {
        return Ok((false, false));
    };
    let trailing = group
        .statements()
        .is_none_or(|s| s.elements().next().is_none());
    let grouped = !trailing
        && group
            .labels()
            .at(at)?
            .elements()
            .filter_map(item)
            .nth(1)
            .is_some();
    Ok((trailing, grouped))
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

impl<'s> Body<'s, '_, '_> {
    pub(super) fn pattern_dispatch(
        &mut self,
        ty: &Ty,
        mut cases: Cases<'s>,
        entries: &mut [Arm<'s>],
        fallback: Label,
        at: Node<'_>,
    ) -> Result<()> {
        // Preserve the selector even when a guard changes the source of
        // the expression. A default or a total type pattern excludes null.
        let slot = self.temp(ty, at)?;
        self.code.store(Kind::Ref, slot);
        self.code.load(Kind::Ref, slot);
        if let Some(null) = cases.null.take() {
            self.code.jump(Condition::Null, null);
        } else {
            self.code.invoke(
                Invoke::Static,
                "java/util/Objects",
                "requireNonNull",
                "(Ljava/lang/Object;)Ljava/lang/Object;",
            );
            self.code.emit(Op::Pop);
        }
        let tests = std::mem::take(&mut cases.tests);
        // The maps detect duplicate constants across the whole switch.
        // Only the initial run can use one hash or integer dispatch.
        for (_, test) in &tests {
            match test {
                LabelTest::Integer(value, _) => {
                    cases.integers.remove(value);
                }
                LabelTest::String(value, _) => {
                    cases.names.remove(value);
                }
                _ => (),
            }
        }
        let default = cases.default.is_some();
        let mut coverage = Coverage::default();
        for (owner, labels) in cases.enums.drain() {
            if labels.complete() {
                coverage.enums.insert(owner);
            }
        }
        if !cases.names.is_empty() || !cases.integers.is_empty() {
            let next = self.code.label();
            self.code.load(Kind::Ref, slot);
            self.dispatch(ty, cases, next, at)?;
            self.code.bind(next);
        }
        for (index, test) in tests {
            let arm = &mut entries[index];
            match test {
                LabelTest::Pattern(case) => {
                    self.pattern_label(ty, slot, case, arm, &mut coverage)?;
                }
                LabelTest::Integer(_, at) | LabelTest::String(_, at)
                    if coverage.covers(self.symbols, ty, at)? =>
                {
                    return Err(error(at, "constant dominated by an earlier case"));
                }
                LabelTest::Integer(value, _) => {
                    self.code.load(Kind::Ref, slot);
                    ty.unbox(&mut self.code);
                    self.code.constant(jolt_classfile::Constant::Int(value));
                    self.code.jump(Condition::IntEq, arm.label);
                }
                LabelTest::String(value, _) => {
                    self.code.load(Kind::Ref, slot);
                    self.code.constant(jolt_classfile::Constant::Utf16(value));
                    self.code.invoke(
                        Invoke::Virtual,
                        "java/lang/String",
                        "equals",
                        "(Ljava/lang/Object;)Z",
                    );
                    self.code.jump(Condition::Ne, arm.label);
                }
                LabelTest::Variant { owner, name, at } => {
                    if coverage.covers(self.symbols, &Ty::Class(owner.clone()), at)? {
                        return Err(error(at, "enum constant dominated by an earlier case"));
                    }
                    self.test_variant(slot, &owner, name, arm.label);
                }
            }
        }
        self.code.goto(fallback);
        if coverage.covers(self.symbols, ty, at)? {
            if default {
                return Err(error(
                    at,
                    "unconditional pattern and default label in switch",
                ));
            }
        } else if !default && !coverage.exhaustive(self.symbols, ty, at)? {
            return Err(error(at, "non-exhaustive switch"));
        }
        Ok(())
    }

    fn pattern_label(
        &mut self,
        selector: &Ty,
        slot: u16,
        case: j::SwitchLabel<'s>,
        arm: &mut Arm<'s>,
        coverage: &mut Coverage,
    ) -> Result<()> {
        let at = case.syntax();
        let (trailing, grouped) = label_group(arm, at)?;
        let guard = match case.guard() {
            Some(j::SwitchGuardSyntax::Guard(g)) => Some(g.condition().at(at)?),
            Some(_) => return Err(feature(at)),
            None => None,
        };
        let base = self.locals.len();
        let miss = self.code.label();
        let matched = self.code.label();
        let mut items = case.items().at(at)?.elements().filter_map(item).peekable();
        let mut first = true;
        // A guard applies to the entire label. Its alternatives dominate
        // later alternatives within that label, even when the guard can
        // fail and leave the selector available to another label.
        let mut alternatives = Coverage::default();
        let mut comparisons = coverage.comparisons;
        let mut unconditional = guard.is_none();
        while let Some(part) = items.next() {
            let j::SwitchLabelItem::CasePattern(p) = part else {
                return Err(error(at, "mixed patterns and constants"));
            };
            let more = items.peek().is_some();
            let next = if more { self.code.label() } else { miss };
            let (ty, record) = match p.pattern().at(at)? {
                j::Pattern::TypePattern(pattern) => {
                    (self.test_pattern(selector, slot, pattern, next)?, None)
                }
                j::Pattern::RecordPattern(pattern) => {
                    let (ty, fields) = self.test_record(selector, slot, pattern, next)?;
                    (ty, Some(fields))
                }
                _ => return Err(feature(at)),
            };
            if (grouped || more || !first) && self.locals.len() != base {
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
                    p.syntax(),
                    &mut comparisons,
                )
            };
            if dominated_by(coverage)? || !unconditional && !first && dominated_by(&alternatives)? {
                return Err(error(p.syntax(), "pattern dominated by an earlier case"));
            }
            // Resolve a shared guard once, with the pattern in scope.
            if first && let Some(expr) = guard {
                unconditional = match constants::expression(self, expr)? {
                    Some((Ty::Boolean, Constant::Integer(0))) => {
                        return Err(error(expr.syntax(), "guard is always false"));
                    }
                    Some((Ty::Boolean, Constant::Integer(_))) => true,
                    _ => false,
                };
            }
            if unconditional {
                coverage.include(self.symbols, selector, ty, record, at)?;
            } else if more {
                alternatives.include(self.symbols, selector, ty, record, at)?;
            }
            if more {
                self.code.goto(matched);
                self.code.bind(next);
            }
            first = false;
        }
        coverage.comparisons = comparisons;
        self.code.bind(matched);
        if let Some(expr) = guard {
            self.guard_captures(expr)?;
            self.guard_condition(expr, miss)?;
        }
        if grouped && self.locals.len() != base {
            return Err(error(at, "cannot share a switch arm with a guard binding"));
        }
        if trailing {
            self.locals.truncate(base);
        } else {
            arm.bindings = self.locals.split_off(base);
        }
        self.code.goto(arm.label);
        self.code.bind(miss);
        Ok(())
    }

    /// Variables outside the guard, including the case's own pattern,
    /// must be effectively final when referenced in a guard (§6.5.6.1).
    fn guard_captures(&mut self, expr: j::Expression<'s>) -> Result<()> {
        let mut locals: HashMap<_, _> = self
            .locals
            .iter_mut()
            .map(|local| (local.name, local))
            .collect();
        for token in expr.syntax().tokens() {
            let at = token.parent();
            if j::NameExpression::cast(at).is_none()
                || at
                    .parent()
                    .is_some_and(|p| j::UnqualifiedMethodInvocation::cast(p).is_some())
            {
                continue;
            }
            if let Some(local) = locals.remove(self.class.unit.text(token)) {
                if local.reassigned || !local.assigned.is_assigned() {
                    return Err(error(
                        at,
                        format!("{} is not effectively final in guard", local.name),
                    ));
                }
                local.is_final = true;
            }
        }
        Ok(())
    }
}
