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

//! Implicit enum members (JLS §8.9). The JVM's Enum superclass owns
//! the name and ordinal. Class initialization builds the private array once,
//! and `values()` clones it so callers cannot change its contents.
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
use jolt_classfile::{Class as Writer, Code, Field, Invoke, Kind, MethodMetadata, Op, access as a};
use jolt_classpath::{Class, Member};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::borrow::Cow;

pub(super) const ENUM: &str = "java/lang/Enum";
/// Hide the two VM parameters from source-level overload resolution.
pub(super) fn descriptor(source: &str) -> String {
    format!("(Ljava/lang/String;I{}", &source[1..])
}

pub(super) fn declare(
    decl: &mut Declaration<'_>,
    class: &mut Class,
    symbols: &crate::symbols::Symbols<'_>,
) -> Result<()> {
    let at = decl.header.node;
    let body = j::EnumDeclaration::cast(at)
        .and_then(j::EnumDeclaration::body)
        .at(at)?;
    let ty = Ty::Class(decl.name.clone());
    let descriptor = ty.descriptor();
    let declared = class.fields.len();
    for value in body
        .constants()
        .into_iter()
        .flat_map(j::EnumConstantList::elements)
        .filter_map(item)
    {
        if let Some(body) = value.body() {
            class
                .permitted_subclasses
                .push(decl.anonymous_name(body, symbols));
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
            deprecation: None,
            access: a::PUBLIC | a::STATIC | a::FINAL | a::ENUM,
            name: name.to_owned(),
            descriptor: descriptor.clone(),
            constant: None,
            signature: None,
            exceptions: vec![],
        });
    }
    class.fields.rotate_left(declared);
    // Only an enum with constant-specific subclasses can leave an
    // abstract method to its constants. Otherwise Check.checkAllDefined
    // diagnoses the unimplemented declaration on the enum itself.
    if !class.permitted_subclasses.is_empty()
        && decl
            .methods
            .iter()
            .any(|m| m.member.access & a::ABSTRACT != 0)
    {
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
    // TypeEnter enters these before the default constructor and source methods.
    decl.methods.rotate_right(2);
    Ok(())
}

/// Lower.syntheticName checks all members, even those in a different
/// namespace. Index just the colliding suffix lengths to avoid rescanning
/// every member after each added dollar sign.
fn synthetic_name(class: &Class, base: &'static str) -> Cow<'static, str> {
    let used: hashbrown::HashSet<_> = class
        .fields
        .iter()
        .chain(&class.methods)
        .map(|m| &m.name)
        .chain(class.member_types.iter().map(|(name, _)| name))
        .filter_map(|name| name.strip_prefix(base))
        .filter(|suffix| suffix.bytes().all(|b| b == b'$'))
        .map(str::len)
        .collect();
    if !used.contains(&0) {
        return base.into();
    }
    let mut name = base.to_owned();
    while used.contains(&(name.len() - base.len())) {
        name.push('$');
    }
    name.into()
}

/// Lower.visitEnumDef generates the factory ahead of the public methods,
/// but neither the factory nor its cache participates in source lookup.
pub(super) fn emit_values_array(
    decl: &Declaration<'_>,
    class: &Class,
    out: &mut Writer,
) -> Result<()> {
    let at = decl.header.node;
    let owner = &decl.name;
    let descriptor = format!("L{owner};");
    let flags = a::PRIVATE | a::STATIC | a::SYNTHETIC;
    out.field(
        flags | a::FINAL,
        &synthetic_name(class, "$VALUES"),
        &format!("[{descriptor}"),
        None,
    );
    let constants = class.fields.iter().take_while(|f| f.access & a::ENUM != 0);
    let mut code = Code::new();
    let line = decl
        .unit
        .lexical
        .lines
        .line_col(at.text_range().start())
        .line
        + 1;
    if let Ok(line) = u16::try_from(line) {
        code.line(line);
    }
    code.int(
        i32::try_from(constants.clone().count())
            .map_err(|_| error(at, "too many enum constants"))?,
    );
    code.new_array(&descriptor);
    for (i, value) in (0_i32..).zip(constants) {
        code.emit(Op::Dup);
        code.int(i);
        code.field(Field::GetStatic, owner, &value.name, &descriptor);
        code.emit(Op::AAStore);
    }
    code.return_value(Kind::Ref);
    out.method(
        flags,
        &synthetic_name(class, "$values"),
        &format!("()[{descriptor}"),
        Some(code),
    );
    Ok(())
}

/// The descriptor contains the VM name and ordinal. The Signature of
/// the declared constructor describes only its source parameters.
pub(super) fn method<'m>(
    m: &'m Method<'_>,
    attributes: &mut MethodMetadata,
) -> Result<Cow<'m, str>> {
    let params = &mut attributes.method_parameters;
    match m.body {
        Implementation::Enum if m.member.name == "valueOf" => params.push((None, a::MANDATED)),
        Implementation::Constructor(_) => {
            attributes
                .signature
                .get_or_insert_with(|| m.member.descriptor.clone());
            params.extend([(None, a::SYNTHETIC), (None, a::SYNTHETIC)]);
            params.extend(
                m.params
                    .iter()
                    .map(|(_, _, is_final)| (None, if *is_final { a::FINAL } else { 0 })),
            );
            return Ok(descriptor(&m.member.descriptor).into());
        }
        Implementation::Anonymous => {
            // A constant-specific subclass forwards all VM parameters.
            let (types, _) = Ty::method(&m.member.descriptor, m.node)?;
            params.extend(
                types
                    .iter()
                    .enumerate()
                    .map(|(i, _)| (None, if i < 2 { a::SYNTHETIC } else { 0 })),
            );
        }
        _ => (),
    }
    Ok(m.member.descriptor.as_str().into())
}

pub(super) fn compile(b: &mut Body<'_, '_, '_>) -> Result<Code> {
    b.line(b.class.header.node);
    let owner = &b.class.name;
    let code = &mut b.code;
    match b.method.member.name.as_str() {
        "values" => {
            let array = format!("[L{owner};");
            let field = synthetic_name(&b.symbols.source[owner], "$VALUES");
            code.field(Field::GetStatic, owner, &field, &array);
            code.invoke(Invoke::Virtual, &array, "clone", "()Ljava/lang/Object;");
            code.checkcast(&array);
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
    Ok(std::mem::take(code))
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
    let descriptor = format!("L{owner};");
    let mut subclass = 0;
    for (i, value) in (0_i32..).zip(constants) {
        b.line(value.syntax());
        let name = b.class.unit.text(value.name().at(at)?);
        let body = value.body();
        let target = if body.is_some() {
            let binary = b.symbols.source[owner].permitted_subclasses[subclass].clone();
            subclass += 1;
            Cow::Owned(binary)
        } else {
            if b.class.header.flags & a::ABSTRACT != 0 {
                return Err(error(
                    value.syntax(),
                    "abstract enum constant requires a class body",
                ));
            }
            Cow::Borrowed(owner.as_str())
        };
        b.code.new_object(&target);
        b.code.emit(Op::Dup);
        b.code.string(name);
        b.code.int(i);
        if let Some(body) = body {
            constant_body(b, value, body, &target)?;
        } else {
            b.construct(owner, value.arguments(), value.syntax())?;
        }
        b.code.field(Field::PutStatic, owner, name, &descriptor);
    }
    b.line(at);
    let class = &b.symbols.source[owner];
    let array = format!("[{descriptor}");
    b.code.invoke(
        Invoke::Static,
        owner,
        &synthetic_name(class, "$values"),
        &format!("(){array}"),
    );
    b.code.field(
        Field::PutStatic,
        owner,
        &synthetic_name(class, "$VALUES"),
        &array,
    );
    Ok(())
}

/// A constant-specific body is an anonymous final subclass. Its private
/// constructor forwards the name, ordinal and resolved source arguments.
fn constant_body<'s>(
    b: &mut Body<'s, '_, '_>,
    value: j::EnumConstant<'s>,
    body: j::ClassBody<'s>,
    name: &str,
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
        .invoke(Invoke::Special, name, "<init>", &parent.descriptor);
    let (mut classes, class) =
        b.enter_anonymous(at, body, name, &Ty::Class(owner.clone()), a::ENUM)?;
    let mut ctor = Method::new(
        at,
        "<init>",
        a::PRIVATE | (parent.access & a::VARARGS),
        Ty::Void,
        Implementation::Anonymous,
    );
    ctor.member.descriptor.clone_from(&parent.descriptor);
    classes[0].anonymous = Some(Enclosing {
        owner: owner.clone(),
        parent,
        diamond: false,
        finals: Finals::default(),
    });
    b.finish_anonymous(classes, class, ctor)
}
