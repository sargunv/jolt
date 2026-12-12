//! Reference patterns in switches (JLS §§14.11, 14.30). Dispatch runs
//! independently of the arm bodies so colon groups retain fall-through.
use std::collections::{HashMap, HashSet};

use jolt_classfile::{Condition, Invoke, Kind, Label, Op, access};
use jolt_classpath::Constant;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

use super::{Arm, Cases};
use crate::{
    Node, Required, Result,
    body::{Assignment, Body},
    constants, error, feature, item,
    symbols::Symbols,
    types::Ty,
};

/// Unguarded patterns indexed by array rank and erased class. Testing a
/// candidate walks its ancestors once, regardless of the number of labels.
#[derive(Default)]
struct Coverage {
    classes: HashMap<usize, HashSet<String>>,
    primitives: HashSet<String>,
    // Deconstruction can cover every component without being an
    // unconditional type pattern. A following default is still legal.
    records: HashSet<String>,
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

    fn covers(&self, symbols: &mut Symbols<'_>, ty: &Ty, at: Node<'_>) -> Result<bool> {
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
            if self.records.contains(&name) || self.covers(symbols, &Ty::Class(name.clone()), at)? {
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
        let patterns = std::mem::take(&mut cases.patterns);
        let default = cases.default.is_some();
        let all_variants = cases
            .variants
            .as_ref()
            .is_some_and(|v| v.len() == cases.names.len());
        if !cases.names.is_empty() || !cases.integers.is_empty() {
            let next = self.code.label();
            self.code.load(Kind::Ref, slot);
            self.dispatch(ty, cases, next, at)?;
            self.code.bind(next);
        }
        let mut coverage = Coverage::default();
        for (index, case) in patterns {
            let arm = &mut entries[index];
            self.pattern_label(ty, slot, case, arm, &mut coverage)?;
        }
        self.code.goto(fallback);
        if coverage.covers(self.symbols, ty, at)? {
            if default {
                return Err(error(
                    at,
                    "unconditional pattern and default label in switch",
                ));
            }
        } else if !default && !all_variants && !coverage.covers_permitted(self.symbols, ty, at)? {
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
        let grouped = if let j::SwitchEntrySyntax::SwitchBlockStatementGroup(group) = arm.entry {
            group
                .labels()
                .at(at)?
                .elements()
                .filter_map(item)
                .nth(1)
                .is_some()
        } else {
            false
        };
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
                    let (ty, complete) = self.test_record(selector, slot, pattern, next)?;
                    (ty, Some(complete))
                }
                _ => return Err(feature(at)),
            };
            if (grouped || more || !first) && self.locals.len() != base {
                return Err(error(
                    at,
                    "cannot share a switch arm with a pattern binding",
                ));
            }
            if coverage.covers(self.symbols, &ty, at)?
                || record.is_some() && coverage.records.contains(ty.class_name().at(at)?)
            {
                return Err(error(at, "pattern dominated by an earlier case"));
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
                match record {
                    None => coverage.add(&ty),
                    Some(true) => {
                        coverage.records.insert(ty.class_name().at(at)?.to_owned());
                    }
                    Some(false) => (),
                }
            }
            if more {
                self.code.goto(matched);
                self.code.bind(next);
            }
            first = false;
        }
        self.code.bind(matched);
        if let Some(expr) = guard {
            self.guard_captures(expr)?;
            self.guard_condition(expr, miss)?;
        }
        if grouped && self.locals.len() != base {
            return Err(error(at, "cannot share a switch arm with a guard binding"));
        }
        arm.bindings = self.locals.split_off(base);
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
                if local.reassigned || local.assigned != Assignment::Always {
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
