/*
 * Copyright (c) 2003, 2025, Oracle and/or its affiliates. All rights reserved.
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

//! Record declarations and the implicitly declared members of JLS §8.10.
//! Generated object methods read component fields directly, so overriding an
//! accessor changes neither equality nor the record's printed representation.

use jolt_classfile::{Bootstrap, BootstrapArg, Code, Field, Invoke, Kind, access};
use jolt_classpath::{Class, Member, RecordComponent};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

use crate::{
    Required, Result,
    body::{Body, Liveness},
    declarations::{Declaration, Implementation, Method},
    error, item,
    symbols::Symbols,
    types::Ty,
    validate::{same_parameter, visibility},
};

pub(super) const RECORD: &str = "java/lang/Record";

pub(super) fn declare(
    decl: &mut Declaration<'_>,
    class: &mut Class,
    symbols: &mut Symbols<'_>,
) -> Result<()> {
    let at = decl.header.node;
    let record = j::RecordDeclaration::cast(at).at(at)?;
    let flags = decl.header.source_flags & (access::PUBLIC | access::PROTECTED | access::PRIVATE);
    let mut constructor = constructor(decl, record, flags, symbols)?;
    // TypeEnter enters the implicit Object methods before the accessors.
    add_method(decl, "toString", Ty::string(), true)?;
    add_method(decl, "hashCode", Ty::Int, true)?;
    add_method(decl, "equals", Ty::Boolean, true)?;
    let mut descriptor = String::from("(");
    let mut signature = String::from("(");
    let mut components = Vec::new();
    let mut duplicate_accessors = Vec::new();
    for component in record
        .components()
        .into_iter()
        .flat_map(j::RecordComponentList::elements)
        .filter_map(item)
    {
        let node = component.syntax();
        let name_token = component.name().at(node)?;
        let name = decl.unit.text(name_token);
        if !enter_component(
            decl,
            component,
            &constructor,
            &mut duplicate_accessors,
            symbols,
        )? {
            continue;
        }
        // javac 25 treats a Javadoc @deprecated tag here as a forbidden
        // field modifier. An @Deprecated annotation alone is legal.
        if node.first_token().is_some_and(j::has_deprecated_tag) {
            return Err(error(
                node,
                "use @Deprecated instead of a record component @deprecated tag",
            )
            .with_detail(crate::diagnostic::Detail::RecordModifiers {
                positioned: component
                    .modifiers()
                    .is_some_and(|mods| mods.items().next().is_some()),
            }));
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
            deprecation: None,
            name: component.name.clone(),
            descriptor: component.descriptor.clone(),
            signature: component.signature.clone(),
            constant: None,
            exceptions: vec![],
            access: access::PRIVATE | access::FINAL,
        });
        decl.finals.push((name.into(), false));
        components.push(component);
        add_method(decl, name, ty, false)?;
    }
    for (offset, name) in duplicate_accessors {
        let issue = decl.duplicate_component(offset, name, true, symbols);
        symbols.log.at(decl.unit.source, issue);
    }
    // Header fields precede the static fields declared in the body.
    class.fields.rotate_right(components.len());
    class.record_components = Some(components);
    descriptor.push_str(")V");
    signature.push_str(")V");
    constructor.member.signature = (signature != descriptor).then_some(signature);
    constructor.member.descriptor = descriptor;
    install_constructor(decl, constructor, symbols)
}

/// `TypeEnter` enters component fields before body fields. Accessors are
/// entered after both and report collisions at the first component's type.
fn enter_component<'s>(
    decl: &Declaration<'s>,
    component: j::RecordComponent<'s>,
    constructor: &Method<'s>,
    duplicates: &mut Vec<(jolt_syntax::TextSize, &'s str)>,
    symbols: &mut Symbols<'_>,
) -> Result<bool> {
    let node = component.syntax();
    let token = component.name().at(node)?;
    let name = decl.unit.text(token);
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
        let mut issue = error(node, format!("illegal record component name {name}")).with_detail(
            crate::diagnostic::Detail::Clash(crate::unique::Clash::Component(name.into())),
        );
        issue.offset = token.text_range().start();
        return Err(issue);
    }
    if let Some((previous, _, _)) = constructor
        .params
        .iter()
        .find(|(other, _, _)| decl.unit.text(*other) == name)
    {
        let offset = previous.parent().text_range().start();
        duplicates.push((offset, name));
        let issue = decl.duplicate_component(token.text_range().start(), name, false, symbols);
        symbols.log.at(decl.unit.source, issue);
        return Ok(false);
    }
    if let Some(&(site, _)) = decl.field_sites.get(name) {
        let offset = j::VariableDeclarator::cast(site)
            .and_then(j::VariableDeclarator::name)
            .at(site)?
            .text_range()
            .start();
        return Err(decl.duplicate_component(offset, name, false, symbols));
    }
    Ok(true)
}

fn constructor<'s>(
    decl: &Declaration<'s>,
    record: j::RecordDeclaration<'s>,
    flags: u16,
    symbols: &mut Symbols<'_>,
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
        if decl.unit.text(ctor.name().at(at)?) != decl.header.name {
            return Err(error(at, "invalid compact constructor"));
        }
        let declared = crate::modifiers::Kind::Constructor { enumeration: false }.check(
            ctor.modifiers(),
            ctor.name().at(at)?,
            decl.unit.source,
            &mut symbols.log,
        );
        if visibility(declared) < visibility(flags) {
            return Err(error(at, "record constructor reduces visibility"));
        }
        compact.get_or_insert((at, declared));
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

/// The derived canonical constructor is also the contract for an explicit
/// declaration (JLS §8.10.4). Erasure identifies a colliding constructor,
/// but its component names, source types and variable arity must match.
fn install_constructor<'s>(
    decl: &mut Declaration<'s>,
    derived: Method<'s>,
    symbols: &mut Symbols<'_>,
) -> Result<()> {
    if j::CompactConstructorDeclaration::cast(derived.node).is_some() {
        let mut duplicates = decl
            .header
            .members
            .children()
            .filter_map(|item| j::CompactConstructorDeclaration::cast(item.as_node()?))
            .skip(1);
        if let Some(second) = duplicates.next() {
            let mut issue = decl.method_clash(&derived, &derived, symbols);
            issue.offset = second.name().at(second.syntax())?.text_range().start();
            return Err(issue);
        }
    }
    let mut explicit = false;
    for method in &decl.methods {
        let Implementation::Constructor(Some(body)) = method.body else {
            continue;
        };
        let at = method.node;
        let invocation = body
            .entries()
            .at(at)?
            .items()
            .find_map(|entry| match entry {
                j::ConstructorBodyEntry::ConstructorInvocation(call) => Some(call),
                _ => None,
            });
        if method.member.descriptor != derived.member.descriptor {
            if invocation
                .and_then(j::ConstructorInvocation::target)
                .is_none_or(|token| j::lexical_text(token) != "this")
            {
                return Err(error(
                    at,
                    "noncanonical record constructor must delegate to this",
                ));
            }
            continue;
        }
        if j::CompactConstructorDeclaration::cast(derived.node).is_some() {
            return Err(
                if at.text_range().start() < derived.node.text_range().start() {
                    decl.method_clash(&derived, method, symbols)
                } else {
                    decl.method_clash(method, &derived, symbols)
                },
            );
        }
        if invocation.is_some() {
            return Err(error(
                at,
                "canonical constructor cannot invoke another constructor",
            ));
        }
        if j::ConstructorDeclaration::cast(at)
            .at(at)?
            .type_parameters()
            .is_some()
        {
            return Err(error(
                at,
                "canonical constructor cannot declare type parameters",
            ));
        }
        if !method.member.exceptions.is_empty() {
            return Err(error(
                at,
                "canonical constructor cannot declare a throws clause",
            ));
        }
        if visibility(method.member.access) < visibility(derived.member.access) {
            return Err(error(at, "canonical constructor reduces visibility"));
        }
        if (method.member.access ^ derived.member.access) & access::VARARGS != 0 {
            return Err(error(
                at,
                "canonical constructor must match component variable arity",
            ));
        }
        for ((name, ty, _), (component, expected, _)) in method.params.iter().zip(&derived.params) {
            if decl.unit.text(*name) != decl.unit.text(*component) || !same_parameter(ty, expected)
            {
                return Err(error(
                    name.parent(),
                    "canonical parameter must match component name and type",
                ));
            }
        }
        explicit = true;
    }
    if !explicit {
        // Gen visits the implicit constructor first. A compact declaration
        // keeps its source position among the explicitly written methods.
        let start = derived.node.text_range().start();
        let index = decl.methods.partition_point(|m| {
            !matches!(m.body, Implementation::Record) && m.node.text_range().start() < start
        });
        decl.methods.insert(index, derived);
    }
    Ok(())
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

/// javac marks the implicit parameters of a compact declaration as
/// mandated. A generated canonical constructor has ordinary parameters.
pub(super) fn parameters(
    decl: &Declaration<'_>,
    method: &Method<'_>,
) -> Vec<(Option<String>, u16)> {
    let compact = j::CompactConstructorDeclaration::cast(method.node).is_some();
    method
        .params
        .iter()
        .map(|(name, _, is_final)| {
            let flags = if compact {
                access::MANDATED
            } else if *is_final {
                access::FINAL
            } else {
                0
            };
            (Some(decl.unit.text(*name).to_owned()), flags)
        })
        .collect()
}

pub(super) fn compile(body: &mut Body<'_, '_, '_>) -> Result<()> {
    let method = body.method;
    match method.member.name.as_str() {
        "<init>" => {
            let compact = j::CompactConstructorDeclaration::cast(method.node);
            let block = compact.and_then(j::CompactConstructorDeclaration::body);
            body.constructor_line(block);
            body.code.load(Kind::Ref, 0);
            body.code.invoke(Invoke::Special, RECORD, "<init>", "()V");
            let patterns = body.code.pattern_scope();
            if let Some(compact) = compact {
                let mut live = Liveness::Alive;
                for entry in block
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
                    live = body.block_statement(stmt, live)?;
                }
                if live == Liveness::Dead {
                    body.finish_patterns(patterns, false)?;
                    return Ok(());
                }
                // Lower assigns each implicit field store the position of
                // the compact constructor's name.
                body.line_at(compact.name().at(method.node)?.text_range().start());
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
            body.finish_patterns(patterns, true)?;
            if let Some(brace) = block.and_then(j::ConstructorBody::close_brace) {
                body.line_at(brace.text_range().start());
            }
        }
        _ if method.member.access & access::FINAL != 0 => {
            body.line(method.node);
            let class = &body.symbols.source[&body.class.name];
            object_method(
                &mut body.code,
                &class.name,
                class.record_components.as_deref().at(method.node)?,
                &method.member,
            );
        }
        name => {
            body.line(method.node);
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
