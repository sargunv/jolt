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
// Rust port of OpenJDK javac 25.0.3 com.sun.tools.javac.code.

#![expect(
    unused_imports,
    reason = "re-exports used across compiler passes as they are ported"
)]

pub(crate) mod attribute;
pub(crate) mod flags;
pub(crate) mod kinds;
pub(crate) mod lint;
pub(crate) mod scope;
pub(crate) mod symbol;
pub(crate) mod symtab;
pub(crate) mod type_rep;
pub(crate) mod type_tag;
pub(crate) mod types;

pub(crate) use attribute::{
    Attribute, Compound, ConstValue, RetentionPolicy, TargetType, TypeAnnotationPosition,
    TypeCompound, TypePathEntry,
};
pub(crate) use kinds::{Kind, KindSelector};
pub(crate) use lint::{Lint, LintCategory};
pub(crate) use scope::{ScopeArena, ScopeData, ScopeId, ScopeKind};
pub(crate) use symbol::{
    AnnotationTypeMeta, BootstrapStaticArg, ClassSymData, Completer, DynamicMeta, ExportsDirective,
    MethodSymData, ModuleSymData, OpensDirective, PackageSymData, ProvidesDirective,
    RequiresDirective, ResolveErrorData, SymArena, SymData, SymId, SymKind, SymbolMetadata,
    VarSymData,
};
pub(crate) use symtab::Symtab;
pub(crate) use type_rep::{
    BoundKind, ClassTypeData, InferenceBound, MethodTypeData, TypeArena, TypeData, TypeId,
    TypeKind, TypeMetadata, UndetVarData,
};
pub(crate) use type_tag::TypeTag;
