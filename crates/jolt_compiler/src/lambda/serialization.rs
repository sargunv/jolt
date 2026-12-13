/*
 * Copyright (c) 2010, 2025, Oracle and/or its affiliates. All rights reserved.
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

//! A serializable call site has two entry points. Both must bootstrap the
//! same factory, but deserialization must first check the linkage
//! against the sites that actually occur in the capturing class.
use super::{Capture, Captured, Functional, Names};
use crate::{Node, Required, Result, body::Body, control::string_hash, types::Ty, unsupported};
use indexmap::IndexMap;
use jolt_classfile::{
    Bootstrap, BootstrapArg as Arg, Class, Code, Condition, Invoke, Kind, Label, MethodHandle, Op,
    access,
};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::{HashMap, HashSet};

const SERIALIZED: &str = "java/lang/invoke/SerializedLambda";
const DESERIALIZE: &str = "$deserializeLambda$";

/// The implementation and target descriptors supplied to the metafactory.
#[derive(Clone)]
struct Site {
    implementation: MethodHandle,
    interface: String,
    name: String,
    erased: String,
    instantiated: String,
}

#[derive(Clone)]
struct Factory {
    descriptor: String,
    captures: Vec<Ty>,
    constant_receiver: Option<jolt_classfile::Constant>,
    options: Vec<Arg>,
}

pub(super) struct Serialization {
    line: Option<u16>,
    sites: IndexMap<String, Vec<(Site, Factory)>>,
    reserved: HashSet<String>,
    serials: HashMap<String, usize>,
}

impl Body<'_, '_, '_> {
    fn serialization(&mut self, at: Node<'_>) -> Result<&mut Serialization> {
        let state = &mut self.lambdas.serialization;
        if let Some(serial) = state {
            return Ok(serial);
        }
        let mut reserved = HashSet::new();
        for m in &self.class.methods {
            if m.member.name == DESERIALIZE
                && m.member
                    .descriptor
                    .starts_with("(Ljava/lang/invoke/SerializedLambda;)")
            {
                return Err(unsupported(at, "conflicting $deserializeLambda$ method"));
            }
            if m.member.name.starts_with("lambda$") {
                reserved.insert(m.member.name.clone());
            }
        }
        Ok(state.insert(Box::new(Serialization {
            line: u16::try_from(
                self.class
                    .unit
                    .lexical
                    .lines
                    .line_col(self.class.header.node.text_range().start())
                    .line
                    + 1,
            )
            .ok(),
            sites: IndexMap::new(),
            reserved,
            serials: HashMap::new(),
        })))
    }

    /// LambdaToMethod.serializedLambdaDisambiguation hashes the owner
    /// signature, descriptor declaration, pending variable and ordered
    /// captures using String.hashCode (UTF-16 code units).
    pub(super) fn serialized_name(
        &mut self,
        at: Node<'_>,
        descriptor_owner: &str,
        captures: &[Captured<'_>],
        receiver: Option<&Ty>,
    ) -> Result<String> {
        let names = self.lambdas.names.as_deref().at(at)?;
        let mut key = names.owner_signature.clone();
        key.push(':');
        key.push_str(&descriptor_owner.replace('/', "."));
        key.push(' ');
        if let Some(name) = std::iter::successors(at.parent(), |n| n.parent())
            .take_while(|n| n.id() != self.class.header.node.id())
            .find_map(|node| j::VariableDeclarator::cast(node)?.name())
        {
            key.push_str(&j::lexical_text(name));
            key.push('=');
        }
        for capture in captures {
            // LambdaToMethod hashes the source variable's type signature.
            // The implementation method descriptor still uses erasure.
            key.push_str(&capture.ty.signature());
            key.push(' ');
            key.push_str(match capture.source {
                Capture::Local(_) => capture.name,
                Capture::Enclosing(i) => &self.class.captures[i].field,
            });
            key.push(',');
        }
        if let Some(ty) = receiver {
            // TransTypes.MemberReferenceToLambda saves an eager receiver as rec$.
            key.push_str(&ty.descriptor());
            key.push_str(" rec$,");
        }
        let owner = &names.owner;
        let hash = string_hash(key.encode_utf16());
        let prefix = format!("lambda${owner}${hash:x}$");
        let serial = self.serialization(at)?;
        let index = serial.serials.entry(prefix.clone()).or_default();
        loop {
            *index += 1;
            let name = format!("{prefix}{index}");
            if !serial.reserved.contains(&name) {
                return Ok(name);
            }
        }
    }
}

impl Functional {
    pub(super) fn bind(
        self,
        body: &mut Body<'_, '_, '_>,
        at: Node<'_>,
        captures: &str,
        constant_receiver: Option<jolt_classfile::Constant>,
        generated: bool,
        implementation: MethodHandle,
    ) -> Result<()> {
        let parameters: String = self.parameters.iter().map(Ty::descriptor).collect();
        let descriptor = format!("({captures})L{};", self.interface);
        let captures = if self.serializable {
            Ty::method(&descriptor, at)?.0
        } else {
            vec![]
        };
        let site = Site {
            implementation,
            interface: self.interface,
            name: self.method.name,
            erased: self.method.descriptor,
            instantiated: format!("({parameters}){}", self.result.descriptor()),
        };
        let factory = Factory {
            descriptor,
            captures,
            constant_receiver,
            options: options(self.serializable, self.markers, self.bridges, at)?,
        };
        if self.serializable {
            // LambdaToMethod appends a test per source site, even when
            // multiple sites have the same erased linkage.
            body.serialization(at)?
                .sites
                .entry(site.implementation.name.clone())
                .or_default()
                .push((site.clone(), factory.clone()));
        }
        let ordinary = if generated && !self.serializable {
            Some((body.lambdas.names.as_deref_mut().at(at)?, at))
        } else {
            None
        };
        site.emit(&mut body.code, factory, ordinary);
        Ok(())
    }
}

/// Optional arguments in the order required by `LambdaMetafactory.altMetafactory`.
fn options(
    serializable: bool,
    markers: Vec<String>,
    bridges: Vec<String>,
    at: Node<'_>,
) -> Result<Vec<Arg>> {
    const SERIALIZABLE: i32 = 1;
    const MARKERS: i32 = 2;
    const BRIDGES: i32 = 4;
    let mut flags = if serializable { SERIALIZABLE } else { 0 };
    if !markers.is_empty() {
        flags |= MARKERS;
    }
    if flags == 0 && bridges.is_empty() {
        return Ok(vec![]);
    }
    // LambdaToMethod counts the descriptor itself in bridges(tree).
    // The protocol transmits only additional signatures.
    flags |= BRIDGES;
    let mut args = vec![Arg::Int(flags)];
    if flags & MARKERS != 0 {
        args.push(Arg::Int(
            i32::try_from(markers.len())
                .map_err(|_| unsupported(at, "too many marker interfaces"))?,
        ));
        args.extend(markers.into_iter().map(Arg::Class));
    }
    args.push(Arg::Int(
        i32::try_from(bridges.len()).map_err(|_| unsupported(at, "too many bridge methods"))?,
    ));
    args.extend(bridges.into_iter().map(Arg::MethodType));
    Ok(args)
}

impl Site {
    fn emit(self, code: &mut Code, factory: Factory, ordinary: Option<(&mut Names, Node<'_>)>) {
        let implementation = match ordinary {
            Some((names, at)) => Arg::DeferredMethod(names.bind(at, self.implementation)),
            None => Arg::Method(self.implementation),
        };
        let mut args = vec![
            Arg::MethodType(self.erased),
            implementation,
            Arg::MethodType(self.instantiated),
        ];
        let (name, descriptor) = if factory.options.is_empty() {
            (
                "metafactory",
                concat!(
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;",
                    "Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;",
                    "Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)",
                    "Ljava/lang/invoke/CallSite;"
                ),
            )
        } else {
            args.extend(factory.options);
            (
                "altMetafactory",
                concat!(
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;",
                    "Ljava/lang/invoke/MethodType;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;"
                ),
            )
        };
        code.invoke_dynamic(
            &self.name,
            &factory.descriptor,
            Bootstrap {
                owner: "java/lang/invoke/LambdaMetafactory".into(),
                name: name.into(),
                descriptor: descriptor.into(),
                arguments: args,
            },
        );
    }

    fn restore(self, code: &mut Code, factory: Factory, next: Label) {
        let handle = &self.implementation;
        // LambdaToMethod.addDeserializationCase checks the original Object
        // symbol. The metafactory still receives the interface method handle.
        let (owner, kind) = if handle.lookup_site.is_some() {
            ("java/lang/Object", 5)
        } else {
            (handle.owner.as_str(), i32::from(handle.reference_kind()))
        };
        code.load(Kind::Ref, 0);
        code.invoke(Invoke::Virtual, SERIALIZED, "getImplMethodKind", "()I");
        code.int(kind);
        code.jump(Condition::IntNe, next);
        for (getter, text) in [
            ("getFunctionalInterfaceClass", self.interface.as_str()),
            ("getFunctionalInterfaceMethodName", &self.name),
            ("getFunctionalInterfaceMethodSignature", &self.erased),
            ("getImplClass", owner),
            ("getImplMethodSignature", &handle.descriptor),
        ] {
            code.load(Kind::Ref, 0);
            code.invoke(Invoke::Virtual, SERIALIZED, getter, "()Ljava/lang/String;");
            code.string(text);
            code.invoke(
                Invoke::Virtual,
                "java/lang/Object",
                "equals",
                "(Ljava/lang/Object;)Z",
            );
            code.jump(Condition::Eq, next);
        }
        for (index, ty) in (0..).zip(&factory.captures) {
            if index == 0
                && let Some(value) = &factory.constant_receiver
            {
                code.constant(value.clone());
                continue;
            }
            code.load(Kind::Ref, 0);
            code.int(index);
            code.invoke(
                Invoke::Virtual,
                SERIALIZED,
                "getCapturedArg",
                "(I)Ljava/lang/Object;",
            );
            if let Some(wrapper) = ty.wrapper() {
                code.checkcast(wrapper);
                Ty::Class(wrapper.into()).unbox(code);
            } else if let Some(class) = ty.class_name() {
                if class != "java/lang/Object" {
                    code.checkcast(class);
                }
            } else {
                code.checkcast(&ty.descriptor());
            }
        }
        self.emit(code, factory, None);
        code.return_value(Kind::Ref);
    }
}

impl Serialization {
    pub(super) fn write(self, out: &mut Class) {
        let mut code = Code::new();
        if let Some(line) = self.line {
            code.line(line);
        }
        let invalid = code.label();
        code.reserve_locals(3);
        code.load(Kind::Ref, 0);
        code.invoke(
            Invoke::Virtual,
            SERIALIZED,
            "getImplMethodName",
            "()Ljava/lang/String;",
        );
        // ClassInfo.deserializeCases is a java.util.HashMap. Its ordinary
        // buckets iterate in table order, then in insertion order. Preserve
        // that order without iterating a randomized Rust hash table.
        let mut groups = self.sites;
        let capacity = (groups.len() * 4).div_ceil(3).next_power_of_two().max(16);
        groups.sort_by_cached_key(|name, _| {
            let hash = string_hash(name.encode_utf16());
            ((hash ^ (hash >> 16)) as usize) & (capacity - 1)
        });
        let mut labels = IndexMap::new();
        let mut cases = Vec::with_capacity(groups.len());
        for (index, (name, sites)) in (0_i32..).zip(groups) {
            let label = code.label();
            labels.insert(name.encode_utf16().collect(), (index, label));
            cases.push((label, sites));
        }
        crate::control::string_dispatch(&mut code, 1, 2, labels, invalid, None);
        for (label, sites) in cases {
            code.entry_point();
            code.resolve_pending();
            code.bind(label);
            for (site, factory) in sites {
                let next = code.label();
                site.restore(&mut code, factory, next);
                code.bind(next);
            }
            code.goto(invalid);
        }
        code.bind(invalid);
        code.end_locals(1..3, true);
        let exception = "java/lang/IllegalArgumentException";
        code.new_object(exception);
        code.emit(Op::Dup);
        code.string("Invalid lambda deserialization");
        code.invoke(
            Invoke::Special,
            exception,
            "<init>",
            "(Ljava/lang/String;)V",
        );
        code.emit(Op::AThrow);
        out.method(
            access::PRIVATE | access::STATIC | access::SYNTHETIC,
            DESERIALIZE,
            "(Ljava/lang/invoke/SerializedLambda;)Ljava/lang/Object;",
            Some(code),
        );
    }
}
