//! Implicit enum members (JLS §8.9). The JVM's Enum superclass owns
//! the name and ordinal. `values()` builds a fresh array on every invocation.
use crate::{
    Required, Result,
    body::Body,
    declarations::{Declaration, Implementation, Method},
    error, item,
    types::Ty,
    unsupported,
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
        if value.body().is_some() {
            return Err(unsupported(value.syntax(), "enum constant with body"));
        }
        let name = decl.unit.text(value.name().at(at)?);
        if decl
            .field_ends
            .insert(name, (value.syntax().text_range().end(), true))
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
    for (i, value) in (0_i32..).zip(constants) {
        let name = b.class.unit.text(value.name().at(at)?);
        b.code.new_object(owner);
        b.code.emit(Op::Dup);
        b.code.string(name);
        b.code.int(i);
        b.construct(owner, value.arguments(), value.syntax())?;
        b.code
            .field(Field::PutStatic, owner, name, &format!("L{owner};"));
    }
    Ok(())
}
