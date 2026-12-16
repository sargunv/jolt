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
// Rust port of OpenJDK javac 25.0.3 code/TypeTag.java.

#![expect(dead_code, reason = "complete 1:1 javac TypeTag.java lattice")]

/// Type classification tag matching `com.sun.tools.javac.code.TypeTag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum TypeTag {
    Byte,
    Char,
    Short,
    Long,
    Float,
    Int,
    Double,
    Boolean,
    Void,
    Class,
    Array,
    Method,
    Package,
    Module,
    TypeVar,
    Wildcard,
    ForAll,
    Deferred,
    Bot,
    None,
    Error,
    UndetVar,
    UninitializedThis,
    UninitializedObject,
}

const BYTE_CLASS: u8 = 1;
const CHAR_CLASS: u8 = 2;
const SHORT_CLASS: u8 = 4;
const INT_CLASS: u8 = 8;
const LONG_CLASS: u8 = 16;
const FLOAT_CLASS: u8 = 32;
const DOUBLE_CLASS: u8 = 64;

const BYTE_SUPERCLASSES: u8 =
    BYTE_CLASS | SHORT_CLASS | INT_CLASS | LONG_CLASS | FLOAT_CLASS | DOUBLE_CLASS;
const CHAR_SUPERCLASSES: u8 = CHAR_CLASS | INT_CLASS | LONG_CLASS | FLOAT_CLASS | DOUBLE_CLASS;
const SHORT_SUPERCLASSES: u8 = SHORT_CLASS | INT_CLASS | LONG_CLASS | FLOAT_CLASS | DOUBLE_CLASS;
const INT_SUPERCLASSES: u8 = INT_CLASS | LONG_CLASS | FLOAT_CLASS | DOUBLE_CLASS;
const LONG_SUPERCLASSES: u8 = LONG_CLASS | FLOAT_CLASS | DOUBLE_CLASS;
const FLOAT_SUPERCLASSES: u8 = FLOAT_CLASS | DOUBLE_CLASS;

impl TypeTag {
    pub(crate) fn is_primitive(self) -> bool {
        matches!(
            self,
            Self::Byte
                | Self::Char
                | Self::Short
                | Self::Long
                | Self::Float
                | Self::Int
                | Self::Double
                | Self::Boolean
        )
    }

    pub(crate) fn is_integral(self) -> bool {
        matches!(
            self,
            Self::Byte | Self::Char | Self::Short | Self::Int | Self::Long
        )
    }

    pub(crate) fn is_numeric(self) -> bool {
        self.numeric_class() != 0
    }

    fn numeric_class(self) -> u8 {
        match self {
            Self::Byte => BYTE_CLASS,
            Self::Char => CHAR_CLASS,
            Self::Short => SHORT_CLASS,
            Self::Int => INT_CLASS,
            Self::Long => LONG_CLASS,
            Self::Float => FLOAT_CLASS,
            Self::Double => DOUBLE_CLASS,
            _ => 0,
        }
    }

    fn super_classes(self) -> u8 {
        match self {
            Self::Byte => BYTE_SUPERCLASSES,
            Self::Char => CHAR_SUPERCLASSES,
            Self::Short => SHORT_SUPERCLASSES,
            Self::Int => INT_SUPERCLASSES,
            Self::Long => LONG_SUPERCLASSES,
            Self::Float => FLOAT_SUPERCLASSES,
            Self::Double => DOUBLE_CLASS,
            _ => 0,
        }
    }

    pub(crate) fn is_strict_sub_range_of(self, other: Self) -> bool {
        (self.super_classes() & other.numeric_class()) != 0 && self != other
    }

    pub(crate) fn is_sub_range_of(self, other: Self) -> bool {
        (self.super_classes() & other.numeric_class()) != 0
    }

    pub(crate) fn is_in_super_classes_of(self, other: Self) -> bool {
        (self.numeric_class() & other.super_classes()) != 0
    }

    pub(crate) fn check_range(self, value: i32) -> bool {
        match self {
            Self::Boolean => value == 0 || value == 1,
            Self::Byte => i32::from(i8::MIN) <= value && value <= i32::from(i8::MAX),
            Self::Char => 0 <= value && value <= i32::from(u16::MAX),
            Self::Short => i32::from(i16::MIN) <= value && value <= i32::from(i16::MAX),
            Self::Int => true,
            _ => false,
        }
    }

    /// JVM stack width (1 or 2 slots; 0 for void).
    pub(crate) fn width(self) -> u16 {
        match self {
            Self::Void => 0,
            Self::Long | Self::Double => 2,
            _ => 1,
        }
    }
}
