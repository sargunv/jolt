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
// Modified for Jolt on 2026-12-13. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Expression attribution and lowering. Resolve assignable locations once,
//! preserving Java's left-to-right receiver, index and argument evaluation.
mod arguments;
mod update;

use crate::capture::{Context, Finality};
use crate::diagnostic::{AssignmentIssue, ReceiverError, ReceiverUse, variable_position};
use crate::{
    Node, Required, Result,
    body::{Assignment, Body, ConditionalContext, LocalRole},
    constants::{self, Immediate},
    control::SwitchResult,
    error, feature,
    generics::{FunctionalContext, Inference, MethodBound},
    inner::Access,
    item, literals,
    symbols::{MethodLookup, MethodSearch, Phase, Resolved, dimensions},
    types::Ty,
};
use jolt_classfile::{Code, Field, Invoke, Kind, Op, TypeTarget, access};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::borrow::{Borrow, Cow};

/// A nested invocation can supply a type, require a target before its
/// remaining arguments are checked, or offer no information to the caller.
pub(crate) enum CallResult {
    Known(Ty),
    Deferred(Vec<Ty>),
    Unknown,
}

impl CallResult {
    pub(crate) fn known(self) -> Option<Ty> {
        match self {
            Self::Known(ty) => Some(ty),
            Self::Deferred(_) | Self::Unknown => None,
        }
    }
}

impl From<Option<Ty>> for CallResult {
    fn from(ty: Option<Ty>) -> Self {
        ty.map_or(Self::Unknown, Self::Known)
    }
}

/// The update can leave the old operand, the new value or nothing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Update {
    Postfix,
    Prefix,
    Discard,
}

impl Update {
    fn keeping(self, keep: bool) -> Self {
        if keep { self } else { Self::Discard }
    }

    fn result(self, ty: Ty) -> Ty {
        if self == Self::Discard { Ty::Void } else { ty }
    }
}

/// Gen.visitUnary narrows after arithmetic and before boxing.
pub(super) fn step(code: &mut Code, ty: &Ty, increment: bool, at: Node<'_>) -> Result<()> {
    let result = ty.promote(&Ty::Int, at)?;
    code.constant(match result {
        Ty::Double => jolt_classfile::Constant::Double(1.0),
        Ty::Float => jolt_classfile::Constant::Float(1.0),
        Ty::Long => jolt_classfile::Constant::Long(1),
        _ => jolt_classfile::Constant::Int(1),
    });
    code.emit(crate::operators::arithmetic(
        &result,
        if increment { "+" } else { "-" },
        at,
    )?);
    result.convert(ty, code);
    Ok(())
}

enum Place {
    Local(usize),
    Capture(usize),
    Field(Resolved, Ty, FieldAccess, bool),
    Element(Ty),
    Length,
}

/// The symbolic reference uses the qualifying type (§13.1). Keep the
/// declaring type in Resolved for final-field and initialization checks.
enum FieldAccess {
    Declared,
    Qualified(Box<str>),
    /// Gen.ClassReferenceVisitor records the selected class when folding
    /// a constant variable, including in the middle of a selector chain.
    ConstantQualifier(Box<str>),
    Accessor(Box<str>, bool),
}

pub(super) enum Receiver {
    Type(String),
    /// Type-variable qualifier, e.g. `T.CONSTANT`. No operand on the stack.
    TypeVariable(crate::types::TypeVar, String),
    Value(Ty),
    Super,
    OuterSuper {
        outer: String,
        parent: String,
    },
    InterfaceSuper(String),
    Implicit,
    Enclosing(String),
    Imported(Vec<Resolved>),
}

pub(super) fn invocation(flags: u16, interface: bool) -> Invoke {
    match (flags & access::STATIC != 0, interface) {
        (true, false) => Invoke::Static,
        (true, true) => Invoke::StaticInterface,
        (false, false) => Invoke::Virtual,
        (false, true) => Invoke::Interface,
    }
}

impl Receiver {
    fn variable(&self) -> Option<&crate::types::TypeVar> {
        match self {
            Self::TypeVariable(name, _) | Self::Value(Ty::Variable(name, _)) => Some(name),
            _ => None,
        }
    }

    /// Member lookup and access need different types for Outer.super.
    /// An explicit receiver of an enclosing type also has that type's
    /// protected access, including when written as Outer.this.
    fn enclosing(&self, symbols: &crate::symbols::Symbols<'_>, current: &str) -> Option<&str> {
        match self {
            Self::Enclosing(owner) | Self::OuterSuper { outer: owner, .. } => Some(owner),
            Self::Value(ty) => {
                let owner = ty.class_name()?;
                if !current
                    .strip_prefix(owner)
                    .is_some_and(|s| s.starts_with('$'))
                {
                    return None;
                }
                let mut class = current;
                while let Some(nest) = symbols.nests.get(class) {
                    if nest.owner == owner {
                        return Some(owner);
                    }
                    class = &nest.owner;
                }
                None
            }
            _ => None,
        }
    }

    /// `Gen.binaryQualifier` (JLS §13.1). The selected type determines both
    /// the symbolic reference and its invocation opcode. Preserve the
    /// declaration for type substitution and special calls such as getClass.
    fn invocation<'a>(
        &self,
        method: &'a Resolved,
        lookup: MethodLookup<'a>,
        symbols: &mut crate::symbols::Symbols<'_>,
        at: Node<'_>,
    ) -> Result<(Invoke, &'a str)> {
        let owner = lookup.owner(at)?;
        let flags = method.member.access;
        let (link, interface) = if method.owner == owner
            || matches!(self, Self::Imported(_))
            || flags & access::STATIC != 0
                && (flags & access::SYNTHETIC != 0 || matches!(self, Self::Enclosing(_)))
        {
            (method.owner.as_str(), method.interface)
        } else {
            // Resolve.findMethod treats Object's public methods as members
            // of an interface. On a class they retain Object as the owner.
            let object = method.owner == "java/lang/Object";
            let interface = (object && !matches!(lookup, MethodLookup::Intersection(_))
                || method.interface)
                && symbols.get(owner, at)?.access & access::INTERFACE != 0;
            if object && !interface {
                (method.owner.as_str(), false)
            } else {
                (owner, interface)
            }
        };
        let kind = match self {
            Self::InterfaceSuper(_) => Invoke::SpecialInterface,
            Self::Super if flags & access::STATIC == 0 => Invoke::Special,
            _ => invocation(flags, interface),
        };
        Ok((kind, link))
    }
}

/// Attribution supplies `ty` for overload selection and Java conversions.
/// The descriptor can leave a different reference type on the JVM stack.
/// `TransTypes` chooses any required checkcast only once the use is known.
pub(super) struct Operand {
    pub ty: Ty,
    pub erased: Option<Erasure>,
    // A method type parameter makes ?: a reference conditional even
    // when inference produces a numeric wrapper (§15.25).
    pub generic_result: bool,
}

/// TransTypes.cast preserves the source position of the erased expression.
/// Keep its identity through target typing and argument fragment assembly.
pub(super) struct Erasure {
    pub ty: Ty,
    invocation: Option<jolt_syntax::NodeId>,
}

impl Erasure {
    pub(super) fn checkcast(&self, code: &mut Code, name: &str) {
        if let Some(id) = self.invocation {
            code.update_annotation_position(id.index());
        }
        code.checkcast(name);
    }
}

impl Operand {
    pub(super) fn plain(ty: Ty) -> Self {
        // TransTypes.visitIdent uses the symbol's erasure even when
        // its descriptor agrees with the source type. A type variable
        // can be consumed through a bound other than its first.
        let erased = match &ty {
            Ty::Variable(_, bound) => Some(Erasure {
                ty: Ty::Class(bound.clone()),
                invocation: None,
            }),
            _ => None,
        };
        Self {
            ty,
            erased,
            generic_result: false,
        }
    }

    fn member(ty: Ty, descriptor: &str, at: Node<'_>) -> Result<Self> {
        let mut value = Self::plain(ty);
        if value.ty.kind() == Kind::Ref && descriptor != value.ty.descriptor() {
            value.erased = Some(Erasure {
                ty: Ty::parse(descriptor, at)?,
                invocation: None,
            });
        }
        Ok(value)
    }
}

enum Selector<'s> {
    Field(j::FieldAccessExpression<'s>),
    Call(j::QualifiedMethodInvocation<'s>),
    Index(j::ArrayAccessExpression<'s>),
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn expr(&mut self, expr: j::Expression<'s>) -> Result<Ty> {
        self.nested_expression(expr.syntax(), |body| body.lower(expr, true))
    }

    pub(super) fn discard(&mut self, expr: j::Expression<'s>) -> Result<()> {
        let ty = self.nested_expression(expr.syntax(), |body| body.lower(expr, false))?;
        if ty != Ty::Void {
            self.code.emit(if ty.wide() { Op::Pop2 } else { Op::Pop });
        }
        Ok(())
    }

    fn lower(&mut self, expr: j::Expression<'s>, keep: bool) -> Result<Ty> {
        if let Some(item) = crate::constants::immediate(self, expr)? {
            let ty = item.ty.clone();
            item.load(&mut self.code);
            return Ok(ty);
        }
        let operand = self.lower_dynamic(expr, keep)?;
        if keep {
            self.retype(&operand, &operand.ty, expr.syntax())?;
        }
        Ok(operand.ty)
    }

    /// `TransTypes.retype` and `coerce`. Reference contexts use the erased
    /// destination. Unboxing first needs the attributed wrapper type.
    pub(super) fn coercion(
        &mut self,
        from: &Ty,
        erased: &Ty,
        target: &Ty,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        let target = if target.kind() == Kind::Ref {
            target
        } else {
            from
        };
        let target = target.erasure();
        if self.symbols.assignable(erased, &target, at)? {
            return Ok(None);
        }
        self.symbols
            .check_reference_access(self.class.unit, &target, at)?;
        Ok(Some(match target.into_owned() {
            Ty::Class(name) => name,
            other => other.descriptor(),
        }))
    }

    /// Returns whether the coercion emitted a checkcast.
    pub(super) fn retype(&mut self, value: &Operand, target: &Ty, at: Node<'_>) -> Result<bool> {
        if let Some(erased) = &value.erased
            && let Some(name) = self.coercion(&value.ty, &erased.ty, target, at)?
        {
            erased.checkcast(&mut self.code, &name);
            return Ok(true);
        }
        Ok(false)
    }

    /// Lower an expression already determined not to be an immediate.
    pub(super) fn dynamic_operand(&mut self, expr: j::Expression<'s>) -> Result<Operand> {
        let expr = crate::operators::unparenthesized(expr)?;
        self.nested_expression(expr.syntax(), |body| body.lower_dynamic(expr, true))
    }

    fn lower_dynamic(&mut self, expr: j::Expression<'s>, keep: bool) -> Result<Operand> {
        use j::Expression as E;
        let at = expr.syntax();
        let ty = match expr {
            E::LambdaExpression(_) | E::MethodReferenceExpression(_) => {
                Err(error(at, "functional expression requires a target type"))
            }
            E::SwitchExpression(s) => self.switch_expr(s, SwitchResult::Standalone),
            E::LiteralExpression(lit) => self.literal(lit, false),
            E::ClassLiteralExpression(literal) => self.class_object(literal),
            E::ParenthesizedExpression(p) => self.expr(p.expression().at(at)?),
            E::ThisExpression(t) if t.qualifier().is_none() => {
                self.load_this(at)?;
                Ok(self.this_type(&self.class.name))
            }
            E::NameExpression(_) | E::FieldAccessExpression(_) | E::ArrayAccessExpression(_) => {
                let place = self.place(expr)?;
                return self.read_operand(&place, at, false);
            }
            E::MethodInvocationExpression(m) => return self.call(m, None),
            E::ObjectCreationExpression(o) => self.create_object(o, None),
            E::ThisExpression(t) => self.qualified_this(t),
            E::ArrayCreationExpression(a) => self.create_array(a),
            E::AssignmentExpression(a) => return self.assignment(a, keep),
            E::BinaryExpression(b) => self.binary(b),
            E::ConditionalExpression(c) => {
                Ok(self.conditional(c, ConditionalContext::Standalone)?.0)
            }
            E::UnaryExpression(u) => {
                let op = &*j::lexical_text(u.operator().at(at)?);
                let operand = u.operand().at(at)?;
                if op == "!" {
                    self.boolean_value(expr)
                } else if matches!(op, "++" | "--") {
                    self.increment(operand, op, Update::Prefix, keep)
                } else {
                    self.unary(operand, op)
                }
            }
            E::PostfixExpression(p) => self.increment(
                p.operand().at(at)?,
                &j::lexical_text(p.operator().at(at)?),
                Update::Postfix,
                keep,
            ),
            E::CastExpression(c) => self.cast_expression(c),
            E::InstanceofExpression(i)
                if matches!(
                    i.target(),
                    Some(
                        j::InstanceofTargetSyntax::TypePattern(_)
                            | j::InstanceofTargetSyntax::RecordPattern(_)
                    )
                ) =>
            {
                self.boolean_value(expr)
            }
            E::InstanceofExpression(i) => self.instance_of(i),
            _ => Err(feature(at)),
        }?;
        Ok(Operand::plain(ty))
    }

    fn assignment(&mut self, a: j::AssignmentExpression<'s>, keep: bool) -> Result<Operand> {
        let at = a.syntax();
        let lhs = j::Expression::cast(a.left().at(at)?.syntax()).at(at)?;
        let op = &*j::lexical_text(a.operator().at(at)?);
        let rhs = a.right().at(at)?;
        if op == "=" {
            let place = if self.before_super {
                self.early_assignment(lhs)?
            } else {
                self.place(lhs)?
            };
            let ty = self.place_type(&place).clone();
            // TransTypes.visitAssign translates the RHS against the erased
            // storage type, then retypes the result of the assignment.
            let result = match &place {
                Place::Field(r, ..) => Operand::member(ty, &r.member.descriptor, at)?,
                _ => Operand::plain(ty),
            };
            let storage = result.erased.as_ref().map_or(&result.ty, |e| &e.ty);
            self.store_after(&place, storage, lhs.syntax(), keep, |body| {
                body.assignment_conversion(
                    rhs,
                    &result.ty,
                    storage,
                    crate::diagnostic::Conversion::Assignment,
                )
                .map(drop)
            })?;
            return Ok(if keep {
                result
            } else {
                Operand::plain(Ty::Void)
            });
        }
        let first = self.next_slot;
        let (place, address) = self.update_place(lhs, Some(rhs))?;
        let ty = self.place_type(&place).clone();
        if let Place::Local(i) = place
            && ty == Ty::Int
            && matches!(op, "+=" | "-=")
            && let Some((
                Ty::Byte | Ty::Short | Ty::Char | Ty::Int,
                jolt_classpath::Constant::Integer(value),
            )) = crate::constants::expression(self, rhs)?
        {
            let delta = if op == "-=" {
                value.wrapping_neg()
            } else {
                value
            };
            return self
                .increment_local(i, lhs.syntax(), delta, Update::Prefix.keeping(keep))
                .map(Operand::plain);
        }
        // Lower.visitAssignop keeps an independent primitive update
        // inside one accessor. A dependent update reloads the address.
        if let Place::Field(field, _, FieldAccess::Accessor(owner, special), _) = &place
            && (ty.numeric() || ty == Ty::Boolean)
            && address.is_none()
            && field.member.access & access::FINAL == 0
            && self.guard_start.is_none()
        {
            let slot = self.symbols.accessors.reserve(owner);
            let (opcode, promoted, argument) =
                self.accessor_operand(&ty, op.trim_end_matches('='), rhs, at)?;
            let access = Access::Compound {
                slot,
                qualified_super: *special,
                opcode,
                promoted: &promoted,
                argument: &argument,
            };
            self.symbols
                .access_outer(owner, field, access, &mut self.code, at)?;
            return Ok(Operand::plain(ty));
        }
        // Gen.visitLetExpr loads its result even in statement context.
        let keep = keep || address.is_some() && self.next_slot > first;
        self.store_after(&place, &ty, lhs.syntax(), keep, |body| {
            body.read_update(&place, address, lhs.syntax())?;
            let result = if op == "+=" {
                body.add_assign(&ty, rhs, at)?
            } else {
                body.compound(&ty, op.trim_end_matches('='), rhs, at)?
            };
            body.cast(&result, &ty, at)
        })?;
        self.end_scopes(first);
        Ok(Operand::plain(if keep { ty } else { Ty::Void }))
    }

    fn cast_expression(&mut self, c: j::CastExpression<'s>) -> Result<Ty> {
        use j::Expression as E;
        let at = c.syntax();
        let ty = c.r#type().at(at)?;
        let operand = c.expression().at(at)?;
        if let j::Type::IntersectionType(bounds) = ty {
            return self.intersection_cast(bounds, operand, at);
        }
        let target = self.symbols.ty(self.class.unit, ty)?;
        if functional_operand(operand) {
            // A cast supplies a target to a lambda or method reference
            // directly. A conditional in a casting context is standalone.
            let mut inner = operand;
            while let E::ParenthesizedExpression(p) = inner {
                inner = p.expression().at(at)?;
            }
            if matches!(inner, E::ConditionalExpression(_) | E::SwitchExpression(_)) {
                return Err(error(
                    inner.syntax(),
                    "cast operand lacks a functional target",
                ));
            }
            self.expect(inner, &target)?;
        } else {
            let value = self.operand(operand, None)?;
            if target.kind() != Kind::Ref {
                self.retype(&value, &target, at)?;
            }
            let from = value.ty;
            self.check_catch_cast(operand, &target, at)?;
            // A reference cast targets checkcast. Other conversions have
            // no checkcast for the annotated type, so mark the first use
            // of the converted value, as javac does for numeric casts.
            if from.kind() == Kind::Ref && target.kind() == Kind::Ref {
                self.annotate_type(at, ty, TypeTarget::Cast(0))?;
                // Gen.visitTypeCast treats the null literal as Object when
                // deciding whether an explicit cast needs an instruction.
                if from == Ty::Null && target.class_name() != Some("java/lang/Object") {
                    self.code
                        .checkcast(target.class_name().unwrap_or(&target.descriptor()));
                } else {
                    self.reference_cast(&from, value.erased.as_ref().map(|e| &e.ty), &target, at)?;
                    if from != target
                        && !target.reifiable()
                        && !(matches!(target, Ty::Variable(..))
                            && self.symbols.is_subtype(&from, &target, at)?)
                    {
                        let source = self.cast_bound(&from, at)?;
                        if !self.symbols.checked_test(&source, &target, at)? {
                            crate::diagnostic::lint::unchecked(
                                self.class,
                                self.symbols,
                                at,
                                &self.locals,
                            );
                        }
                    }
                }
                return Ok(target);
            }
            self.cast(&from, &target, at)?;
        }
        self.annotate_type(at, ty, TypeTarget::Cast(0))?;
        Ok(target)
    }

    fn instance_of(&mut self, i: j::InstanceofExpression<'s>) -> Result<Ty> {
        let at = i.syntax();
        let ty = self.operand(i.expression().at(at)?, None)?.ty;
        if ty.kind() != Kind::Ref {
            return Err(error(at, "instanceof requires a reference"));
        }
        let t = j::Type::cast(i.target().at(at)?.syntax()).ok_or_else(|| feature(at))?;
        let target = self.symbols.ty(self.class.unit, t)?;
        self.check_catch_cast(i.expression().at(at)?, &target, at)?;
        self.check_type_test(&ty, &target, at)?;
        self.annotate_type(at, t, TypeTarget::InstanceOf)?;
        self.code
            .instance_of(target.class_name().unwrap_or(&target.descriptor()));
        Ok(Ty::Boolean)
    }

    pub(super) fn check_catch_cast(
        &mut self,
        mut operand: j::Expression<'s>,
        target: &Ty,
        at: Node<'_>,
    ) -> Result<()> {
        if self.control.catches.is_empty() || target.arguments().is_empty() {
            return Ok(());
        }
        while let j::Expression::ParenthesizedExpression(p) = operand {
            operand = p.expression().at(at)?;
        }
        if let j::Expression::NameExpression(n) = operand {
            let name = self.class.unit.text(n.identifier().at(at)?);
            if let Some(catch) = self.control.catches.iter().find(|catch| catch.name == name)
                && catch.alternatives.len() > 1
            {
                self.symbols
                    .check_catch_cast(&catch.alternatives, target, at)?;
            }
        }
        Ok(())
    }

    pub(super) fn check_type_test(&mut self, source: &Ty, target: &Ty, at: Node<'_>) -> Result<()> {
        let bounded = self.cast_bound(source, at)?;
        self.symbols.check_cast(&bounded, target, at)?;
        if source != target
            && *source != Ty::Null
            && !self.symbols.checked_test(&bounded, target, at)?
        {
            return Err(error(
                at,
                format!("unchecked type test from {source} to {target}"),
            ));
        }
        Ok(())
    }

    fn create_object(
        &mut self,
        o: j::ObjectCreationExpression<'s>,
        target: Option<&Ty>,
    ) -> Result<Ty> {
        let at = o.syntax();
        let ty = j::Type::cast(o.r#type().at(at)?.syntax()).at(at)?;
        let (allocated, qualifier) = if let Some(q) = o.qualifier() {
            let (allocated, qualifier) = self.qualified_new(q, ty)?;
            (allocated, Some(qualifier))
        } else {
            (self.symbols.ty(self.class.unit, ty)?, None)
        };
        let name = allocated.class_name().at(at)?;
        if self.symbols.visible_class(name, at)?.is_none() {
            return Err(error(at, format!("inaccessible constructor of {name}")));
        }
        if allocated
            .arguments()
            .iter()
            .any(|t| matches!(t, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)))
        {
            return Err(error(at, "wildcard in constructor type"));
        }
        let diamond = allocated.arguments().is_empty() && uses_diamond(o);
        let inferred;
        let explicit =
            self.symbols
                .invocation_types(self.class.unit, o.constructor_type_arguments(), at)?;
        if diamond && !explicit.is_empty() {
            return Err(error(
                at,
                "diamond cannot be combined with explicit constructor type arguments",
            ));
        }
        let receiver = if diamond {
            inferred = self.symbols.diamond_arguments(name, target, at)?;
            &inferred[..]
        } else {
            allocated.arguments()
        };
        let site = Inference {
            receiver,
            enclosing: allocated.enclosing_type(),
            diamond,
            explicit: &explicit,
            ..Inference::default()
        };
        // Annotate.TypeAnnotate.visitNewClass scans the constructor's
        // explicit arguments before the type being instantiated.
        self.annotate_invocation(o.constructor_type_arguments())?;
        self.annotate_new(o, ty, name)?;
        if let Some(body) = o.body() {
            return self.anonymous(o, body, &allocated, site, qualifier);
        }
        if self.symbols.get(name, at)?.access & (access::ABSTRACT | access::ENUM) != 0 {
            return Err(error(at, "cannot instantiate abstract type"));
        }
        self.code.new_object(name);
        self.code.emit(Op::Dup);
        if let Some((_, code)) = qualifier {
            self.code.append(code);
        } else {
            self.implicit_outer(name, false, at)?;
        }
        let result = self.construct_as(name, o.arguments(), site, at)?;
        Ok(if !diamond {
            allocated
        } else if let Ty::Inner(_, inner) = allocated {
            result.with_owner(inner.owner)
        } else {
            result
        })
    }

    fn class_object(&mut self, literal: j::ClassLiteralExpression<'s>) -> Result<Ty> {
        let ty = self.symbols.class_literal(self.class.unit, literal)?;
        let reference = ty.kind() == Kind::Ref;
        let class = ty.class_literal_argument();
        if reference {
            if let Some(name) = class.class_name() {
                self.code.class_literal(name);
            } else {
                self.code.class_literal(&class.descriptor());
            }
        } else {
            let wrapper = class.class_name().at(literal.syntax())?;
            self.code
                .field(Field::GetStatic, wrapper, "TYPE", "Ljava/lang/Class;");
        }
        Ok(Ty::Applied("java/lang/Class".into(), vec![class]))
    }

    pub(super) fn literal(&mut self, lit: j::LiteralExpression<'s>, negative: bool) -> Result<Ty> {
        let (ty, value) = literals::literal(lit, negative)?;
        if let Some(v) = value {
            self.code.constant(literals::constant(&v));
        } else {
            self.code.emit(Op::AConstNull);
        }
        Ok(ty)
    }

    pub(super) fn fragment(&mut self, expr: j::Expression<'s>) -> Result<(Ty, Code)> {
        self.code_fragment(|body| body.expr(expr))
    }

    pub(super) fn code_fragment<T>(
        &mut self,
        emit: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<(T, Code)> {
        let outer = std::mem::take(&mut self.code);
        let value = emit(self);
        let code = std::mem::replace(&mut self.code, outer);
        Ok((value?, code))
    }

    pub(super) fn expect(&mut self, expr: j::Expression<'s>, target: &Ty) -> Result<()> {
        self.assignment_operand(expr, target).map(drop)
    }

    pub(super) fn assignment_operand(
        &mut self,
        expr: j::Expression<'s>,
        target: &Ty,
    ) -> Result<Ty> {
        self.assignment_conversion(
            expr,
            target,
            target,
            crate::diagnostic::Conversion::Assignment,
        )
    }

    pub(super) fn assignment_compatible(
        &mut self,
        from: &Ty,
        to: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        let converts = if matches!(from, Ty::Variable(..)) && !to.arguments().is_empty() {
            self.variable_assignment(from, to, at)?
        } else {
            self.symbols.convertible(from, to, at)?
        };
        Ok(converts || self.secondary_assignment(from, to, at)?)
    }

    /// Inference uses the source target. Field stores use their JVM descriptor.
    pub(super) fn assignment_conversion(
        &mut self,
        expr: j::Expression<'s>,
        target: &Ty,
        destination: &Ty,
        context: crate::diagnostic::Conversion,
    ) -> Result<Ty> {
        let (operand, item) = self.deferred_operand(expr, Some(target), context)?;
        let at = expr.syntax();
        self.retype(&operand, destination, at)?;
        self.assign_value(operand.ty, item, target, at, context)
    }

    pub(super) fn assign_value(
        &mut self,
        ty: Ty,
        item: Option<Immediate>,
        target: &Ty,
        at: Node<'_>,
        context: crate::diagnostic::Conversion,
    ) -> Result<Ty> {
        if self.assignment_compatible(&ty, target, at)? {
            if self.symbols.unchecked_conversion(&ty, target, at)? {
                crate::diagnostic::lint::unchecked(self.class, self.symbols, at, &self.locals);
            }
            ty.adapt_item(item, target, &mut self.code, self.class.unit.lexical, at);
            return Ok(ty);
        }
        // JLS §5.2 allows representable integer constants to narrow before
        // boxing in assignment contexts.
        let boxed = target.primitive().filter(|t| {
            matches!(target, Ty::Class(_)) && matches!(t, Ty::Byte | Ty::Short | Ty::Char)
        });
        let narrowed = boxed.as_ref().unwrap_or(target);
        if !item.as_ref().is_some_and(|item| item.fits(narrowed)) {
            return Err(crate::diagnostic::incompatible(
                at,
                ty,
                target,
                context,
                self.symbols,
            ));
        }
        narrowed.adapt_item(item, target, &mut self.code, self.class.unit.lexical, at);
        Ok(ty)
    }

    pub(super) fn initializer(&mut self, value: j::VariableInitializer<'s>, ty: &Ty) -> Result<()> {
        self.initialize_value(value.value().at(value.syntax())?, ty)
    }

    fn initialize_value(&mut self, value: j::VariableInitializerValue<'s>, ty: &Ty) -> Result<()> {
        let node = value.syntax();
        if let Some(array) = j::ArrayInitializer::cast(node) {
            let Ty::Array(element) = ty else {
                return Err(error(node, "array initializer requires an array"));
            };
            self.array_literal(array, element)
        } else {
            self.expect(j::Expression::cast(node).at(node)?, ty)
        }
    }

    fn array_literal(&mut self, array: j::ArrayInitializer<'s>, element: &Ty) -> Result<()> {
        check_array_element(element, array.syntax())?;
        let values = array
            .values()
            .into_iter()
            .flat_map(j::VariableInitializerList::elements)
            .filter_map(item);
        let values = values.collect::<Vec<_>>();
        self.code.int(
            i32::try_from(values.len()).map_err(|_| error(array.syntax(), "array too large"))?,
        );
        self.code.new_array(&element.descriptor());
        for (index, value) in (0_i32..).zip(values) {
            self.code.emit(Op::Dup);
            self.code.int(index);
            self.initialize_value(value, element)?;
            self.code.emit(element.array_ops().1);
        }
        Ok(())
    }

    fn create_array(&mut self, a: j::ArrayCreationExpression<'s>) -> Result<Ty> {
        let at = a.syntax();
        let base = j::Type::cast(a.r#type().at(at)?.syntax()).at(at)?;
        let ty = self.symbols.ty(self.class.unit, base)?;
        self.annotate_array(a, base)?;
        let mut dims = a
            .dimension_expressions()
            .into_iter()
            .flat_map(j::DimExpressionList::elements)
            .filter_map(item);
        if let Some(lit) = a.initializer() {
            if dims.next().is_some() {
                return Err(error(at, "cannot specify size with initializer"));
            }
            let ty = ty.array(dimensions(a.dimensions()), at)?;
            let Ty::Array(inner) = &ty else {
                return Err(error(at, "expected array"));
            };
            self.array_literal(lit, inner)?;
            Ok(ty)
        } else {
            check_array_element(&ty, at)?;
            // JLS §15.10.2: evaluate all sizes left to right before
            // checking for a negative dimension or allocating anything.
            let mut sizes = 0_u8;
            for dim in dims {
                sizes = sizes
                    .checked_add(1)
                    .ok_or_else(|| error(at, "array has more than 255 dimensions"))?;
                self.expect(dim.expression().at(at)?, &Ty::Int)?;
            }
            if sizes == 0 {
                return Err(error(at, "missing array dimension"));
            }
            let rank = usize::from(sizes) + dimensions(a.dimensions());
            let array = ty.array(rank, at)?;
            self.code.allocate_array(array.descriptor(), sizes);
            Ok(array)
        }
    }

    pub(super) fn load_this(&mut self, at: Node<'_>) -> Result<()> {
        self.load_receiver(None, ReceiverUse::This, at)
    }

    /// Postfix chains have no parser depth limit. Collect their selectors
    /// once, then evaluate the receiver and arguments in source order.
    pub(super) fn receiver(&mut self, expr: j::Expression<'s>) -> Result<Receiver> {
        Ok(self.call_receiver(expr)?.0)
    }

    /// A method descriptor can return a more precise type than the
    /// receiver's first bound. Preserve it until the next selection.
    fn call_receiver(&mut self, mut expr: j::Expression<'s>) -> Result<(Receiver, Option<Ty>)> {
        use j::Expression as E;
        let mut chain = Vec::new();
        loop {
            let at = expr.syntax();
            expr = match expr {
                E::FieldAccessExpression(f) => {
                    chain.push(Selector::Field(f));
                    f.receiver().at(at)?
                }
                E::MethodInvocationExpression(m) => {
                    let j::MethodInvocationFormSyntax::QualifiedMethodInvocation(q) =
                        m.form().at(at)?
                    else {
                        break;
                    };
                    self.annotate_invocation(q.type_arguments())?;
                    chain.push(Selector::Call(q));
                    q.receiver().at(at)?
                }
                E::ArrayAccessExpression(a) => {
                    chain.push(Selector::Index(a));
                    a.array().at(at)?
                }
                _ => break,
            };
        }
        let mut receiver = self.receiver_head(expr, &mut chain)?;
        let mut stack_type = None;
        for step in chain.into_iter().rev() {
            let previous = stack_type.take();
            receiver = Receiver::Value(match step {
                Selector::Field(f) => {
                    let at = f.syntax();
                    let name = self.class.unit.text(f.name().at(at)?);
                    let place = self.field_place(&receiver, name, at)?;
                    self.read(&place, at, false)?
                }
                Selector::Call(q) => {
                    let at = q.syntax();
                    let name = self
                        .class
                        .unit
                        .text(q.name().at(at)?.element().first_token().at(at)?);
                    let value = self.method_call(
                        (&receiver, previous.as_ref()),
                        name,
                        q.arguments(),
                        q.type_arguments(),
                        None,
                        at,
                    )?;
                    if !self.retype(&value, &value.ty, at)? && matches!(value.ty, Ty::Variable(..))
                    {
                        stack_type = value.erased.map(|erased| erased.ty);
                    }
                    value.ty
                }
                Selector::Index(a) => {
                    let Receiver::Value(array) = receiver else {
                        return Err(error(a.syntax(), "expected array"));
                    };
                    let place = self.index_place(array, a)?;
                    self.read(&place, a.syntax(), false)?
                }
            });
        }
        Ok((receiver, stack_type))
    }

    fn receiver_head(
        &mut self,
        expr: j::Expression<'s>,
        chain: &mut Vec<Selector<'s>>,
    ) -> Result<Receiver> {
        let at = expr.syntax();
        if let j::Expression::SuperExpression(s) = expr {
            return self.super_receiver(s);
        }
        if let j::Expression::NameExpression(n) = expr {
            let first = self.class.unit.text(n.identifier().at(at)?);
            if !self.locals.iter().any(|l| l.name == first)
                && self.class.lexical_capture(first).is_none()
                && self
                    .symbols
                    .simple_field(self.class.unit, &self.class.name, first, at)?
                    .is_none()
            {
                // A dotted prefix may name a package and member type. Bound
                // speculative classpath lookups independently of chain length.
                let mut name = first.to_owned();
                let mut fields = 0;
                for step in chain.iter().rev().take(32) {
                    let Selector::Field(f) = step else { break };
                    name.push('/');
                    name.push_str(self.class.unit.text(f.name().at(at)?));
                    fields += 1;
                }
                loop {
                    if let Some(receiver) =
                        self.symbols
                            .expression_qualifier(self.class.unit, &name, at)?
                    {
                        if let Receiver::Type(owner) = &receiver {
                            let site = if fields > 0
                                && let Selector::Field(f) = &chain[chain.len() - fields]
                            {
                                f.syntax()
                            } else {
                                at
                            };
                            crate::diagnostic::lint::type_use(
                                self.class,
                                self.symbols,
                                owner,
                                site,
                                &self.locals,
                            );
                        }
                        chain.truncate(chain.len() - fields);
                        return Ok(receiver);
                    }
                    let Some(end) = name.rfind('/') else { break };
                    name.truncate(end);
                    fields -= 1;
                }
            }
        }
        Ok(Receiver::Value(self.expr(expr)?))
    }

    fn owner<'a>(&'a self, receiver: &'a Receiver, at: Node<'_>) -> Result<&'a str> {
        match receiver {
            Receiver::Type(name)
            | Receiver::TypeVariable(_, name)
            | Receiver::InterfaceSuper(name)
            | Receiver::Enclosing(name)
            | Receiver::Value(
                Ty::Class(name) | Ty::Applied(name, _) | Ty::Inner(name, _) | Ty::Variable(_, name),
            ) => Ok(name),
            Receiver::Imported(methods) => MethodLookup::Imported(methods).owner(at),
            Receiver::Implicit => Ok(&self.class.name),
            Receiver::Super => Ok(&self.class.parent),
            Receiver::OuterSuper { parent, .. } => Ok(parent),
            Receiver::Value(Ty::Array(_) | Ty::Wildcard) => Ok("java/lang/Object"),
            Receiver::Value(_) => Err(error(at, "cannot dereference this expression")),
        }
    }

    fn prepare_receiver(
        &mut self,
        receiver: &Receiver,
        member: &Resolved,
        at: Node<'_>,
    ) -> Result<()> {
        // A type variable has the inherited members of its bounds
        // (§4.4), even inside the declaring class's own nest.
        if member.member.access & access::PRIVATE != 0 && receiver.variable().is_some() {
            return Err(self.symbols.member_access_error(member, at));
        }
        if let Receiver::Value(Ty::Class(owner) | Ty::Applied(owner, _) | Ty::Inner(owner, _)) =
            receiver
            && let Err(failure) = self.symbols.check_type_access(self.class.unit, owner, at)
        {
            return Err(self.symbols.site_access_error(member, at, failure));
        }
        if let Receiver::InterfaceSuper(qualifier) = receiver {
            self.check_default_call(qualifier, member, at)?;
        }
        if matches!(
            receiver,
            Receiver::Super | Receiver::OuterSuper { .. } | Receiver::InterfaceSuper(_)
        ) && member.member.access & access::ABSTRACT != 0
        {
            return Err(error(at, "cannot invoke an abstract superclass method"));
        }
        if member.interface
            && member.member.access & access::STATIC != 0
            && member.member.descriptor.starts_with('(')
            && matches!(
                receiver,
                Receiver::Value(_) | Receiver::Super | Receiver::OuterSuper { .. }
            )
        {
            return Err(error(
                at,
                "static interface method requires a type qualifier",
            ));
        }
        if let Receiver::Value(ty) = receiver
            && member.member.access & access::PROTECTED != 0
            && member.member.access & access::STATIC == 0
            && crate::symbols::package(&member.owner) != self.class.unit.package
            && receiver.enclosing(self.symbols, &self.class.name).is_none()
            && !self
                .symbols
                .assignable(ty, &Ty::Class(self.class.name.clone()), at)?
        {
            return Err(self.symbols.member_access_error(member, at));
        }
        match (receiver, member.member.access & access::STATIC != 0) {
            (Receiver::Implicit, false) => {
                self.load_receiver(None, ReceiverUse::Member(member), at)?;
            }
            (Receiver::Enclosing(owner), false) => {
                self.load_receiver(Some(owner), ReceiverUse::Member(member), at)?;
            }
            // The explicit super expression was resolved before selection.
            (Receiver::Super, false) => self.code.load(Kind::Ref, 0),
            (Receiver::Type(_) | Receiver::TypeVariable(..), false) => {
                return Err(ReceiverUse::Member(member).invalid(at, self.symbols, false));
            }
            (Receiver::Value(_) | Receiver::OuterSuper { .. }, true) => {
                self.code.emit(Op::Pop);
            }
            _ => (),
        }
        Ok(())
    }

    pub(super) fn qualified_super(
        &mut self,
        owner: &str,
        q: j::ConstructorQualifier<'s>,
    ) -> Result<()> {
        let at = q.syntax();
        let outer = self
            .symbols
            .get(owner, at)?
            .enclosing_class
            .clone()
            .ok_or_else(|| error(at, "qualified super requires an inner superclass"))?;
        let ty = match q {
            j::ConstructorQualifier::Expression(e) => self.expr(e)?,
            j::ConstructorQualifier::Name(n) => {
                let name = self.class.unit.text(n.identifier().at(at)?);
                let place = if let Some(i) = self.locals.iter().rposition(|l| l.name == name) {
                    Place::Local(i)
                } else {
                    self.field_place(&Receiver::Implicit, name, at)?
                };
                self.read(&place, at, false)?
            }
            j::ConstructorQualifier::QualifiedName(_) => return Err(feature(at)),
        };
        let Some(name) = ty.class_name() else {
            return Err(error(at, "expected an enclosing instance"));
        };
        if !self.symbols.hierarchy(name, at, |c| c.name == outer)? {
            return Err(error(at, "incompatible enclosing instance"));
        }
        if let j::ConstructorQualifier::Expression(expr) = q
            && !crate::inner::needs_null_check(expr, &ty, &self.class.name)
        {
            return Ok(());
        }
        let pos = match q {
            j::ConstructorQualifier::Expression(e) => crate::body::expression_pos(e),
            _ => at.text_range().start(),
        };
        crate::inner::check_qualifier(&mut self.code, self.class.unit.lexical.line(pos));
        Ok(())
    }

    /// A resource access evaluates its owner and reads the variable once,
    /// before the synthetic cleanup scope opens (JLS §14.20.3).
    pub(super) fn resource_access(&mut self, expr: j::Expression<'s>) -> Result<Ty> {
        let at = expr.syntax();
        let place = self.place(expr)?;
        match &place {
            Place::Local(i) => {
                let flow = &mut self.symbols.capture_flow;
                let id = self.locals[*i].binding(flow);
                flow.reference(id, at, Context::Resource);
            }
            // CaptureAnalyzer.visitTry checks the resource before scanning
            // its expression as a lambda or inner-class capture.
            Place::Capture(i) => self.symbols.capture_flow.reference(
                self.class.captures[*i].binding,
                at,
                Context::Resource,
            ),
            Place::Field(r, ..) => {
                // Only locals can become effectively final. A field's
                // declaration already determines the result.
                if r.member.access & access::FINAL == 0 {
                    self.symbols.log.at(
                        self.class.unit.source,
                        Context::Resource.error(&r.member.name, variable_position(at)),
                    );
                }
            }
            Place::Length | Place::Element(_) => {
                return Err(error(at, "resource must be final or effectively final"));
            }
        }
        self.read(&place, at, false)
    }

    /// JLS §8.8.7.1 permits a write to a field declared by this class
    /// with no initializer. The verifier permits only putfield on the
    /// uninitialized receiver. Reads, increments and compound assignments
    /// therefore still go through the ordinary receiver checks.
    fn early_assignment(&mut self, mut lhs: j::Expression<'s>) -> Result<Place> {
        use j::Expression as E;
        while let E::ParenthesizedExpression(p) = lhs {
            lhs = p.expression().at(p.syntax())?;
        }
        let at = lhs.syntax();
        let (name, qualified, parent) = match lhs {
            E::NameExpression(n) => {
                let name = self.class.unit.text(n.identifier().at(at)?);
                if self.locals.iter().any(|l| l.name == name)
                    || self.class.lexical_capture(name).is_some()
                {
                    return self.place(lhs);
                }
                (name, false, false)
            }
            E::FieldAccessExpression(f) => {
                let mut receiver = f.receiver().at(at)?;
                while let E::ParenthesizedExpression(p) = receiver {
                    receiver = p.expression().at(p.syntax())?;
                }
                let (qualifier, parent) = match receiver {
                    E::ThisExpression(t) => (t.qualifier(), false),
                    E::SuperExpression(s) => (s.qualifier(), true),
                    _ => return self.place(lhs),
                };
                if let Some(q) = qualifier
                    && self.qualifier_type(q, at)? != self.class.name
                {
                    return self.place(lhs);
                }
                (
                    self.class.unit.text(f.name().at(at)?),
                    qualifier.is_some(),
                    parent,
                )
            }
            _ => return self.place(lhs),
        };
        let owner = &self.class.name;
        let site = if parent { &self.class.parent } else { owner };
        let Some(member) = self.symbols.field(owner, site, name, false, at)? else {
            return self.place(lhs);
        };
        // Attr.checkAssignable checks a final field first, then tests
        // ownership and initialization for an early instance assignment.
        let is_static = member.member.access & access::STATIC != 0;
        let initialized = member.owner == *owner
            && self
                .class
                .field_sites
                .get(name)
                .and_then(|&(site, _)| j::VariableDeclarator::cast(site))
                .and_then(j::VariableDeclarator::initializer)
                .is_some();
        if member.member.access & access::FINAL != 0
            && (qualified || initialized || member.owner != *owner)
        {
            return Err(final_variable(at, name, is_static));
        }
        if !is_static && member.owner != *owner {
            return Err(ReceiverError::Early(name.into()).at(at));
        }
        if !is_static && initialized {
            return Err(ReceiverError::Initialized(name.into()).at(at));
        }
        if !is_static {
            self.code.load(Kind::Ref, 0);
        }
        let (ty, raw) =
            self.symbols
                .field_type(self.class.unit, &member, Some(&self.this_type(owner)), at)?;
        Ok(Place::Field(member, ty, FieldAccess::Declared, raw))
    }

    fn place(&mut self, mut expr: j::Expression<'s>) -> Result<Place> {
        while let j::Expression::ParenthesizedExpression(p) = expr {
            expr = p.expression().at(p.syntax())?;
        }
        let at = expr.syntax();
        let (receiver, name) = match expr {
            j::Expression::NameExpression(n) => {
                let name = self.class.unit.text(n.identifier().at(at)?);
                if let Some(i) = self.locals.iter().rposition(|l| l.name == name) {
                    self.locals[i].check_inferred()?;
                    // TransPatterns.visitIdent replaces a reference to a
                    // binding with an identifier at the original use. A
                    // preserved binding can be used after its statement.
                    if matches!(
                        self.locals[i].role,
                        LocalRole::Pattern {
                            instanceof: true,
                            ..
                        }
                    ) {
                        self.pattern_position(at.text_range().start());
                    }
                    return Ok(Place::Local(i));
                }
                if let Some(i) = self.class.lexical_capture(name) {
                    if self.is_static() {
                        return Err(crate::diagnostic::static_reference(
                            at,
                            "variable",
                            name.into(),
                        ));
                    }
                    return Ok(Place::Capture(i));
                }
                (Receiver::Implicit, name)
            }
            j::Expression::FieldAccessExpression(f) => {
                let receiver = self.receiver(f.receiver().at(at)?)?;
                let name = self.class.unit.text(f.name().at(at)?);
                (receiver, name)
            }
            j::Expression::ArrayAccessExpression(a) => {
                let array = self.expr(a.array().at(at)?)?;
                return self.index_place(array, a);
            }
            _ => return Err(error(at, "expected an assignable variable")),
        };
        self.field_place(&receiver, name, at)
    }

    fn index_place(&mut self, array: Ty, a: j::ArrayAccessExpression<'s>) -> Result<Place> {
        let at = a.syntax();
        if let Some(j::Expression::ArrayCreationExpression(new)) = a.array()
            && new.initializer().is_none()
        {
            return Err(error(
                at,
                "sized array dimension cannot follow unsized dimensions",
            ));
        }
        let Ty::Array(element) = array else {
            return Err(error(at, "expected array"));
        };
        self.expect(a.index().at(at)?, &Ty::Int)?;
        Ok(Place::Element(*element))
    }

    pub(super) fn this_type(&self, owner: &str) -> Ty {
        self.symbols.implicit_type(owner)
    }

    fn field_place(&mut self, receiver: &Receiver, name: &str, at: Node<'_>) -> Result<Place> {
        if matches!(receiver, Receiver::Value(Ty::Array(_))) && name == "length" {
            return Ok(Place::Length);
        }
        let lexical;
        let missing = || error(at, format!("cannot resolve variable {name}"));
        let (mut member, receiver) = if matches!(receiver, Receiver::Implicit) {
            let (member, resolved) = self
                .symbols
                .lexical_field(self.class.unit, &self.class.name, name, at)?
                .ok_or_else(|| {
                    missing().with_detail(crate::diagnostic::Detail::MissingVariable {
                        name: name.into(),
                        owner: self
                            .class
                            .unit
                            .source_name(self.class.header.node)
                            .unwrap_or_else(|| self.class.name.replace('/', ".")),
                    })
                })?;
            lexical = resolved;
            (member, &lexical)
        } else {
            let owner = self.owner(receiver, at)?.to_owned();
            let caller = receiver
                .enclosing(self.symbols, &self.class.name)
                .unwrap_or(&self.class.name);
            let field = if let Some(variable) = receiver.variable() {
                self.symbols
                    .variable_field(self.class.unit, caller, variable, &owner, name, at)?
            } else {
                let qualified = matches!(receiver, Receiver::Value(_) | Receiver::Type(_));
                self.symbols.field(caller, &owner, name, qualified, at)?
            };
            (field.ok_or_else(missing)?, receiver)
        };
        self.deprecated_member(&member, at);
        self.check_init(&member, at);
        self.prepare_receiver(receiver, &member, at)?;
        let implicit;
        let source =
            if member.member.signature.is_none() || member.member.access & access::STATIC != 0 {
                None
            } else {
                match receiver {
                    Receiver::Implicit
                    | Receiver::Super
                    | Receiver::OuterSuper { .. }
                    | Receiver::InterfaceSuper(_)
                    | Receiver::Enclosing(_) => {
                        implicit = self.this_type(match receiver {
                            Receiver::Enclosing(name)
                            | Receiver::OuterSuper { outer: name, .. } => name,
                            _ => &self.class.name,
                        });
                        Some(&implicit)
                    }
                    Receiver::Value(ty) => Some(ty),
                    Receiver::Type(_) | Receiver::TypeVariable(..) | Receiver::Imported(_) => None,
                }
            };
        let (ty, raw) = self
            .symbols
            .field_type(self.class.unit, &member, source, at)?;
        let link = self.field_access(receiver, &mut member, at)?;
        Ok(Place::Field(member, ty, link, raw))
    }

    fn field_access(
        &mut self,
        receiver: &Receiver,
        member: &mut Resolved,
        at: Node<'_>,
    ) -> Result<FieldAccess> {
        let flags = member.member.access;
        if let Receiver::Type(owner) = receiver
            && member.member.constant.is_some()
            && flags & access::FINAL != 0
        {
            return Ok(FieldAccess::ConstantQualifier(owner.as_str().into()));
        }
        let qualified_super = matches!(receiver, Receiver::OuterSuper { .. });
        if (qualified_super
            || flags & access::PROTECTED != 0
                && crate::symbols::package(&member.owner) != self.class.unit.package)
            && let Some(outer) = receiver.enclosing(self.symbols, &self.class.name)
        {
            if let Receiver::OuterSuper { parent, .. } = receiver {
                member.owner.clone_from(parent);
            }
            return Ok(FieldAccess::Accessor(outer.into(), qualified_super));
        }
        let owner = self.owner(receiver, at)?;
        if member.owner == owner {
            return Ok(FieldAccess::Declared);
        }
        let owner: Box<str> = owner.into();
        // Lower qualifies an enclosing static access by its declaration.
        // A type variable's erasure may omit a secondary interface bound.
        if flags & access::STATIC != 0
            && (flags & access::SYNTHETIC != 0 || matches!(receiver, Receiver::Enclosing(_)))
            || receiver.variable().is_some()
                && !self
                    .symbols
                    .hierarchy(&owner, at, |c| c.name == member.owner)?
        {
            member.qualify(self.symbols, &self.class.name, &owner, at)?;
            return Ok(FieldAccess::Declared);
        }
        Ok(FieldAccess::Qualified(owner))
    }

    fn emit_field(
        &mut self,
        field: &Resolved,
        link: &FieldAccess,
        op: Field,
        at: Node<'_>,
    ) -> Result<()> {
        let owner = match link {
            FieldAccess::Declared => &field.owner,
            FieldAccess::Qualified(owner) | FieldAccess::ConstantQualifier(owner) => owner.as_ref(),
            FieldAccess::Accessor(outer, special) => {
                let qualified_super = *special;
                let access = match op {
                    Field::GetField | Field::GetStatic => Access::Read { qualified_super },
                    Field::PutField | Field::PutStatic => Access::Write { qualified_super },
                };
                return self
                    .symbols
                    .access_outer(outer, field, access, &mut self.code, at);
            }
        };
        self.code
            .field(op, owner, &field.member.name, &field.member.descriptor);
        Ok(())
    }

    fn place_type<'p>(&'p self, p: &'p Place) -> &'p Ty {
        match p {
            Place::Local(i) => &self.locals[*i].ty,
            Place::Capture(i) => &self.class.captures[*i].ty,
            Place::Field(_, ty, ..) | Place::Element(ty) => ty,
            Place::Length => &Ty::Int,
        }
    }

    fn read(&mut self, p: &Place, at: Node<'_>, retain: bool) -> Result<Ty> {
        let value = self.read_operand(p, at, retain)?;
        self.retype(&value, &value.ty, at)?;
        Ok(value.ty)
    }

    fn read_constant(
        &mut self,
        value: &jolt_classpath::Constant,
        link: &FieldAccess,
        is_static: bool,
        at: Node<'_>,
    ) {
        // Inlining a constant variable (§13.1) still evaluates
        // the receiver and must preserve its null check (§15.11.1).
        if !is_static {
            if let Some(receiver) =
                j::FieldAccessExpression::cast(at).and_then(j::FieldAccessExpression::receiver)
            {
                self.expression_line(receiver);
            }
            crate::inner::discard_qualifier(&mut self.code);
        }
        let owners = match link {
            FieldAccess::ConstantQualifier(owner) => vec![owner.to_string()],
            _ => Vec::new(),
        };
        self.code
            .constant_with_references(literals::constant(value), owners);
    }

    fn read_operand(&mut self, p: &Place, at: Node<'_>, retain: bool) -> Result<Operand> {
        let ty = self.place_type(p).clone().read_type();
        match p {
            Place::Capture(i) => self.read_capture(*i, at)?,
            Place::Local(i) => {
                let slot = self.read_local(*i, at)?;
                if let Some(value) = &self.locals[*i].constant {
                    self.code.constant(crate::literals::constant(value));
                } else {
                    self.code.load(ty.kind(), slot);
                }
            }
            Place::Field(r, _, link, _) => {
                let is_static = r.member.access & access::STATIC != 0;
                if r.owner == self.class.name
                    && r.member.access & access::FINAL != 0
                    && self_reference(at)
                {
                    // Component fields are assigned after the compact constructor body.
                    if !is_static
                        && j::CompactConstructorDeclaration::cast(self.method.node).is_some()
                    {
                        return Err(error(at, "record component is not initialized"));
                    }
                    if let Some(context) = self.lambda_context {
                        context.finals.read(&r.member.name, at)?;
                    } else if let Some(index) =
                        self.finals.names.iter().position(|n| *n == r.member.name)
                        && !self.finals.assigned[index].is_assigned()
                    {
                        self.finals.assigned[index].recover_read();
                        let failure = AssignmentIssue::Uninitialized
                            .error(&r.member.name, variable_position(at));
                        self.symbols.log.at(self.class.unit.source, failure);
                    }
                } else if r.member.access & access::FINAL != 0
                    && j::NameExpression::cast(at).is_some()
                    && matches!(
                        self.method.body,
                        crate::declarations::Implementation::Anonymous
                    )
                    && let Some(enclosing) = &self.class.anonymous
                    && r.owner == enclosing.owner
                {
                    // Only initializers run immediately at the allocation site.
                    enclosing.finals.read(&r.member.name, at)?;
                    self.symbols
                        .local_types
                        .final_reads
                        .entry(self.class.header.node.id())
                        .or_default()
                        .push((r.member.name.clone(), at.id()));
                }
                if retain && !is_static {
                    self.code.emit(Op::Dup);
                }
                if let Some(v) = &r.member.constant
                    && r.member.access & access::FINAL != 0
                {
                    self.read_constant(v, link, is_static, at);
                } else {
                    let op = if is_static {
                        Field::GetStatic
                    } else {
                        Field::GetField
                    };
                    self.emit_field(r, link, op, at)?;
                    return Operand::member(ty, &r.member.descriptor, at);
                }
            }
            Place::Element(t) => {
                if retain {
                    self.code.emit(Op::Dup2);
                }
                self.code.emit(t.array_ops().0);
            }
            Place::Length => self.code.emit(Op::ArrayLength),
        }
        Ok(Operand::plain(ty))
    }

    fn duplicate(&mut self, p: &Place, ty: &Ty) {
        let depth = match p {
            Place::Element(_) => 2,
            Place::Field(r, ..) if r.member.access & access::STATIC == 0 => 1,
            _ => 0,
        };
        self.code.emit(match (depth, ty.wide()) {
            (2, true) => Op::Dup2X2,
            (2, false) => Op::DupX2,
            (1, true) => Op::Dup2X1,
            (1, false) => Op::DupX1,
            (_, true) => Op::Dup2,
            (_, false) => Op::Dup,
        });
    }

    /// Lower.visitAssign translates the destination before the RHS.
    /// Reserve its synthetic accessor first, then invoke it only once
    /// the RHS has actually left the new value on the stack.
    fn store_after(
        &mut self,
        place: &Place,
        ty: &Ty,
        at: Node<'_>,
        keep: bool,
        value: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        if matches!(place, Place::Field(_, _, FieldAccess::Accessor(..), _)) {
            let ((), store) = self.code_fragment(|body| body.write(place, ty, at, keep))?;
            value(self)?;
            self.code.append(store);
            Ok(())
        } else {
            value(self)?;
            self.write(place, ty, at, keep)
        }
    }

    fn write(&mut self, p: &Place, ty: &Ty, at: Node<'_>, keep: bool) -> Result<()> {
        // Lower.accessDef returns the stored value from the accessor.
        let accessor = matches!(p, Place::Field(_, _, FieldAccess::Accessor(..), _));
        if keep && !accessor {
            self.duplicate(p, ty);
        }
        match p {
            Place::Local(i) => {
                let slot = self.write_local(*i, at)?;
                self.code.store(ty.kind(), slot);
            }
            Place::Field(r, _, link, raw) => {
                if self.guard_start.is_some() {
                    self.symbols.log.at(
                        self.class.unit.source,
                        Context::GuardWrite.error(&r.member.name, variable_position(at)),
                    );
                }
                let is_static = r.member.access & access::STATIC != 0;
                if r.member.access & access::FINAL != 0 {
                    if r.owner != self.class.name || !self_reference(at) {
                        return Err(final_variable(at, &r.member.name, is_static));
                    }
                    let (index, before) = self
                        .finals
                        .write(&r.member.name)
                        .ok_or_else(|| final_variable(at, &r.member.name, is_static))?;
                    if !before.is_unassigned() {
                        let failure = AssignmentIssue::Reassigned
                            .error(&r.member.name, variable_position(at));
                        self.symbols.log.at(self.class.unit.source, failure);
                    }
                    self.control.wrote(index, before, at);
                }
                if *raw {
                    crate::diagnostic::lint::unchecked(self.class, self.symbols, at, &self.locals);
                }
                let op = if is_static {
                    Field::PutStatic
                } else {
                    Field::PutField
                };
                self.emit_field(r, link, op, at)?;
                if accessor && !keep {
                    self.code.emit(if ty.wide() { Op::Pop2 } else { Op::Pop });
                }
            }
            Place::Element(t) => self.code.emit(t.array_ops().1),
            Place::Capture(i) => {
                let id = self.class.captures[*i].binding;
                self.symbols
                    .capture_flow
                    .write(id, at, self.capture_context())?;
                self.code.emit(if ty.wide() { Op::Pop2 } else { Op::Pop });
            }
            Place::Length => return Err(error(at, "array length is final")),
        }
        Ok(())
    }

    pub(super) fn read_capture(&mut self, i: usize, at: Node<'_>) -> Result<()> {
        let c = &self.class.captures[i];
        if !c.assigned.is_assigned() {
            return Err(AssignmentIssue::Uninitialized.error(&c.name, variable_position(at)));
        }
        self.symbols
            .capture_flow
            .reference(c.binding, at, self.capture_context());
        self.load_capture(i, at)
    }

    fn capture_context(&self) -> Context {
        if self.guard_start.is_some() {
            Context::Guard
        } else if self.lambda_context.is_some() {
            Context::Lambda
        } else {
            Context::Inner
        }
    }

    pub(super) fn read_local(&mut self, i: usize, at: Node<'_>) -> Result<u16> {
        let l = &mut self.locals[i];
        let flow = &mut self.symbols.capture_flow;
        if self.guard_start.is_some_and(|start| l.slot < start) {
            let id = l.binding(flow);
            flow.reference(id, at, Context::Guard);
        } else if let Finality::Captured(id) = l.finality {
            flow.reference(id, at, Context::Lambda);
        }
        if let Err(failure) = l.read(at) {
            if self.lambda_context.is_some()
                || self.symbols.local_types.get(&self.class.name).is_some()
                || !matches!(
                    failure.detail.as_deref(),
                    Some(crate::diagnostic::Detail::Assignment { .. })
                )
            {
                return Err(failure);
            }
            l.assigned.recover_read();
            self.symbols.log.at(self.class.unit.source, failure);
        }
        Ok(l.slot)
    }

    fn write_local(&mut self, i: usize, at: Node<'_>) -> Result<u16> {
        let l = &mut self.locals[i];
        if self.guard_start.is_some_and(|start| l.slot < start) {
            let flow = &mut self.symbols.capture_flow;
            let id = l.binding(flow);
            flow.reference(id, at, Context::GuardWrite);
        } else if let Finality::Captured(id) = l.finality {
            self.symbols.capture_flow.write(id, at, Context::Lambda)?;
            l.assigned = Assignment::Always;
            return Ok(l.slot);
        }
        if l.is_final && (!l.blank || !l.assigned.is_unassigned()) {
            let issue = if l.role == LocalRole::Parameter {
                AssignmentIssue::Parameter
            } else if !l.blank {
                return Err(final_variable(at, l.name, false));
            } else {
                AssignmentIssue::Reassigned
            };
            let failure = issue.error(l.name, variable_position(at));
            if self.lambda_context.is_some() {
                return Err(failure);
            }
            self.symbols.log.at(self.class.unit.source, failure);
        }
        self.control
            .wrote(self.finals.assigned.len() + i, l.assigned, at);
        if !l.assigned.is_unassigned() {
            l.reassign(&mut self.symbols.capture_flow);
        }
        l.assigned = Assignment::Always;
        Ok(l.slot)
    }

    /// iinc changes one int local without touching the operand stack.
    /// Preserve the old or new value only in a value context. A delta
    /// beyond the wide form's signed short needs explicit arithmetic.
    fn increment_local(
        &mut self,
        i: usize,
        at: Node<'_>,
        delta: i32,
        update: Update,
    ) -> Result<Ty> {
        let slot = self.read_local(i, at)?;
        self.write_local(i, at)?;
        if update == Update::Postfix {
            self.code.load(Kind::Int, slot);
        }
        if let Ok(n) = i16::try_from(delta) {
            self.code.iinc(slot, n);
        } else {
            self.code.load(Kind::Int, slot);
            self.code.int(delta.wrapping_abs());
            self.code.emit(if delta < 0 { Op::ISub } else { Op::IAdd });
            self.code.store(Kind::Int, slot);
        }
        if update == Update::Prefix {
            self.code.load(Kind::Int, slot);
        }
        Ok(update.result(Ty::Int))
    }

    fn increment(
        &mut self,
        operand: j::Expression<'s>,
        op: &str,
        update: Update,
        keep: bool,
    ) -> Result<Ty> {
        let at = operand.syntax();
        let first = self.next_slot;
        let (place, address) = self.update_place(operand, None)?;
        // Lower.visitUnary rewrites a primitive accessor update as a
        // single invocation. A discarded postfix still uses its own code.
        if let Place::Field(field, ty, FieldAccess::Accessor(owner, qualified_super), _) = &place
            && ty.numeric()
            && field.member.access & access::FINAL == 0
            && self.guard_start.is_none()
        {
            let access = Access::Step {
                qualified_super: *qualified_super,
                postfix: update == Update::Postfix,
                increment: op == "++",
            };
            self.symbols
                .access_outer(owner, field, access, &mut self.code, at)?;
            return Ok(ty.clone());
        }
        // Lower.lowerBoxedPostop preserves the original wrapper's identity.
        // Even a discarded postfix reads the saved value before popping it.
        let old = if update == Update::Postfix
            && let Some(reload) = &address
        {
            self.code.append((**reload).clone());
            let ty = self.read(&place, at, false)?;
            let slot = self.temp(&ty, at)?;
            self.code.store(Kind::Ref, slot);
            Some(slot)
        } else {
            None
        };
        let update = update.keeping(keep || address.is_some() && self.next_slot > first);
        // Smaller integral types still require narrowing after arithmetic.
        if let Place::Local(i) = place
            && self.locals[i].ty == Ty::Int
        {
            return self.increment_local(i, at, if op == "++" { 1 } else { -1 }, update);
        }
        let ty = self.place_type(&place).clone().read_type();
        self.store_after(&place, &ty, at, update == Update::Prefix, |body| {
            body.read_update(&place, address, at)?;
            let unboxed = ty.primitive();
            let numeric = unboxed.as_ref().unwrap_or(&ty);
            if !numeric.numeric() {
                return Err(error(at, "increment requires a numeric variable"));
            }
            if update == Update::Postfix && old.is_none() {
                body.duplicate(&place, &ty);
            }
            ty.adapt(numeric, &mut body.code);
            step(&mut body.code, numeric, op == "++", at)?;
            numeric.adapt(&ty, &mut body.code);
            Ok(())
        })?;
        if let Some(slot) = old {
            self.code.load(Kind::Ref, slot);
        }
        self.end_scopes(first);
        Ok(update.result(ty))
    }

    pub(super) fn operand(
        &mut self,
        expr: j::Expression<'s>,
        target: Option<&Ty>,
    ) -> Result<Operand> {
        let (operand, item) =
            self.deferred_operand(expr, target, crate::diagnostic::Conversion::Assignment)?;

        if let Some(value) = item {
            value.load(&mut self.code);
        }
        Ok(operand)
    }

    pub(super) fn deferred_operand(
        &mut self,
        expr: j::Expression<'s>,
        target: Option<&Ty>,
        context: crate::diagnostic::Conversion,
    ) -> Result<(Operand, Option<Immediate>)> {
        use j::Expression as E;
        let expr = crate::operators::unparenthesized(expr)?;
        if let Some(item) = constants::immediate(self, expr)? {
            return Ok((Operand::plain(item.ty.clone()), Some(item)));
        }
        let at = expr.syntax();
        let ty = match (expr, target) {
            (E::MethodInvocationExpression(m), _) => {
                return Ok((
                    self.nested_expression(at, |body| body.call(m, target))?,
                    None,
                ));
            }
            (E::ObjectCreationExpression(o), _) => {
                self.nested_expression(at, |body| body.create_object(o, target))?
            }
            (E::SwitchExpression(s), Some(target)) => self
                .nested_expression(at, |body| {
                    body.switch_expr(s, SwitchResult::Assignment(target.clone()))
                })
                .map_err(|e| e.enclosing_result(context))?,
            (E::ConditionalExpression(c), Some(target)) => {
                self.nested_expression(at, |body| {
                    body.conditional(c, ConditionalContext::Assignment(target))
                })
                .map_err(|e| e.enclosing_result(context))?
                .0
            }
            (E::LambdaExpression(lambda), Some(target)) => {
                self.nested_expression(at, |body| {
                    body.lambda(lambda, target, FunctionalContext::default(), false)
                })?;
                target.clone()
            }
            (E::MethodReferenceExpression(reference), Some(target)) => {
                self.method_reference(reference, target, None)?;
                target.clone()
            }
            _ => return Ok((self.dynamic_operand(expr)?, None)),
        };
        Ok((Operand::plain(ty), None))
    }

    fn qualified_call<T: Borrow<Ty>>(
        &mut self,
        call: j::QualifiedMethodInvocation<'s>,
        at: Node<'s>,
        target: impl FnOnce(&mut Self, &Receiver) -> Result<Option<T>>,
    ) -> Result<Operand> {
        self.annotate_invocation(call.type_arguments())?;
        let (receiver, stack_type) = self.call_receiver(call.receiver().at(at)?)?;
        let target = target(self, &receiver)?;
        let name = self
            .class
            .unit
            .text(call.name().at(at)?.element().first_token().at(at)?);
        self.method_call(
            (&receiver, stack_type.as_ref()),
            name,
            call.arguments(),
            call.type_arguments(),
            target.as_ref().map(Borrow::borrow),
            at,
        )
    }

    fn call(
        &mut self,
        m: j::MethodInvocationExpression<'s>,
        target: Option<&Ty>,
    ) -> Result<Operand> {
        let at = m.syntax();
        match m.form().at(at)? {
            j::MethodInvocationFormSyntax::QualifiedMethodInvocation(q) => {
                self.qualified_call(q, at, |_, _| Ok(target))
            }
            j::MethodInvocationFormSyntax::UnqualifiedMethodInvocation(u) => {
                self.annotate_invocation(u.type_arguments())?;
                let name = self
                    .class
                    .unit
                    .text(u.name().at(at)?.element().first_token().at(at)?);
                let receiver =
                    self.symbols
                        .lexical_method(self.class.unit, &self.class.name, name, at)?;
                self.method_call(
                    (&receiver, None),
                    name,
                    u.arguments(),
                    u.type_arguments(),
                    target,
                    at,
                )
            }
            j::MethodInvocationFormSyntax::Bogus(_) => Err(feature(at)),
        }
    }

    fn invoke_method(
        &mut self,
        receiver: &Receiver,
        lookup: MethodLookup<'_>,
        method: &mut Resolved,
        at: Node<'_>,
    ) -> Result<()> {
        self.deprecated_member(method, at);
        let owner = lookup.owner(at)?;
        let special = matches!(receiver, Receiver::OuterSuper { .. });
        let protected = method.member.access & access::PROTECTED != 0
            && crate::symbols::package(&method.owner) != self.class.unit.package;
        if let MethodLookup::Enclosing { caller: outer, .. } = lookup
            && (special || protected)
        {
            // A protected accessor selects through the enclosing subtype,
            // a qualified super accessor through its direct superclass.
            if method.owner != "java/lang/Object" {
                owner.clone_into(&mut method.owner);
            }
            let op = if special { Access::Super } else { Access::Call };
            self.symbols
                .access_outer(outer, method, op, &mut self.code, at)?;
        } else {
            if matches!(receiver, Receiver::Enclosing(_))
                && method.member.access & access::STATIC != 0
            {
                method.qualify(self.symbols, lookup.caller(&self.class.name), owner, at)?;
            }
            let (kind, link) = receiver.invocation(method, lookup, self.symbols, at)?;
            let member = &method.member;
            if kind == Invoke::Interface && method.owner == "java/lang/Object" {
                // Resolve.findMethod creates a fresh symbol only when lookup
                // on the interface failed. A declaration on an interface
                // (including an inherited one) still has its usual identity.
                let site = u32::try_from(at.id().index()).ok().at(at)?;
                self.code
                    .invoke_interface_object(link, &member.name, &member.descriptor, site);
            } else {
                self.code
                    .invoke(kind, link, &member.name, &member.descriptor);
            }
        }
        Ok(())
    }

    fn method_bound(
        &mut self,
        receiver: &Receiver,
        name: &str,
        at: Node<'_>,
    ) -> Result<MethodBound> {
        match receiver {
            Receiver::Value(Ty::Variable(var, erasure)) => {
                self.symbols
                    .method_bound(self.class.unit, var, erasure, name, at)
            }
            _ => Ok(MethodBound::Single),
        }
    }

    fn method_call(
        &mut self,
        (receiver, stack_type): (&Receiver, Option<&Ty>),
        name: &str,
        args: Option<j::ArgumentList<'s>>,
        explicit: Option<j::TypeArgumentList<'s>>,
        target: Option<&Ty>,
        at: Node<'s>,
    ) -> Result<Operand> {
        // Array clone is public, returns the array type and throws no
        // checked exceptions (JLS §10.7). The JVM descriptor still returns Object.
        if let Receiver::Value(ty @ Ty::Array(_)) = receiver
            && name == "clone"
            && args
                .and_then(j::ArgumentList::arguments)
                .is_none_or(|a| a.elements().next().is_none())
        {
            self.symbols
                .invocation_types(self.class.unit, explicit, at)?;
            let owner = ty.descriptor();
            self.invocation_line(args);
            self.code
                .invoke(Invoke::Virtual, &owner, "clone", "()Ljava/lang/Object;");
            return Operand::member(ty.clone(), "Ljava/lang/Object;", at);
        }
        let bound = self.method_bound(receiver, name, at)?;
        let (secondary, compound) = match bound {
            MethodBound::Single => (None, false),
            MethodBound::Primary => (None, true),
            MethodBound::Secondary(ty) => (Some(Receiver::Value(ty)), false),
        };
        let receiver = secondary.as_ref().unwrap_or(receiver);
        let owner = self.owner(receiver, at)?.to_owned();
        // A super call can specialize both the member's own arguments
        // and those of its declaring instance, e.g. Outer<T>.Base<U>.
        let projected;
        let outer;
        let (mut type_args, enclosing) = match receiver {
            Receiver::Implicit | Receiver::Enclosing(_) => {
                outer = self.symbols.implicit_owner(&owner);
                (
                    Cow::Owned(self.symbols.implicit_arguments(&owner)),
                    outer.as_ref(),
                )
            }
            Receiver::Super | Receiver::InterfaceSuper(_) | Receiver::OuterSuper { .. } => {
                let this = match receiver {
                    Receiver::OuterSuper { outer, .. } => outer,
                    _ => &self.class.name,
                };
                projected = self
                    .symbols
                    .supertype(&self.this_type(this), &owner, at)?
                    .at(at)?;
                (
                    Cow::Borrowed(projected.arguments()),
                    projected.enclosing_type(),
                )
            }
            Receiver::Value(Ty::Variable(name, _)) => (
                Cow::Owned(self.symbols.bound_arguments(self.class.unit, name, at)?),
                None,
            ),
            Receiver::Value(t) => (Cow::Borrowed(t.arguments()), t.enclosing_type()),
            Receiver::Type(_) | Receiver::TypeVariable(..) | Receiver::Imported(_) => {
                (Cow::Borrowed(&[][..]), None)
            }
        };
        // Target typing and final applicability must share one capture
        // for this receiver, including uses of it inside a SAM signature.
        if type_args.iter().any(Ty::is_wildcard) {
            self.symbols
                .capture_parameters(&owner, type_args.to_mut(), at)?;
        }
        let invocation = explicit.map(|args| args.syntax().id());
        let explicit = self
            .symbols
            .invocation_types(self.class.unit, explicit, at)?;
        let site = Inference {
            receiver: &type_args,
            enclosing,
            target,
            explicit: &explicit,
            ..Inference::default()
        };
        let caller = receiver.enclosing(self.symbols, &self.class.name);
        let lookup = match (receiver, caller) {
            (Receiver::Imported(methods), _) => MethodLookup::Imported(methods),
            (_, Some(caller)) => MethodLookup::Enclosing {
                owner: &owner,
                caller,
            },
            _ if compound => MethodLookup::Intersection(&owner),
            _ => MethodLookup::Type(&owner),
        };
        let resolved = self.arguments(lookup, name, args, site, at)?;
        // TransTypes.visitSelect coerces a compound receiver to the
        // declaring type when its first bound lacks the selected member.
        let declaring;
        let lookup = if secondary.is_some() {
            self.symbols
                .check_type_access(self.class.unit, &resolved.0.owner, at)?;
            declaring = resolved.0.owner.clone();
            if stack_type.is_none_or(|ty| ty.class_name() != Some(&declaring)) {
                self.code.checkcast(&declaring);
            }
            MethodLookup::Type(&declaring)
        } else {
            lookup
        };
        let mut value = self.emit_call(receiver, lookup, resolved, args, at)?;
        if let Some(erased) = &mut value.erased {
            erased.invocation = invocation;
        }
        Ok(value)
    }

    // Gen.visitApply sets the call position after evaluating the
    // receiver and all arguments. Nested invocations can change the
    // current line, even when the enclosing call started earlier.
    fn invocation_line(&mut self, args: Option<j::ArgumentList<'s>>) {
        if let Some(args) = args {
            self.line(args.syntax());
        }
    }

    fn emit_call(
        &mut self,
        receiver: &Receiver,
        lookup: MethodLookup<'_>,
        (mut method, arguments, ret): (Resolved, Code, Ty),
        args: Option<j::ArgumentList<'s>>,
        at: Node<'s>,
    ) -> Result<Operand> {
        if method.recovered {
            return Ok(Operand::plain(ret));
        }
        self.prepare_receiver(receiver, &method, at)?;
        self.code.append(arguments);
        self.invocation_line(args);
        self.invoke_method(receiver, lookup, &mut method, at)?;
        // JLS §15.12.2.6 gives Object.getClass its receiver's erased type.
        if method.member.name == "getClass" && method.owner == "java/lang/Object" {
            let erased = match receiver {
                Receiver::Value(ty @ Ty::Array(_)) => ty.erasure().into_owned(),
                _ => Ty::Class(lookup.owner(at)?.to_owned()),
            };
            return Ok(Operand::plain(Ty::Applied(
                "java/lang/Class".into(),
                vec![Ty::Extends(Box::new(erased))],
            )));
        }
        let (_, descriptor) = method.member.descriptor.split_once(')').at(at)?;
        let mut value = Operand::member(ret, descriptor, at)?;
        value.generic_result = method.member.signature.as_deref().is_some_and(|sig| {
            sig.starts_with('<')
                && sig
                    .split_once(')')
                    .is_some_and(|(_, result)| result.starts_with('T'))
        });
        Ok(value)
    }

    pub(super) fn construct(
        &mut self,
        owner: &str,
        args: Option<j::ArgumentList<'s>>,
        at: Node<'s>,
    ) -> Result<()> {
        let explicit = self.symbols.invocation_types(
            self.class.unit,
            j::ConstructorInvocation::cast(at).and_then(j::ConstructorInvocation::type_arguments),
            at,
        )?;
        // A delegating constructor has the same enclosing type as
        // its caller. A superclass can specialize that type further.
        let receiver = if owner == "java/lang/Object" {
            None
        } else {
            let this = self.this_type(&self.class.name);
            if owner == self.class.name {
                Some(this)
            } else {
                self.symbols.supertype(&this, owner, at)?
            }
        };
        self.construct_as(
            owner,
            args,
            Inference {
                receiver: receiver.as_ref().map_or(&[], Ty::arguments),
                enclosing: receiver.as_ref().and_then(Ty::enclosing_type),
                explicit: &explicit,
                ..Inference::default()
            },
            at,
        )?;
        Ok(())
    }

    fn construct_as(
        &mut self,
        owner: &str,
        args: Option<j::ArgumentList<'s>>,
        site: Inference<'_>,
        at: Node<'s>,
    ) -> Result<Ty> {
        let (method, arguments, result) =
            self.arguments(MethodLookup::Type(owner), "<init>", args, site, at)?;
        self.deprecated_member(&method, at);
        if let Some(call) = j::ConstructorInvocation::cast(at)
            && owner == self.class.name
        {
            let position = call.target().at(at)?.text_range().start();
            self.method
                .delegates_to
                .set((method.member.descriptor.clone(), position))
                .map_err(|_| error(at, "multiple constructor invocations"))?;
        }
        self.code.append(arguments);
        self.pass_captures(owner, at)?;
        if j::ConstructorInvocation::cast(at).is_some() {
            self.invocation_line(args);
            // The arguments may contain patterns. Their handler must
            // precede invokespecial, while this is still uninitialized.
            self.prologue_handler =
                self.finish_patterns(jolt_classfile::PatternScope::default(), true)?;
        }
        let descriptor = if owner == self.class.name && self.class.header.flags & access::ENUM != 0
        {
            crate::enums::descriptor(&method.member.descriptor)
        } else {
            method.member.descriptor
        };
        self.code
            .invoke(Invoke::Special, owner, "<init>", &descriptor);
        Ok(result)
    }

    /// A poly expression contributes its ground target type to inference.
    /// It does not introduce fresh wildcard captures.
    fn functional_argument(
        &mut self,
        arg: j::Expression<'s>,
        target: Ty,
        context: FunctionalContext<'_>,
        recovered: bool,
    ) -> Result<(Ty, bool)> {
        use j::Expression as E;
        let (refined, unchecked) = match arg {
            E::LambdaExpression(lambda) => self.nested_expression(lambda.syntax(), |body| {
                body.lambda(lambda, &target, context, recovered)
            })?,
            E::MethodReferenceExpression(reference) => (
                self.method_reference(reference, &target, context.result)?,
                false,
            ),
            _ => {
                self.expect(arg, &target)?;
                (None, false)
            }
        };
        let mut actual = refined.unwrap_or(target);
        if let Ty::Applied(_, args) = &mut actual {
            for ty in args {
                if matches!(ty, Ty::Extends(_) | Ty::Wildcard) {
                    *ty = ty.clone().read_type();
                }
            }
        }
        Ok((actual, unchecked))
    }

    /// A nested invocation can receive a target before lowering if every
    /// still-applicable signature supplies the same parameter type.
    fn argument_target(
        &mut self,
        search: &MethodSearch<'_>,
        expressions: &[j::Expression<'s>],
        receiver: Option<&Receiver>,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let name = search.name;
        let arity = expressions.len();
        let owner = search.lookup.owner(at)?;
        let prior = site.prior;
        let index = prior.len();
        let candidates = &search.methods;
        let arg = expressions[index];
        let result = match arg {
            // The return type of a nested invocation can rule out a
            // parameter even while its type arguments are unresolved.
            j::Expression::MethodInvocationExpression(call) if candidates.len() > 1 => {
                let result = self.argument_result(call, receiver)?;
                if let CallResult::Deferred(upper) = &result
                    && arity == 1
                    && name != "<init>"
                    && candidates.iter().all(|c| {
                        c.member.signature.is_none() && c.member.access & access::VARARGS == 0
                    })
                {
                    return self.deferred_target(search, site.receiver, upper, at);
                }
                result.known()
            }
            // A diamond's arguments depend on the target. Its class is
            // already known and can exclude unrelated overloads.
            j::Expression::ObjectCreationExpression(o)
                if candidates.len() > 1 && o.qualifier().is_none() && uses_diamond(o) =>
            {
                let ty = j::Type::cast(o.r#type().at(at)?.syntax()).at(at)?;
                Some(self.symbols.ty(self.class.unit, ty)?)
            }
            _ => None,
        };
        let unique = candidates.len() == 1;
        let mut target = None;
        for (candidate_index, candidate) in candidates.iter().enumerate() {
            let descriptor = &candidate.member.descriptor;
            let (mut params, _) =
                self.symbols
                    .source_parameters(&candidate.owner, name, descriptor, at)?;
            // With more arguments than formals only a spread invocation
            // is possible. Every tail expression targets the same element.
            let spread = candidate.member.access & access::VARARGS != 0
                && arity > params.len()
                && !params.is_empty();
            if !spread && params.len() != arity {
                continue;
            }
            let slot = index.min(params.len() - 1);
            if !self
                .symbols
                .applicable(&prior[..slot], &params[..slot], Phase::Loose, at)?
            {
                continue;
            }
            if params[slot].kind() != Kind::Ref {
                let call = matches!(arg, j::Expression::MethodInvocationExpression(_));
                let conditional = matches!(arg, j::Expression::ConditionalExpression(_));
                if unique && (call || conditional) {
                    return Ok(Some(params[slot].clone()));
                }
                // A primitive competes before boxing, but only at a
                // matching arity. Other overloads cannot deprive a switch
                // yielding lambdas of its invocation target (§15.28).
                if matches!(arg, j::Expression::SwitchExpression(_)) {
                    return Ok(None);
                }
                continue;
            }
            let nested_diamond = unique
                && matches!(arg, j::Expression::ObjectCreationExpression(o) if uses_diamond(o));
            let scope = search.scope(candidate_index);
            let hints = (unique && index == 0 && arity > 1 && site.explicit.is_empty())
                .then(|| self.sibling_bounds(candidate, expressions, nested_diamond, scope, at))
                .flatten();
            let site = Inference {
                hints: hints.as_deref().unwrap_or(site.hints),
                nested_diamond,
                prior: &prior[..slot],
                deferred_scope: Some(scope),
                ..site
            };
            self.symbols.contextual_parameters(
                owner,
                candidate,
                &mut params,
                std::iter::once((slot, site.functional)),
                site,
                at,
            )?;
            let param = if spread && slot + 1 == params.len() {
                let Ty::Array(element) = params.swap_remove(slot) else {
                    continue;
                };
                *element
            } else {
                params.swap_remove(slot)
            };
            if let Some(erasure) = &result
                && !self.symbols.convertible(erasure, &param, at)?
            {
                continue;
            }
            if target.as_ref().is_some_and(|t| *t != param) {
                return Ok(None);
            }
            target = Some(param);
        }
        // A type variable still constrains a nested invocation even if
        // its erasure is Object, e.g. new Box<T>(genericFactory()).
        Ok(target.filter(|t| !matches!(t, Ty::Class(name) if name == "java/lang/Object")))
    }

    fn poly_argument(
        &mut self,
        arg: j::Expression<'s>,
        target: Option<Ty>,
    ) -> Result<(Operand, Phase)> {
        let (ty, phase) = match arg {
            j::Expression::SwitchExpression(s) => {
                let mode = target.map_or(SwitchResult::Standalone, SwitchResult::Argument);
                (
                    self.nested_expression(s.syntax(), |body| body.switch_expr(s, mode))?,
                    Phase::Strict,
                )
            }
            j::Expression::ConditionalExpression(c) => self
                .nested_expression(c.syntax(), |body| {
                    body.conditional(c, ConditionalContext::Argument(target.as_ref()))
                })?,
            _ => return Ok((self.operand(arg, target.as_ref())?, Phase::Strict)),
        };
        Ok((Operand::plain(ty), phase))
    }
}

pub(super) fn uses_diamond(o: j::ObjectCreationExpression<'_>) -> bool {
    o.r#type()
        .and_then(|ty| j::ClassType::cast(ty.syntax()))
        .and_then(j::ClassType::segments)
        .and_then(|list| list.elements().filter_map(item).last())
        .and_then(j::ClassTypeSegmentNode::type_arguments)
        .is_some_and(|args| {
            args.arguments()
                .is_none_or(|l| l.elements().next().is_none())
        })
}

/// Array creation requires a reifiable component type (JLS §§4.7, 15.10).
fn check_array_element(element: &Ty, at: Node<'_>) -> Result<()> {
    if !element.reifiable() {
        return Err(error(at, "generic array creation"));
    }
    Ok(())
}

pub(super) fn final_variable(at: Node<'_>, name: &str, is_static: bool) -> crate::Error {
    let mut failure = error(at, format!("cannot assign to final variable {name}")).with_detail(
        crate::diagnostic::Detail::FinalVariable {
            name: name.into(),
            is_static,
        },
    );
    failure.offset = variable_position(at);
    failure
}

fn self_reference(mut at: Node<'_>) -> bool {
    while let Some(p) = j::ParenthesizedExpression::cast(at) {
        let Some(expr) = p.expression() else {
            return false;
        };
        at = expr.syntax();
    }
    let mut receiver =
        j::FieldAccessExpression::cast(at).and_then(j::FieldAccessExpression::receiver);
    while let Some(j::Expression::ParenthesizedExpression(p)) = receiver {
        receiver = p.expression();
    }
    j::NameExpression::cast(at).is_some()
        || matches!(receiver, Some(j::Expression::ThisExpression(_)))
}

// Functional expressions require a target type before they can be lowered.
// Parentheses, conditionals and switch result expressions propagate it.
pub(super) fn functional_operand(expr: j::Expression<'_>) -> bool {
    use j::Expression as E;
    match expr {
        E::LambdaExpression(_) | E::MethodReferenceExpression(_) => true,
        E::ParenthesizedExpression(p) => p.expression().is_some_and(functional_operand),
        E::ConditionalExpression(c) => {
            c.then_expression().is_some_and(functional_operand)
                || c.else_expression().is_some_and(functional_operand)
        }
        E::SwitchExpression(s) => s
            .body()
            .is_some_and(|b| switch_results(b, functional_operand)),
        _ => false,
    }
}

/// Only results of this switch receive its target type. Skip operands in
/// nested statements and expressions such as a lambda passed to a call.
pub(super) fn switch_results<'s>(
    block: j::SwitchBlock<'s>,
    mut predicate: impl FnMut(j::Expression<'s>) -> bool,
) -> bool {
    let mut pending = vec![block.syntax()];
    while let Some(node) = pending.pop() {
        if let Some(y) = j::YieldStatement::cast(node) {
            if y.expression().is_some_and(&mut predicate) {
                return true;
            }
        } else if let Some(j::SwitchRuleBody::Expression(expr)) =
            j::SwitchRule::cast(node).and_then(j::SwitchRule::body)
        {
            if predicate(expr) {
                return true;
            }
        } else if j::Expression::cast(node).is_none() && j::ClassBody::cast(node).is_none() {
            pending.extend(
                node.children()
                    .filter_map(jolt_syntax::SyntaxElement::as_node),
            );
        }
    }
    false
}
