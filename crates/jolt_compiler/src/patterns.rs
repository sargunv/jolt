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
use jolt_classfile::{Condition, Invoke, Kind, Label, Op, access};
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

/// A switch has already tested the primary type unless a label
/// combines several alternatives with distinct primary classes.
#[derive(Clone, Copy)]
enum Primary<'a> {
    InstanceOf,
    Switch {
        selector: &'a Ty,
        test_primary: bool,
    },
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

    /// Emit the assignment and any component conditions for a selected
    /// label. A failed condition resumes the enclosing switch at `miss`.
    pub(super) fn bind_switch_pattern(
        &mut self,
        selector: &Ty,
        slot: u16,
        pattern: j::Pattern<'s>,
        ty: &Ty,
        miss: Label,
        test_primary: bool,
    ) -> Result<Option<Vec<Component>>> {
        match pattern {
            j::Pattern::TypePattern(p) => {
                self.bind_type_pattern(
                    selector,
                    &PatternValue::Slot(slot),
                    p,
                    ty,
                    test_primary.then_some(miss),
                )?;
                Ok(None)
            }
            j::Pattern::RecordPattern(p) => self.nested_expression(p.syntax(), |body| {
                let primary = Primary::Switch {
                    selector,
                    test_primary,
                };
                body.deconstruct(slot, p, ty, miss, primary).map(Some)
            }),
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
    ) -> Result<()> {
        let ty = self.binding_type(source, pattern)?;
        self.bind_type_pattern(source, value, pattern, &ty, Some(miss))
    }

    fn declare_pattern(&mut self, pattern: j::TypePattern<'s>, ty: Ty) -> Result<Option<u16>> {
        let at = pattern.syntax();
        let id = self.class.unit.text(pattern.name().at(at)?);
        let is_final = self.local_modifiers(pattern.modifiers())?;
        (id != "_")
            .then(|| self.declare(id, ty, is_final, true, at))
            .transpose()
    }

    fn bind_type_pattern(
        &mut self,
        source: &Ty,
        value: &PatternValue,
        pattern: j::TypePattern<'s>,
        ty: &Ty,
        test: Option<Label>,
    ) -> Result<()> {
        let at = pattern.syntax();
        // BasicBindingContext hoists the binding outside the temporary
        // for the operand. The store still runs only on the matching edge.
        let binding = self.declare_pattern(pattern, ty.clone())?;
        if binding.is_none() && test.is_none() {
            return Ok(());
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
        // Gen.genCond closes the operand's let-expression on both edges.
        if matches!(value, PatternValue::Stack(_)) {
            self.end_scopes(temp.at(at)?);
        }
        Ok(())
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

    pub(super) fn test_record(
        &mut self,
        source: &Ty,
        slot: u16,
        pattern: j::RecordPattern<'s>,
        miss: Label,
    ) -> Result<(Ty, Vec<Component>)> {
        self.nested_expression(pattern.syntax(), |body| {
            let ty = body.record_pattern_type(source, pattern)?;
            let fields = body.deconstruct(slot, pattern, &ty, miss, Primary::InstanceOf)?;
            Ok((ty, fields))
        })
    }

    fn deconstruct(
        &mut self,
        slot: u16,
        pattern: j::RecordPattern<'s>,
        ty: &Ty,
        miss: Label,
        primary: Primary<'_>,
    ) -> Result<Vec<Component>> {
        let at = pattern.syntax();
        let owner = ty.class_name().at(at)?;
        let class = self.symbols.get(owner, at)?;
        let components = checked_components(class, at)?;
        let patterns: Vec<_> = pattern
            .components()
            .at(at)?
            .elements()
            .filter_map(item)
            .collect();
        if components.len() != patterns.len() {
            return Err(error(
                at,
                "record pattern has the wrong number of components",
            ));
        }
        if !matches!(
            primary,
            Primary::Switch {
                test_primary: false,
                ..
            }
        ) {
            self.code.load(Kind::Ref, slot);
            self.code.instance_of(owner);
            self.code.jump(Condition::Eq, miss);
        }
        if components.is_empty() && matches!(primary, Primary::InstanceOf) {
            return Ok(Vec::new());
        }
        let components = components.to_vec();
        // TransPatterns.unrollRecordPattern introduces a synthetic binding
        // even for a record with no accessors.
        let receiver = self.temp(ty, at)?;
        if matches!(primary, Primary::Switch { .. }) {
            self.line(at);
        }
        self.code.load(Kind::Ref, slot);
        let cast = match primary {
            Primary::InstanceOf => true,
            Primary::Switch { selector, .. } => {
                !self
                    .symbols
                    .assignable(&selector.erasure(), &ty.erasure(), at)?
            }
        };
        if cast {
            self.code.checkcast(owner);
        }
        self.code.store(Kind::Ref, receiver);
        if components.is_empty() {
            return Ok(Vec::new());
        }
        // Only the invocation is protected. A failing generic checkcast or
        // an exception from a later guard must propagate unchanged.
        let handler = self.code.label();
        let mut fields = Vec::with_capacity(components.len());
        for (component, entry) in components.into_iter().zip(patterns) {
            let p = entry.pattern().at(at)?;
            let desc = format!("(){}", component.descriptor);
            let value = self
                .symbols
                .member_type(
                    owner,
                    &component.descriptor,
                    component.signature.as_deref(),
                    Some(ty),
                    at,
                )?
                .read_type();
            self.code.load(Kind::Ref, receiver);
            let start = self.code.label();
            let end = self.code.label();
            self.code.bind(start);
            self.code
                .invoke(Invoke::Virtual, owner, &component.name, &desc);
            self.code.bind(end);
            self.code
                .catch(start, end, handler, Some("java/lang/Throwable"));
            if value.descriptor() != component.descriptor {
                self.code
                    .checkcast(value.class_name().unwrap_or(&value.descriptor()));
            }
            let restriction = self.component_pattern(&value, p, miss)?;
            fields.push(Component {
                ty: value,
                restriction,
            });
        }
        self.match_handler(handler, at)?;
        Ok(fields)
    }

    fn component_pattern(
        &mut self,
        value: &Ty,
        pattern: j::Pattern<'s>,
        miss: Label,
    ) -> Result<Restriction> {
        let at = pattern.syntax();
        match pattern {
            j::Pattern::MatchAllPattern(_) => {
                self.code
                    .emit(if value.wide() { Op::Pop2 } else { Op::Pop });
                Ok(Restriction::Any)
            }
            j::Pattern::RecordPattern(nested) => {
                let slot = self.temp(value, at)?;
                self.code.store(value.kind(), slot);
                let (ty, fields) = self.test_record(value, slot, nested, miss)?;
                Ok(Restriction::Record(ty, fields))
            }
            j::Pattern::TypePattern(p) => {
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
                // Unlike a top-level instanceof, an unconditional component
                // pattern also binds a null reference.
                if self.symbols.assignable(value, &ty, at)? {
                    if let Some(dest) = self.declare_pattern(p, ty)? {
                        self.code.store(value.kind(), dest);
                    } else {
                        self.code
                            .emit(if value.wide() { Op::Pop2 } else { Op::Pop });
                    }
                    Ok(Restriction::Any)
                } else {
                    self.check_type_test(value, &ty, at)?;
                    self.bind_type_pattern(value, &PatternValue::Stack(None), p, &ty, Some(miss))?;
                    Ok(Restriction::Type(ty))
                }
            }
            j::Pattern::Bogus(_) => Err(feature(at)),
        }
    }

    fn match_handler(&mut self, handler: Label, at: Node<'_>) -> Result<()> {
        let done = self.code.label();
        self.code.goto(done);
        self.code.bind(handler);
        let cause = self.temp(&Ty::Class("java/lang/Throwable".into()), at)?;
        self.code.store(Kind::Ref, cause);
        self.code.new_object("java/lang/MatchException");
        self.code.emit(Op::Dup);
        self.code.load(Kind::Ref, cause);
        self.code.invoke(
            Invoke::Virtual,
            "java/lang/Throwable",
            "toString",
            "()Ljava/lang/String;",
        );
        self.code.load(Kind::Ref, cause);
        self.code.invoke(
            Invoke::Special,
            "java/lang/MatchException",
            "<init>",
            "(Ljava/lang/String;Ljava/lang/Throwable;)V",
        );
        self.code.emit(Op::AThrow);
        self.code.bind(done);
        Ok(())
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
