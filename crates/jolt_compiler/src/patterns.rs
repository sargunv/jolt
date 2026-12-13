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

//! Type and record patterns (JLS §14.30.2). A switch checks its primary
//! types during dispatch. Ordinary `instanceof` and nested patterns test
//! their operands before assigning the bindings.
use crate::{
    Node, Required, Result,
    body::{Body, PatternValue, verification_type},
    error, feature, item,
    symbols::dimensions,
    types::Ty,
    unsupported,
};
use jolt_classfile::{Condition, Kind, Label, access};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::HashSet;

/// Restrictions on one record component. Unconditional type patterns and
/// unnamed components both accept null. Nested deconstruction never does.
#[derive(PartialEq, Eq, Hash)]
pub(super) enum Restriction {
    Any,
    Type(Ty),
    Record(Ty, Vec<Component>),
}

#[derive(PartialEq, Eq, Hash)]
pub(super) struct Component {
    pub ty: Ty,
    pub restriction: Restriction,
}

/// TransPatterns.BasicBindingContext passes bindings up until the
/// enclosing block or lambda. Statement declarations keep their order,
/// whereas each expression declaration wraps the preceding let.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BindingContext {
    Statement,
    Expression(jolt_syntax::TextSize),
}

impl BindingContext {
    pub(super) fn enclosing(at: Node<'_>) -> Option<Self> {
        use j::JavaSyntaxKind as K;
        let mut context = None;
        for node in std::iter::successors(at.parent(), |n| n.parent()) {
            match K::from_raw(node.kind()) {
                K::Block | K::ClassBody | K::LambdaExpression => break,
                K::IfStatement
                | K::WhileStatement
                | K::DoStatement
                | K::BasicForStatement
                | K::Guard => {
                    context = Some(Self::Statement);
                }
                K::BinaryExpression | K::ConditionalExpression | K::InstanceofExpression => {
                    context = j::Expression::cast(node)
                        .map(|expr| Self::Expression(crate::body::expression_pos(expr)));
                }
                _ => (),
            }
        }
        context
    }
}

impl<'s> Body<'s, '_, '_> {
    /// Attribute a label before collecting the bootstrap arguments. No
    /// label variables enter scope until dispatch reaches this label.
    pub(super) fn switch_pattern_type(
        &mut self,
        selector: &Ty,
        pattern: j::Pattern<'s>,
    ) -> Result<Ty> {
        match pattern {
            j::Pattern::TypePattern(p) => self.binding_type(selector, p),
            j::Pattern::RecordPattern(p) => self.record_pattern_type(selector, p),
            _ => Err(feature(pattern.syntax())),
        }
    }

    fn binding_type(&mut self, source: &Ty, pattern: j::TypePattern<'s>) -> Result<Ty> {
        let at = pattern.syntax();
        let syntax = j::Type::cast(pattern.r#type().at(at)?.syntax()).at(at)?;
        let ty = self
            .symbols
            .ty(self.class.unit, syntax)?
            .array(dimensions(pattern.dimensions()), at)?;
        if ty.kind() != Kind::Ref {
            return Err(unsupported(at, "primitive type pattern"));
        }
        self.check_type_test(source, &ty, at)?;
        Ok(ty)
    }

    pub(super) fn pattern_slot(
        &mut self,
        value: &PatternValue,
        source: &Ty,
        at: Node<'_>,
    ) -> Result<u16> {
        if let PatternValue::Slot(slot) = value {
            return Ok(*slot);
        }
        if let PatternValue::Captured(i) = value {
            self.read_capture(*i, at)?;
        }
        let slot = self.temp(source, at)?;
        self.code.store(Kind::Ref, slot);
        Ok(slot)
    }

    pub(super) fn test_pattern(
        &mut self,
        source: &Ty,
        value: &PatternValue,
        pattern: j::TypePattern<'s>,
        miss: Label,
    ) -> Result<Option<u16>> {
        let ty = self.binding_type(source, pattern)?;
        self.bind_type_pattern(source, value, pattern, &ty, Some(miss))
    }

    fn declare_pattern(&mut self, pattern: j::TypePattern<'s>, ty: Ty) -> Result<Option<u16>> {
        let at = pattern.syntax();
        let token = pattern.name().at(at)?;
        let is_final = self.local_modifiers(pattern.modifiers())?;
        (self.class.unit.text(token) != "_")
            .then(|| self.declare(token, ty, is_final, true, at))
            .transpose()
    }

    pub(super) fn bind_type_pattern(
        &mut self,
        source: &Ty,
        value: &PatternValue,
        pattern: j::TypePattern<'s>,
        ty: &Ty,
        test: Option<Label>,
    ) -> Result<Option<u16>> {
        let at = pattern.syntax();
        // BasicBindingContext hoists the binding outside the temporary
        // for the operand. The store still runs only on the matching edge.
        let binding = self.declare_pattern(pattern, ty.clone())?;
        if binding.is_none() && test.is_none() {
            return Ok(None);
        }
        let name = verification_type(ty).at(at)?;
        let temp = if let PatternValue::Captured(i) = value {
            self.read_capture(*i, at)?;
            None
        } else {
            Some(self.pattern_slot(value, source, at)?)
        };
        if let Some(miss) = test {
            if let Some(slot) = temp {
                self.code.load(Kind::Ref, slot);
            }
            self.code.instance_of(&name);
            self.code.jump(Condition::Eq, miss);
        }
        if let Some(slot) = binding {
            // TransPatterns.visitBindingPattern emits the assignment as
            // an expression statement at the start of the pattern.
            if at.parent().is_some_and(|n| {
                j::InstanceofExpression::cast(n).is_some() || j::CasePattern::cast(n).is_some()
            }) {
                self.line(at);
            }
            if let PatternValue::Captured(i) = value {
                self.load_capture(*i, at)?;
            } else {
                self.code.load(Kind::Ref, temp.at(at)?);
            }
            // TransPatterns.convert compares erased types. A generic call
            // returning String at the source can still require checkcast.
            let erased = match value {
                PatternValue::Stack(Some(t)) => std::borrow::Cow::Borrowed(t),
                _ => source.erasure(),
            };
            if !self.symbols.assignable(&erased, &ty.erasure(), at)? {
                self.code.checkcast(&name);
            }
            self.code.store(Kind::Ref, slot);
        }
        Ok(temp.filter(|_| matches!(value, PatternValue::Stack(_))))
    }

    /// Infer omitted record arguments from the selector's parameterization
    /// (JLS §18.5.5). Preserve wildcard bounds for component reads.
    fn record_type(&mut self, source: &Ty, ty: Ty, at: Node<'_>) -> Result<Ty> {
        let Ty::Class(owner) = &ty else { return Ok(ty) };
        let bound = self.cast_bound(source, at)?;
        if bound.arguments().is_empty() || !self.symbols.raw_receiver(owner, &[], at)? {
            return Ok(ty);
        }
        let inferred = self.symbols.projected_arguments(owner, Some(&bound), at)?;
        let record = Ty::Applied(owner.clone(), inferred);
        self.symbols.validate_arguments(&record, at)?;
        Ok(record)
    }

    fn record_pattern_type(&mut self, source: &Ty, pattern: j::RecordPattern<'s>) -> Result<Ty> {
        let at = pattern.syntax();
        let syntax = j::Type::cast(pattern.r#type().at(at)?.syntax()).at(at)?;
        let declared = self.symbols.ty(self.class.unit, syntax)?;
        let ty = self.record_type(source, declared, at)?;
        if source.kind() != Kind::Ref || matches!(ty, Ty::Variable(..)) {
            return Err(error(at, "expected a record type"));
        }
        self.check_type_test(source, &ty, at)?;
        Ok(ty)
    }
}

/// TransPatterns.unrollRecordPattern makes a primary binding and a
/// conjunction of component tests. Each accessor reads an earlier binding.
/// The order here is the order of evaluation, including throwing reads.
pub(super) struct Record<'s> {
    pub steps: Vec<Step<'s>>,
    pub fields: Vec<Component>,
}

pub(super) struct Step<'s> {
    pub pattern: j::Pattern<'s>,
    pub ty: Ty,
    pub read: Option<Read>,
    slot: Option<u16>,
}

pub(super) struct Read {
    receiver: usize,
    method: String,
    descriptor: String,
    pub value: Ty,
    test: bool,
}

impl Step<'_> {
    fn unnamed(&self) -> bool {
        matches!(self.pattern,j::Pattern::TypePattern(p) if p.name().is_some_and(|name|j::lexical_text(name)=="_"))
    }
}

impl Record<'_> {
    /// The final exact primitive label is joined with null. A label
    /// with two alternatives cannot be combined in processCases.
    pub(super) fn common_prefix(&self, other: &Self, following: Option<&Self>) -> usize {
        let mut length = 0;
        let mut adjacent = following.is_some();
        while self.shares(other, length) {
            if other.steps[length].ty.kind() != Kind::Ref && !adjacent {
                break;
            }
            adjacent &= following.is_some_and(|r| other.shares(r, length));
            length += 1;
        }
        length
    }

    /// processCases compares the component expression after substituting
    /// the common binding. An unconditional reference check accepts null
    /// and cannot be peeled into a nested switch.
    pub(super) fn shares(&self, other: &Self, depth: usize) -> bool {
        let (Some(left), Some(right)) = (self.steps.get(depth + 1), other.steps.get(depth + 1))
        else {
            return false;
        };
        let (Some(a), Some(b)) = (&left.read, &right.read) else {
            return false;
        };
        a.test
            && b.test
            && self.steps[depth].unnamed() == other.steps[depth].unnamed()
            && a.receiver == b.receiver
            && a.method == b.method
            && a.value.erasure() == b.value.erasure()
            && self.steps[depth].ty.erasure() == other.steps[depth].ty.erasure()
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn unroll_record(
        &mut self,
        ty: &Ty,
        pattern: j::RecordPattern<'s>,
    ) -> Result<Record<'s>> {
        let mut steps = vec![Step {
            pattern: j::Pattern::RecordPattern(pattern),
            ty: ty.clone(),
            read: None,
            slot: None,
        }];
        let fields = self.unroll_components(&mut steps, 0, pattern)?;
        Ok(Record { steps, fields })
    }

    fn unroll_components(
        &mut self,
        steps: &mut Vec<Step<'s>>,
        receiver: usize,
        pattern: j::RecordPattern<'s>,
    ) -> Result<Vec<Component>> {
        let at = pattern.syntax();
        let mut ty = steps[receiver].ty.clone();
        // Attr.visitRecordPattern captures once for all components. Each
        // inferred binding projects its own substituted type out of that site.
        self.symbols
            .capture_arguments(std::slice::from_mut(&mut ty), at)?;
        let owner = ty.class_name().at(at)?;
        let components = checked_components(self.symbols.get(owner, at)?, at)?.to_vec();
        let mut patterns = pattern.components().at(at)?.elements().filter_map(item);
        let arity = || error(at, "record pattern has the wrong number of components");
        let first = steps.len();
        let mut fields = Vec::with_capacity(components.len());
        for component in components {
            let p = patterns.next().ok_or_else(arity)?.pattern().at(at)?;
            let value = self
                .symbols
                .member_type(
                    owner,
                    &component.descriptor,
                    component.signature.as_deref(),
                    Some(&ty),
                    at,
                )?
                .read_type();
            let value = self.symbols.upward(value, at)?;
            let (target, restriction) = self.component_type(&value, p)?;
            let test = restriction != Restriction::Any
                || (value.kind() != Kind::Ref && matches!(p, j::Pattern::TypePattern(_)));
            let read = Read {
                receiver,
                method: component.name,
                descriptor: format!("(){}", component.descriptor),
                value: value.clone(),
                test,
            };
            steps.push(Step {
                pattern: p,
                ty: target,
                read: Some(read),
                slot: None,
            });
            fields.push(Component {
                ty: value,
                restriction,
            });
        }
        if patterns.next().is_some() {
            return Err(arity());
        }
        // All sibling checks precede any descendant checks.
        for (i, field) in fields.iter_mut().enumerate() {
            if let j::Pattern::RecordPattern(nested) = steps[first + i].pattern {
                let children = self.nested_expression(nested.syntax(), |body| {
                    body.unroll_components(steps, first + i, nested)
                })?;
                field.restriction = Restriction::Record(steps[first + i].ty.clone(), children);
            }
        }
        Ok(fields)
    }

    fn component_type(&mut self, value: &Ty, pattern: j::Pattern<'s>) -> Result<(Ty, Restriction)> {
        let at = pattern.syntax();
        let j::Pattern::TypePattern(p) = pattern else {
            return match pattern {
                j::Pattern::MatchAllPattern(_) => Ok((value.clone(), Restriction::Any)),
                j::Pattern::RecordPattern(r) => {
                    let ty = self.record_pattern_type(value, r)?;
                    Ok((ty.clone(), Restriction::Record(ty, Vec::new())))
                }
                _ => Err(feature(at)),
            };
        };
        let syntax = j::Type::cast(p.r#type().at(at)?.syntax()).at(at)?;
        let dims = dimensions(p.dimensions());
        let mut tokens = syntax.syntax().tokens();
        let inferred = tokens
            .next()
            .is_some_and(|t| self.class.unit.text(t) == "var")
            && tokens.next().is_none();
        let ty = if inferred {
            if dims > 0 {
                return Err(error(at, "array dimensions on var pattern"));
            }
            value.clone()
        } else {
            self.symbols.ty(self.class.unit, syntax)?.array(dims, at)?
        };
        if ty != *value && (ty.kind() != Kind::Ref || value.kind() != Kind::Ref) {
            return Err(error(at, "incompatible primitive component pattern"));
        }
        if self.symbols.assignable(value, &ty, at)? {
            Ok((ty, Restriction::Any))
        } else {
            self.check_type_test(value, &ty, at)?;
            Ok((ty.clone(), Restriction::Type(ty)))
        }
    }

    /// TransPatterns.unrollRecordPattern visits all siblings before
    /// their nested checks. A later guard's bindings precede even the
    /// first guard's temporaries. Their widths are known from the record
    /// descriptors before the selector supplies any type arguments.
    pub(super) fn reserve_guard_record(&mut self, root: j::RecordPattern<'s>) -> Result<()> {
        let slot = self.reserve_slot(false, root.syntax())?;
        self.pattern_slots.insert(root.syntax().id(), slot);
        let mut pending = vec![root];
        while let Some(record) = pending.pop() {
            let at = record.syntax();
            let syntax = j::Type::cast(record.r#type().at(at)?.syntax()).at(at)?;
            let ty = self.symbols.ty(self.class.unit, syntax)?;
            let class = self.symbols.get(ty.class_name().at(at)?, at)?;
            let wide: Vec<_> = class
                .record_components
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|component| matches!(component.descriptor.as_str(), "J" | "D"))
                .collect();
            let start = pending.len();
            let components = record.components().at(at)?.elements().filter_map(item);
            for (component, wide) in components.zip(wide) {
                let pattern = component.pattern().at(at)?;
                match pattern {
                    j::Pattern::RecordPattern(nested) => pending.push(nested),
                    j::Pattern::TypePattern(p) if self.class.unit.text(p.name().at(at)?) != "_" => {
                    }
                    _ => continue,
                }
                let slot = self.reserve_slot(wide, pattern.syntax())?;
                self.pattern_slots.insert(pattern.syntax().id(), slot);
            }
            pending[start..].reverse();
        }
        Ok(())
    }

    /// `BasicBindingContext` reserves every binding before evaluating the
    /// first component. Grouped rows refer to the same prefix slots.
    pub(super) fn reserve_record(
        &mut self,
        record: &mut Record<'s>,
        shared: &[Step<'s>],
        reverse: bool,
    ) -> Result<()> {
        let count = record.steps.len();
        for i in 0..count {
            let i = if reverse { count - 1 - i } else { i };
            let step = &mut record.steps[i];
            let at = step.pattern.syntax();
            let common = shared.get(i).and_then(|s| s.slot);
            step.slot = match step.pattern {
                j::Pattern::TypePattern(p) => {
                    if let Some(slot) = common {
                        self.pattern_slots.insert(at.id(), slot);
                    }
                    let dest = self.declare_pattern(p, step.ty.clone())?;
                    if reverse && dest.is_none() {
                        self.temp(&step.ty, at)?;
                    }
                    dest
                }
                j::Pattern::RecordPattern(_) => Some(
                    match common.or_else(|| self.pattern_slots.remove(&at.id())) {
                        Some(slot) => slot,
                        None => self.temp(&step.ty, at)?,
                    },
                ),
                _ => None,
            };
        }
        Ok(())
    }

    pub(super) fn read_component(&mut self, record: &Record<'s>, index: usize) -> Result<()> {
        let step = &record.steps[index];
        let read = step.read.as_ref().at(step.pattern.syntax())?;
        let receiver = &record.steps[read.receiver];
        let at = receiver.pattern.syntax();
        self.code.load(Kind::Ref, receiver.slot.at(at)?);
        self.invoke_component(
            receiver.ty.class_name().at(at)?,
            &read.method,
            &read.descriptor,
            at,
        );
        if read.descriptor[2..] != read.value.descriptor() {
            self.code.checkcast(&verification_type(&read.value).at(at)?);
        }
        Ok(())
    }

    pub(super) fn assign_step(&mut self, step: &Step<'s>, source: &Ty, slot: u16) -> Result<()> {
        let Some(dest) = step.slot else { return Ok(()) };
        let at = step.pattern.syntax();
        self.line(at);
        self.code.load(source.kind(), slot);
        if !self
            .symbols
            .assignable(&source.erasure(), &step.ty.erasure(), at)?
        {
            self.code.checkcast(&verification_type(&step.ty).at(at)?);
        }
        self.code.store(step.ty.kind(), dest);
        Ok(())
    }

    pub(super) fn component_checks(
        &mut self,
        record: &Record<'s>,
        first: usize,
        miss: Label,
    ) -> Result<bool> {
        let mut can_fail = false;
        for (i, step) in record.steps.iter().enumerate().skip(first) {
            let at = step.pattern.syntax();
            let read = step.read.as_ref().at(at)?;
            // The synthetic instanceof starts its let expression at
            // the record, including the load of the accessor receiver.
            self.line(record.steps[read.receiver].pattern.syntax());
            self.read_component(record, i)?;
            let slot = self.temp(&read.value, at)?;
            let kind = read.value.kind();
            self.code.store(kind, slot);
            if read.test {
                self.code.load(kind, slot);
                if kind == Kind::Ref {
                    self.code.instance_of(&verification_type(&step.ty).at(at)?);
                } else {
                    // Gen's exact primitive test evaluates its operand
                    // into a second temporary and yields true.
                    let check = self.temp(&read.value, at)?;
                    self.code.store(kind, check);
                    self.code.int(1);
                }
                self.code.jump(Condition::Eq, miss);
                can_fail = true;
            }
            self.assign_step(step, &read.value, slot)?;
            self.end_scopes(slot);
        }
        Ok(can_fail)
    }

    pub(super) fn test_record(
        &mut self,
        source: &Ty,
        value: &PatternValue,
        pattern: j::RecordPattern<'s>,
        miss: Label,
    ) -> Result<Option<u16>> {
        let at = pattern.syntax();
        let ty = self.record_pattern_type(source, pattern)?;
        let mut record = self.unroll_record(&ty, pattern)?;
        let reverse = BindingContext::enclosing(at) != Some(BindingContext::Statement);
        self.reserve_record(&mut record, &[], reverse)?;
        let slot = self.pattern_slot(value, source, at)?;
        self.code.load(Kind::Ref, slot);
        self.code.instance_of(ty.class_name().at(at)?);
        self.code.jump(Condition::Eq, miss);
        let erased = match value {
            PatternValue::Stack(Some(ty)) => ty,
            _ => source,
        };
        self.assign_step(&record.steps[0], erased, slot)?;
        self.component_checks(&record, 1, miss)?;
        Ok((!matches!(value, PatternValue::Slot(_))).then_some(slot))
    }
}

/// A binary record's component metadata alone does not guarantee a usable
/// public accessor. Check all signatures in one pass before generating calls.
fn checked_components<'a>(
    class: &'a jolt_classpath::Class,
    at: Node<'_>,
) -> Result<&'a [jolt_classpath::RecordComponent]> {
    let components = class
        .record_components
        .as_deref()
        .ok_or_else(|| error(at, format!("{} is not a record", class.name)))?;
    let mut needed: HashSet<_> = components
        .iter()
        .map(|c| (c.name.as_str(), c.descriptor.as_str()))
        .collect();
    for method in &class.methods {
        if method.access & (access::STATIC | access::PUBLIC) == access::PUBLIC
            && let Some(result) = method.descriptor.strip_prefix("()")
        {
            needed.remove(&(method.name.as_str(), result));
        }
    }
    if needed.is_empty() {
        Ok(components)
    } else {
        Err(error(at, "missing record accessor"))
    }
}
