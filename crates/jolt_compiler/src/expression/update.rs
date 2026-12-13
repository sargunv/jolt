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

//! Lower.abstractLval and abstractRval (JLS §§15.14, 15.15, 15.26.2).
//! A boxed update becomes a separate assignment and read. Only stable
//! loads may be repeated. A mutable receiver or array index is evaluated
//! once and saved before the next part of the address is evaluated.

use super::{Body, Code, FieldAccess, Node, Place, Receiver, Required, Result, Ty};
use crate::operators::unparenthesized;
use jolt_java_syntax::Expression as E;
use jolt_syntax::AstNode;

impl<'s> Body<'s, '_, '_> {
    /// A primitive update already has its address on the operand stack.
    /// Boxed and dependent updates return a fragment for reloading it.
    pub(super) fn update_place(
        &mut self,
        expr: E<'s>,
        rhs: Option<E<'s>>,
    ) -> Result<(Place, Option<Box<Code>>)> {
        let expr = unparenthesized(expr)?;
        let at = expr.syntax();
        let (place, code, split) = match expr {
            E::FieldAccessExpression(f) => {
                let selected = f.receiver().at(at)?;
                let name = self.class.unit.text(f.name().at(at)?);
                let (receiver, mut code) = self.code_fragment(|body| body.receiver(selected))?;
                let (place, prepare) =
                    self.code_fragment(|body| body.field_place(&receiver, name, at))?;
                let split = self.split_update(&place, rhs);
                if let Receiver::Value(ty) = &receiver
                    && split
                {
                    code = self.abstract_rval(selected, ty, code)?;
                }
                code.append(prepare);
                (place, code, split)
            }
            E::ArrayAccessExpression(a) => {
                let indexed = a.array().at(at)?;
                let (array, code) = self.fragment(indexed)?;
                if !matches!(&array, Ty::Array(element) if element.primitive().is_some()) {
                    self.code.append(code);
                    return Ok((self.index_place(array, a)?, None));
                }
                let mut address = self.abstract_rval(indexed, &array, code)?;
                let (place, index) = self.code_fragment(|body| body.index_place(array, a))?;
                address.append(self.abstract_rval(a.index().at(at)?, &Ty::Int, index)?);
                return Ok((place, Some(Box::new(address))));
            }
            _ => {
                let (place, code) = self.code_fragment(|body| body.place(expr))?;
                let split = self.split_update(&place, rhs);
                (place, code, split)
            }
        };
        if split {
            Ok((place, Some(Box::new(code))))
        } else {
            self.code.append(code);
            Ok((place, None))
        }
    }

    /// Lower.AssignopDependencyScanner splits an access when the RHS
    /// applies a compound or unary operator to the same field. Before
    /// attributing the RHS, conservatively match the selected name.
    fn split_update(&self, place: &Place, rhs: Option<E<'s>>) -> bool {
        if self.place_type(place).primitive().is_some() {
            return true;
        }
        let (Place::Field(field, _, FieldAccess::Accessor(..), _), Some(rhs)) = (place, rhs) else {
            return false;
        };
        rhs.syntax()
            .descendants()
            .filter_map(jolt_syntax::SyntaxElement::as_node)
            .filter_map(E::cast)
            .filter_map(|expr| match expr {
                E::AssignmentExpression(a) if self.class.unit.text(a.operator()?) != "=" => {
                    E::cast(a.left()?.syntax())
                }
                E::PostfixExpression(p) => p.operand(),
                E::UnaryExpression(u) => u.operand(),
                _ => None,
            })
            .filter_map(|expr| match unparenthesized(expr).ok()? {
                E::FieldAccessExpression(f) => f.name(),
                E::NameExpression(n) => n.identifier(),
                _ => None,
            })
            .any(|name| self.class.unit.text(name) == field.member.name)
    }

    fn abstract_rval(&mut self, expr: E<'s>, ty: &Ty, mut code: Code) -> Result<Code> {
        let expr = unparenthesized(expr)?;
        let at = expr.syntax();
        match expr {
            E::ThisExpression(_) | E::SuperExpression(_) | E::LiteralExpression(_) => {
                return Ok(code);
            }
            E::NameExpression(n) => {
                let name = self.class.unit.text(n.identifier().at(at)?);
                if self
                    .locals
                    .iter()
                    .rev()
                    .find(|local| local.name == name)
                    .is_some_and(|local| local.is_final)
                {
                    return Ok(code);
                }
            }
            _ => (),
        }
        // Gen.visitVarDef allocates the variable before its initializer.
        // Its initializer may have nested updates with their own slots.
        code.insert_local(self.next_slot, 1)
            .map_err(|_| crate::error(at, "too many local variables"))?;
        self.code.append(code);
        let slot = self.temp(ty, at)?;
        self.code.store(ty.kind(), slot);
        let mut reload = Code::new();
        reload.load(ty.kind(), slot);
        Ok(reload)
    }

    pub(super) fn read_update(
        &mut self,
        place: &Place,
        address: Option<Box<Code>>,
        at: Node<'_>,
    ) -> Result<Ty> {
        if let Some(reload) = address {
            self.code.append((*reload).clone());
            self.code.append(*reload);
            self.read(place, at, false)
        } else {
            self.read(place, at, true)
        }
    }
}
