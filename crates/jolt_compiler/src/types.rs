/*
 * Copyright (c) 1999, 2022, Oracle and/or its affiliates. All rights reserved.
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
// Modified for Jolt on 2026-12-13. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! JVM descriptors at linkage boundaries, Java types during attribution.
use crate::{Node, Result, declarations::Lexical, error};
use jolt_classfile::{Kind, Op};
use jolt_java_syntax::TypeParameter;
use jolt_syntax::{AstNode, NodeId};
use std::{borrow::Cow, sync::Arc};

/// A declaration in a parsed compilation unit. Node IDs are local to one
/// syntax tree. The units borrow stable trees for the compilation lifetime.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct SourceParameter {
    tree: usize,
    node: NodeId,
    name: String,
}

/// Signature variables are unbound syntax. A source declaration, a fresh
/// capture and a variable in a particular inference scope are distinct
/// even when their spellings and erased bounds agree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum TypeVar {
    Signature(String),
    Source(Arc<SourceParameter>),
    Capture(usize),
    Descriptor(usize),
    Projection(usize),
    Inference(InferenceVar),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct InferenceScope(pub usize);

/// The ordinal is meaningful only in the declaration opened in this scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct InferenceVar {
    pub scope: InferenceScope,
    pub slot: usize,
}

impl TypeVar {
    pub(super) fn source(parameter: TypeParameter<'_>, name: String) -> Self {
        let node = parameter.syntax();
        Self::Source(Arc::new(SourceParameter {
            tree: std::ptr::from_ref(node.tree()).addr(),
            node: node.id(),
            name,
        }))
    }

    pub(super) fn declaration<'s>(&self, site: Node<'s>) -> Option<TypeParameter<'s>> {
        match self {
            Self::Source(parameter) if parameter.tree == std::ptr::from_ref(site.tree()).addr() => {
                TypeParameter::cast(site.node(parameter.node))
            }
            _ => None,
        }
    }

    pub(super) fn name(&self) -> Option<&str> {
        match self {
            Self::Source(parameter) => Some(&parameter.name),
            Self::Signature(name) => Some(name),
            _ => None,
        }
    }
}

impl std::fmt::Display for TypeVar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Source(parameter) => f.write_str(&parameter.name),
            Self::Signature(name) => f.write_str(name),
            Self::Capture(id) => write!(f, "capture#{id}"),
            Self::Descriptor(slot) => write!(f, "descriptor#{slot}"),
            Self::Projection(slot) => write!(f, "projection#{slot}"),
            Self::Inference(var) => write!(f, "inference#{}", var.slot),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum Ty {
    Void,
    Boolean,
    Byte,
    Char,
    Short,
    Int,
    Long,
    Float,
    Double,
    Class(String),
    Applied(String, Vec<Self>),
    /// A non-static member selected through a parameterized enclosing type.
    /// The binary name still uses '$', including in erased descriptors.
    Inner(String, Box<InnerType>),
    /// Type parameter identity and the JVM internal name of its erasure.
    Variable(TypeVar, String),
    Wildcard,
    Extends(Box<Self>),
    Super(Box<Self>),
    Array(Box<Self>),
    Null,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct InnerType {
    pub owner: Ty,
    pub arguments: Vec<Ty>,
}

impl InnerType {
    pub(super) fn simple_name<'a>(&self, binary: &'a str) -> &'a str {
        self.owner
            .class_name()
            .and_then(|outer| binary.strip_prefix(outer))
            .and_then(|tail| tail.strip_prefix('$'))
            .unwrap_or(binary)
    }
}

impl Ty {
    pub(super) fn string() -> Self {
        Self::Class("java/lang/String".into())
    }

    pub(super) fn kind(&self) -> Kind {
        match self {
            Self::Void => Kind::Void,
            Self::Float => Kind::Float,
            Self::Double => Kind::Double,
            Self::Long => Kind::Long,
            Self::Array(_)
            | Self::Class(_)
            | Self::Applied(_, _)
            | Self::Inner(_, _)
            | Self::Variable(..)
            | Self::Wildcard
            | Self::Extends(_)
            | Self::Super(_)
            | Self::Null => Kind::Ref,
            _ => Kind::Int,
        }
    }

    pub(super) fn wide(&self) -> bool {
        matches!(self, Self::Long | Self::Double)
    }

    pub(super) fn array(mut self, count: usize, at: Node<'_>) -> Result<Self> {
        let mut rank = count;
        let mut element = &self;
        while let Self::Array(inner) = element {
            rank += 1;
            element = inner;
        }
        if rank > 255 {
            return Err(crate::diagnostic::array_rank(at));
        }
        if self == Self::Void {
            return Err(error(at, "invalid array type"));
        }
        for _ in 0..count {
            self = Self::Array(Box::new(self));
        }
        Ok(self)
    }

    /// JVM type of a value at a linkage boundary. Preserve array rank
    /// and erase each type variable to its leftmost bound (§4.6).
    pub(super) fn erasure(&self) -> Cow<'_, Self> {
        match self {
            Self::Applied(name, _) | Self::Inner(name, _) | Self::Variable(_, name) => {
                Cow::Owned(Self::Class(name.clone()))
            }
            Self::Extends(bound) => Cow::Owned(bound.erasure().into_owned()),
            Self::Null | Self::Wildcard | Self::Super(_) => {
                Cow::Owned(Self::Class("java/lang/Object".into()))
            }
            Self::Array(element) => match element.erasure() {
                Cow::Borrowed(_) => Cow::Borrowed(self),
                Cow::Owned(erased) => Cow::Owned(Self::Array(Box::new(erased))),
            },
            _ => Cow::Borrowed(self),
        }
    }

    pub(super) fn descriptor(&self) -> String {
        match self {
            Self::Void => "V",
            Self::Boolean => "Z",
            Self::Char => "C",
            Self::Byte => "B",
            Self::Short => "S",
            Self::Int => "I",
            Self::Long => "J",
            Self::Float => "F",
            Self::Double => "D",
            Self::Class(name)
            | Self::Applied(name, _)
            | Self::Inner(name, _)
            | Self::Variable(_, name) => {
                return format!("L{name};");
            }
            Self::Array(element) => return format!("[{}", element.descriptor()),
            // Capture keeps the upper bound even under array dimensions.
            // Reads of T[] may need a checkcast from Object[] to that array.
            Self::Extends(bound) => return bound.descriptor(),
            Self::Null | Self::Wildcard | Self::Super(_) => "Ljava/lang/Object;",
        }
        .into()
    }

    pub(super) fn parse(desc: &str, at: Node<'_>) -> Result<Self> {
        let mut rest = desc;
        let ty = Self::read(&mut rest, at)?;
        if rest.is_empty() {
            Ok(ty)
        } else {
            Err(error(at, "invalid field descriptor"))
        }
    }

    fn read(desc: &mut &str, at: Node<'_>) -> Result<Self> {
        let base = desc.trim_start_matches('[');
        let dims = desc.len() - base.len();
        let bad = || error(at, "invalid JVM descriptor");
        let (tag, mut rest) = base.split_at_checked(1).ok_or_else(bad)?;
        let ty = match tag {
            "V" if dims == 0 => Self::Void,
            "Z" => Self::Boolean,
            "B" => Self::Byte,
            "C" => Self::Char,
            "S" => Self::Short,
            "I" => Self::Int,
            "J" => Self::Long,
            "F" => Self::Float,
            "D" => Self::Double,
            "L" => {
                let (name, tail) = rest.split_once(';').ok_or_else(bad)?;
                rest = tail;
                Self::Class(name.into())
            }
            _ => return Err(bad()),
        };
        *desc = rest;
        if dims == 0 {
            Ok(ty)
        } else {
            ty.array(dims, at)
        }
    }

    pub(super) fn method(desc: &str, at: Node<'_>) -> Result<(Vec<Self>, Self)> {
        let mut rest = desc
            .strip_prefix('(')
            .ok_or_else(|| error(at, "invalid method descriptor"))?;
        let mut params = vec![];
        while !rest.starts_with(')') {
            let ty = Self::read(&mut rest, at)?;
            if ty == Self::Void {
                return Err(error(at, "void parameter"));
            }
            params.push(ty);
        }
        Ok((params, Self::parse(&rest[1..], at)?))
    }

    pub(super) fn numeric(&self) -> bool {
        matches!(
            self,
            Self::Byte
                | Self::Short
                | Self::Char
                | Self::Int
                | Self::Long
                | Self::Float
                | Self::Double
        )
    }

    pub(super) fn integral(&self) -> bool {
        self.numeric() && !matches!(self, Self::Float | Self::Double)
    }

    pub(super) fn promote(&self, other: &Self, at: Node<'_>) -> Result<Self> {
        if !self.numeric() || !other.numeric() {
            return Err(error(at, "numeric operands required"));
        }
        Ok([Self::Double, Self::Float, Self::Long]
            .into_iter()
            .find(|t| t == self || t == other)
            .unwrap_or(Self::Int))
    }

    pub(super) fn widens_to(&self, to: &Self) -> bool {
        self == to
            || matches!(
                (self, to),
                (Self::Byte, Self::Short)
                    | (Self::Byte | Self::Char | Self::Short, Self::Int)
                    | (
                        Self::Byte | Self::Char | Self::Short | Self::Int,
                        Self::Long
                    )
                    | (
                        Self::Byte | Self::Char | Self::Short | Self::Int | Self::Long,
                        Self::Float
                    )
                    | (
                        Self::Byte
                            | Self::Char
                            | Self::Short
                            | Self::Int
                            | Self::Long
                            | Self::Float,
                        Self::Double
                    )
            )
    }

    /// Items.Item.coerce first converts between JVM stack types. Only a
    /// change to a narrow Java type requires a second instruction.
    pub(super) fn convert(&self, to: &Self, code: &mut jolt_classfile::Code) {
        if self == to {
            return;
        }
        let op = match (self.kind(), to.kind()) {
            (Kind::Int, Kind::Long) => Op::I2L,
            (Kind::Int, Kind::Float) => Op::I2F,
            (Kind::Int, Kind::Double) => Op::I2D,
            (Kind::Long, Kind::Int) => Op::L2I,
            (Kind::Long, Kind::Float) => Op::L2F,
            (Kind::Long, Kind::Double) => Op::L2D,
            (Kind::Float, Kind::Int) => Op::F2I,
            (Kind::Float, Kind::Long) => Op::F2L,
            (Kind::Float, Kind::Double) => Op::F2D,
            (Kind::Double, Kind::Int) => Op::D2I,
            (Kind::Double, Kind::Long) => Op::D2L,
            (Kind::Double, Kind::Float) => Op::D2F,
            (Kind::Int, Kind::Int) => return Self::narrow(to, code),
            _ => return,
        };
        code.emit(op);
        Self::narrow(to, code);
    }

    fn narrow(to: &Self, code: &mut jolt_classfile::Code) {
        match to {
            Self::Byte => code.emit(Op::I2B),
            Self::Char => code.emit(Op::I2C),
            Self::Short => code.emit(Op::I2S),
            _ => (),
        }
    }

    pub(super) fn array_ops(&self) -> (Op, Op) {
        match self {
            Self::Byte | Self::Boolean => (Op::BALoad, Op::BAStore),
            Self::Char => (Op::CALoad, Op::CAStore),
            Self::Short => (Op::SALoad, Op::SAStore),
            Self::Int => (Op::IALoad, Op::IAStore),
            Self::Long => (Op::LALoad, Op::LAStore),
            Self::Float => (Op::FALoad, Op::FAStore),
            Self::Double => (Op::DALoad, Op::DAStore),
            _ => (Op::AALoad, Op::AAStore),
        }
    }
}

/// Boxing and unboxing conversions for assignment and loose invocation
/// contexts. Strict invocation resolution never calls these conversions.
impl Ty {
    pub(super) fn wrapper(&self) -> Option<&'static str> {
        Some(match self {
            Self::Boolean => "java/lang/Boolean",
            Self::Byte => "java/lang/Byte",
            Self::Char => "java/lang/Character",
            Self::Short => "java/lang/Short",
            Self::Int => "java/lang/Integer",
            Self::Long => "java/lang/Long",
            Self::Float => "java/lang/Float",
            Self::Double => "java/lang/Double",
            _ => return None,
        })
    }

    /// The type argument in `Class<T>` for a class literal (JLS §15.8.2).
    /// A primitive denotes its wrapper, including `void.class` as `Class<Void>`.
    pub(super) fn class_literal_argument(self) -> Self {
        if self.kind() == Kind::Ref {
            self
        } else {
            Self::Class(self.wrapper().unwrap_or("java/lang/Void").into())
        }
    }

    pub(super) fn primitive(&self) -> Option<Self> {
        Some(match self.class_name()? {
            "java/lang/Boolean" => Self::Boolean,
            "java/lang/Byte" => Self::Byte,
            "java/lang/Character" => Self::Char,
            "java/lang/Short" => Self::Short,
            "java/lang/Integer" => Self::Int,
            "java/lang/Long" => Self::Long,
            "java/lang/Float" => Self::Float,
            "java/lang/Double" => Self::Double,
            _ => return None,
        })
    }

    pub(super) fn unbox(&self, code: &mut jolt_classfile::Code) -> Self {
        let Some(primitive) = self.primitive() else {
            return self.clone();
        };
        let method = match primitive {
            Self::Boolean => "booleanValue",
            Self::Byte => "byteValue",
            Self::Char => "charValue",
            Self::Short => "shortValue",
            Self::Int => "intValue",
            Self::Long => "longValue",
            Self::Float => "floatValue",
            Self::Double => "doubleValue",
            _ => return self.clone(),
        };
        if let Some(name) = self.class_name() {
            code.invoke(
                jolt_classfile::Invoke::Virtual,
                name,
                method,
                &format!("(){}", primitive.descriptor()),
            );
        }
        primitive
    }

    /// Gen.genExpr coerces an immediate before loading it. A reference
    /// target still requires boxing the original primitive type.
    pub(super) fn adapt_item(
        &self,
        item: Option<crate::constants::Immediate>,
        to: &Self,
        code: &mut jolt_classfile::Code,
        source: &Lexical,
        at: Node<'_>,
    ) {
        if let Some(value) = item {
            value.coerce(to).load(code);
            if to.kind() != Kind::Ref {
                return;
            }
        }
        // Lower.boxPrimitive and Lower.unbox call TreeMaker.at with
        // a DiagnosticPosition, so the invoke uses the operand's start
        // even if its operator or selection appears on a later line.
        if (self.kind() == Kind::Ref) != (to.kind() == Kind::Ref)
            && let Some(line) = source.line(at.text_range().start())
        {
            code.line(line);
        }
        self.adapt(to, code);
    }

    pub(super) fn adapt(&self, to: &Self, code: &mut jolt_classfile::Code) {
        if to.kind() == Kind::Ref {
            if let Some(wrapper) = self.wrapper() {
                code.invoke(
                    jolt_classfile::Invoke::Static,
                    wrapper,
                    "valueOf",
                    &format!("({})L{wrapper};", self.descriptor()),
                );
            }
        } else if self.kind() == Kind::Ref {
            self.unbox(code).convert(to, code);
        } else {
            self.convert(to, code);
        }
    }
}
