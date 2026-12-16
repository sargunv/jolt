/*
 * Copyright (c) 1999, 2024, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
// Rust port of OpenJDK javac 25.0.3 code/Attribute.java and code/TypeAnnotationPosition.java.

#![expect(
    dead_code,
    reason = "complete 1:1 javac Attribute.java and TypeAnnotationPosition.java"
)]

use crate::code::{SymId, TypeId};
use crate::util::Pos;

/// Compile-time constant value (`Type.constValue()` / `Attribute.Constant.value`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ConstValue {
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    /// Regular UTF-8 string or raw UTF-16 units when isolated surrogates are present.
    String(String),
    Utf16(Vec<u16>),
}

impl ConstValue {
    pub(crate) fn as_int(&self) -> Option<i32> {
        match *self {
            Self::Int(v) => Some(v),
            _ => None,
        }
    }

    pub(crate) fn as_long(&self) -> Option<i64> {
        match *self {
            Self::Long(v) => Some(v),
            Self::Int(v) => Some(i64::from(v)),
            _ => None,
        }
    }

    pub(crate) fn as_float(&self) -> Option<f32> {
        match *self {
            Self::Float(v) => Some(v),
            _ => None,
        }
    }

    pub(crate) fn as_double(&self) -> Option<f64> {
        match *self {
            Self::Double(v) => Some(v),
            _ => None,
        }
    }

    /// Exact bitwise equality matching Java's boxed constant comparison (`Float.floatToIntBits`
    /// / `Double.doubleToLongBits` for pool deduplication, canonicalizing NaN while distinguishing
    /// `-0.0` and `0.0`).
    pub(crate) fn pool_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Long(a), Self::Long(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => {
                crate::jvm::pool_writer::float_to_java_bits(*a)
                    == crate::jvm::pool_writer::float_to_java_bits(*b)
            }
            (Self::Double(a), Self::Double(b)) => {
                crate::jvm::pool_writer::double_to_java_bits(*a)
                    == crate::jvm::pool_writer::double_to_java_bits(*b)
            }
            (Self::String(a), Self::String(b)) => a == b,
            (Self::Utf16(a), Self::Utf16(b)) => a == b,
            _ => false,
        }
    }
}

/// Annotation element value (`com.sun.tools.javac.code.Attribute`).
#[derive(Debug, Clone)]
pub(crate) enum Attribute {
    Constant { ty: TypeId, value: ConstValue },
    Class { ty: TypeId, class_type: TypeId },
    Compound(Compound),
    TypeCompound(TypeCompound),
    Array { ty: TypeId, values: Vec<Attribute> },
    Enum { ty: TypeId, value: SymId },
    Error { ty: TypeId },
    UnresolvedClass { ty: TypeId, class_type: TypeId },
}

/// Retention policy (`Attribute.RetentionPolicy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetentionPolicy {
    Source,
    Class,
    Runtime,
}

/// Compound annotation (`Attribute.Compound`).
#[derive(Debug, Clone)]
pub(crate) struct Compound {
    pub(crate) ty: TypeId,
    pub(crate) values: Vec<(SymId, Attribute)>,
    pub(crate) synthesized: bool,
}

/// Type annotation (`Attribute.TypeCompound`).
#[derive(Debug, Clone)]
pub(crate) struct TypeCompound {
    pub(crate) compound: Compound,
    pub(crate) position: TypeAnnotationPosition,
}

/// JVMS §4.7.20 `target_type` (`code/TargetType.java`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum TargetType {
    ClassTypeParameter = 0x00,
    MethodTypeParameter = 0x01,
    ClassExtends = 0x10,
    ClassTypeParameterBound = 0x11,
    MethodTypeParameterBound = 0x12,
    Field = 0x13,
    MethodReturn = 0x14,
    MethodReceiver = 0x15,
    MethodFormalParameter = 0x16,
    Throws = 0x17,
    LocalVariable = 0x40,
    ResourceVariable = 0x41,
    ExceptionParameter = 0x42,
    Instanceof = 0x43,
    New = 0x44,
    ConstructorReference = 0x45,
    MethodReference = 0x46,
    Cast = 0x47,
    ConstructorInvocationTypeArgument = 0x48,
    MethodInvocationTypeArgument = 0x49,
    ConstructorReferenceTypeArgument = 0x4a,
    MethodReferenceTypeArgument = 0x4b,
    Unknown = 0xff,
}

/// JVMS §4.7.20.2 `type_path_entry` (`TypeAnnotationPosition.TypePathEntry`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TypePathEntry {
    pub(crate) kind: u8,
    pub(crate) arg: u8,
}

/// Position of a type annotation (`code/TypeAnnotationPosition.java`).
#[derive(Debug, Clone)]
pub(crate) struct TypeAnnotationPosition {
    pub(crate) target_type: TargetType,
    pub(crate) location: Vec<TypePathEntry>,
    pub(crate) pos: Pos,
    pub(crate) is_valid_offset: bool,
    pub(crate) offset: i32,
    pub(crate) lvar_offset: Vec<i32>,
    pub(crate) lvar_length: Vec<i32>,
    pub(crate) lvar_index: Vec<i32>,
    pub(crate) bound_index: i32,
    pub(crate) parameter_index: i32,
    pub(crate) type_index: i32,
    pub(crate) exception_index: i32,
    pub(crate) on_lambda: Option<crate::tree::TreeId>,
}

impl Default for TypeAnnotationPosition {
    fn default() -> Self {
        Self {
            target_type: TargetType::Unknown,
            location: Vec::new(),
            pos: crate::util::NOPOS,
            is_valid_offset: false,
            offset: -1,
            lvar_offset: Vec::new(),
            lvar_length: Vec::new(),
            lvar_index: Vec::new(),
            bound_index: i32::MIN,
            parameter_index: i32::MIN,
            type_index: i32::MIN,
            exception_index: i32::MIN,
            on_lambda: None,
        }
    }
}
