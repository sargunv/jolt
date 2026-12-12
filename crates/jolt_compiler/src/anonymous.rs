//! Anonymous classes (JLS §15.9.5). Attribution happens at the allocation
//! site, where the target type and the values in lexical scope are known.
use crate::{
    Required, Result,
    body::{Assignment, Body},
    declarations::{Declaration, Finals, Header, Implementation, Method},
    error, feature,
    generics::Inference,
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
    pub parent: Member,
    pub diamond: bool,
    pub method: Option<(String, String)>,
    pub captures: Vec<Capture>,
    pub finals: Finals,
}

#[derive(Clone)]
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

impl Declaration<'_> {
    pub(super) fn next_anonymous_name(&self) -> String {
        let index = self
            .anonymous_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        format!("{}${index}", self.name)
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn anonymous(
        &mut self,
        expr: j::ObjectCreationExpression<'s>,
        body: j::ClassBody<'s>,
        base: Ty,
        diamond: bool,
    ) -> Result<Ty> {
        let at = expr.syntax();
        self.check_anonymous_site(at)?;
        let parent = base.class_name().at(at)?;
        let supertype = self.symbols.get(parent, at)?;
        if !supertype.permitted_subclasses.is_empty() {
            return Err(error(at, "anonymous class cannot extend a sealed type"));
        }
        let flags = supertype.access;
        if flags & a::FINAL != 0 {
            return Err(error(at, "cannot extend final class"));
        }
        let name = self.class.next_anonymous_name();
        let (mut decl, mut class) = self.enter_anonymous(at, body, name, &base, flags)?;
        let ctor = self.anonymous_constructor(expr, body, &base, &mut decl, &mut class, diamond)?;
        // The creation expression has the anonymous class's own type.
        // Its declared members are selectable, its parent's private ones
        // are not inherited (JLS §15.9.1).
        // Diamond in an invocation context participates in inference as
        // the parameterized base (JLS §18.5.2). A standalone expression
        // or explicit class arguments keep the anonymous type.
        let ty = if diamond
            && std::iter::successors(at.parent(), |n| n.parent())
                .find(|&n| j::ParenthesizedExpression::cast(n).is_none())
                .is_some_and(|n| n.kind() == j::JavaSyntaxKind::ExpressionList.to_raw())
        {
            base.clone()
        } else {
            Ty::Class(decl.name.clone())
        };
        if !base.arguments().is_empty() {
            self.symbols.anonymous_bases.insert(decl.name.clone(), base);
        }
        self.finish_anonymous(decl, class, ctor)?;
        Ok(ty)
    }

    fn check_anonymous_site(&self, at: crate::Node<'_>) -> Result<()> {
        if self.before_super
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
            return Err(unsupported(at, "anonymous class in constructor or lambda"));
        }
        Ok(())
    }

    pub(super) fn enter_anonymous(
        &mut self,
        at: crate::Node<'s>,
        body: j::ClassBody<'s>,
        name: String,
        base: &Ty,
        flags: u16,
    ) -> Result<(Declaration<'s>, jolt_classpath::Class)> {
        let parent = base.class_name().at(at)?;
        let members = body.members().at(at)?;
        for m in members.items() {
            match m {
                j::ClassBodyMember::MethodDeclaration(_)
                | j::ClassBodyMember::EmptyDeclaration(_)
                | j::ClassBodyMember::InstanceInitializer(_) => {}
                j::ClassBodyMember::FieldDeclaration(f)
                    if !f.modifiers().is_some_and(|m| {
                        m.syntax()
                            .tokens()
                            .any(|t| t.kind() == j::JavaSyntaxKind::StaticKw.to_raw())
                    }) => {}
                _ => return Err(feature(m.syntax())),
            }
        }
        let owner = &self.class.name;
        let header = Header {
            node: at,
            sealing: crate::sealed::Sealing::Ordinary,
            name: "",
            flags: a::SUPER
                | if flags & a::ENUM != 0 {
                    a::ENUM | a::FINAL
                } else {
                    0
                },
            source_flags: 0,
            parent: None,
            outer: None,
            interfaces: None,
            members: members.syntax(),
        };
        let mut decl = Declaration::enter_as(self.class.unit, header, name, self.symbols)?;
        let mut class = self.symbols.source[&decl.name].clone();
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
        self.symbols.enter_nest(&decl.name, owner);
        decl.members(&mut class, self.symbols)?;
        Ok((decl, class))
    }

    pub(super) fn finish_anonymous(
        &mut self,
        mut decl: Declaration<'s>,
        mut class: jolt_classpath::Class,
        ctor: Method<'s>,
    ) -> Result<()> {
        decl.methods.push(ctor);
        class.methods = decl.methods.iter().map(|m| m.member.clone()).collect();
        self.symbols.source.insert(decl.name.clone(), class);
        decl.validate(self.symbols)?;
        let file = decl.lower(self.symbols)?.finish(self.symbols)?;
        self.symbols.generated.push(file);
        Ok(())
    }

    fn anonymous_constructor(
        &mut self,
        expr: j::ObjectCreationExpression<'s>,
        body: j::ClassBody<'s>,
        base: &Ty,
        decl: &mut Declaration<'s>,
        class: &mut jolt_classpath::Class,
        diamond: bool,
    ) -> Result<Method<'s>> {
        let at = expr.syntax();
        let owner = &self.class.name;
        let mut ctor = Method::new(at, "<init>", 0, Ty::Void, Implementation::Anonymous);
        self.code.new_object(&decl.name);
        self.code.emit(Op::Dup);
        let mut descriptor = String::from("(");
        if !self.is_static() {
            self.code.load(Kind::Ref, 0);
            descriptor.push_str(&Ty::Class(owner.clone()).descriptor());
            class.enclosing_class = Some(owner.clone());
            decl.is_inner = true;
            self.symbols
                .prepare_inner(&decl.name, &class.fields, &mut []);
        }
        let (parent, arguments, _) = self.arguments(
            crate::symbols::MethodLookup::Type(&decl.parent),
            "<init>",
            expr.arguments(),
            Inference {
                receiver: base.arguments(),
                ..Inference::default()
            },
            at,
        )?;
        if parent.member.signature.is_some() {
            return Err(unsupported(at, "generic anonymous superclass constructor"));
        }
        self.code.append(arguments);
        let parent = parent.member;
        // JLS §15.9.5.1. An anonymous constructor declares only the
        // checked exceptions it can throw, and preserves variable arity.
        ctor.member.access |= parent.access & a::VARARGS;
        for name in &parent.exceptions {
            if !self.unchecked(&Ty::Class(name.clone()), at)? {
                ctor.member.exceptions.push(name.clone());
            }
        }
        descriptor.push_str(
            parent
                .descriptor
                .strip_prefix('(')
                .and_then(|s| s.strip_suffix(")V"))
                .at(at)?,
        );
        let captures = self.capture_values(body, &class.fields)?;
        for c in &captures {
            descriptor.push_str(&c.ty.descriptor());
        }
        descriptor.push_str(")V");
        ctor.member.descriptor = descriptor;
        // Explicit interface implementations expose source constructor
        // arity in the generic signature, excluding captured locals.
        if !diamond && !class.interfaces.is_empty() && !captures.is_empty() {
            ctor.member.signature = Some("()V".into());
        }
        self.code.invoke(
            Invoke::Special,
            &decl.name,
            "<init>",
            &ctor.member.descriptor,
        );
        class.fields.extend(captures.iter().map(Capture::member));
        let method = &self.method.member;
        decl.anonymous = Some(Enclosing {
            owner: owner.clone(),
            parent,
            diamond,
            method: (method.name != "<clinit>" && self.initializing.is_none())
                .then(|| (method.name.clone(), method.descriptor.clone())),
            captures,
            finals: self.finals.clone(),
        });
        Ok(ctor)
    }

    fn capture_values(
        &mut self,
        body: j::ClassBody<'s>,
        fields: &[Member],
    ) -> Result<Vec<Capture>> {
        let mut result = Vec::new();
        let mut names: HashSet<_> = fields.iter().map(|f| f.name.as_str()).collect();
        // Constructor arguments and fields follow first use, which need
        // not coincide with the declaration order of the enclosing locals.
        for t in body.syntax().tokens() {
            let Some(n) = j::NameExpression::cast(t.parent()) else {
                continue;
            };
            let name = self.class.unit.text(n.identifier().at(n.syntax())?);
            if !names.insert(name) {
                continue;
            }
            if let Some(local) = self.locals.iter_mut().find(|l| l.name == name) {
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
            } else if let Some(info) = &self.class.anonymous
                && let Some(c) = info.captures.iter().find(|c| c.name == name)
            {
                self.load_this(body.syntax())?;
                self.code.field(
                    Field::GetField,
                    &self.class.name,
                    &c.field,
                    &c.ty.descriptor(),
                );
                result.push(c.clone());
            }
        }
        Ok(result)
    }
}

pub(super) fn constructor(b: &mut Body<'_, '_, '_>) -> Result<Code> {
    let at = b.method.node;
    let info = b.class.anonymous.as_ref().at(at)?;
    let (params, _) = Ty::method(&info.parent.descriptor, at)?;
    let start = b.next_slot;
    for p in &params {
        b.temp(p, at)?;
    }
    for c in &info.captures {
        let slot = b.temp(&c.ty, at)?;
        b.code.load(Kind::Ref, 0);
        b.code.load(c.ty.kind(), slot);
        b.code
            .field(Field::PutField, &b.class.name, &c.field, &c.ty.descriptor());
    }
    b.code.load(Kind::Ref, 0);
    let mut slot = start;
    for p in &params {
        b.code.load(p.kind(), slot);
        slot += 1 + u16::from(p.wide());
    }
    b.code.invoke(
        Invoke::Special,
        &b.class.parent,
        "<init>",
        &info.parent.descriptor,
    );
    b.initialize(false)?;
    b.finals.complete(at)?;

    b.code.return_value(Kind::Void);
    Ok(std::mem::take(&mut b.code))
}
