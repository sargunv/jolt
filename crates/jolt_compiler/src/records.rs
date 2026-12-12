//! Record declarations and the implicitly declared members of JLS §8.10.
//! Generated object methods read component fields directly, so overriding an
//! accessor changes neither equality nor the record's printed representation.

use jolt_classfile::{Bootstrap, BootstrapArg, Class as Writer, Code, Field, Invoke, Kind, access};
use jolt_classpath::{Class, Member, RecordComponent};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

use crate::{
    Required, Result,
    body::Body,
    declarations::{Declaration, Implementation, Initializer, Method, modifiers},
    error, item,
    symbols::Symbols,
    types::Ty,
    unsupported,
};

pub(super) const RECORD: &str = "java/lang/Record";

pub(super) fn declare(
    decl: &mut Declaration<'_>,
    class: &mut Class,
    symbols: &mut Symbols<'_>,
) -> Result<()> {
    let at = decl.header.node;
    let record = j::RecordDeclaration::cast(at).at(at)?;
    check_body(decl, class)?;
    let flags = decl.header.source_flags & (access::PUBLIC | access::PROTECTED | access::PRIVATE);
    let mut constructor = constructor(decl, record, flags)?;
    let mut descriptor = String::from("(");
    let mut signature = String::from("(");
    let mut components = Vec::new();
    for component in record
        .components()
        .into_iter()
        .flat_map(j::RecordComponentList::elements)
        .filter_map(item)
    {
        let node = component.syntax();
        let name_token = component.name().at(node)?;
        let name = decl.unit.text(name_token);
        if matches!(
            name,
            "clone"
                | "finalize"
                | "getClass"
                | "hashCode"
                | "notify"
                | "notifyAll"
                | "toString"
                | "wait"
        ) {
            return Err(error(node, format!("illegal record component name {name}")));
        }
        if class.fields.iter().any(|f| f.name == name) {
            return Err(error(node, format!("duplicate field {name}")));
        }
        if component
            .modifiers()
            .is_some_and(|m| m.syntax().tokens().next().is_some())
            || component
                .varargs_annotations()
                .is_some_and(|annotations| annotations.syntax().tokens().next().is_some())
        {
            return Err(unsupported(node, "annotated record component"));
        }
        if constructor.member.access & access::VARARGS != 0 {
            return Err(error(node, "variable arity component must be last"));
        }
        let mut ty = symbols.ty(decl.unit, component.r#type().at(node)?)?;
        if component.ellipsis().is_some() {
            ty = ty.array(1, node)?;
            constructor.member.access |= access::VARARGS;
        }
        if ty == Ty::Void {
            return Err(error(node, "component cannot be void"));
        }
        let erased = ty.descriptor();
        descriptor.push_str(&erased);
        let generic = ty.signature();
        signature.push_str(&generic);
        constructor.params.push((name_token, ty.clone(), false));
        let component = RecordComponent {
            name: name.into(),
            signature: (generic != erased).then_some(generic),
            descriptor: erased,
        };
        class.fields.push(Member {
            name: component.name.clone(),
            descriptor: component.descriptor.clone(),
            signature: component.signature.clone(),
            constant: None,
            exceptions: vec![],
            access: access::PRIVATE | access::FINAL,
        });
        components.push(component);
        add_method(decl, name, ty, false)?;
    }
    class.record_components = Some(components);
    descriptor.push_str(")V");
    signature.push_str(")V");
    constructor.member.signature = (signature != descriptor).then_some(signature);
    constructor.member.descriptor = descriptor;
    decl.methods.push(constructor);
    add_method(decl, "equals", Ty::Boolean, true)?;
    add_method(decl, "hashCode", Ty::Int, true)?;
    add_method(decl, "toString", Ty::string(), true)?;
    Ok(())
}

fn check_body(decl: &Declaration<'_>, class: &Class) -> Result<()> {
    let at = decl.header.node;
    if class
        .fields
        .iter()
        .any(|field| field.access & access::STATIC == 0)
        || decl
            .initializers
            .iter()
            .any(|init| matches!(init, Initializer::Block(_, false)))
    {
        return Err(error(
            at,
            "record cannot declare instance fields or initializers",
        ));
    }
    if decl
        .methods
        .iter()
        .any(|m| m.member.access & access::NATIVE != 0)
    {
        return Err(error(at, "record cannot declare native methods"));
    }
    Ok(())
}

fn constructor<'s>(
    decl: &Declaration<'s>,
    record: j::RecordDeclaration<'s>,
    flags: u16,
) -> Result<Method<'s>> {
    let mut compact = None;
    for entry in record
        .body()
        .and_then(j::RecordBody::members)
        .into_iter()
        .flat_map(j::RecordBodyMemberList::items)
    {
        let j::ClassBodyMember::CompactConstructorDeclaration(ctor) = entry else {
            continue;
        };
        let at = ctor.syntax();
        if compact.is_some() || decl.unit.text(ctor.name().at(at)?) != decl.header.name {
            return Err(error(at, "invalid or duplicate compact constructor"));
        }
        let declared = modifiers(
            ctor.modifiers(),
            access::PUBLIC | access::PROTECTED | access::PRIVATE,
        )?;
        let visibility = |bits| match bits {
            access::PUBLIC => 3,
            access::PROTECTED => 2,
            access::PRIVATE => 0,
            _ => 1,
        };
        if visibility(declared) < visibility(flags) {
            return Err(error(at, "record constructor reduces visibility"));
        }
        compact = Some((at, declared));
    }
    let (node, access) = compact.unwrap_or((record.syntax(), flags));
    Ok(Method::new(
        node,
        "<init>",
        access,
        Ty::Void,
        Implementation::Record,
    ))
}

/// An explicit implementation suppresses only the matching method, never
/// an overload. It must have the exact result type and public access.
fn add_method(decl: &mut Declaration<'_>, name: &str, ret: Ty, object_method: bool) -> Result<()> {
    let params = if name == "equals" && object_method {
        "(Ljava/lang/Object;)"
    } else {
        "()"
    };
    if let Some(method) = decl
        .methods
        .iter()
        .find(|m| m.member.name == name && m.member.descriptor.starts_with(params))
    {
        if method.ret != ret
            || j::MethodDeclaration::cast(method.node)
                .and_then(j::MethodDeclaration::type_parameters)
                .is_some()
            || method.member.access & (access::PUBLIC | access::STATIC) != access::PUBLIC
            || !method.member.exceptions.is_empty()
        {
            return Err(error(
                method.node,
                format!("invalid implementation of record method {name}"),
            ));
        }
        return Ok(());
    }
    let flags = access::PUBLIC | if object_method { access::FINAL } else { 0 };
    let mut method = Method::new(decl.header.node, name, flags, ret, Implementation::Record);
    method.member.descriptor = format!("{params}{}", method.ret.descriptor());
    let signature = format!("{params}{}", method.ret.signature());
    method.member.signature = (signature != method.member.descriptor).then_some(signature);
    decl.methods.push(method);
    Ok(())
}

pub(super) fn metadata(class: &Class, out: &mut Writer) {
    if let Some(components) = &class.record_components {
        out.record(components.iter().map(|m| {
            (
                m.name.as_str(),
                m.descriptor.as_str(),
                m.signature.as_deref(),
            )
        }));
    }
}

pub(super) fn compile(body: &mut Body<'_, '_, '_>) -> Result<()> {
    let method = body.method;
    match method.member.name.as_str() {
        "<init>" => {
            body.code.load(Kind::Ref, 0);
            body.code.invoke(Invoke::Special, RECORD, "<init>", "()V");
            if let Some(compact) = j::CompactConstructorDeclaration::cast(method.node) {
                let mut falls = true;
                for entry in compact
                    .body()
                    .and_then(j::ConstructorBody::entries)
                    .into_iter()
                    .flat_map(j::ConstructorBodyEntryList::items)
                {
                    let j::ConstructorBodyEntry::BlockStatement(stmt) = entry else {
                        return Err(error(
                            entry.syntax(),
                            "constructor invocation inside compact constructor",
                        ));
                    };
                    falls = body.block_statement(stmt, falls)?;
                }
                if !falls {
                    return Ok(());
                }
            }
            for ((token, ty, _), local) in method.params.iter().zip(&body.locals) {
                body.code.load(Kind::Ref, 0);
                body.code.load(ty.kind(), local.slot);
                body.code.field(
                    Field::PutField,
                    &body.class.name,
                    body.class.unit.text(*token),
                    &ty.descriptor(),
                );
            }
        }
        _ if method.member.access & access::FINAL != 0 => {
            let class = &body.symbols.source[&body.class.name];
            object_method(
                &mut body.code,
                &class.name,
                class.record_components.as_deref().at(method.node)?,
                &method.member,
            );
        }
        name => {
            body.code.load(Kind::Ref, 0);
            body.code.field(
                Field::GetField,
                &body.class.name,
                name,
                &method.ret.descriptor(),
            );
        }
    }
    body.code.return_value(method.ret.kind());
    Ok(())
}

/// Use the JDK's record bootstrap for nulls, floating-point bit semantics,
/// reference identity of arrays and future changes to record formatting.
fn object_method(code: &mut Code, owner: &str, components: &[RecordComponent], method: &Member) {
    code.load(Kind::Ref, 0);
    if method.name == "equals" {
        code.load(Kind::Ref, 1);
    }
    let names = components
        .iter()
        .map(|f| f.name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let mut arguments = vec![
        BootstrapArg::Class(owner.to_owned()),
        BootstrapArg::String(names),
    ];
    arguments.extend(components.iter().map(|f| BootstrapArg::GetField {
        owner: owner.to_owned(),
        name: f.name.clone(),
        descriptor: f.descriptor.clone(),
    }));
    let bootstrap = Bootstrap {
        owner: "java/lang/runtime/ObjectMethods".into(),
        name: "bootstrap".into(),
        descriptor: concat!(
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;",
            "Ljava/lang/invoke/TypeDescriptor;Ljava/lang/Class;Ljava/lang/String;",
            "[Ljava/lang/invoke/MethodHandle;)Ljava/lang/Object;"
        )
        .into(),
        arguments,
    };
    let descriptor = format!("(L{owner};{}", &method.descriptor[1..]);
    code.invoke_dynamic(&method.name, &descriptor, bootstrap);
}
