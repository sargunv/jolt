/*
 * Copyright (c) 1999, 2024, Oracle and/or its affiliates. All rights reserved.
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

//! Declaration and type annotations (JVMS §§4.7.16–22).
use super::{Constant, Pool, Result, count, u2, u4};

/// A single use, identified by a JVM type descriptor. Omitted elements
/// take their defaults from the annotation interface at lookup time.
#[derive(Clone, Debug)]
pub struct Annotation {
    pub descriptor: String,
    pub elements: Vec<(String, ElementValue)>,
}

/// A JVM `element_value` (JVMS §4.7.16.1).
#[derive(Clone, Debug)]
pub enum ElementValue {
    /// The tag distinguishes integral types sharing one constant pool entry.
    /// Strings use `s`, primitives use their one-byte descriptor.
    Constant(u8, Constant),
    /// Class literal descriptor, including primitives, arrays or void.
    Class(String),
    /// Enum type descriptor and unqualified constant name.
    Enum(String, String),
    Annotation(Annotation),
    Array(Vec<Self>),
}

/// Runtime-visible and runtime-invisible annotations on one declaration.
/// Source-retention annotations do not appear in a class file.
#[derive(Default, Clone)]
pub struct Annotations {
    /// The independent `Deprecated` attribute (JVMS §4.7.15).
    pub deprecated: bool,
    pub visible: Vec<Annotation>,
    pub invisible: Vec<Annotation>,
    pub types: Vec<TypeAnnotation>,
}

/// A type annotation. The target identifies a signature or code location,
/// the path selects a component of that type (JVMS §4.7.20).
#[derive(Clone, Debug)]
pub struct TypeAnnotation {
    pub target: TypeTarget,
    pub path: Vec<TypeStep>,
    pub visible: bool,
    pub annotation: Annotation,
}

#[derive(Clone, Copy, Debug)]
pub enum TypeTarget {
    ClassParameter(usize),
    MethodParameter(usize),
    Superclass,
    Interface(usize),
    ClassBound(usize, usize),
    MethodBound(usize, usize),
    Field,
    Return,
    Receiver,
    FormalParameter(usize),
    Throws(usize),
    Local(u16),
    Resource(u16),
    Catch(usize),
    InstanceOf,
    New,
    ConstructorReference,
    MethodReference,
    Cast(usize),
    ConstructorArgument(usize),
    MethodArgument(usize),
    ConstructorReferenceArgument(usize),
    MethodReferenceArgument(usize),
}

#[derive(Clone, Copy, Debug)]
pub enum TypeStep {
    Array,
    Inner,
    Wildcard,
    Argument(usize),
}

/// Code positions are known only after branch relocation and dead code removal.
#[derive(Clone, Copy)]
pub(crate) enum Position<'a> {
    Signature,
    Instruction(u16),
    Ranges(&'a [(u16, u16)]),
    Handler(u16),
}

impl TypeAnnotation {
    fn write(&self, out: &mut Vec<u8>, pool: &mut Pool, position: Position<'_>) -> Result<()> {
        let index = |i| u8::try_from(i).map_err(|_| "type annotation index exceeds u1");
        match self.target {
            TypeTarget::ClassParameter(i) => out.extend([0, index(i)?]),
            TypeTarget::MethodParameter(i) => out.extend([1, index(i)?]),
            TypeTarget::Superclass => out.extend([0x10, 0xff, 0xff]),
            TypeTarget::Interface(i) => {
                out.push(0x10);
                u2(out, count(i, "superinterface index exceeds u2")?);
            }
            TypeTarget::ClassBound(i, j) => out.extend([0x11, index(i)?, index(j)?]),
            TypeTarget::MethodBound(i, j) => out.extend([0x12, index(i)?, index(j)?]),
            TypeTarget::Field => out.push(0x13),
            TypeTarget::Return => out.push(0x14),
            TypeTarget::Receiver => out.push(0x15),
            TypeTarget::FormalParameter(i) => out.extend([0x16, index(i)?]),
            TypeTarget::Throws(i) => {
                out.push(0x17);
                u2(out, count(i, "throws index exceeds u2")?);
            }
            TypeTarget::Local(slot) | TypeTarget::Resource(slot) => {
                let Position::Ranges(ranges) = position else {
                    return Err("missing local type annotation range".into());
                };
                out.push(if matches!(self.target, TypeTarget::Resource(_)) {
                    0x41
                } else {
                    0x40
                });
                u2(out, count(ranges.len(), "too many annotated local ranges")?);
                for &(start, end) in ranges {
                    u2(out, start);
                    u2(out, end - start);
                    u2(out, slot);
                }
            }
            TypeTarget::Catch(_) => {
                let Position::Handler(i) = position else {
                    return Err("missing exception handler".into());
                };
                out.push(0x42);
                u2(out, i);
            }
            target => {
                let Position::Instruction(pc) = position else {
                    return Err("missing type annotation offset".into());
                };
                let (tag, arg) = match target {
                    TypeTarget::InstanceOf => (0x43, None),
                    TypeTarget::New => (0x44, None),
                    TypeTarget::ConstructorReference => (0x45, None),
                    TypeTarget::MethodReference => (0x46, None),
                    TypeTarget::Cast(i) => (0x47, Some(index(i)?)),
                    TypeTarget::ConstructorArgument(i) => (0x48, Some(index(i)?)),
                    TypeTarget::MethodArgument(i) => (0x49, Some(index(i)?)),
                    TypeTarget::ConstructorReferenceArgument(i) => (0x4a, Some(index(i)?)),
                    TypeTarget::MethodReferenceArgument(i) => (0x4b, Some(index(i)?)),
                    _ => return Err("invalid instruction type annotation".into()),
                };
                out.push(tag);
                u2(out, pc);
                out.extend(arg);
            }
        }
        out.push(index(self.path.len())?);
        for step in &self.path {
            out.extend(match *step {
                TypeStep::Array => [0, 0],
                TypeStep::Inner => [1, 0],
                TypeStep::Wildcard => [2, 0],
                TypeStep::Argument(i) => [3, index(i)?],
            });
        }
        self.annotation.write(out, pool)
    }
}

/// Optional generic signature and annotation attributes for a method.
#[derive(Clone, Default)]
pub struct MethodMetadata {
    pub signature: Option<String>,
    /// An unnamed parameter uses `name_index` zero (JVMS §4.7.24).
    pub method_parameters: Vec<(Option<String>, u16)>,
    pub annotations: Annotations,
    pub default: Option<ElementValue>,
    /// If any parameter carries annotations, include every parameter in order.
    pub parameters: Vec<Annotations>,
}

/// Reserve the attribute length, then fill it without a temporary payload.
pub(super) fn attribute(
    out: &mut Vec<u8>,
    pool: &mut Pool,
    name: &str,
    write: impl FnOnce(&mut Vec<u8>, &mut Pool) -> Result<()>,
) -> Result<()> {
    u2(out, pool.utf8(name));
    let start = out.len();
    u4(out, 0);
    write(out, pool)?;
    let size = u32::try_from(out.len() - start - 4).map_err(|_| "attribute too large")?;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
    Ok(())
}

impl Annotation {
    fn write(&self, out: &mut Vec<u8>, pool: &mut Pool) -> Result<()> {
        u2(out, pool.descriptor(&self.descriptor));
        u2(
            out,
            count(self.elements.len(), "too many annotation elements")?,
        );
        for (key, value) in &self.elements {
            u2(out, pool.utf8(key));
            value.write(out, pool)?;
        }
        Ok(())
    }
}

impl ElementValue {
    fn write(&self, out: &mut Vec<u8>, pool: &mut Pool) -> Result<()> {
        match self {
            Self::Constant(tag, constant) => {
                out.push(*tag);
                // A string annotation value directly indexes CONSTANT_Utf8.
                let index = match (tag, constant) {
                    (b's', Constant::String(text)) => pool.utf8(text),
                    (b's', Constant::Utf16(units)) => pool.utf16(units),
                    (b'B' | b'C' | b'I' | b'S' | b'Z', Constant::Int(_))
                    | (b'D', Constant::Double(_))
                    | (b'F', Constant::Float(_))
                    | (b'J', Constant::Long(_)) => pool.constant(constant),
                    _ => return Err("invalid annotation constant".into()),
                };
                u2(out, index);
            }
            Self::Class(descriptor) => {
                out.push(b'c');
                u2(out, pool.descriptor(descriptor));
            }
            Self::Enum(descriptor, constant) => {
                out.push(b'e');
                u2(out, pool.descriptor(descriptor));
                u2(out, pool.utf8(constant));
            }
            Self::Annotation(value) => {
                out.push(b'@');
                value.write(out, pool)?;
            }
            Self::Array(values) => {
                out.push(b'[');
                u2(
                    out,
                    count(values.len(), "too many annotation array values")?,
                );
                for value in values {
                    value.write(out, pool)?;
                }
            }
        }
        Ok(())
    }
}

fn write_list(out: &mut Vec<u8>, pool: &mut Pool, list: &[Annotation]) -> Result<()> {
    u2(out, count(list.len(), "too many annotations")?);
    for ann in list {
        ann.write(out, pool)?;
    }
    Ok(())
}

impl Annotations {
    pub(super) fn count(&self) -> u16 {
        u16::from(!self.visible.is_empty())
            + u16::from(!self.invisible.is_empty())
            + u16::from(self.deprecated)
            + u16::from(self.types.iter().any(|t| t.visible))
            + u16::from(self.types.iter().any(|t| !t.visible))
    }
    pub(super) fn write(&self, out: &mut Vec<u8>, pool: &mut Pool) -> Result<()> {
        self.write_member(out, pool, None)
    }
    pub(super) fn write_member(
        &self,
        out: &mut Vec<u8>,
        pool: &mut Pool,
        signature: Option<&str>,
    ) -> Result<()> {
        if self.deprecated {
            u2(out, pool.utf8("Deprecated"));
            u4(out, 0);
        }
        if let Some(signature) = signature {
            super::write_signature(out, pool, signature);
        }
        for (name, list) in [
            ("RuntimeVisibleAnnotations", &self.visible),
            ("RuntimeInvisibleAnnotations", &self.invisible),
        ] {
            if !list.is_empty() {
                attribute(out, pool, name, |out, pool| write_list(out, pool, list))?;
            }
        }
        write_types(
            out,
            pool,
            &self.types.iter().map(|t| (t, Position::Signature)),
        )?;
        Ok(())
    }
}

pub(crate) fn write_types<'a>(
    out: &mut Vec<u8>,
    pool: &mut Pool,
    types: &(impl Iterator<Item = (&'a TypeAnnotation, Position<'a>)> + Clone),
) -> Result<u16> {
    let mut attributes = 0;
    for (name, visible) in [
        ("RuntimeVisibleTypeAnnotations", true),
        ("RuntimeInvisibleTypeAnnotations", false),
    ] {
        let uses = types.clone().filter(|(t, _)| t.visible == visible);
        let n = uses.clone().count();
        if n != 0 {
            attributes += 1;
            attribute(out, pool, name, |out, pool| {
                u2(out, count(n, "too many type annotations")?);
                for (t, position) in uses {
                    t.write(out, pool, position)?;
                }
                Ok(())
            })?;
        }
    }
    Ok(attributes)
}

impl MethodMetadata {
    pub(super) fn count(&self) -> u16 {
        self.annotations.count()
            + u16::from(self.default.is_some())
            + u16::from(self.parameters.iter().any(|p| !p.visible.is_empty()))
            + u16::from(self.parameters.iter().any(|p| !p.invisible.is_empty()))
    }
    pub(super) fn write(&self, out: &mut Vec<u8>, pool: &mut Pool) -> Result<()> {
        if let Some(value) = &self.default {
            attribute(out, pool, "AnnotationDefault", |out, pool| {
                value.write(out, pool)
            })?;
        }
        let parameters = &self.method_parameters;
        if !parameters.is_empty() {
            attribute(out, pool, "MethodParameters", |out, pool| {
                out.push(
                    u8::try_from(parameters.len())
                        .map_err(|_| crate::Error::limit("too many method parameters"))?,
                );
                for (name, flags) in parameters {
                    u2(out, name.as_ref().map_or(0, |name| pool.utf8(name)));
                    u2(out, *flags);
                }
                Ok(())
            })?;
        }
        self.annotations
            .write_member(out, pool, self.signature.as_deref())?;
        for (name, visible) in [
            ("RuntimeVisibleParameterAnnotations", true),
            ("RuntimeInvisibleParameterAnnotations", false),
        ] {
            let lists = self
                .parameters
                .iter()
                .map(|p| if visible { &p.visible } else { &p.invisible });
            if lists.clone().any(|v| !v.is_empty()) {
                attribute(out, pool, name, |out, pool| {
                    out.push(
                        u8::try_from(self.parameters.len()).map_err(|_| "too many parameters")?,
                    );
                    for list in lists {
                        write_list(out, pool, list)?;
                    }
                    Ok(())
                })?;
            }
        }
        Ok(())
    }
}
