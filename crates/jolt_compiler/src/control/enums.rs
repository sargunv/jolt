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

//! Enum constants in switches (§14.11.1). The declaration and name identify
//! the constant, even when its class body defines an anonymous subclass.
use super::{Arm, Cases, LabelTest};
use crate::{Node, Required, Result, body::Body, error, expression::Receiver, types::Ty};
use jolt_classfile::{
    Bootstrap, BootstrapArg, Code, Condition, Constant, Field, Invoke, Kind, Label, Op, access,
};
use jolt_java_syntax::Expression;
use jolt_syntax::AstNode;
use std::collections::HashMap;

pub(super) struct EnumLabels(HashMap<String, (i32, bool)>);

impl EnumLabels {
    pub(super) fn new(class: &jolt_classpath::Class) -> Self {
        Self(
            class
                .fields
                .iter()
                .filter(|f| f.access & access::ENUM != 0)
                .enumerate()
                .map(|(i, f)| {
                    (
                        f.name.clone(),
                        (
                            i32::try_from(i).expect("enum fields fit in a classfile"),
                            false,
                        ),
                    )
                })
                .collect(),
        )
    }

    pub(super) fn complete(&self) -> bool {
        self.0.values().all(|(_, seen)| *seen)
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn switch_variant(
        &mut self,
        mut expr: Expression<'s>,
        selector: &Ty,
        cases: &mut Cases<'s>,
        arm: usize,
    ) -> Result<()> {
        let at = expr.syntax();
        while let Expression::ParenthesizedExpression(p) = expr {
            expr = p.expression().at(at)?;
        }
        let invalid = || error(at, "expected enum case constant");
        let (owner, name) = match expr {
            Expression::NameExpression(n) => {
                let name = self.class.unit.text(n.identifier().at(at)?);
                let owner = if cases.enum_selector {
                    selector.class_name().at(at)?.to_owned()
                } else {
                    if self.locals.iter().any(|l| l.name == name)
                        || self.class.lexical_capture(name).is_some()
                    {
                        return Err(invalid());
                    }
                    self.symbols
                        .simple_field(self.class.unit, &self.class.name, name, at)?
                        .filter(|f| f.member.access & access::ENUM != 0)
                        .ok_or_else(invalid)?
                        .owner
                };
                (owner, name)
            }
            Expression::FieldAccessExpression(f) => (
                self.enum_qualifier(f.receiver().at(at)?)?,
                self.class.unit.text(f.name().at(at)?),
            ),
            _ => return Err(invalid()),
        };
        if !cases.enums.contains_key(&owner) {
            if self.symbols.get(&owner, at)?.access & access::ENUM == 0 {
                return Err(invalid());
            }
            if !self
                .symbols
                .assignable(&Ty::Class(owner.clone()), selector, at)?
            {
                return Err(error(
                    at,
                    "enum constant is incompatible with switch selector",
                ));
            }
            cases.enums.insert(
                owner.clone(),
                EnumLabels::new(self.symbols.get(&owner, at)?),
            );
        }
        let (_, seen) = cases
            .enums
            .get_mut(&owner)
            .at(at)?
            .0
            .get_mut(name)
            .ok_or_else(|| error(at, format!("unknown enum constant {name}")))?;
        if std::mem::replace(seen, true) {
            return Err(error(at, "duplicate case label"));
        }
        cases
            .tests
            .push((arm, LabelTest::Variant { owner, name, at }));
        Ok(())
    }

    /// Lower.visitEnumSwitch uses declaration ordinals only when this
    /// compilation owns the enum and its consumer as one top-level nest.
    pub(super) fn enum_dispatch(
        &mut self,
        (owner, selector): (&str, Code),
        cases: &Cases<'s>,
        entries: &[Arm<'s>],
        default: Label,
        at: Node<'_>,
    ) -> Result<()> {
        let variants = cases.tests.iter().filter_map(|(arm, test)| match test {
            LabelTest::Variant { name, .. } => Some((*name, entries[*arm].label)),
            _ => None,
        });
        if let Some(null) = cases.null {
            self.code.append(selector);
            return self.nullable_enum(owner, variants, null, default, at);
        }
        let direct = self.symbols.outer_cache.pruned
            || self.symbols.nest_host(&self.class.name) == self.symbols.nest_host(owner)
                && self
                    .symbols
                    .source
                    .get(&self.class.parent)
                    .is_none_or(|parent| parent.access & access::ENUM == 0);
        let names = variants.clone().map(|(name, _)| name);
        let keys = if direct {
            let labels = &cases.enums[owner];
            names.map(|name| labels.0[name].0).collect()
        } else {
            let offset = at.text_range().start();
            let line = self.class.unit.lexical.lines.line_col(offset).line + 1;
            let (holder, mappings) = self.symbols.enum_holder(&self.class.name, owner);
            let (field, keys) = mappings.enter(
                owner,
                at.text_range().end(),
                u16::try_from(line).unwrap_or(0),
                names,
            );
            self.code.field(Field::GetStatic, holder, &field, "[I");
            keys
        };
        self.code.append(selector);
        self.code.invoke(Invoke::Virtual, owner, "ordinal", "()I");
        if !direct {
            self.code.emit(Op::IALoad);
        }
        if entries.is_empty() {
            self.code.emit(Op::Pop);
        } else {
            self.code.switch(
                keys.into_iter()
                    .zip(variants.map(|(_, label)| label))
                    .collect(),
                default,
            );
        }
        Ok(())
    }

    /// `TransPatterns` translates null-aware enum switches before Lower.
    /// The bootstrap returns -1 for null and a zero-based label index otherwise.
    fn nullable_enum(
        &mut self,
        owner: &str,
        variants: impl Iterator<Item = (&'s str, Label)>,
        null: Label,
        default: Label,
        at: Node<'_>,
    ) -> Result<()> {
        let selector = self.temp(&Ty::Class(owner.into()), at)?;
        let restart = self.temp(&Ty::Int, at)?;
        self.code.store(Kind::Ref, selector);
        self.code.int(0);
        self.code.store(Kind::Int, restart);
        self.code.entry_point();
        self.code.load(Kind::Ref, selector);
        self.code.load(Kind::Int, restart);
        let mut keys = vec![(-1, null)];
        let mut arguments = Vec::new();
        for (index, (name, label)) in (0..).zip(variants) {
            keys.push((index, label));
            arguments.push(BootstrapArg::String(name.into()));
        }
        self.code.invoke_dynamic(
            "enumSwitch",
            &format!("(L{owner};I)I"),
            Bootstrap {
                owner: "java/lang/runtime/SwitchBootstraps".into(),
                name: "enumSwitch".into(),
                descriptor: concat!(
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;",
                    "Ljava/lang/invoke/MethodType;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;"
                )
                .into(),
                arguments,
            },
        );
        self.code.switch(keys, default);
        Ok(())
    }

    fn enum_qualifier(&mut self, expr: Expression<'s>) -> Result<String> {
        let at = expr.syntax();
        let mut head = expr;
        while let Expression::FieldAccessExpression(f) = head {
            head = f.receiver().at(at)?;
        }
        let invalid = || error(at, "expected enum constant name");
        if !matches!(head, Expression::NameExpression(_)) {
            return Err(invalid());
        }
        // javac permits a variable name as qualifier. Resolve its type
        // without emitting any evaluation of the qualifier.
        let code = std::mem::take(&mut self.code);
        let receiver = self.receiver(expr);
        self.code = code;
        match receiver? {
            Receiver::Type(owner) => Ok(owner),
            Receiver::Value(ty) => ty.class_name().map(str::to_owned).ok_or_else(invalid),
            _ => Err(invalid()),
        }
    }

    pub(super) fn test_variant(&mut self, slot: u16, owner: &str, name: &str, target: Label) {
        // Match by declaring enum and name. Reading the static field here
        // would initialize unrelated enums and fail on a deleted constant.
        let miss = self.code.label();
        self.code.load(Kind::Ref, slot);
        self.code.instance_of(owner);
        self.code.jump(Condition::Eq, miss);
        self.code.load(Kind::Ref, slot);
        self.code.checkcast("java/lang/Enum");
        self.code.invoke(
            Invoke::Virtual,
            "java/lang/Enum",
            "name",
            "()Ljava/lang/String;",
        );
        self.code
            .constant(Constant::Utf16(name.encode_utf16().collect()));
        self.code.invoke(
            Invoke::Virtual,
            "java/lang/String",
            "equals",
            "(Ljava/lang/Object;)Z",
        );
        self.code.jump(Condition::Ne, target);
        self.code.bind(miss);
    }
}
