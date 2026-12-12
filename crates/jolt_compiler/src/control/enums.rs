//! Enum constants in switches (§14.11.1). The declaration and name identify
//! the constant, even when its class body defines an anonymous subclass.
use super::{Cases, LabelTest};
use crate::{Required, Result, body::Body, error, expression::Receiver, types::Ty};
use jolt_classfile::{Condition, Constant, Invoke, Kind, Label, access};
use jolt_java_syntax::Expression;
use jolt_syntax::AstNode;
use std::collections::HashMap;

pub(super) struct EnumLabels(HashMap<String, bool>);

impl EnumLabels {
    pub(super) fn new(class: &jolt_classpath::Class) -> Self {
        Self(
            class
                .fields
                .iter()
                .filter(|f| f.access & access::ENUM != 0)
                .map(|f| (f.name.clone(), false))
                .collect(),
        )
    }

    pub(super) fn complete(&self) -> bool {
        self.0.values().all(|seen| *seen)
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn switch_variant(
        &mut self,
        mut expr: Expression<'s>,
        selector: &Ty,
        cases: &mut Cases<'s>,
        arm: usize,
        label: Label,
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
        let seen = cases
            .enums
            .get_mut(&owner)
            .at(at)?
            .0
            .get_mut(name)
            .ok_or_else(|| error(at, format!("unknown enum constant {name}")))?;
        if std::mem::replace(seen, true) {
            return Err(error(at, "duplicate case label"));
        }
        if cases.enum_selector && cases.tests.is_empty() {
            // A leading run on a known enum can use the hash switch.
            cases.names.insert(name.encode_utf16().collect(), label);
        } else {
            cases
                .tests
                .push((arm, LabelTest::Variant { owner, name, at }));
        }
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
