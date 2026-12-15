/*
 * Copyright (c) 1999, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
// Rust port of OpenJDK javac 25.0.3 jvm/ClassFile.java.

#![expect(dead_code, reason = "1:1 javac ClassFile.java constants")]

pub(crate) const JAVA_MAGIC: u32 = 0xCAFE_BABE;
pub(crate) const JAVA_25_MAJOR: u16 = 69;
pub(crate) const JAVA_25_MINOR: u16 = 0;

pub(crate) const CONSTANT_UTF8: u8 = 1;
pub(crate) const CONSTANT_INTEGER: u8 = 3;
pub(crate) const CONSTANT_FLOAT: u8 = 4;
pub(crate) const CONSTANT_LONG: u8 = 5;
pub(crate) const CONSTANT_DOUBLE: u8 = 6;
pub(crate) const CONSTANT_CLASS: u8 = 7;
pub(crate) const CONSTANT_STRING: u8 = 8;
pub(crate) const CONSTANT_FIELDREF: u8 = 9;
pub(crate) const CONSTANT_METHODREF: u8 = 10;
pub(crate) const CONSTANT_INTERFACEMETHODREF: u8 = 11;
pub(crate) const CONSTANT_NAMEANDTYPE: u8 = 12;
pub(crate) const CONSTANT_METHODHANDLE: u8 = 15;
pub(crate) const CONSTANT_METHODTYPE: u8 = 16;
pub(crate) const CONSTANT_DYNAMIC: u8 = 17;
pub(crate) const CONSTANT_INVOKEDYNAMIC: u8 = 18;
pub(crate) const CONSTANT_MODULE: u8 = 19;
pub(crate) const CONSTANT_PACKAGE: u8 = 20;

pub(crate) const REF_GETFIELD: u8 = 1;
pub(crate) const REF_GETSTATIC: u8 = 2;
pub(crate) const REF_PUTFIELD: u8 = 3;
pub(crate) const REF_PUTSTATIC: u8 = 4;
pub(crate) const REF_INVOKEVIRTUAL: u8 = 5;
pub(crate) const REF_INVOKESTATIC: u8 = 6;
pub(crate) const REF_INVOKESPECIAL: u8 = 7;
pub(crate) const REF_NEWINVOKESPECIAL: u8 = 8;
pub(crate) const REF_INVOKEINTERFACE: u8 = 9;

pub(crate) const MAX_PARAMETERS: usize = 255;
pub(crate) const MAX_DIMENSIONS: usize = 255;
pub(crate) const MAX_CODE: usize = 65535;
pub(crate) const MAX_LOCALS: usize = 65535;
pub(crate) const MAX_STACK: usize = 65535;
pub(crate) const MAX_POOL: usize = 65535;
