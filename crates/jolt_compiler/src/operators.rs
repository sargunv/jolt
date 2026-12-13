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

//! Java numeric promotion, comparisons, short-circuiting and conversions.
use jolt_classfile::{BootstrapArg, Code, Condition as C, Invoke, Kind, Op};
use jolt_classpath::Constant;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::borrow::Cow;

use crate::{
    Node, Required, Result,
    body::Body,
    constants::{self, Immediate},
    error,
    types::Ty,
};

impl<'s> Body<'s, '_, '_> {
    /// Retain the arguments of the first bound when comparing a type
    /// variable to a concrete type. Its JVM erasure alone loses, for example,
    /// the `T` in `T extends Comparable<T>`.
    pub(super) fn cast_bound<'t>(&mut self, ty: &'t Ty, at: Node<'_>) -> Result<Cow<'t, Ty>> {
        if let Ty::Variable(name, owner) = ty {
            let args = self.symbols.bound_arguments(self.class.unit, name, at)?;
            if !args.is_empty() {
                return Ok(Cow::Owned(Ty::Applied(owner.clone(), args)));
            }
            return Ok(Cow::Owned(Ty::Class(owner.clone())));
        }
        Ok(Cow::Borrowed(ty))
    }

    /// A value of type T can be read through any of T's interface
    /// bounds. Its descriptor retains only the first bound (§4.9).
    pub(super) fn secondary_assignment(
        &mut self,
        source: &Ty,
        target: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        let Ty::Variable(name, _) = source else {
            return Ok(false);
        };
        let Some(list) = crate::generics::variable(name, at).and_then(j::TypeParameter::bounds)
        else {
            return Ok(false);
        };
        for ty in crate::generics::bounds(list)?.into_iter().skip(1) {
            let bound = self.symbols.ty(self.class.unit, ty)?;
            if self.symbols.assignable(&bound, target, at)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// When assigning X to a parameterized type, its erasure proves only
    /// the raw relation. Check containment using the declared bound. Each
    /// '? super X' argument can introduce another obligation on X itself.
    /// A circular proof supplies no evidence of a subtype (§4.10.2).
    pub(super) fn variable_assignment(
        &mut self,
        source: &Ty,
        target: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        if self.symbols.intersection_bounds(source).is_some() {
            return self.symbols.assignable(source, target, at);
        }
        let bound = self.cast_bound(source, at)?;
        if bound.arguments().is_empty() {
            return self.symbols.assignable(source, target, at);
        }
        self.check_lower_bounds(source, &bound, target, &mut Vec::new(), &mut 128, at)
    }

    fn check_lower_bounds(
        &mut self,
        source: &Ty,
        bound: &Ty,
        target: &Ty,
        active: &mut Vec<Ty>,
        budget: &mut usize,
        at: Node<'_>,
    ) -> Result<bool> {
        // Bound both depth and total work for branching recursive bounds.
        *budget = budget
            .checked_sub(1)
            .ok_or_else(|| crate::unsupported(at, "complex type variable bounds"))?;
        if active.contains(target) || !self.symbols.assignable(bound, target, at)? {
            return Ok(false);
        }
        if !target
            .arguments()
            .iter()
            .any(|t| matches!(t, Ty::Super(t) if **t == *source))
        {
            return Ok(true);
        }
        if active.len() == 16 {
            return Err(crate::unsupported(at, "recursive type variable bounds"));
        }
        active.push(target.clone());
        let args = self
            .symbols
            .supertype_arguments(bound, target.class_name().at(at)?, at)?;
        for (actual, required) in args.iter().zip(target.arguments()) {
            if matches!(required, Ty::Super(t) if **t == *source)
                && !actual.arguments().is_empty()
                && !self.check_lower_bounds(source, bound, actual, active, budget, at)?
            {
                return Ok(false);
            }
        }
        active.pop();
        Ok(true)
    }

    pub(super) fn reference_cast(
        &mut self,
        from: &Ty,
        erased: Option<&Ty>,
        to: &Ty,
        at: Node<'_>,
    ) -> Result<()> {
        let source = self.cast_bound(from, at)?;
        let target = self.cast_bound(to, at)?;
        let narrow = !self.symbols.assignable(&source, &target, at)?;
        if narrow && !self.symbols.castable(&source, &target, at)? {
            return Err(self.invalid_cast(from, to, at));
        }
        // Gen.visitTypeCast compares erased types. A widening source
        // cast may narrow the stack value. Conversely, casting List<?>
        // to List<String> requires a warning but no instruction.
        // For an explicit array cast, Types.asSuper tests the array
        // class symbol. Only identical erased arrays avoid checkcast,
        // even when the component type widens.
        if matches!(to, Ty::Array(_)) {
            let descriptor = to.descriptor();
            if erased.unwrap_or(from).descriptor() != descriptor {
                self.code.checkcast(&descriptor);
            }
        } else if narrow || erased.is_some() {
            let source;
            let erased = if let Some(erased) = erased {
                erased
            } else {
                source = from.erasure();
                &source
            };
            if let Some(name) = self.coercion(from, erased, to, at)? {
                self.code.checkcast(&name);
            }
        }
        Ok(())
    }

    fn invalid_cast(&mut self, from: &Ty, to: &Ty, at: Node<'_>) -> crate::Error {
        // Attr.visitTypeCast passes the operand position to Check.checkCastable.
        let operand = j::CastExpression::cast(at).and_then(j::CastExpression::expression);
        crate::diagnostic::incompatible(
            operand.map_or(at, AstNode::syntax),
            from.clone(),
            to,
            crate::diagnostic::Conversion::Cast,
            self.symbols,
        )
    }

    pub(super) fn cast(&mut self, from: &Ty, to: &Ty, at: Node<'_>) -> Result<()> {
        if from.numeric() && to.numeric() {
            from.convert(to, &mut self.code);
        } else if from.kind() == Kind::Ref && to.kind() == Kind::Ref {
            self.reference_cast(from, None, to, at)?;
        } else if *to != Ty::Void && self.symbols.convertible(from, to, at)? {
            // JLS §5.5 permits boxing with reference widening, and
            // unboxing with primitive widening.
            let operand = j::CastExpression::cast(at).and_then(j::CastExpression::expression);
            from.adapt_item(
                None,
                to,
                &mut self.code,
                self.class.unit.lexical,
                operand.map_or(at, AstNode::syntax),
            );
        } else if from.kind() == Kind::Ref
            && *from != Ty::Null
            && let Some(wrapper) = to.wrapper()
        {
            // A cast from Object to int checks specifically for Integer.
            // Calling Number.intValue() would incorrectly accept Long.
            let boxed = Ty::Class(wrapper.into());
            let source = self.cast_bound(from, at)?;
            if !self.symbols.assignable(&boxed, &source, at)?
                || source
                    .arguments()
                    .iter()
                    .any(|a| matches!(a, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)))
            {
                return Err(self.invalid_cast(from, to, at));
            }
            self.code.checkcast(wrapper);
            if let Some(expr) = j::CastExpression::cast(at).and_then(j::CastExpression::expression)
            {
                self.line(expr.syntax());
            }
            boxed.unbox(&mut self.code);
        } else {
            return Err(self.invalid_cast(from, to, at));
        }
        Ok(())
    }

    pub(super) fn unary(&mut self, e: j::Expression<'s>, op: &str) -> Result<Ty> {
        let at = e.syntax();
        let ty = if op == "-"
            && let j::Expression::LiteralExpression(l) = e
        {
            self.literal(l, true)?
        } else {
            self.expr(e)?
        };
        if ty.kind() == Kind::Ref {
            self.line(at);
        }
        let ty = ty.unbox(&mut self.code);
        let result = ty.promote(&Ty::Int, at)?;
        match (op, &result) {
            ("+", _) => (),
            ("-", Ty::Int) => self.code.emit(Op::INeg),
            ("-", Ty::Long) => self.code.emit(Op::LNeg),
            ("-", Ty::Float) => self.code.emit(Op::FNeg),
            ("-", Ty::Double) => self.code.emit(Op::DNeg),
            ("~", Ty::Int) => {
                self.code.int(-1);
                self.code.emit(Op::IXor);
            }
            ("~", Ty::Long) => {
                self.code.constant(jolt_classfile::Constant::Long(-1));
                self.code.emit(Op::LXor);
            }
            _ => return Err(error(at, format!("invalid unary operator {op} for {ty}"))),
        }
        Ok(result)
    }

    pub(super) fn binary(&mut self, b: j::BinaryExpression<'s>) -> Result<Ty> {
        let at = b.syntax();
        let token = b.operator().at(at)?;
        let op = &*j::lexical_text(token);
        if matches!(op, "&&" | "||") {
            // Lower.visitBinary replaces a constant left operand with
            // the right-hand tree when evaluation always continues.
            if self.constant_boolean(b.left().at(at)?)? == Some(op == "&&") {
                if let Err(err) = self.expect(b.right().at(at)?, &Ty::Boolean) {
                    if let Some(found) = err.boolean_mismatch() {
                        return Err(invalid_logical(token, None, Some(found)));
                    }
                    return Err(err);
                }
                return Ok(Ty::Boolean);
            }
            return self.boolean_value(j::Expression::BinaryExpression(b));
        }
        let (ty, value) = self.binary_chain(b, true)?;
        value.load(&mut self.code);
        Ok(ty)
    }

    pub(super) fn binary_condition(&mut self, op: &str, b: j::BinaryExpression<'s>) -> Result<C> {
        let (left, value) = self.binary_chain(b, false)?;
        self.compare(&left, value, op, b)
    }

    fn operator_operand(&mut self, expr: j::Expression<'s>) -> Result<(Ty, Pending)> {
        let value = self.dynamic_operand(expr)?;
        Ok((
            value.ty,
            value.erased.map_or(Pending::Stack, Pending::Erased),
        ))
    }

    fn binary_chain(
        &mut self,
        b: j::BinaryExpression<'s>,
        include_root: bool,
    ) -> Result<(Ty, Pending)> {
        let at = b.syntax();
        let mut l = b.left().at(at)?;
        // Evaluate the left spine iteratively. The constant prefix retains
        // its interned identity until we know the enclosing operation.
        let mut spine = Vec::new();
        while let j::Expression::BinaryExpression(inner) = unparenthesized(l)? {
            let op = j::lexical_text(inner.operator().at(at)?);
            if matches!(op.as_ref(), "&&" | "||") {
                break;
            }
            spine.push(inner);
            l = inner.left().at(at)?;
        }
        let mut result = if let Some(item) = constants::prefix(self, l, &mut spine)? {
            Ok((item.ty.clone(), Pending::Constant(item)))
        } else if crate::body::null_arm(l) {
            Ok((Ty::Null, Pending::Null))
        } else {
            self.operator_operand(l)
        };
        let mut remaining = spine.into_iter().rev().chain(std::iter::once(b));
        while let Some(inner) = remaining.next() {
            let (left, value) = match result {
                Ok(pair) => pair,
                Err(failure) => {
                    return self
                        .remaining_operands(failure, std::iter::once(inner).chain(remaining));
                }
            };
            if !include_root && inner == b {
                return Ok((left, value));
            }
            let at = inner.syntax();
            let op = j::lexical_text(inner.operator().at(at)?);
            result = if op == "+" {
                self.add(&left, value, inner.right().at(at)?, at)
            } else {
                self.binary_value(&left, value, &op, inner)
                    .map(|ty| (ty, Pending::Stack))
            };
        }
        result
    }

    /// Attr.visitBinary attributes both operands before resolving the
    /// operator. Once the left type is erroneous, visit the remaining
    /// right subtrees once each, without applying the enclosing operators.
    #[cold]
    fn remaining_operands(
        &mut self,
        failure: crate::Error,
        remaining: impl Iterator<Item = j::BinaryExpression<'s>>,
    ) -> Result<(Ty, Pending)> {
        // Report the first error before its siblings, including at the
        // diagnostic limit. Log rejects repeat reports at the same site.
        self.check_value(Err(failure.clone()))?;
        for binary in remaining {
            let rhs = binary.right().at(binary.syntax())?;
            let value = self.expr(rhs);
            self.check_value(value.map(drop))?;
        }
        Err(failure)
    }

    /// The assignment target is already duplicated and loaded by the caller.
    pub(super) fn add_assign(
        &mut self,
        left: &Ty,
        rhs: j::Expression<'s>,
        at: Node<'_>,
    ) -> Result<Ty> {
        let (ty, value) = self.add(left, Pending::Stack, rhs, at)?;
        value.load(&mut self.code);
        Ok(ty)
    }

    fn add(
        &mut self,
        left: &Ty,
        value: Pending,
        rhs: j::Expression<'s>,
        at: Node<'_>,
    ) -> Result<(Ty, Pending)> {
        // A parenthesized addition can be numeric or a nested string
        // concatenation. Only the latter contributes its individual terms.
        let rhs = unparenthesized(rhs)?;
        let (right, right_value, fragment) = self.right_operand(rhs, true)?;
        if !is_string(left) && !is_string(&right) {
            let ty = self.combine((left, value), "+", (&right, right_value, fragment), at)?;
            return Ok((ty, Pending::Stack));
        }
        if left == &Ty::Void || right == Ty::Void {
            return Err(error(at, "void in string concatenation"));
        }
        let mut args = if let Pending::Concat(args) = value {
            args
        } else {
            let mut args = Vec::with_capacity(2);
            // The first operand is already in the enclosing method.
            if let Pending::Erased(erased) = &value
                && is_string(left)
            {
                erased.checkcast(&mut self.code, "java/lang/String");
                Pending::Stack.collect(&mut args, left, Code::new(), at)?;
            } else {
                value.collect(&mut args, left, Code::new(), at)?;
            }
            args
        };
        right_value.collect(&mut args, &right, fragment, at)?;
        Ok((Ty::string(), Pending::Concat(args)))
    }

    /// The RHS is evaluated in its own fragment. Its type determines
    /// the conversion to insert before it, on the left operand.
    fn right_operand(
        &mut self,
        rhs: j::Expression<'s>,
        concat: bool,
    ) -> Result<(Ty, Pending, Code)> {
        if let Some(item) = constants::immediate(self, rhs)? {
            return Ok((item.ty.clone(), Pending::Constant(item), Code::new()));
        }
        if crate::body::null_arm(rhs) {
            return Ok((Ty::Null, Pending::Null, Code::new()));
        }
        let outer = std::mem::take(&mut self.code);
        let value = if concat
            && let j::Expression::BinaryExpression(b) = rhs
            && j::lexical_text(b.operator().at(b.syntax())?) == "+"
        {
            self.nested_expression(rhs.syntax(), |body| body.binary_chain(b, true))
        } else {
            self.operator_operand(rhs)
        };
        let fragment = std::mem::replace(&mut self.code, outer);
        value.map(|(ty, pending)| (ty, pending, fragment))
    }

    /// Lower.accessSymbol uses the promoted right parameter of the
    /// binary operator. Shift distances have their own unary promotion.
    pub(super) fn accessor_operand(
        &mut self,
        left: &Ty,
        op: &str,
        rhs: j::Expression<'s>,
        at: Node<'_>,
    ) -> Result<(Op, Ty, Ty)> {
        let (right, value, code) = self.right_operand(rhs, false)?;
        let promoted = arithmetic_type(left, &right, op, at)?;
        let opcode = arithmetic(&promoted, op, at)?;
        let mut argument = if matches!(op, "<<" | ">>" | ">>>") {
            right
                .primitive()
                .as_ref()
                .unwrap_or(&right)
                .promote(&Ty::Int, at)?
        } else {
            promoted.clone()
        };
        self.code.append(code);
        value.adapt(&right, &argument, self, rhs.syntax())?;
        // Lower.accessSymbol uses the integer bitwise operator
        // for the synthetic method's binary parameter.
        if argument == Ty::Boolean {
            argument = Ty::Int;
        }
        Ok((opcode, promoted, argument))
    }

    pub(super) fn compound(
        &mut self,
        left: &Ty,
        op: &str,
        rhs: j::Expression<'s>,
        at: Node<'_>,
    ) -> Result<Ty> {
        let (right, value, code) = self.right_operand(rhs, false)?;
        self.combine((left, Pending::Stack), op, (&right, value, code), at)
    }

    fn binary_value(
        &mut self,
        left: &Ty,
        value: Pending,
        op: &str,
        b: j::BinaryExpression<'s>,
    ) -> Result<Ty> {
        if comparison(op) {
            let condition = self.compare(left, value, op, b)?;
            // CondItem.load branches to false and falls through to true.
            let no = self.code.label();
            let done = self.code.label();
            self.code.jump(!condition, no);
            self.code.int(1);
            self.code.goto(done);
            self.code.bind(no);
            self.code.int(0);
            self.code.bind(done);
            return Ok(Ty::Boolean);
        }
        let at = b.syntax();
        let (right, rv, fragment) = self.right_operand(b.right().at(at)?, false)?;
        self.combine((left, value), op, (&right, rv, fragment), at)
    }

    /// Gen.completeBinop leaves a comparison as a pending branch. Only a
    /// use as a value needs to materialize the two boolean constants.
    fn compare(
        &mut self,
        l: &Ty,
        lv: Pending,
        op: &str,
        binary: j::BinaryExpression<'s>,
    ) -> Result<C> {
        let at = binary.syntax();
        let rhs = binary.right().at(at)?;
        let eq = matches!(op, "==" | "!=");
        if eq && l.kind() == Kind::Ref && crate::body::null_arm(rhs) {
            self.symbols.check_cast(l, &Ty::Null, at)?;
            lv.load(&mut self.code);
            return Ok(if op == "==" { C::Null } else { C::NonNull });
        }
        let lhs = binary.left().at(at)?;
        let (unary, binary) = match op {
            "==" => (C::Eq, C::IntEq),
            "!=" => (C::Ne, C::IntNe),
            "<" => (C::Lt, C::IntLt),
            ">" => (C::Gt, C::IntGt),
            "<=" => (C::Le, C::IntLe),
            _ => (C::Ge, C::IntGe),
        };
        let (r, rv, fragment) = self.right_operand(rhs, false)?;
        if eq && l.kind() == Kind::Ref && r.kind() == Kind::Ref {
            let left = self.cast_bound(l, at)?;
            let right = self.cast_bound(&r, at)?;
            self.symbols.check_cast(&left, &right, at)?;
            lv.load(&mut self.code);
            self.code.append(fragment);
            rv.load(&mut self.code);
            return Ok(if op == "==" { C::RefEq } else { C::RefNe });
        }
        let left = l.primitive();
        let right = r.primitive();
        let x = left.as_ref().unwrap_or(l);
        let y = right.as_ref().unwrap_or(&r);
        let ty = if eq && x == &Ty::Boolean && x == y {
            Ty::Boolean
        } else {
            x.promote(y, at)?
        };
        lv.adapt(l, &ty, self, lhs.syntax())?;
        if ty.kind() == Kind::Int
            && matches!(
                rv,
                Pending::Constant(Immediate {
                    value: Constant::Integer(0),
                    ..
                })
            )
        {
            return Ok(unary);
        }
        self.code.append(fragment);
        rv.adapt(&r, &ty, self, rhs.syntax())?;
        let lower = matches!(op, "<" | "<=");
        self.code.emit(match ty {
            Ty::Double => {
                if lower {
                    Op::DCmpG
                } else {
                    Op::DCmpL
                }
            }
            Ty::Float => {
                if lower {
                    Op::FCmpG
                } else {
                    Op::FCmpL
                }
            }
            Ty::Long => Op::LCmp,
            _ => return Ok(binary),
        });
        Ok(unary)
    }

    fn combine(
        &mut self,
        (l, lv): (&Ty, Pending),
        op: &str,
        (r, rv, fragment): (&Ty, Pending, Code),
        at: Node<'_>,
    ) -> Result<Ty> {
        let ty = arithmetic_type(l, r, op, at)?;
        let shift = matches!(op, "<<" | ">>" | ">>>");
        let (lhs, rhs) = if let Some(binary) = j::BinaryExpression::cast(at) {
            (
                binary.left().at(at)?.syntax(),
                binary.right().at(at)?.syntax(),
            )
        } else {
            let assign = j::AssignmentExpression::cast(at).at(at)?;
            (
                assign.left().at(at)?.syntax(),
                assign.right().at(at)?.syntax(),
            )
        };
        lv.adapt(l, &ty, self, lhs)?;
        self.code.append(fragment);
        rv.adapt(r, if shift { &Ty::Int } else { &ty }, self, rhs)?;
        self.code.emit(arithmetic(&ty, op, at)?);
        Ok(ty)
    }
}

impl crate::Error {
    pub(super) fn boolean_mismatch(&self) -> Option<&str> {
        match self.detail.as_deref() {
            Some(crate::diagnostic::Detail::Problem(
                crate::diagnostic::Fragment::Incompatible {
                    found, required, ..
                },
            )) if required == "boolean" => Some(found),
            _ => None,
        }
    }
}

pub(super) fn invalid_logical(
    token: jolt_syntax::SyntaxToken<'_>,
    left: Option<&str>,
    right: Option<&str>,
) -> crate::Error {
    let op = j::lexical_text(token).into_owned();
    let left = left.unwrap_or("boolean").to_owned();
    let right = right.unwrap_or("boolean").to_owned();
    crate::Error {
        offset: token.text_range().start(),
        kind: crate::DiagnosticKind::Error,
        message: format!("cannot apply {op} to {left} and {right}"),
        detail: Some(Box::new(crate::diagnostic::Detail::BinaryOperator {
            op,
            left,
            right,
        })),
    }
}

pub(super) fn comparison(op: &str) -> bool {
    matches!(op, "==" | "!=" | "<" | ">" | "<=" | ">=")
}

fn is_string(ty: &Ty) -> bool {
    matches!(ty, Ty::Class(name) if name == "java/lang/String")
}

pub(super) fn unparenthesized(mut expr: j::Expression<'_>) -> Result<j::Expression<'_>> {
    while let j::Expression::ParenthesizedExpression(p) = expr {
        expr = p.expression().at(p.syntax())?;
    }
    Ok(expr)
}

/// The leftmost dynamic operand is already on the stack. Defer constants
/// and string additions until their enclosing operator is known.
enum Pending {
    Stack,
    Erased(crate::expression::Erasure),
    Null,
    Constant(Immediate),
    Concat(Vec<Argument>),
}

impl Pending {
    fn load(self, code: &mut Code) {
        match self {
            Self::Stack | Self::Erased(_) => (),
            Self::Null => code.emit(Op::AConstNull),
            Self::Constant(c) => c.load(code),
            Self::Concat(args) => emit_concat(code, args),
        }
    }

    fn adapt(self, from: &Ty, to: &Ty, body: &mut Body<'_, '_, '_>, at: Node<'_>) -> Result<()> {
        if let Self::Constant(item) = self {
            from.adapt_item(Some(item), to, &mut body.code, body.class.unit.lexical, at);
        } else {
            if let Self::Erased(erased) = &self
                && let Some(name) = body.coercion(from, &erased.ty, to, at)?
            {
                erased.checkcast(&mut body.code, &name);
            }
            self.load(&mut body.code);
            from.adapt_item(None, to, &mut body.code, body.class.unit.lexical, at);
        }
        Ok(())
    }

    fn collect(
        self,
        args: &mut Vec<Argument>,
        ty: &Ty,
        mut fragment: Code,
        at: Node<'_>,
    ) -> Result<()> {
        let mut actual = ty.clone();
        let text = match self {
            Self::Stack => None,
            Self::Erased(erased) => {
                // Only String operands select a String parameter. All other
                // references use the Object concatenation operator.
                if is_string(ty) {
                    erased.checkcast(&mut fragment, "java/lang/String");
                } else {
                    actual = erased.ty;
                }
                None
            }
            Self::Null => Some("null".encode_utf16().collect()),
            Self::Constant(c) => Some(constants::text((c.ty, c.value)).at(at)?),
            Self::Concat(mut nested) => {
                // A grouped RHS was lowered in its own fragment. Its
                // leftmost value belongs just before the remaining terms.
                fragment.append(std::mem::take(&mut nested[0].fragment));
                nested[0].fragment = fragment;
                args.extend(nested);
                return Ok(());
            }
        };
        args.push(Argument {
            ty: actual,
            text,
            fragment,
        });
        Ok(())
    }
}

struct Argument {
    ty: Ty,
    text: Option<Vec<u16>>,
    fragment: Code,
}

/// javac StringConcat.IndyConstants. Split by source operand width before
/// extracting constants, including empty strings, into the UTF-16 recipe.
fn emit_concat(code: &mut Code, args: Vec<Argument>) {
    let mut args = args.into_iter().peekable();
    let mut chunks = 0;
    while args.peek().is_some() {
        let mut slots = 0;
        let mut parameters = String::new();
        let mut recipe = Vec::new();
        let mut constants = Vec::new();
        while let Some(arg) = args.next_if(|arg| slots + 1 + usize::from(arg.ty.wide()) < 200) {
            slots += 1 + usize::from(arg.ty.wide());
            if let Some(text) = arg.text {
                if text.iter().any(|unit| matches!(unit, 1 | 2)) {
                    recipe.push(2);
                    constants.push(BootstrapArg::Utf16(text));
                } else {
                    recipe.extend(text);
                }
                continue;
            }
            code.append(arg.fragment);
            // Convert mutable references before the next operand can
            // change them (JLS §15.18.1). Wrapper values can stay boxed.
            recipe.push(1);
            let ty = arg.ty;
            if ty.kind() == Kind::Ref && !is_string(&ty) && ty.primitive().is_none() {
                code.invoke(
                    Invoke::Static,
                    "java/lang/String",
                    "valueOf",
                    "(Ljava/lang/Object;)Ljava/lang/String;",
                );
                parameters.push_str("Ljava/lang/String;");
            } else {
                parameters.push_str(&ty.descriptor());
            }
        }
        code.concat(&parameters, recipe, constants);
        chunks += 1;
    }
    if chunks > 1 {
        code.concat(
            &"Ljava/lang/String;".repeat(chunks),
            vec![1; chunks],
            Vec::new(),
        );
    }
}

fn arithmetic_type(l: &Ty, r: &Ty, op: &str, at: Node<'_>) -> Result<Ty> {
    let left = l.primitive();
    let right = r.primitive();
    let x = left.as_ref().unwrap_or(l);
    let y = right.as_ref().unwrap_or(r);
    let shift = matches!(op, "<<" | ">>" | ">>>");
    let ty = if shift {
        if !x.integral() || !y.integral() {
            return Err(error(at, "shift requires integers"));
        }
        x.promote(&Ty::Int, at)?
    } else if x == &Ty::Boolean && y == x && matches!(op, "&" | "|" | "^") {
        Ty::Boolean
    } else {
        x.promote(y, at)?
    };
    Ok(ty)
}

pub(super) fn arithmetic(ty: &Ty, op: &str, at: Node<'_>) -> Result<Op> {
    let options = match op {
        "+" => [Op::IAdd, Op::LAdd, Op::FAdd, Op::DAdd],
        "-" => [Op::ISub, Op::LSub, Op::FSub, Op::DSub],
        "*" => [Op::IMul, Op::LMul, Op::FMul, Op::DMul],
        "/" => [Op::IDiv, Op::LDiv, Op::FDiv, Op::DDiv],
        "%" => [Op::IRem, Op::LRem, Op::FRem, Op::DRem],
        _ if ty.integral() || *ty == Ty::Boolean => {
            let (int, long) = match op {
                "&" => (Op::IAnd, Op::LAnd),
                "|" => (Op::IOr, Op::LOr),
                "^" => (Op::IXor, Op::LXor),
                "<<" => (Op::IShl, Op::LShl),
                ">>" => (Op::IShr, Op::LShr),
                ">>>" => (Op::IUShr, Op::LUShr),
                _ => return Err(error(at, format!("invalid operator {op}"))),
            };
            return Ok(if *ty == Ty::Long { long } else { int });
        }
        _ => return Err(error(at, "integral operands required")),
    };
    Ok(options[match ty {
        Ty::Long => 1,
        Ty::Float => 2,
        Ty::Double => 3,
        _ => 0,
    }])
}
