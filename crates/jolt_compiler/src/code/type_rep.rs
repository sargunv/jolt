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
// Rust port of OpenJDK javac 25.0.3 code/Type.java and code/BoundKind.java.

#![expect(dead_code, reason = "complete 1:1 javac Type.java arena representation")]

use std::fmt;
use std::ops::{Index, IndexMut};

use crate::code::{ConstValue, SymId, TypeCompound, TypeTag};
use crate::tree::TreeId;

/// Handle into `TypeArena` (1:1 with a `com.sun.tools.javac.code.Type` reference).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub(crate) struct TypeId(pub(crate) u32);

impl fmt::Debug for TypeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TypeId({})", self.0)
    }
}

/// Wildcard bound kind (`code/BoundKind.java`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BoundKind {
    Extends,
    Super,
    Unbound,
}

/// Inference variable bound kind (`Type.UndetVar.InferenceBound`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum InferenceBound {
    Lower,
    Eq,
    Upper,
    Throws,
}

/// Type metadata (`code/TypeMetadata.java`): annotations and constant value.
#[derive(Debug, Clone, Default)]
pub(crate) struct TypeMetadata {
    pub(crate) annotations: Vec<TypeCompound>,
    pub(crate) const_value: Option<ConstValue>,
}

/// Concrete type node (`com.sun.tools.javac.code.Type`).
#[derive(Debug, Clone)]
pub(crate) struct TypeData {
    pub(crate) tag: TypeTag,
    pub(crate) tsym: Option<SymId>,
    pub(crate) metadata: TypeMetadata,
    pub(crate) kind: TypeKind,
}

/// Exact 1:1 variants of `com.sun.tools.javac.code.Type` subclasses.
#[derive(Debug, Clone)]
pub(crate) enum TypeKind {
    /// `JCPrimitiveType`
    Primitive,
    /// `JCVoidType`
    Void,
    /// `BottomType` (`<null>`)
    Bottom,
    /// `JCNoType` (with `TypeTag::None`, `TypeTag::Void`, `TypeTag::Unknown`, etc.)
    NoType,
    /// `ClassType` (including `ErasedClassType`, `UnionClassType`, `IntersectionClassType`)
    Class(ClassTypeData),
    /// `ArrayType`
    Array { elemtype: TypeId },
    /// `MethodType`
    Method(MethodTypeData),
    /// `PackageType`
    Package,
    /// `ModuleType`
    Module,
    /// `WildcardType`
    Wildcard {
        ty: TypeId,
        kind: BoundKind,
        bound: Option<TypeId>,
    },
    /// `TypeVar`
    TypeVar {
        bound: Option<TypeId>,
        lower: TypeId,
    },
    /// `CapturedType` (extends `TypeVar`)
    Captured {
        bound: Option<TypeId>,
        lower: TypeId,
        wildcard: TypeId,
    },
    /// `ForAll`
    ForAll {
        tvars: Vec<TypeId>,
        qtype: TypeId,
    },
    /// `UndetVar` (inference variable)
    UndetVar(UndetVarData),
    /// `ErrorType`
    Error { original_type: Option<TypeId> },
    /// `DeferredType` (`comp/DeferredAttr.java`)
    Deferred {
        tree: TreeId,
        speculative_cache: Vec<(usize, TypeId)>,
    },
    /// Pseudo-types for JVM `Code` stack map frames (`UninitializedType`).
    Uninitialized {
        qtype: TypeId,
        offset: i32,
        is_this: bool,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct ClassTypeData {
    pub(crate) outer_field: TypeId,
    pub(crate) typarams_field: Vec<TypeId>,
    pub(crate) allparams_field: Option<Vec<TypeId>>,
    pub(crate) supertype_field: Option<TypeId>,
    pub(crate) interfaces_field: Option<Vec<TypeId>>,
    pub(crate) all_interfaces_field: Option<Vec<TypeId>>,
    pub(crate) is_erased: bool,
    pub(crate) is_intersection: bool,
    pub(crate) is_union: bool,
    /// Alternatives for `UnionClassType` (multi-catch).
    pub(crate) alternatives: Vec<TypeId>,
}

#[derive(Debug, Clone)]
pub(crate) struct MethodTypeData {
    pub(crate) argtypes: Vec<TypeId>,
    pub(crate) restype: TypeId,
    pub(crate) thrown: Vec<TypeId>,
    pub(crate) recvtype: Option<TypeId>,
}

#[derive(Debug, Clone)]
pub(crate) struct UndetVarData {
    pub(crate) qtype: TypeId,
    pub(crate) lower: Vec<TypeId>,
    pub(crate) eq: Vec<TypeId>,
    pub(crate) upper: Vec<TypeId>,
    pub(crate) throws_bounds: Vec<TypeId>,
    pub(crate) inst: Option<TypeId>,
    pub(crate) declared_bounds_count: usize,
    pub(crate) is_throws: bool,
}

impl UndetVarData {
    pub(crate) fn bounds(&self, kind: InferenceBound) -> &[TypeId] {
        match kind {
            InferenceBound::Lower => &self.lower,
            InferenceBound::Eq => &self.eq,
            InferenceBound::Upper => &self.upper,
            InferenceBound::Throws => &self.throws_bounds,
        }
    }

    pub(crate) fn bounds_mut(&mut self, kind: InferenceBound) -> &mut Vec<TypeId> {
        match kind {
            InferenceBound::Lower => &mut self.lower,
            InferenceBound::Eq => &mut self.eq,
            InferenceBound::Upper => &mut self.upper,
            InferenceBound::Throws => &mut self.throws_bounds,
        }
    }
}

/// Flat arena storing all `TypeData` values.
#[derive(Debug, Default)]
pub(crate) struct TypeArena {
    items: Vec<TypeData>,
}

impl TypeArena {
    pub(crate) fn alloc(&mut self, data: TypeData) -> TypeId {
        let id = TypeId(u32::try_from(self.items.len()).expect("type arena overflow"));
        self.items.push(data);
        id
    }

    pub(crate) fn alloc_primitive(&mut self, tag: TypeTag) -> TypeId {
        self.alloc(TypeData {
            tag,
            tsym: None,
            metadata: TypeMetadata::default(),
            kind: TypeKind::Primitive,
        })
    }

    pub(crate) fn alloc_const(&mut self, base: TypeId, value: ConstValue) -> TypeId {
        let mut cloned = self.items[base.0 as usize].clone();
        cloned.metadata.const_value = Some(value);
        self.alloc(cloned)
    }

    pub(crate) fn alloc_array(&mut self, elemtype: TypeId, array_class: SymId) -> TypeId {
        self.alloc(TypeData {
            tag: TypeTag::Array,
            tsym: Some(array_class),
            metadata: TypeMetadata::default(),
            kind: TypeKind::Array { elemtype },
        })
    }

    pub(crate) fn alloc_method(
        &mut self,
        argtypes: Vec<TypeId>,
        restype: TypeId,
        thrown: Vec<TypeId>,
        method_class: SymId,
    ) -> TypeId {
        self.alloc(TypeData {
            tag: TypeTag::Method,
            tsym: Some(method_class),
            metadata: TypeMetadata::default(),
            kind: TypeKind::Method(MethodTypeData {
                argtypes,
                restype,
                thrown,
                recvtype: None,
            }),
        })
    }

    pub(crate) fn alloc_class(
        &mut self,
        outer_field: TypeId,
        typarams_field: Vec<TypeId>,
        tsym: SymId,
    ) -> TypeId {
        self.alloc(TypeData {
            tag: TypeTag::Class,
            tsym: Some(tsym),
            metadata: TypeMetadata::default(),
            kind: TypeKind::Class(ClassTypeData {
                outer_field,
                typarams_field,
                allparams_field: None,
                supertype_field: None,
                interfaces_field: None,
                all_interfaces_field: None,
                is_erased: false,
                is_intersection: false,
                is_union: false,
                alternatives: Vec::new(),
            }),
        })
    }

    pub(crate) fn alloc_wildcard(
        &mut self,
        ty: TypeId,
        kind: BoundKind,
        bound_class: SymId,
        bound: Option<TypeId>,
    ) -> TypeId {
        self.alloc(TypeData {
            tag: TypeTag::Wildcard,
            tsym: Some(bound_class),
            metadata: TypeMetadata::default(),
            kind: TypeKind::Wildcard { ty, kind, bound },
        })
    }

    pub(crate) fn alloc_forall(&mut self, tvars: Vec<TypeId>, qtype: TypeId) -> TypeId {
        let tsym = self.items[qtype.0 as usize].tsym;
        self.alloc(TypeData {
            tag: TypeTag::ForAll,
            tsym,
            metadata: TypeMetadata::default(),
            kind: TypeKind::ForAll { tvars, qtype },
        })
    }

    pub(crate) fn alloc_error(&mut self, tsym: SymId, original_type: Option<TypeId>) -> TypeId {
        self.alloc(TypeData {
            tag: TypeTag::Error,
            tsym: Some(tsym),
            metadata: TypeMetadata::default(),
            kind: TypeKind::Error { original_type },
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }
}

impl Index<TypeId> for TypeArena {
    type Output = TypeData;

    fn index(&self, id: TypeId) -> &Self::Output {
        &self.items[id.0 as usize]
    }
}

impl IndexMut<TypeId> for TypeArena {
    fn index_mut(&mut self, id: TypeId) -> &mut Self::Output {
        &mut self.items[id.0 as usize]
    }
}
