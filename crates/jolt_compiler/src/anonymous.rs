//! Anonymous classes (JLS §15.9.5). Attribution happens at the allocation
//! site, where the target type and the values in lexical scope are known.
use crate::{
    Required, Result,
    body::{Assignment, Body},
    declarations::{Declaration, Header, Implementation, Method},
    error, feature,
    symbols::Resolved,
    types::Ty,
    unsupported,
};
use jolt_classfile::{Code, Field, Invoke, Kind, Op, access as a};
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::HashSet;

pub(super) struct Enclosing {
    pub owner: String,
    pub method: Option<(String, String)>,
    pub captures: Vec<Capture>,
}

pub(super) struct Capture {
    pub name: String,
    field: String,
    ty: Ty,
}

impl Capture {
    fn member(&self) -> Member {
        Member {
            name: self.field.clone(),
            descriptor: self.ty.descriptor(),
            access: a::FINAL | a::SYNTHETIC,
            constant: None,
            signature: None,
            exceptions: vec![],
        }
    }
    pub(super) fn resolved(&self, owner: &str) -> Resolved {
        let mut member = self.member();
        member.signature = Some(self.ty.signature());
        Resolved {
            owner: owner.into(),
            member,
            interface: false,
        }
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn anonymous(
        &mut self,
        expr: j::ObjectCreationExpression<'s>,
        body: j::ClassBody<'s>,
        base: Ty,
        target: Option<&Ty>,
    ) -> Result<Ty> {
        let at = expr.syntax();
        let members = self.anonymous_members(expr, body)?;
        let (base, diamond) = anonymous_base(expr, base, target)?;
        let parent = base.class_name().at(at)?;
        let supertype = self.symbols.get(parent, at)?;
        if !supertype.permitted_subclasses.is_empty() {
            return Err(error(at, "anonymous class cannot extend a sealed type"));
        }
        let flags = supertype.access;
        if flags & a::FINAL != 0 {
            return Err(error(at, "cannot extend final class"));
        }
        let owner = &self.class.name;
        let header = Header {
            node: at,
            sealing: crate::sealed::Sealing::Ordinary,
            name: "",
            flags: a::SUPER,
            source_flags: 0,
            parent: None,
            outer: Some(self.class.header.name),
            interfaces: None,
            members: members.syntax(),
        };
        let index = self.class.anonymous_count.get() + 1;
        self.class.anonymous_count.set(index);
        let name = format!("{owner}${index}");
        let mut decl = Declaration::enter_as(self.class.unit, header, name.clone(), self.symbols)?;
        let mut class = self.symbols.source[&name].clone();
        if flags & a::INTERFACE != 0 {
            class.interfaces.push(parent.to_owned());
            if !base.arguments().is_empty() {
                class.signature = Some(format!("Ljava/lang/Object;{}", base.signature()));
            }
        } else {
            parent.clone_into(&mut decl.parent);
            class.super_name = Some(parent.to_owned());
            if !base.arguments().is_empty() {
                class.signature = Some(base.signature());
            }
        }
        decl.members(&mut class, self.symbols)?;
        let method = &self.method.member;
        let mut ctor = Method::new(at, "<init>", 0, Ty::Void, Implementation::Anonymous);
        self.code.new_object(&name);
        self.code.emit(Op::Dup);
        let captures = self.capture_values(body)?;
        let args: String = captures.iter().map(|c| c.ty.descriptor()).collect();
        ctor.member.descriptor = format!("({args})V");
        // javac preserves source arity for captured locals in an explicit
        // anonymous class. Diamond inference produces only the JVM descriptor.
        if !diamond && captures.iter().any(|c| !c.name.is_empty()) {
            ctor.member.signature = Some("()V".into());
        }
        self.code
            .invoke(Invoke::Special, &name, "<init>", &ctor.member.descriptor);
        class.fields = captures
            .iter()
            .filter(|c| !c.field.is_empty())
            .map(Capture::member)
            .collect();
        decl.anonymous = Some(Enclosing {
            owner: owner.clone(),
            method: (method.name != "<clinit>" && method.name != "<init>")
                .then(|| (method.name.clone(), method.descriptor.clone())),
            captures,
        });
        decl.methods.push(ctor);
        class.methods = decl.methods.iter().map(|m| m.member.clone()).collect();
        if !base.arguments().is_empty() {
            self.symbols
                .anonymous_bases
                .insert(name.clone(), base.clone());
        }
        self.symbols.source.insert(name, class);
        decl.validate(self.symbols)?;
        let file = decl.emit(self.symbols)?;
        self.symbols.generated.push(file);
        Ok(base)
    }

    fn anonymous_members(
        &self,
        expr: j::ObjectCreationExpression<'s>,
        body: j::ClassBody<'s>,
    ) -> Result<j::ClassBodyMemberList<'s>> {
        let at = expr.syntax();
        if self.class.header.outer.is_some()
            || self.class.anonymous.is_some()
            || self.before_super
            || (matches!(self.method.body, Implementation::Constructor(_))
                && self
                    .class
                    .methods
                    .iter()
                    .filter(|m| m.member.name == "<init>")
                    .count()
                    > 1)
            || matches!(self.method.body, Implementation::Lambda(_))
        {
            return Err(unsupported(
                at,
                "nested anonymous class or anonymous class in constructor",
            ));
        }
        if expr
            .arguments()
            .and_then(j::ArgumentList::arguments)
            .is_some_and(|l| l.elements().next().is_some())
        {
            return Err(unsupported(
                at,
                "anonymous superclass constructor arguments",
            ));
        }
        let members = body.members().at(at)?;
        for m in members.items() {
            if !matches!(
                m,
                j::ClassBodyMember::MethodDeclaration(_) | j::ClassBodyMember::EmptyDeclaration(_)
            ) {
                return Err(feature(m.syntax()));
            }
        }
        Ok(members)
    }

    fn capture_values(&mut self, body: j::ClassBody<'s>) -> Result<Vec<Capture>> {
        let mut result = Vec::new();
        let mut names = HashSet::new();
        let mut outer = false;
        for t in body.syntax().tokens() {
            if let Some(n) = j::NameExpression::cast(t.parent()) {
                names.insert(self.class.unit.text(n.identifier().at(n.syntax())?));
            }
            outer |= j::ThisExpression::cast(t.parent()).is_some_and(|e| e.qualifier().is_some());
        }
        if !self.is_static() {
            self.code.load(Kind::Ref, 0);
            result.push(Capture {
                name: String::new(),
                field: if outer {
                    "this$0".into()
                } else {
                    String::new()
                },
                ty: Ty::Class(self.class.name.clone()),
            });
        } else if outer {
            return Err(error(body.syntax(), "no enclosing instance"));
        }
        for local in &mut self.locals {
            if !names.contains(local.name) {
                continue;
            }
            if local.assigned != Assignment::Always || local.reassigned {
                return Err(error(
                    body.syntax(),
                    format!("{} must be assigned and effectively final", local.name),
                ));
            }
            local.is_final = true;
            self.code.load(local.ty.kind(), local.slot);
            result.push(Capture {
                name: local.name.into(),
                field: format!("val${}", local.name),
                ty: local.ty.clone(),
            });
        }
        Ok(result)
    }

    pub(super) fn qualified_this(&mut self, t: j::ThisExpression<'s>) -> Result<Ty> {
        let at = t.syntax();
        let info = self.class.anonymous.as_ref().ok_or_else(|| feature(at))?;
        let Some(j::Expression::NameExpression(q)) = t.qualifier() else {
            return Err(feature(at));
        };
        let name = self.class.unit.text(q.identifier().at(at)?);
        if self.is_static()
            || info.owner.rsplit('/').next() != Some(name)
            || !info.captures.iter().any(|c| c.name.is_empty())
        {
            return Err(error(at, "no such enclosing instance"));
        }
        self.code.load(Kind::Ref, 0);
        self.code.field(
            Field::GetField,
            &self.class.name,
            "this$0",
            &format!("L{};", info.owner),
        );
        Ok(Ty::Class(info.owner.clone()))
    }
}

pub(super) fn constructor(b: &mut Body<'_, '_, '_>) -> Result<Code> {
    let at = b.method.node;
    let info = b.class.anonymous.as_ref().at(at)?;
    let mut slot = 1;
    for c in &info.captures {
        if c.field.is_empty() {
            slot += 1;
            continue;
        }
        b.code.load(Kind::Ref, 0);
        b.code.load(c.ty.kind(), slot);
        b.code
            .field(Field::PutField, &b.class.name, &c.field, &c.ty.descriptor());
        slot += 1 + u16::from(c.ty.wide());
    }
    b.code.load(Kind::Ref, 0);
    b.construct(&b.class.parent, None, at)?;
    b.code.return_value(Kind::Void);
    Ok(std::mem::take(&mut b.code))
}

fn anonymous_base(
    expr: j::ObjectCreationExpression<'_>,
    mut base: Ty,
    target: Option<&Ty>,
) -> Result<(Ty, bool)> {
    let at = expr.syntax();
    let diamond = expr
        .r#type()
        .and_then(|t| j::ClassType::cast(t.syntax()))
        .and_then(j::ClassType::segments)
        .is_some_and(|l| {
            l.elements().filter_map(crate::item).any(|s| {
                s.type_arguments()
                    .is_some_and(|a| a.arguments().is_none_or(|l| l.elements().next().is_none()))
            })
        });
    if diamond {
        base = target
            .filter(|t| t.class_name() == base.class_name() && !t.arguments().is_empty())
            .ok_or_else(|| unsupported(at, "anonymous diamond inference"))?
            .clone();
    }

    Ok((base, diamond))
}
