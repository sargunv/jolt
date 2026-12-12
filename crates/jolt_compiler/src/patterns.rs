//! Record deconstruction (JLS §14.30.2). Read components through their
//! accessors, in order, only while all earlier component patterns match.
use crate::{
    Node, Required, Result, body::Body, error, feature, item, symbols::dimensions, types::Ty,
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

impl<'s> Body<'s, '_, '_> {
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

    /// Return the record and component restrictions for exhaustiveness.
    pub(super) fn test_record(
        &mut self,
        source: &Ty,
        slot: u16,
        pattern: j::RecordPattern<'s>,
        miss: Label,
    ) -> Result<(Ty, Vec<Component>)> {
        let at = pattern.syntax();
        self.nested_expression(at, |body| body.deconstruct(source, slot, pattern, miss))
    }

    fn deconstruct(
        &mut self,
        source: &Ty,
        slot: u16,
        pattern: j::RecordPattern<'s>,
        miss: Label,
    ) -> Result<(Ty, Vec<Component>)> {
        let at = pattern.syntax();
        let syntax = j::Type::cast(pattern.r#type().at(at)?.syntax()).at(at)?;
        let declared = self.symbols.ty(self.class.unit, syntax)?;
        let ty = self.record_type(source, declared, at)?;
        let owner = ty.class_name().at(at)?;
        if source.kind() != Kind::Ref || matches!(ty, Ty::Variable(..)) {
            return Err(error(at, "expected a record type"));
        }
        self.check_type_test(source, &ty, at)?;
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
        self.code.load(Kind::Ref, slot);
        self.code.instance_of(owner);
        self.code.jump(Condition::Eq, miss);
        if components.is_empty() {
            return Ok((ty, Vec::new()));
        }
        // Only the invocation is protected. A failing generic checkcast or
        // an exception from a later guard must propagate unchanged.
        let handler = self.code.label();
        let components = components.to_vec();
        let receiver = self.temp(&ty, at)?;
        self.code.load(Kind::Ref, slot);
        self.code.checkcast(owner);
        self.code.store(Kind::Ref, receiver);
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
                    Some(&ty),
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
        Ok((ty, fields))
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
                    let is_final = self.local_modifiers(p.modifiers())?;
                    let name = self.class.unit.text(p.name().at(at)?);
                    if name == "_" {
                        self.code
                            .emit(if value.wide() { Op::Pop2 } else { Op::Pop });
                    } else {
                        let dest = self.declare(name, ty, is_final, true, at)?;
                        self.code.store(value.kind(), dest);
                    }
                    Ok(Restriction::Any)
                } else {
                    let slot = self.temp(value, at)?;
                    self.code.store(value.kind(), slot);
                    let tested = self.test_pattern(value, slot, p, miss)?;
                    Ok(Restriction::Type(tested))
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
