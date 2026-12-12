//! Implicit enum members (JLS §8.9). The JVM's Enum superclass owns
//! the name and ordinal. `values()` builds a fresh array on every invocation.
use crate::{
    Required, Result,
    anonymous::Enclosing,
    body::Body,
    declarations::{Declaration, Finals, Implementation, Method},
    error,
    generics::Inference,
    item,
    symbols::MethodLookup,
    types::Ty,
};
use jolt_classfile::{Code, Field, Invoke, Kind, Op, access as a};
use jolt_classpath::{Class, Member};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

const ENUM: &str = "java/lang/Enum";
/// Hide the two VM parameters from source-level overload resolution.
pub(super) fn descriptor(source: &str) -> String {
    format!("(Ljava/lang/String;I{}", &source[1..])
}

pub(super) fn declare(decl: &mut Declaration<'_>, class: &mut Class) -> Result<()> {
    let at = decl.header.node;
    let body = j::EnumDeclaration::cast(at)
        .and_then(j::EnumDeclaration::body)
        .at(at)?;
    decl.parent = ENUM.into();
    class.super_name = Some(ENUM.into());
    let ty = Ty::Class(decl.name.clone());
    let descriptor = ty.descriptor();
    let mut signature = format!("Ljava/lang/Enum<{descriptor}>;");
    if let Some(interfaces) = class
        .signature
        .as_deref()
        .and_then(|s| s.strip_prefix("Ljava/lang/Object;"))
    {
        signature.push_str(interfaces);
    } else {
        for interface in &class.interfaces {
            signature.push('L');
            signature.push_str(interface);
            signature.push(';');
        }
    }
    class.signature = Some(signature);
    for value in body
        .constants()
        .into_iter()
        .flat_map(j::EnumConstantList::elements)
        .filter_map(item)
    {
        if let Some(body) = value.body() {
            class
                .permitted_subclasses
                .push(decl.anonymous_name(Some(body)));
        }
        let name = decl.unit.text(value.name().at(at)?);
        if decl
            .field_sites
            .insert(name, (value.syntax(), true))
            .is_some()
        {
            return Err(error(value.syntax(), "duplicate enum constant"));
        }
        class.fields.push(Member {
            access: a::PUBLIC | a::STATIC | a::FINAL | a::ENUM,
            name: name.to_owned(),
            descriptor: descriptor.clone(),
            constant: None,
            signature: None,
            exceptions: vec![],
        });
    }
    if let Some(m) = decl
        .methods
        .iter()
        .find(|m| m.member.access & a::ABSTRACT != 0)
    {
        if class.permitted_subclasses.is_empty() {
            return Err(error(at, format!("enum must implement {}", m.member.name)));
        }
        decl.header.flags |= a::ABSTRACT;
        class.access |= a::ABSTRACT;
    }
    let public = a::PUBLIC | a::STATIC;
    for (name, access, ret, desc) in [
        (
            "values",
            public,
            Ty::Array(Box::new(ty.clone())),
            format!("()[{descriptor}"),
        ),
        (
            "valueOf",
            public,
            ty,
            format!("(Ljava/lang/String;){descriptor}"),
        ),
    ] {
        if decl.methods.iter().any(|m| {
            m.member.name == name
                && m.member.descriptor.split_once(')').map(|x| x.0)
                    == desc.split_once(')').map(|x| x.0)
        }) {
            return Err(error(at, "duplicate enum method"));
        }
        let mut method = Method::new(at, name, access, ret, Implementation::Enum);
        method.member.descriptor = desc;
        decl.methods.push(method);
    }
    Ok(())
}

pub(super) fn compile(b: &mut Body<'_, '_, '_>) -> Result<Code> {
    let owner = &b.class.name;
    let class = &b.symbols.source[owner];
    let constants = class.fields.iter().filter(|f| f.access & a::ENUM != 0);
    let descriptor = format!("L{owner};");
    let mut code = Code::new();
    match b.method.member.name.as_str() {
        "values" => {
            code.int(
                i32::try_from(constants.clone().count())
                    .map_err(|_| error(b.method.node, "too many enum constants"))?,
            );
            code.new_array(&descriptor);
            for (i, value) in (0_i32..).zip(constants) {
                code.emit(Op::Dup);
                code.int(i);
                code.field(Field::GetStatic, owner, &value.name, &descriptor);
                code.emit(Op::AAStore);
            }
        }
        "valueOf" => {
            code.class_literal(owner);
            code.load(Kind::Ref, 0);
            code.invoke(
                Invoke::Static,
                ENUM,
                "valueOf",
                "(Ljava/lang/Class;Ljava/lang/String;)Ljava/lang/Enum;",
            );
            code.checkcast(owner);
        }
        _ => return Err(error(b.method.node, "invalid enum method")),
    }
    code.return_value(b.method.ret.kind());
    Ok(code)
}

/// Constants precede every explicitly declared static field and block.
pub(super) fn initialize(b: &mut Body<'_, '_, '_>) -> Result<()> {
    let at = b.class.header.node;
    let owner = &b.class.name;
    let body = j::EnumDeclaration::cast(at)
        .and_then(j::EnumDeclaration::body)
        .at(at)?;
    let constants = body
        .constants()
        .into_iter()
        .flat_map(j::EnumConstantList::elements)
        .filter_map(item);
    let mut subclass = 0;
    for (i, value) in (0_i32..).zip(constants) {
        let name = b.class.unit.text(value.name().at(at)?);
        let target = if value.body().is_some() {
            let binary = b.symbols.source[owner].permitted_subclasses[subclass].clone();
            subclass += 1;
            binary
        } else {
            if b.class.header.flags & a::ABSTRACT != 0 {
                return Err(error(
                    value.syntax(),
                    "abstract enum constant requires a class body",
                ));
            }
            owner.clone()
        };
        b.code.new_object(&target);
        b.code.emit(Op::Dup);
        b.code.string(name);
        b.code.int(i);
        if let Some(body) = value.body() {
            constant_body(b, value, body, target)?;
        } else {
            b.construct(owner, value.arguments(), value.syntax())?;
        }
        b.code
            .field(Field::PutStatic, owner, name, &format!("L{owner};"));
    }
    Ok(())
}

/// A constant-specific body is an anonymous final subclass. Its private
/// constructor forwards the name, ordinal and resolved source arguments.
fn constant_body<'s>(
    b: &mut Body<'s, '_, '_>,
    value: j::EnumConstant<'s>,
    body: j::ClassBody<'s>,
    name: String,
) -> Result<()> {
    let at = value.syntax();
    let owner = &b.class.name;
    let (resolved, arguments, _) = b.arguments(
        MethodLookup::Type(owner),
        "<init>",
        value.arguments(),
        Inference::default(),
        at,
    )?;
    let mut parent = resolved.member;
    parent.descriptor = descriptor(&parent.descriptor);
    b.code.append(arguments);
    b.code
        .invoke(Invoke::Special, &name, "<init>", &parent.descriptor);
    let (mut decl, class) =
        b.enter_anonymous(at, body, name, &Ty::Class(owner.clone()), a::ENUM)?;
    let mut ctor = Method::new(
        at,
        "<init>",
        a::PRIVATE,
        Ty::Void,
        Implementation::Anonymous,
    );
    ctor.member.descriptor.clone_from(&parent.descriptor);
    decl.anonymous = Some(Enclosing {
        owner: owner.clone(),
        parent,
        diamond: false,
        method: None,
        captures: Vec::new(),
        finals: Finals::default(),
    });
    b.finish_anonymous(decl, class, ctor)
}
