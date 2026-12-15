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
// Rust port of OpenJDK javac 25.0.3 code/Flags.java.

#![expect(dead_code, reason = "complete 1:1 javac Flags.java constant set")]

// Standard Java flags (bits 0..15)
pub(crate) const PUBLIC: u64 = 1;
pub(crate) const PRIVATE: u64 = 1 << 1;
pub(crate) const PROTECTED: u64 = 1 << 2;
pub(crate) const STATIC: u64 = 1 << 3;
pub(crate) const FINAL: u64 = 1 << 4;
pub(crate) const SYNCHRONIZED: u64 = 1 << 5;
pub(crate) const VOLATILE: u64 = 1 << 6;
pub(crate) const TRANSIENT: u64 = 1 << 7;
pub(crate) const NATIVE: u64 = 1 << 8;
pub(crate) const INTERFACE: u64 = 1 << 9;
pub(crate) const ABSTRACT: u64 = 1 << 10;
pub(crate) const STRICTFP: u64 = 1 << 11;
pub(crate) const SYNTHETIC: u64 = 1 << 12;
pub(crate) const ANNOTATION: u64 = 1 << 13;
pub(crate) const ENUM: u64 = 1 << 14;
pub(crate) const MANDATED: u64 = 1 << 15;

pub(crate) const STANDARD_FLAGS: u64 = 0x0fff;

// Classfile overloaded access flags
pub(crate) const ACC_SUPER: u64 = 0x0020;
pub(crate) const ACC_BRIDGE: u64 = 0x0040;
pub(crate) const ACC_VARARGS: u64 = 0x0080;
pub(crate) const ACC_MODULE: u64 = 0x8000;

// Internal compiler flags (bits 17..63)
pub(crate) const DEPRECATED: u64 = 1 << 17;
pub(crate) const BODY_ONLY_FINALIZE: u64 = 1 << 17; // blocks only
pub(crate) const HASINIT: u64 = 1 << 18;
pub(crate) const IMPLICIT_CLASS: u64 = 1 << 19;
pub(crate) const BLOCK: u64 = 1 << 20;
pub(crate) const FROM_SOURCE: u64 = 1 << 21;
pub(crate) const NOOUTERTHIS: u64 = 1 << 22;
pub(crate) const EXISTS: u64 = 1 << 23;
pub(crate) const COMPOUND: u64 = 1 << 24;
pub(crate) const GENERATED_MEMBER: u64 = 1 << 24; // MethodSymbols and VarSymbols
pub(crate) const CLASS_SEEN: u64 = 1 << 25;
pub(crate) const SOURCE_SEEN: u64 = 1 << 26;
pub(crate) const LOCKED: u64 = 1 << 27;
pub(crate) const UNATTRIBUTED: u64 = 1 << 28;
pub(crate) const ANONCONSTR: u64 = 1 << 29; // non-class members
pub(crate) const SUPER_OWNER_ATTRIBUTED: u64 = 1 << 29; // ClassSymbols
pub(crate) const ACYCLIC: u64 = 1 << 30;
pub(crate) const BRIDGE: u64 = 1 << 31;
pub(crate) const PARAMETER: u64 = 1 << 33;
pub(crate) const VARARGS: u64 = 1 << 34;
pub(crate) const ACYCLIC_ANN: u64 = 1 << 35;
pub(crate) const GENERATEDCONSTR: u64 = 1 << 36;
pub(crate) const HYPOTHETICAL: u64 = 1 << 37;
pub(crate) const PROPRIETARY: u64 = 1 << 38;
pub(crate) const UNION: u64 = 1 << 39;
pub(crate) const RECOVERABLE: u64 = 1 << 40;
pub(crate) const EFFECTIVELY_FINAL: u64 = 1 << 41;
pub(crate) const CLASH: u64 = 1 << 42;
pub(crate) const DEFAULT: u64 = 1 << 43;
pub(crate) const AUXILIARY: u64 = 1 << 44;
pub(crate) const NOT_IN_PROFILE: u64 = 1 << 45;
pub(crate) const BAD_OVERRIDE: u64 = 1 << 45;
pub(crate) const SIGNATURE_POLYMORPHIC: u64 = 1 << 46;
pub(crate) const THROWS: u64 = 1 << 47;
pub(crate) const SEALED: u64 = 1 << 48;
pub(crate) const LAMBDA_METHOD: u64 = 1 << 49;
pub(crate) const LOCAL_CAPTURE_FIELD: u64 = 1 << 49;
pub(crate) const TYPE_TRANSLATED: u64 = 1 << 50;
pub(crate) const MODULE: u64 = 1 << 51;
pub(crate) const COMPACT_RECORD_CONSTRUCTOR: u64 = 1 << 51;
pub(crate) const UNINITIALIZED_FIELD: u64 = 1 << 51;
pub(crate) const AUTOMATIC_MODULE: u64 = 1 << 52;
pub(crate) const HAS_RESOURCE: u64 = 1 << 52;
pub(crate) const NAME_FILLED: u64 = 1 << 52;
pub(crate) const SYSTEM_MODULE: u64 = 1 << 53;
pub(crate) const VALUE_BASED: u64 = 1 << 53;
pub(crate) const FIELD_INIT_TYPE_ANNOTATIONS_QUEUED: u64 = 1 << 53;
pub(crate) const DEPRECATED_ANNOTATION: u64 = 1 << 54;
pub(crate) const DEPRECATED_REMOVAL: u64 = 1 << 55;
pub(crate) const PREVIEW_API: u64 = 1 << 56;
pub(crate) const ANONCONSTR_BASED: u64 = 1 << 57;
pub(crate) const PREVIEW_REFLECTIVE: u64 = 1 << 58;
pub(crate) const MATCH_BINDING: u64 = 1 << 59;
pub(crate) const MATCH_BINDING_TO_OUTER: u64 = 1 << 60;
pub(crate) const RECORD: u64 = 1 << 61;
pub(crate) const RESTRICTED: u64 = 1 << 62;
pub(crate) const REQUIRES_IDENTITY: u64 = 1 << 62;
pub(crate) const NON_SEALED: u64 = 1 << 63;

// Modifier masks
pub(crate) const ACCESS_FLAGS: u64 = PUBLIC | PROTECTED | PRIVATE;
pub(crate) const LOCAL_CLASS_FLAGS: u64 = FINAL | ABSTRACT | STRICTFP | ENUM | SYNTHETIC;
pub(crate) const STATIC_LOCAL_FLAGS: u64 = LOCAL_CLASS_FLAGS | STATIC | INTERFACE;
pub(crate) const MEMBER_CLASS_FLAGS: u64 = LOCAL_CLASS_FLAGS | INTERFACE | ACCESS_FLAGS;
pub(crate) const MEMBER_STATIC_CLASS_FLAGS: u64 = MEMBER_CLASS_FLAGS | STATIC;
pub(crate) const CLASS_FLAGS: u64 = LOCAL_CLASS_FLAGS | INTERFACE | PUBLIC | ANNOTATION;
pub(crate) const INTERFACE_VAR_FLAGS: u64 = FINAL | STATIC | PUBLIC;
pub(crate) const VAR_FLAGS: u64 = ACCESS_FLAGS | FINAL | STATIC | VOLATILE | TRANSIENT | ENUM;
pub(crate) const CONSTRUCTOR_FLAGS: u64 = ACCESS_FLAGS;
pub(crate) const INTERFACE_METHOD_FLAGS: u64 = ABSTRACT | PUBLIC;
pub(crate) const METHOD_FLAGS: u64 =
    ACCESS_FLAGS | ABSTRACT | STATIC | NATIVE | SYNCHRONIZED | FINAL | STRICTFP;
pub(crate) const RECORD_METHOD_FLAGS: u64 =
    ACCESS_FLAGS | ABSTRACT | STATIC | SYNCHRONIZED | FINAL | STRICTFP;
pub(crate) const EXTENDED_STANDARD_FLAGS: u64 = STANDARD_FLAGS | DEFAULT | SEALED | NON_SEALED;
pub(crate) const EXTENDED_MEMBER_CLASS_FLAGS: u64 = MEMBER_CLASS_FLAGS | SEALED | NON_SEALED;
pub(crate) const EXTENDED_MEMBER_STATIC_CLASS_FLAGS: u64 =
    MEMBER_STATIC_CLASS_FLAGS | SEALED | NON_SEALED;
pub(crate) const EXTENDED_CLASS_FLAGS: u64 = CLASS_FLAGS | SEALED | NON_SEALED;
pub(crate) const MODIFIER_FLAGS: u64 =
    (STANDARD_FLAGS & !INTERFACE) | DEFAULT | SEALED | NON_SEALED;
pub(crate) const INTERFACE_METHOD_MASK: u64 =
    ABSTRACT | PRIVATE | STATIC | PUBLIC | STRICTFP | DEFAULT;
pub(crate) const ANNOTATION_TYPE_ELEMENT_MASK: u64 = ABSTRACT | PUBLIC;
pub(crate) const LOCAL_VAR_FLAGS: u64 = FINAL | PARAMETER;
pub(crate) const RECEIVER_PARAM_FLAGS: u64 = PARAMETER;
