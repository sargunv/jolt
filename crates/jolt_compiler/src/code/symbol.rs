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
// Rust port of OpenJDK javac 25.0.3 code/Symbol.java and code/SymbolMetadata.java.

#![expect(
    dead_code,
    reason = "complete 1:1 javac Symbol.java arena representation"
)]

use std::fmt;
use std::ops::{Index, IndexMut};

use crate::code::{Attribute, Compound, ConstValue, Kind, ScopeId, TypeCompound, TypeId};
use crate::comp::env::EnvId;
use crate::tree::TreeId;
use crate::util::{NOPOS, NameId, Pos};

/// Handle into `SymArena` (1:1 with a `com.sun.tools.javac.code.Symbol` reference).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub(crate) struct SymId(pub(crate) u32);

impl fmt::Debug for SymId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SymId({})", self.0)
    }
}

/// Lazy symbol completion hook (`Symbol.Completer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Completer {
    #[default]
    None,
    /// Load binary `.class` via `jvm/class_reader.rs`.
    ClassFinder,
    /// Complete source class via `comp/type_enter.rs`.
    TypeEnter,
    /// Complete module via `comp/modules.rs`.
    Modules,
}

/// Annotations and type annotations attached to a symbol (`code/SymbolMetadata.java`).
#[derive(Debug, Clone, Default)]
pub(crate) struct SymbolMetadata {
    pub(crate) attributes: Vec<Compound>,
    pub(crate) type_attributes: Vec<TypeCompound>,
    pub(crate) init_type_attributes: Vec<TypeCompound>,
    pub(crate) clinit_type_attributes: Vec<TypeCompound>,
}

/// Core symbol struct (`com.sun.tools.javac.code.Symbol`).
#[derive(Debug, Clone)]
pub(crate) struct SymData {
    pub(crate) kind: Kind,
    pub(crate) flags: u64,
    pub(crate) name: NameId,
    pub(crate) owner: Option<SymId>,
    pub(crate) ty: TypeId,
    pub(crate) erasure_field: Option<TypeId>,
    pub(crate) completer: Completer,
    pub(crate) metadata: SymbolMetadata,
    pub(crate) detail: SymKind,
}

impl SymData {
    pub(crate) fn is_static(&self) -> bool {
        (self.flags & crate::code::flags::STATIC) != 0
    }

    pub(crate) fn is_interface(&self) -> bool {
        (self.flags & crate::code::flags::INTERFACE) != 0
    }

    pub(crate) fn is_enum(&self) -> bool {
        (self.flags & crate::code::flags::ENUM) != 0
    }

    pub(crate) fn is_record(&self) -> bool {
        (self.flags & crate::code::flags::RECORD) != 0
    }

    pub(crate) fn is_constructor(&self, init_name: NameId) -> bool {
        self.kind == Kind::Mth && self.name == init_name
    }
}

/// Exact 1:1 subclasses of `com.sun.tools.javac.code.Symbol`.
#[derive(Debug, Clone)]
pub(crate) enum SymKind {
    TypeVariable,
    Module(ModuleSymData),
    Package(PackageSymData),
    Class(ClassSymData),
    Var(VarSymData),
    Method(MethodSymData),
    Operator {
        opcode: i32,
    },
    /// Resolution error sentinel (`Resolve.ResolveError`).
    ResolveError(ResolveErrorData),
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ModuleSymData {
    pub(crate) version: Option<NameId>,
    pub(crate) module_info: Option<SymId>,
    pub(crate) is_open: bool,
    pub(crate) is_unnamed: bool,
    pub(crate) requires: Vec<RequiresDirective>,
    pub(crate) exports: Vec<ExportsDirective>,
    pub(crate) opens: Vec<OpensDirective>,
    pub(crate) uses: Vec<SymId>,
    pub(crate) provides: Vec<ProvidesDirective>,
    pub(crate) visible_packages: hashbrown::HashMap<NameId, SymId>,
    pub(crate) read_modules: Vec<SymId>,
}

#[derive(Debug, Clone)]
pub(crate) struct RequiresDirective {
    pub(crate) module: SymId,
    pub(crate) flags: u16,
    pub(crate) version: Option<NameId>,
}

#[derive(Debug, Clone)]
pub(crate) struct ExportsDirective {
    pub(crate) package: SymId,
    pub(crate) modules: Option<Vec<SymId>>,
    pub(crate) flags: u16,
}

#[derive(Debug, Clone)]
pub(crate) struct OpensDirective {
    pub(crate) package: SymId,
    pub(crate) modules: Option<Vec<SymId>>,
    pub(crate) flags: u16,
}

#[derive(Debug, Clone)]
pub(crate) struct ProvidesDirective {
    pub(crate) service: SymId,
    pub(crate) impls: Vec<SymId>,
}

#[derive(Debug, Clone)]
pub(crate) struct PackageSymData {
    pub(crate) members_field: Option<ScopeId>,
    pub(crate) fullname: NameId,
    pub(crate) package_info: Option<SymId>,
    pub(crate) modle: Option<SymId>,
    pub(crate) is_root: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ClassSymData {
    pub(crate) members_field: Option<ScopeId>,
    pub(crate) fullname: NameId,
    pub(crate) flatname: NameId,
    pub(crate) sourcefile: Option<String>,
    pub(crate) is_binary: bool,
    pub(crate) trans_local: Option<Vec<SymId>>,
    pub(crate) record_components: Vec<SymId>,
    pub(crate) permitted: Vec<SymId>,
    pub(crate) nest_host: Option<SymId>,
    pub(crate) nest_members: Vec<SymId>,
    pub(crate) enclosing_method: Option<SymId>,
    pub(crate) annotation_type_metadata: Option<AnnotationTypeMeta>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct AnnotationTypeMeta {
    pub(crate) retention: Option<crate::code::RetentionPolicy>,
    pub(crate) targets: Vec<NameId>,
    pub(crate) repeatable_container: Option<SymId>,
    pub(crate) documented: bool,
    pub(crate) inherited: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct VarSymData {
    pub(crate) pos: Pos,
    /// JVM local variable slot (`adr`), or `-1` if unassigned / field.
    pub(crate) adr: i32,
    pub(crate) const_value: Option<ConstValue>,
    pub(crate) is_const_evaluating: bool,
    pub(crate) is_record_component: bool,
    pub(crate) is_param: bool,
    pub(crate) is_binding: bool,
    /// For `RecordComponent`: corresponding accessor method and backing field.
    pub(crate) accessor: Option<SymId>,
    /// For `DynamicVarSymbol` (`ConstantDynamic`).
    pub(crate) dynamic: Option<DynamicMeta>,
}

impl Default for VarSymData {
    fn default() -> Self {
        Self {
            pos: NOPOS,
            adr: -1,
            const_value: None,
            is_const_evaluating: false,
            is_record_component: false,
            is_param: false,
            is_binding: false,
            accessor: None,
            dynamic: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct MethodSymData {
    pub(crate) params: Vec<SymId>,
    pub(crate) captured_locals: Vec<SymId>,
    pub(crate) default_value: Option<Attribute>,
    pub(crate) extra_params: Vec<SymId>,
    /// For `DynamicMethodSymbol` (`invokedynamic`).
    pub(crate) dynamic: Option<DynamicMeta>,
    /// For `MethodHandleSymbol`: `(ref_kind, base_sym)`.
    pub(crate) method_handle: Option<(u8, SymId)>,
}

/// Bootstrap method metadata for `DynamicMethodSymbol` / `DynamicVarSymbol`.
#[derive(Debug, Clone)]
pub(crate) struct DynamicMeta {
    pub(crate) bsm: SymId,
    pub(crate) bsm_kind: u8,
    pub(crate) static_args: Vec<BootstrapStaticArg>,
}

#[derive(Debug, Clone)]
pub(crate) enum BootstrapStaticArg {
    Const(ConstValue),
    Class(TypeId),
    MethodType(TypeId),
    MethodHandle { kind: u8, sym: SymId },
    Dynamic(SymId),
}

#[derive(Debug, Clone)]
pub(crate) struct ResolveErrorData {
    pub(crate) sym: Option<SymId>,
    pub(crate) candidates: Vec<SymId>,
    pub(crate) message: String,
}

/// Deferred constant initializer metadata stored for `final` fields (`VarSymbol.setLazyConstValue`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct LazyConstInit {
    pub(crate) init_env: EnvId,
    pub(crate) decl_tree: TreeId,
}

#[derive(Debug, Clone, Copy)]
enum LazyConstState {
    Pending(LazyConstInit),
    Evaluated,
}

/// Flat arena storing all `SymData` values.
#[derive(Debug, Default)]
pub(crate) struct SymArena {
    items: Vec<SymData>,
    lazy_consts: hashbrown::HashMap<SymId, LazyConstState>,
}

impl SymArena {
    pub(crate) fn alloc(&mut self, data: SymData) -> SymId {
        let id = SymId(u32::try_from(self.items.len()).expect("symbol arena overflow"));
        self.items.push(data);
        id
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    pub(crate) fn set_lazy_const(&mut self, sym: SymId, init: LazyConstInit) {
        self.lazy_consts.insert(sym, LazyConstState::Pending(init));
    }

    pub(crate) fn take_lazy_const(&mut self, sym: SymId) -> Option<LazyConstInit> {
        let state = self.lazy_consts.get_mut(&sym)?;
        match *state {
            LazyConstState::Pending(init) => {
                *state = LazyConstState::Evaluated;
                Some(init)
            }
            LazyConstState::Evaluated => None,
        }
    }

    pub(crate) fn is_lazy_const(&self, sym: SymId) -> bool {
        self.lazy_consts.contains_key(&sym)
    }
}

impl Index<SymId> for SymArena {
    type Output = SymData;

    fn index(&self, id: SymId) -> &Self::Output {
        &self.items[id.0 as usize]
    }
}

impl IndexMut<SymId> for SymArena {
    fn index_mut(&mut self, id: SymId) -> &mut Self::Output {
        &mut self.items[id.0 as usize]
    }
}
