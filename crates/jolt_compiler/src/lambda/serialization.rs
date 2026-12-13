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
use super::{Functional, Names};
use crate::{Node, Required, Result, body::Body, types::Ty, unsupported};
use jolt_classfile::{
    Bootstrap, BootstrapArg as Arg, Class, Code, Condition, Invoke, Kind, Label, MethodHandle, Op,
    access,
};
use std::collections::{BTreeMap, HashMap, HashSet, btree_map::Entry};

const SERIALIZED: &str = "java/lang/invoke/SerializedLambda";
const DESERIALIZE: &str = "$deserializeLambda$";

/// All the fields in `SerializedLambda` that distinguish sites in one class.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Site {
    implementation: MethodHandle,
    interface: String,
    name: String,
    erased: String,
    instantiated: String,
    count: i32,
}

/// These fields aren't saved in the stream. They must be unambiguous.
#[derive(Clone, PartialEq, Eq)]
struct Factory {
    descriptor: String,
    captures: Vec<Ty>,
    options: Vec<Arg>,
}

pub(super) struct Serialization {
    owner: String,
    sites: BTreeMap<Site, Factory>,
    reserved: HashSet<String>,
    serials: HashMap<u64, usize>,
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
            if m.member.name.starts_with("lambda$serial$") {
                reserved.insert(m.member.name.clone());
            }
        }
        Ok(state.insert(Box::new(Serialization {
            owner: self.class.name.clone(),
            sites: BTreeMap::new(),
            reserved,
            serials: HashMap::new(),
        })))
    }

    pub(super) fn serialized_name(&mut self, at: Node<'_>) -> Result<String> {
        // FNV-1a over the enclosing signature and expression tokens, ignoring
        // trivia. Only identical expressions or hash collisions need a
        // source-order suffix within the class.
        let method = &self.method.member;
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for part in [method.name.as_str(), &method.descriptor]
            .into_iter()
            .chain(at.tokens().map(jolt_syntax::SyntaxToken::text))
        {
            for byte in part.bytes().chain([0xff]) {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        let serial = self.serialization(at)?;
        let index = serial.serials.entry(hash).or_default();
        loop {
            *index += 1;
            let name = format!("lambda$serial${hash:x}${index}");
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
            count: i32::try_from(captures.len())
                .map_err(|_| unsupported(at, "too many captures"))?,
        };
        let factory = Factory {
            descriptor,
            captures,
            options: options(self.serializable, self.markers, self.bridges, at)?,
        };
        if self.serializable {
            match body.serialization(at)?.sites.entry(site.clone()) {
                Entry::Vacant(entry) => {
                    entry.insert(factory.clone());
                }
                Entry::Occupied(entry) if *entry.get() != factory => {
                    return Err(unsupported(at, "ambiguous serialized method reference"));
                }
                Entry::Occupied(_) => {}
            }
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
    if !bridges.is_empty() {
        flags |= BRIDGES;
    }
    if flags == 0 {
        return Ok(vec![]);
    }
    let mut args = vec![Arg::Int(flags)];
    if flags & MARKERS != 0 {
        args.push(Arg::Int(
            i32::try_from(markers.len())
                .map_err(|_| unsupported(at, "too many marker interfaces"))?,
        ));
        args.extend(markers.into_iter().map(Arg::Class));
    }
    if flags & BRIDGES != 0 {
        args.push(Arg::Int(
            i32::try_from(bridges.len()).map_err(|_| unsupported(at, "too many bridge methods"))?,
        ));
        args.extend(bridges.into_iter().map(Arg::MethodType));
    }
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
        for (getter, text) in [
            ("getImplMethodName", &handle.name),
            ("getImplClass", &handle.owner),
            ("getImplMethodSignature", &handle.descriptor),
            ("getFunctionalInterfaceClass", &self.interface),
            ("getFunctionalInterfaceMethodName", &self.name),
            ("getFunctionalInterfaceMethodSignature", &self.erased),
            ("getInstantiatedMethodType", &self.instantiated),
        ] {
            check_string(code, getter, text, next);
        }
        for (getter, n) in [
            ("getImplMethodKind", i32::from(handle.reference_kind())),
            ("getCapturedArgCount", self.count),
        ] {
            code.load(Kind::Ref, 0);
            code.invoke(Invoke::Virtual, SERIALIZED, getter, "()I");
            code.int(n);
            code.jump(Condition::IntNe, next);
        }
        for (index, ty) in (0..).zip(&factory.captures) {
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
                code.checkcast(class);
            } else {
                code.checkcast(&ty.descriptor());
            }
        }
        self.emit(code, factory, None);
        code.return_value(Kind::Ref);
    }
}

fn check_string(code: &mut Code, getter: &str, expected: &str, next: Label) {
    code.string(expected);
    code.load(Kind::Ref, 0);
    code.invoke(Invoke::Virtual, SERIALIZED, getter, "()Ljava/lang/String;");
    code.invoke(
        Invoke::Virtual,
        "java/lang/String",
        "equals",
        "(Ljava/lang/Object;)Z",
    );
    code.jump(Condition::Eq, next);
}

impl Serialization {
    pub(super) fn write(self, out: &mut Class) {
        let mut code = Code::new();
        let invalid = code.label();
        check_string(&mut code, "getCapturingClass", &self.owner, invalid);
        let mut groups = BTreeMap::new();
        for (site, factory) in self.sites {
            let hash = site
                .implementation
                .name
                .encode_utf16()
                .fold(0_i32, |hash, c| {
                    hash.wrapping_mul(31).wrapping_add(i32::from(c))
                });
            let (_, group) = groups.entry(hash).or_insert_with(|| (code.label(), vec![]));
            group.push((site, factory));
        }
        if groups.len() > 1 {
            code.load(Kind::Ref, 0);
            code.invoke(
                Invoke::Virtual,
                SERIALIZED,
                "getImplMethodName",
                "()Ljava/lang/String;",
            );
            code.invoke(
                Invoke::Static,
                "java/util/Objects",
                "hashCode",
                "(Ljava/lang/Object;)I",
            );
            code.switch(
                groups
                    .iter()
                    .map(|(&hash, (label, _))| (hash, *label))
                    .collect(),
                invalid,
            );
        }
        for (label, group) in groups.into_values() {
            code.bind(label);
            let mut sites = group.into_iter().peekable();
            while let Some((site, factory)) = sites.next() {
                let next = if sites.peek().is_some() {
                    code.label()
                } else {
                    invalid
                };
                site.restore(&mut code, factory, next);
                if next != invalid {
                    code.bind(next);
                }
            }
        }
        code.bind(invalid);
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
