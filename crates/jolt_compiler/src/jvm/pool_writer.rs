/*
 * Copyright (c) 2019, 2024, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
//! Rust port of OpenJDK javac 25.0.3 `jvm/PoolConstant.java` and `jvm/PoolWriter.java`.

#![expect(dead_code, reason = "complete 1:1 javac PoolConstant/PoolWriter API")]

use std::collections::VecDeque;

use hashbrown::HashMap;
use indexmap::IndexSet;

use crate::code::{
    BootstrapStaticArg, BoundKind, ConstValue, Kind, SymId, SymKind, TypeId, TypeKind, TypeTag,
};
use crate::context::CompilerContext;
use crate::jvm::class_file::{
    CONSTANT_CLASS, CONSTANT_DOUBLE, CONSTANT_DYNAMIC, CONSTANT_FIELDREF, CONSTANT_FLOAT,
    CONSTANT_INTEGER, CONSTANT_INTERFACEMETHODREF, CONSTANT_INVOKEDYNAMIC, CONSTANT_LONG,
    CONSTANT_METHODHANDLE, CONSTANT_METHODREF, CONSTANT_METHODTYPE, CONSTANT_MODULE,
    CONSTANT_NAMEANDTYPE, CONSTANT_PACKAGE, CONSTANT_STRING, CONSTANT_UTF8, MAX_POOL, REF_GETFIELD,
    REF_GETSTATIC, REF_INVOKEINTERFACE, REF_INVOKESTATIC, REF_INVOKEVIRTUAL, REF_NEWINVOKESPECIAL,
    REF_PUTFIELD, REF_PUTSTATIC,
};
use crate::util::NameId;
use crate::util::convert::{internalize, string_to_mutf8, utf16_to_mutf8};

/// Canonical Java `Float.floatToIntBits`: collapse any NaN bit pattern (such as x86_64
/// negative QNaN `0xffc0_0000` from `0.0f / 0.0f`) to JVM canonical NaN `0x7fc0_0000`.
#[inline]
pub(crate) fn float_to_java_bits(v: f32) -> u32 {
    if v.is_nan() { 0x7fc0_0000 } else { v.to_bits() }
}

/// Canonical Java `Double.doubleToLongBits`: collapse any NaN bit pattern (such as x86_64
/// negative QNaN `0xfff8_0000_0000_0000` from `0.0 / 0.0`) to JVM canonical NaN
/// `0x7ff8_0000_0000_0000`.
#[inline]
pub(crate) fn double_to_java_bits(v: f64) -> u64 {
    if v.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        v.to_bits()
    }
}

/// Maximum number of constant pool entries (`PoolWriter.MAX_ENTRIES`).
pub(crate) const MAX_ENTRIES: usize = MAX_POOL;

/// Maximum byte length of a Modified UTF-8 string constant (`PoolWriter.MAX_STRING_LENGTH`).
pub(crate) const MAX_STRING_LENGTH: usize = 0xFFFF;

/// Loadable constant pool entity (`PoolConstant.LoadableConstant`).
#[derive(Debug, Clone)]
pub(crate) enum LoadableConstant {
    Int(i32),
    Float(f32),
    Long(i64),
    Double(f64),
    String(String),
    Utf16(Vec<u16>),
    Class(TypeId),
    MethodType(TypeId),
    MethodHandle { kind: u8, sym: SymId },
    Dynamic(SymId),
}

impl LoadableConstant {
    pub(crate) fn from_const_value(val: &ConstValue) -> Self {
        match val {
            ConstValue::Int(v) => Self::Int(*v),
            ConstValue::Float(v) => Self::Float(*v),
            ConstValue::Long(v) => Self::Long(*v),
            ConstValue::Double(v) => Self::Double(*v),
            ConstValue::String(s) => Self::String(s.clone()),
            ConstValue::Utf16(u) => Self::Utf16(u.clone()),
        }
    }

    pub(crate) fn from_bsm_arg(arg: &BootstrapStaticArg) -> Self {
        match arg {
            BootstrapStaticArg::Const(v) => Self::from_const_value(v),
            BootstrapStaticArg::Class(t) => Self::Class(*t),
            BootstrapStaticArg::MethodType(t) => Self::MethodType(*t),
            BootstrapStaticArg::MethodHandle { kind, sym } => Self::MethodHandle {
                kind: *kind,
                sym: *sym,
            },
            BootstrapStaticArg::Dynamic(sym) => Self::Dynamic(*sym),
        }
    }
}

/// Deduplication key for a bootstrap method static argument.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum BsmArgKey {
    Int(i32),
    Float(u32),
    Long(i64),
    Double(u64),
    String(Vec<u8>),
    Class(String),
    MethodType(String),
    MethodHandle {
        ref_kind: u8,
        member_tag: u8,
        owner: String,
        name: NameId,
        desc: String,
        distinct_sym: Option<SymId>,
    },
    Dynamic {
        name: NameId,
        bsm_key: Box<BsmKey>,
        desc: String,
    },
}

/// Deduplication key for a `BootstrapMethods` attribute entry (`PoolConstant.Dynamic.BsmKey`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct BsmKey {
    pub(crate) bsm_kind: u8,
    pub(crate) bsm_member_tag: u8,
    pub(crate) bsm_owner: String,
    pub(crate) bsm_name: NameId,
    pub(crate) bsm_desc: String,
    pub(crate) static_args: Vec<BsmArgKey>,
}

/// Concrete `BootstrapMethods` table entry in insertion order.
#[derive(Debug, Clone)]
pub(crate) struct BsmEntry {
    pub(crate) bsm_kind: u8,
    pub(crate) bsm_sym: SymId,
    pub(crate) static_args: Vec<LoadableConstant>,
}

/// Canonical deduplication key for constant pool entries (`PoolConstant.poolKey`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PoolKey {
    Utf8(Vec<u8>),
    Integer(i32),
    Float(u32),
    Long(i64),
    Double(u64),
    String(Vec<u8>),
    Class(String),
    FieldRef {
        owner: String,
        name: NameId,
        desc: String,
    },
    MethodRef {
        owner: String,
        name: NameId,
        desc: String,
        distinct_sym: Option<SymId>,
    },
    InterfaceMethodRef {
        owner: String,
        name: NameId,
        desc: String,
        distinct_sym: Option<SymId>,
    },
    NameAndType {
        name: NameId,
        desc: String,
    },
    MethodHandle {
        ref_kind: u8,
        member_tag: u8,
        owner: String,
        name: NameId,
        desc: String,
        distinct_sym: Option<SymId>,
    },
    MethodType(String),
    Dynamic {
        name: NameId,
        bsm_key: BsmKey,
        desc: String,
    },
    InvokeDynamic {
        name: NameId,
        bsm_key: BsmKey,
        desc: String,
    },
    Module(NameId),
    Package(String),
}

/// Queued pool item waiting to be serialized into `poolbuf` in exact javac FIFO order.
#[derive(Debug, Clone)]
enum PendingPoolItem {
    Utf8(Vec<u8>),
    Integer(i32),
    Float(f32),
    Long(i64),
    Double(f64),
    String(Vec<u8>),
    Class {
        internal_name: String,
        csym: Option<SymId>,
    },
    MemberRef {
        tag: u8,
        owner_sym: SymId,
        owner_name: String,
        name: NameId,
        desc: String,
        inners: Vec<SymId>,
    },
    NameAndType {
        name: NameId,
        desc: String,
        inners: Vec<SymId>,
    },
    MethodHandle {
        ref_kind: u8,
        sym: SymId,
    },
    MethodType {
        desc: String,
        inners: Vec<SymId>,
    },
    Dynamic {
        tag: u8,
        sym: SymId,
        name: NameId,
        desc: String,
        inners: Vec<SymId>,
        bsm_key: BsmKey,
        bsm_entry: BsmEntry,
    },
    Module(NameId),
    Package(String),
}

/// Error returned if constant pool exceeds JVM classfile limits.
#[derive(Debug, Clone)]
pub(crate) enum PoolError {
    PoolOverflow,
    StringOverflow(String),
}

/// Constant pool writer (`com.sun.tools.javac.jvm.PoolWriter`).
///
/// Uses an explicit FIFO `todo` queue matching `PoolWriter.WriteablePoolHelper` so
/// constant pool indices are assigned in exact 1:1 javac order.
#[derive(Debug, Clone)]
pub(crate) struct PoolWriter {
    keys_to_pos: HashMap<PoolKey, u16>,
    poolbuf: Vec<u8>,
    current_index: usize,
    todo: VecDeque<PendingPoolItem>,
    pub(crate) overflow_string: Option<String>,
    /// Inner classes referenced by this class, enclosing-first (`PoolWriter.innerClasses`).
    pub(crate) inner_classes: IndexSet<SymId>,
    /// Deduplicated `BootstrapMethods` entries in insertion order (`PoolWriter.bootstrapMethods`).
    bsm_map: HashMap<BsmKey, u16>,
    pub(crate) bootstrap_methods: Vec<BsmEntry>,
}

impl Default for PoolWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl PoolWriter {
    pub(crate) fn new() -> Self {
        Self {
            keys_to_pos: HashMap::with_capacity(64),
            poolbuf: Vec::with_capacity(0x1000),
            current_index: 1,
            todo: VecDeque::new(),
            overflow_string: None,
            inner_classes: IndexSet::new(),
            bsm_map: HashMap::new(),
            bootstrap_methods: Vec::new(),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.keys_to_pos.clear();
        self.poolbuf.clear();
        self.current_index = 1;
        self.todo.clear();
        self.overflow_string = None;
        self.inner_classes.clear();
        self.bsm_map.clear();
        self.bootstrap_methods.clear();
    }

    /// Number of constant pool slots (`constant_pool_count`).
    pub(crate) fn size(&self) -> usize {
        self.current_index
    }

    /// Raw serialized constant pool bytes (excluding the leading `u2 constant_pool_count`).
    pub(crate) fn pool_bytes(&self) -> &[u8] {
        &self.poolbuf
    }

    /// Write `constant_pool_count` and all pool entries to `out`.
    pub(crate) fn write_pool(&self, out: &mut Vec<u8>) -> Result<(), PoolError> {
        if let Some(ref s) = self.overflow_string {
            return Err(PoolError::StringOverflow(s.clone()));
        }
        let sz = self.size();
        if sz > MAX_ENTRIES {
            return Err(PoolError::PoolOverflow);
        }
        out.extend_from_slice(&(sz as u16).to_be_bytes());
        out.extend_from_slice(&self.poolbuf);
        Ok(())
    }

    /// Put a `NameId` as `CONSTANT_Utf8` (`PoolWriter.putName`).
    pub(crate) fn put_name(&mut self, ctx: &CompilerContext<'_>, name: NameId) -> u16 {
        let bytes = string_to_mutf8(ctx.names.as_str(name));
        self.put_utf8_bytes(ctx, bytes)
    }

    /// Put a UTF-8 string slice as `CONSTANT_Utf8`.
    pub(crate) fn put_utf8(&mut self, ctx: &CompilerContext<'_>, s: &str) -> u16 {
        let bytes = string_to_mutf8(s);
        self.put_utf8_bytes(ctx, bytes)
    }

    /// Put pre-encoded Modified UTF-8 bytes as `CONSTANT_Utf8`.
    pub(crate) fn put_utf8_bytes(&mut self, ctx: &CompilerContext<'_>, bytes: Vec<u8>) -> u16 {
        let key = PoolKey::Utf8(bytes.clone());
        self.write_if_needed(ctx, key, PendingPoolItem::Utf8(bytes), false)
    }

    /// Put a `ClassSymbol` as `CONSTANT_Class` (`PoolWriter.putClass(ClassSymbol)`).
    pub(crate) fn put_class(&mut self, ctx: &CompilerContext<'_>, csym: SymId) -> u16 {
        let ty = ctx.syms[csym].ty;
        self.put_class_type(ctx, ty)
    }

    /// Put a `TypeId` (class, type variable, or array) as `CONSTANT_Class` (`PoolWriter.putClass(Type)`).
    pub(crate) fn put_class_type(&mut self, ctx: &CompilerContext<'_>, ty: TypeId) -> u16 {
        let erased = erasure(ctx, ty);
        match ctx.types[erased].tag {
            TypeTag::Array => {
                let mut inner_refs = Vec::new();
                let mut desc = String::new();
                assemble_erased_sig(ctx, erased, &mut desc, &mut inner_refs);
                for c in inner_refs {
                    self.enter_inner(ctx, c);
                }
                let key = PoolKey::Class(desc.clone());
                self.write_if_needed(
                    ctx,
                    key,
                    PendingPoolItem::Class {
                        internal_name: desc,
                        csym: None,
                    },
                    false,
                )
            }
            _ => {
                let csym = ctx.types[erased]
                    .tsym
                    .unwrap_or_else(|| ctx.types[ctx.symtab.object_type].tsym.unwrap());
                let flat = class_flat_name(ctx, csym);
                let internal = internalize(ctx.names.as_str(flat));
                let key = PoolKey::Class(internal.clone());
                self.write_if_needed(
                    ctx,
                    key,
                    PendingPoolItem::Class {
                        internal_name: internal,
                        csym: Some(csym),
                    },
                    false,
                )
            }
        }
    }

    /// Put a synthetic erased array type `[...<elem>` as `CONSTANT_Class`.
    pub(crate) fn put_class_array_type(
        &mut self,
        ctx: &CompilerContext<'_>,
        dims: u8,
        elem: TypeId,
    ) -> u16 {
        let mut inner_refs = Vec::new();
        let mut desc = String::with_capacity(usize::from(dims) + 32);
        for _ in 0..dims {
            desc.push('[');
        }
        assemble_erased_sig(ctx, erasure(ctx, elem), &mut desc, &mut inner_refs);
        for c in inner_refs {
            self.enter_inner(ctx, c);
        }
        let key = PoolKey::Class(desc.clone());
        self.write_if_needed(
            ctx,
            key,
            PendingPoolItem::Class {
                internal_name: desc,
                csym: None,
            },
            false,
        )
    }

    /// Put an internal class name directly as `CONSTANT_Class`.
    pub(crate) fn put_class_name(&mut self, ctx: &CompilerContext<'_>, internal_name: &str) -> u16 {
        let s = internal_name.to_owned();
        let key = PoolKey::Class(s.clone());
        self.write_if_needed(
            ctx,
            key,
            PendingPoolItem::Class {
                internal_name: s,
                csym: None,
            },
            false,
        )
    }

    /// Put a field or method reference (`PoolWriter.putMember`).
    pub(crate) fn put_member_ref(&mut self, ctx: &CompilerContext<'_>, sym: SymId) -> u16 {
        let (tag, owner_sym, owner_name, name, desc, inners) = member_ref_parts(ctx, sym);
        let key = match tag {
            CONSTANT_FIELDREF => PoolKey::FieldRef {
                owner: owner_name.clone(),
                name,
                desc: desc.clone(),
            },
            CONSTANT_INTERFACEMETHODREF => PoolKey::InterfaceMethodRef {
                owner: owner_name.clone(),
                name,
                desc: desc.clone(),
                distinct_sym: is_anonymous_interface_member(ctx, sym).then_some(sym),
            },
            _ => PoolKey::MethodRef {
                owner: owner_name.clone(),
                name,
                desc: desc.clone(),
                distinct_sym: ((ctx.syms[sym].flags & crate::code::flags::HYPOTHETICAL) != 0)
                    .then_some(sym),
            },
        };
        self.write_if_needed(
            ctx,
            key,
            PendingPoolItem::MemberRef {
                tag,
                owner_sym,
                owner_name,
                name,
                desc,
                inners,
            },
            false,
        )
    }

    /// Put a `CONSTANT_NameAndType` for a symbol (`PoolWriter.putNameAndType`).
    pub(crate) fn put_name_and_type(&mut self, ctx: &CompilerContext<'_>, sym: SymId) -> u16 {
        let name = ctx.syms[sym].name;
        let mut inners = Vec::new();
        let desc = symbol_descriptor(ctx, sym, &mut inners);
        self.put_name_and_type_with_inners(ctx, name, desc, inners)
    }

    /// Put a `CONSTANT_NameAndType` from a `NameId` and descriptor string.
    pub(crate) fn put_name_and_type_raw(
        &mut self,
        ctx: &CompilerContext<'_>,
        name: NameId,
        desc: String,
    ) -> u16 {
        self.put_name_and_type_with_inners(ctx, name, desc, Vec::new())
    }

    fn put_name_and_type_with_inners(
        &mut self,
        ctx: &CompilerContext<'_>,
        name: NameId,
        desc: String,
        inners: Vec<SymId>,
    ) -> u16 {
        let key = PoolKey::NameAndType {
            name,
            desc: desc.clone(),
        };
        self.write_if_needed(
            ctx,
            key,
            PendingPoolItem::NameAndType { name, desc, inners },
            false,
        )
    }

    /// Put a field or method descriptor for a `TypeId` (`PoolWriter.putDescriptor(Type)`).
    pub(crate) fn put_descriptor_type(&mut self, ctx: &CompilerContext<'_>, ty: TypeId) -> u16 {
        let mut inner_refs = Vec::new();
        let mut desc = String::new();
        assemble_erased_sig(ctx, ty, &mut desc, &mut inner_refs);
        for c in inner_refs {
            self.enter_inner(ctx, c);
        }
        self.put_utf8(ctx, &desc)
    }

    /// Put a field or method descriptor for a `SymId` (`PoolWriter.putDescriptor(Symbol)`).
    pub(crate) fn put_descriptor_sym(&mut self, ctx: &CompilerContext<'_>, sym: SymId) -> u16 {
        let desc = self.symbol_descriptor_string(ctx, sym);
        self.put_utf8(ctx, &desc)
    }

    /// Put a generic `Signature` attribute string (`PoolWriter.putSignature`).
    pub(crate) fn put_signature(&mut self, ctx: &CompilerContext<'_>, sym: SymId) -> u16 {
        let mut inner_refs = Vec::new();
        let sig = if ctx.syms[sym].kind == Kind::Typ {
            class_sig(ctx, ctx.syms[sym].ty, &mut inner_refs)
        } else {
            type_sig(ctx, ctx.syms[sym].ty, &mut inner_refs)
        };
        for c in inner_refs {
            self.enter_inner(ctx, c);
        }
        self.put_utf8(ctx, &sig)
    }

    /// Put a primitive/string `ConstValue` into the constant pool (`PoolWriter.putConstant(Object)`).
    pub(crate) fn put_constant(&mut self, ctx: &CompilerContext<'_>, val: &ConstValue) -> u16 {
        let lc = LoadableConstant::from_const_value(val);
        self.put_loadable(ctx, &lc)
    }

    /// Put a `LoadableConstant` into the constant pool (`PoolWriter.putConstant(LoadableConstant)`).
    pub(crate) fn put_loadable(&mut self, ctx: &CompilerContext<'_>, c: &LoadableConstant) -> u16 {
        match c {
            LoadableConstant::Int(v) => self.write_if_needed(
                ctx,
                PoolKey::Integer(*v),
                PendingPoolItem::Integer(*v),
                false,
            ),
            LoadableConstant::Float(v) => self.write_if_needed(
                ctx,
                PoolKey::Float(float_to_java_bits(*v)),
                PendingPoolItem::Float(*v),
                false,
            ),
            LoadableConstant::Long(v) => {
                self.write_if_needed(ctx, PoolKey::Long(*v), PendingPoolItem::Long(*v), true)
            }
            LoadableConstant::Double(v) => self.write_if_needed(
                ctx,
                PoolKey::Double(double_to_java_bits(*v)),
                PendingPoolItem::Double(*v),
                true,
            ),
            LoadableConstant::String(s) => {
                let bytes = string_to_mutf8(s);
                let key = PoolKey::String(bytes.clone());
                self.write_if_needed(ctx, key, PendingPoolItem::String(bytes), false)
            }
            LoadableConstant::Utf16(units) => {
                let bytes = utf16_to_mutf8(units);
                let key = PoolKey::String(bytes.clone());
                self.write_if_needed(ctx, key, PendingPoolItem::String(bytes), false)
            }
            LoadableConstant::Class(ty) => self.put_class_type(ctx, *ty),
            LoadableConstant::MethodType(ty) => self.put_method_type(ctx, *ty),
            LoadableConstant::MethodHandle { kind, sym } => {
                self.put_method_handle(ctx, *kind, *sym)
            }
            LoadableConstant::Dynamic(sym) => self.put_dynamic(ctx, *sym),
        }
    }

    /// Put a `CONSTANT_MethodType` entry (`PoolWriter.putConstant(MethodType)`).
    pub(crate) fn put_method_type(&mut self, ctx: &CompilerContext<'_>, ty: TypeId) -> u16 {
        let mut inner_refs = Vec::new();
        let mut desc = String::new();
        assemble_erased_sig(ctx, ty, &mut desc, &mut inner_refs);
        let key = PoolKey::MethodType(desc.clone());
        self.write_if_needed(
            ctx,
            key,
            PendingPoolItem::MethodType {
                desc,
                inners: inner_refs,
            },
            false,
        )
    }

    /// Put a `CONSTANT_MethodHandle` entry (`PoolWriter.putConstant(MethodHandleSymbol)`).
    pub(crate) fn put_method_handle(
        &mut self,
        ctx: &CompilerContext<'_>,
        ref_kind: u8,
        sym: SymId,
    ) -> u16 {
        let (member_tag, _owner_sym, owner, name, desc, _inners) = member_ref_parts(ctx, sym);
        let key = PoolKey::MethodHandle {
            ref_kind,
            member_tag,
            owner,
            name,
            desc,
            distinct_sym: is_anonymous_interface_member(ctx, sym).then_some(sym),
        };
        self.write_if_needed(
            ctx,
            key,
            PendingPoolItem::MethodHandle { ref_kind, sym },
            false,
        )
    }

    /// Put a `CONSTANT_Dynamic` entry for a `DynamicVarSymbol` (`PoolWriter.putDynamic`).
    pub(crate) fn put_dynamic(&mut self, ctx: &CompilerContext<'_>, sym: SymId) -> u16 {
        self.put_dynamic_common(ctx, sym, CONSTANT_DYNAMIC)
    }

    /// Put a `CONSTANT_InvokeDynamic` entry for a `DynamicMethodSymbol` (`PoolWriter.putDynamic`).
    pub(crate) fn put_invoke_dynamic(&mut self, ctx: &CompilerContext<'_>, sym: SymId) -> u16 {
        self.put_dynamic_common(ctx, sym, CONSTANT_INVOKEDYNAMIC)
    }

    fn put_dynamic_common(&mut self, ctx: &CompilerContext<'_>, sym: SymId, tag: u8) -> u16 {
        let name = ctx.syms[sym].name;
        let mut inners = Vec::new();
        let desc = symbol_descriptor(ctx, sym, &mut inners);
        let meta = match &ctx.syms[sym].detail {
            SymKind::Method(m) => m
                .dynamic
                .as_ref()
                .expect("DynamicMethodSymbol missing dynamic meta"),
            SymKind::Var(v) => v
                .dynamic
                .as_ref()
                .expect("DynamicVarSymbol missing dynamic meta"),
            _ => panic!("put_dynamic called on non-dynamic symbol {sym:?}"),
        };
        let static_args: Vec<LoadableConstant> = meta
            .static_args
            .iter()
            .map(LoadableConstant::from_bsm_arg)
            .collect();
        let bsm_key = build_bsm_key(ctx, meta.bsm_kind, meta.bsm, &static_args);
        let bsm_entry = BsmEntry {
            bsm_kind: meta.bsm_kind,
            bsm_sym: meta.bsm,
            static_args,
        };
        let key = if tag == CONSTANT_INVOKEDYNAMIC {
            PoolKey::InvokeDynamic {
                name,
                bsm_key: bsm_key.clone(),
                desc: desc.clone(),
            }
        } else {
            PoolKey::Dynamic {
                name,
                bsm_key: bsm_key.clone(),
                desc: desc.clone(),
            }
        };
        self.write_if_needed(
            ctx,
            key,
            PendingPoolItem::Dynamic {
                tag,
                sym,
                name,
                desc,
                inners,
                bsm_key,
                bsm_entry,
            },
            false,
        )
    }

    /// Put a `CONSTANT_Module` entry (`PoolWriter.putModule`).
    pub(crate) fn put_module(&mut self, ctx: &CompilerContext<'_>, msym: SymId) -> u16 {
        let name = ctx.syms[msym].name;
        self.write_if_needed(
            ctx,
            PoolKey::Module(name),
            PendingPoolItem::Module(name),
            false,
        )
    }

    /// Put a `CONSTANT_Package` entry (`PoolWriter.putPackage`).
    pub(crate) fn put_package(&mut self, ctx: &CompilerContext<'_>, psym: SymId) -> u16 {
        let fullname = match &ctx.syms[psym].detail {
            SymKind::Package(p) => p.fullname,
            _ => ctx.syms[psym].name,
        };
        let internal = internalize(ctx.names.as_str(fullname));
        let key = PoolKey::Package(internal.clone());
        self.write_if_needed(ctx, key, PendingPoolItem::Package(internal), false)
    }

    /// Record an inner class in `inner_classes` enclosing-first (`PoolWriter.enterInner`).
    pub(crate) fn enter_inner(&mut self, ctx: &CompilerContext<'_>, csym: SymId) {
        if let Some(owner) = ctx.syms[csym].owner
            && let Some(encl) = encl_class(ctx, owner)
            && !self.inner_classes.contains(&csym)
        {
            self.enter_inner(ctx, encl);
            self.inner_classes.insert(csym);
        }
    }

    fn make_bootstrap_entry(&mut self, bsm_key: BsmKey, entry: BsmEntry) -> u16 {
        if let Some(&idx) = self.bsm_map.get(&bsm_key) {
            return idx;
        }
        let idx = u16::try_from(self.bootstrap_methods.len()).expect("BootstrapMethods overflow");
        self.bootstrap_methods.push(entry);
        self.bsm_map.insert(bsm_key, idx);
        idx
    }

    fn write_if_needed(
        &mut self,
        ctx: &CompilerContext<'_>,
        key: PoolKey,
        item: PendingPoolItem,
        two_slots: bool,
    ) -> u16 {
        if let Some(&idx) = self.keys_to_pos.get(&key) {
            return idx;
        }
        let idx = self.current_index;
        self.current_index += if two_slots { 2 } else { 1 };
        let idx_u16 = idx as u16;
        self.keys_to_pos.insert(key, idx_u16);
        let first = self.todo.is_empty();
        self.todo.push_back(item);
        if first {
            while let Some(front) = self.todo.front().cloned() {
                self.write_constant(ctx, front);
                self.todo.pop_front();
            }
        }
        idx_u16
    }

    fn write_constant(&mut self, ctx: &CompilerContext<'_>, item: PendingPoolItem) {
        match item {
            PendingPoolItem::Utf8(bytes) => {
                self.poolbuf.push(CONSTANT_UTF8);
                self.poolbuf
                    .extend_from_slice(&(bytes.len() as u16).to_be_bytes());
                self.poolbuf.extend_from_slice(&bytes);
                if self.overflow_string.is_none() && bytes.len() > MAX_STRING_LENGTH {
                    self.overflow_string = Some(String::from_utf8_lossy(&bytes).into_owned());
                }
            }
            PendingPoolItem::Integer(v) => {
                self.poolbuf.push(CONSTANT_INTEGER);
                self.poolbuf.extend_from_slice(&v.to_be_bytes());
            }
            PendingPoolItem::Float(v) => {
                self.poolbuf.push(CONSTANT_FLOAT);
                self.poolbuf
                    .extend_from_slice(&float_to_java_bits(v).to_be_bytes());
            }
            PendingPoolItem::Long(v) => {
                self.poolbuf.push(CONSTANT_LONG);
                self.poolbuf.extend_from_slice(&v.to_be_bytes());
            }
            PendingPoolItem::Double(v) => {
                self.poolbuf.push(CONSTANT_DOUBLE);
                self.poolbuf
                    .extend_from_slice(&double_to_java_bits(v).to_be_bytes());
            }
            PendingPoolItem::String(bytes) => {
                let utf_idx = self.put_utf8_bytes(ctx, bytes);
                self.poolbuf.push(CONSTANT_STRING);
                self.poolbuf.extend_from_slice(&utf_idx.to_be_bytes());
            }
            PendingPoolItem::Class {
                internal_name,
                csym,
            } => {
                let name_idx = self.put_utf8(ctx, &internal_name);
                self.poolbuf.push(CONSTANT_CLASS);
                self.poolbuf.extend_from_slice(&name_idx.to_be_bytes());
                if let Some(c) = csym {
                    self.enter_inner(ctx, c);
                }
            }
            PendingPoolItem::MemberRef {
                tag,
                owner_sym,
                owner_name: _,
                name,
                desc,
                inners,
            } => {
                let class_idx = self.put_class(ctx, owner_sym);
                let nat_idx = self.put_name_and_type_with_inners(ctx, name, desc, inners);
                self.poolbuf.push(tag);
                self.poolbuf.extend_from_slice(&class_idx.to_be_bytes());
                self.poolbuf.extend_from_slice(&nat_idx.to_be_bytes());
            }
            PendingPoolItem::NameAndType { name, desc, inners } => {
                let name_idx = self.put_name(ctx, name);
                for c in inners {
                    self.enter_inner(ctx, c);
                }
                let desc_idx = self.put_utf8(ctx, &desc);
                self.poolbuf.push(CONSTANT_NAMEANDTYPE);
                self.poolbuf.extend_from_slice(&name_idx.to_be_bytes());
                self.poolbuf.extend_from_slice(&desc_idx.to_be_bytes());
            }
            PendingPoolItem::MethodHandle { ref_kind, sym } => {
                let member_idx = self.put_member_ref(ctx, sym);
                self.poolbuf.push(CONSTANT_METHODHANDLE);
                self.poolbuf.push(ref_kind);
                self.poolbuf.extend_from_slice(&member_idx.to_be_bytes());
            }
            PendingPoolItem::MethodType { desc, inners } => {
                for c in inners {
                    self.enter_inner(ctx, c);
                }
                let desc_idx = self.put_utf8(ctx, &desc);
                self.poolbuf.push(CONSTANT_METHODTYPE);
                self.poolbuf.extend_from_slice(&desc_idx.to_be_bytes());
            }
            PendingPoolItem::Dynamic {
                tag,
                sym: _,
                name,
                desc,
                inners,
                bsm_key,
                bsm_entry,
            } => {
                let bsm_idx = self.make_bootstrap_entry(bsm_key, bsm_entry);
                let nat_idx = self.put_name_and_type_with_inners(ctx, name, desc, inners);
                self.poolbuf.push(tag);
                self.poolbuf.extend_from_slice(&bsm_idx.to_be_bytes());
                self.poolbuf.extend_from_slice(&nat_idx.to_be_bytes());
            }
            PendingPoolItem::Module(name) => {
                let name_idx = self.put_name(ctx, name);
                self.poolbuf.push(CONSTANT_MODULE);
                self.poolbuf.extend_from_slice(&name_idx.to_be_bytes());
            }
            PendingPoolItem::Package(internal_name) => {
                let name_idx = self.put_utf8(ctx, &internal_name);
                self.poolbuf.push(CONSTANT_PACKAGE);
                self.poolbuf.extend_from_slice(&name_idx.to_be_bytes());
            }
        }
    }

    fn symbol_descriptor_string(&mut self, ctx: &CompilerContext<'_>, sym: SymId) -> String {
        let mut inner_refs = Vec::new();
        let desc = symbol_descriptor(ctx, sym, &mut inner_refs);
        for c in inner_refs {
            self.enter_inner(ctx, c);
        }
        desc
    }
}

// ---------------------------------------------------------------------------
// Self-contained JVM descriptor / erasure / signature / symbol helpers
// ---------------------------------------------------------------------------

/// Return enclosing `ClassSymbol` starting from `sym` (returns `Some(sym)` if `sym` is a class).
pub(crate) fn encl_class(ctx: &CompilerContext<'_>, mut sym: SymId) -> Option<SymId> {
    loop {
        if ctx.syms[sym].kind == Kind::Typ && matches!(ctx.syms[sym].detail, SymKind::Class(_)) {
            return Some(sym);
        }
        match ctx.syms[sym].owner {
            Some(owner) => sym = owner,
            None => return None,
        }
    }
}

/// Return the JVM `flatname` of a class symbol (`ClassSymbol.flatName()`).
pub(crate) fn class_flat_name(ctx: &CompilerContext<'_>, csym: SymId) -> NameId {
    match &ctx.syms[csym].detail {
        SymKind::Class(c) => c.flatname,
        _ => ctx.syms[csym].name,
    }
}

/// Return JVM internal name (`/`-separated) for a class symbol (or erased array descriptor for
/// array-qualified synthetic class symbols created by `Gen.binaryQualifier`).
pub(crate) fn class_internal_name(ctx: &CompilerContext<'_>, csym: SymId) -> String {
    let ty = erasure(ctx, ctx.syms[csym].ty);
    if ctx.types[ty].tag == TypeTag::Array {
        let mut desc = String::new();
        assemble_erased_sig(ctx, ty, &mut desc, &mut Vec::new());
        return desc;
    }
    let flat = class_flat_name(ctx, csym);
    internalize(ctx.names.as_str(flat))
}

/// If `sym` is a constructor of a non-static member inner class whose erased type does not yet
/// include the synthetic enclosing instance parameter (either because the owning class is in
/// another compilation unit not yet lowered, or because `ClassReader` stripped it on load),
/// return the erased enclosing class type (`Symbol.externalType`).
pub(crate) fn ctor_implicit_outer_this(ctx: &CompilerContext<'_>, sym: SymId) -> Option<TypeId> {
    let data = &ctx.syms[sym];
    if data.kind != Kind::Mth || data.name != ctx.names.init {
        return None;
    }
    if let SymKind::Method(ref m) = data.detail
        && !m.extra_params.is_empty()
    {
        return None;
    }
    let owner = data.owner?;
    let owner_data = &ctx.syms[owner];
    if owner_data.name == ctx.names.empty
        || (owner_data.flags
            & (crate::code::flags::STATIC
                | crate::code::flags::INTERFACE
                | crate::code::flags::ENUM
                | crate::code::flags::RECORD
                | crate::code::flags::NOOUTERTHIS))
            != 0
    {
        return None;
    }
    let encl = owner_data.owner?;
    if ctx.syms[encl].kind == Kind::Typ && matches!(ctx.syms[encl].detail, SymKind::Class(_)) {
        Some(erasure(ctx, ctx.syms[encl].ty))
    } else {
        None
    }
}

/// Compute the JVM `REF_*` kind for a method/field symbol handle (`MethodSymbol.asHandle`).
pub(crate) fn method_handle_kind(ctx: &CompilerContext<'_>, sym: SymId) -> u8 {
    let data = &ctx.syms[sym];
    if data.kind == Kind::Var {
        return if data.is_static() {
            REF_GETSTATIC
        } else {
            REF_GETFIELD
        };
    }
    if data.is_static() {
        REF_INVOKESTATIC
    } else if data.is_constructor(ctx.names.init) {
        REF_NEWINVOKESPECIAL
    } else if let Some(owner) = data.owner
        && ctx.syms[owner].is_interface()
    {
        REF_INVOKEINTERFACE
    } else {
        REF_INVOKEVIRTUAL
    }
}

/// Helper for `REF_PUTFIELD` / `REF_PUTSTATIC` when needed.
pub(crate) fn field_put_handle_kind(ctx: &CompilerContext<'_>, sym: SymId) -> u8 {
    if ctx.syms[sym].is_static() {
        REF_PUTSTATIC
    } else {
        REF_PUTFIELD
    }
}

fn member_ref_parts(
    ctx: &CompilerContext<'_>,
    sym: SymId,
) -> (u8, SymId, String, NameId, String, Vec<SymId>) {
    let data = &ctx.syms[sym];
    let owner_sym = data
        .owner
        .and_then(|o| encl_class(ctx, o))
        .unwrap_or_else(|| ctx.types[ctx.symtab.object_type].tsym.unwrap());
    let tag = if data.kind == Kind::Var {
        CONSTANT_FIELDREF
    } else if ctx.syms[owner_sym].is_interface() {
        CONSTANT_INTERFACEMETHODREF
    } else {
        CONSTANT_METHODREF
    };
    let owner_name = class_internal_name(ctx, owner_sym);
    let mut inners = Vec::new();
    let desc = symbol_descriptor(ctx, sym, &mut inners);
    (tag, owner_sym, owner_name, data.name, desc, inners)
}

fn build_bsm_key(
    ctx: &CompilerContext<'_>,
    bsm_kind: u8,
    bsm_sym: SymId,
    static_args: &[LoadableConstant],
) -> BsmKey {
    let (bsm_member_tag, _owner_sym, bsm_owner, bsm_name, bsm_desc, _) =
        member_ref_parts(ctx, bsm_sym);
    let args = static_args.iter().map(|a| bsm_arg_key(ctx, a)).collect();
    BsmKey {
        bsm_kind,
        bsm_member_tag,
        bsm_owner,
        bsm_name,
        bsm_desc,
        static_args: args,
    }
}

fn bsm_arg_key(ctx: &CompilerContext<'_>, arg: &LoadableConstant) -> BsmArgKey {
    match arg {
        LoadableConstant::Int(v) => BsmArgKey::Int(*v),
        LoadableConstant::Float(v) => BsmArgKey::Float(float_to_java_bits(*v)),
        LoadableConstant::Long(v) => BsmArgKey::Long(*v),
        LoadableConstant::Double(v) => BsmArgKey::Double(double_to_java_bits(*v)),
        LoadableConstant::String(s) => BsmArgKey::String(string_to_mutf8(s)),
        LoadableConstant::Utf16(u) => BsmArgKey::String(utf16_to_mutf8(u)),
        LoadableConstant::Class(ty) => {
            let erased = erasure(ctx, *ty);
            let name = match ctx.types[erased].tag {
                TypeTag::Array => {
                    let mut s = String::new();
                    assemble_erased_sig(ctx, erased, &mut s, &mut Vec::new());
                    s
                }
                _ => {
                    let csym = ctx.types[erased]
                        .tsym
                        .unwrap_or_else(|| ctx.types[ctx.symtab.object_type].tsym.unwrap());
                    class_internal_name(ctx, csym)
                }
            };
            BsmArgKey::Class(name)
        }
        LoadableConstant::MethodType(ty) => {
            let mut s = String::new();
            assemble_erased_sig(ctx, *ty, &mut s, &mut Vec::new());
            BsmArgKey::MethodType(s)
        }
        LoadableConstant::MethodHandle { kind, sym } => {
            let (member_tag, _o, owner, name, desc, _) = member_ref_parts(ctx, *sym);
            BsmArgKey::MethodHandle {
                ref_kind: *kind,
                member_tag,
                owner,
                name,
                desc,
                distinct_sym: is_anonymous_interface_member(ctx, *sym).then_some(*sym),
            }
        }
        LoadableConstant::Dynamic(sym) => {
            let name = ctx.syms[*sym].name;
            let desc = symbol_descriptor(ctx, *sym, &mut Vec::new());
            let meta = match &ctx.syms[*sym].detail {
                SymKind::Var(v) => v.dynamic.as_ref().expect("dynamic var missing meta"),
                SymKind::Method(m) => m.dynamic.as_ref().expect("dynamic method missing meta"),
                _ => panic!("unexpected dynamic arg symbol {sym:?}"),
            };
            let sargs: Vec<LoadableConstant> = meta
                .static_args
                .iter()
                .map(LoadableConstant::from_bsm_arg)
                .collect();
            let bsm_key = build_bsm_key(ctx, meta.bsm_kind, meta.bsm, &sargs);
            BsmArgKey::Dynamic {
                name,
                bsm_key: Box::new(bsm_key),
                desc,
            }
        }
    }
}

/// Returns true when `sym` is a synthetic anonymous `MethodSymbol` created for a `java.lang.Object`
/// method referenced via an interface that does not declare it (`Resolve.java:1931`).
/// In javac, those anonymous symbols inherit `PoolConstant.poolKey` = `this` (object identity),
/// so neither their `MethodHandle` nor their `InterfaceMethodref` deduplicates across call sites.
fn is_anonymous_interface_member(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
    if ctx.syms[sym].kind != Kind::Mth {
        return false;
    }
    let Some(owner) = ctx.syms[sym].owner else {
        return false;
    };
    if !ctx.syms[owner].is_interface() {
        return false;
    }
    let name = ctx.syms[sym].name;
    let desc = symbol_descriptor(ctx, sym, &mut Vec::new());
    // Must correspond to a `java.lang.Object` method.
    let Some(obj_sym) = ctx.types[ctx.symtab.object_type].tsym else {
        return false;
    };
    let in_object = if let SymKind::Class(c) = &ctx.syms[obj_sym].detail
        && let Some(scope) = c.members_field
    {
        ctx.scopes
            .get_symbols_by_name(scope, name)
            .iter()
            .any(|&m| {
                ctx.syms[m].kind == Kind::Mth && symbol_descriptor(ctx, m, &mut Vec::new()) == desc
            })
    } else {
        false
    };
    if !in_object {
        return false;
    }
    // Check whether `owner` or any superinterface declares a matching method.
    let mut stack = vec![owner];
    let mut visited = hashbrown::HashSet::new();
    while let Some(intf) = stack.pop() {
        if !visited.insert(intf) {
            continue;
        }
        if let SymKind::Class(c) = &ctx.syms[intf].detail
            && let Some(scope) = c.members_field
        {
            for m in ctx.scopes.get_symbols_by_name(scope, name) {
                if ctx.syms[m].kind == Kind::Mth
                    && symbol_descriptor(ctx, m, &mut Vec::new()) == desc
                {
                    return false;
                }
            }
        }
        let intf_ty = ctx.syms[intf].ty;
        if let TypeKind::Class(ct) = &ctx.types[intf_ty].kind
            && let Some(ref supers) = ct.interfaces_field
        {
            for &sup in supers {
                if let Some(stsym) = ctx.types[sup].tsym {
                    stack.push(stsym);
                }
            }
        }
    }
    true
}

/// Self-contained JVM type erasure (`Types.erasure`).
pub(crate) fn erasure(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    match &ctx.types[ty].kind {
        TypeKind::Primitive | TypeKind::Void | TypeKind::Bottom | TypeKind::NoType => ty,
        TypeKind::Uninitialized { qtype, .. } => erasure(ctx, *qtype),
        TypeKind::Class(c) => {
            if c.is_intersection {
                if let Some(csym) = ctx.types[ty].tsym
                    && let Some(erased) = ctx.syms[csym].erasure_field
                {
                    return erasure(ctx, erased);
                }
                if let Some(sup) = c.supertype_field {
                    let is_obj = ctx.types[sup].tsym == ctx.types[ctx.symtab.object_type].tsym;
                    if !is_obj
                        || c.interfaces_field
                            .as_ref()
                            .is_none_or(|ifaces| ifaces.is_empty())
                    {
                        return erasure(ctx, sup);
                    }
                }
                if let Some(ref ifaces) = c.interfaces_field
                    && let Some(&first) = ifaces.first()
                {
                    return erasure(ctx, first);
                }
                return ctx.symtab.object_type;
            }
            if c.is_union {
                if let Some(tsym) = ctx.types[ty].tsym {
                    let lub_ty = ctx.syms[tsym].ty;
                    if lub_ty != ty {
                        return erasure(ctx, lub_ty);
                    }
                }
                if let Some(sup) = c.supertype_field {
                    return erasure(ctx, sup);
                }
                return ctx.symtab.throwable_type;
            }
            if let Some(csym) = ctx.types[ty].tsym {
                if let Some(erased) = ctx.syms[csym].erasure_field {
                    return erased;
                }
                return ctx.syms[csym].ty;
            }
            ty
        }
        TypeKind::TypeVar { bound, .. } | TypeKind::Captured { bound, .. } => match bound {
            Some(b) => erasure(ctx, *b),
            None => ctx.symtab.object_type,
        },
        TypeKind::Wildcard {
            ty: inner,
            kind,
            bound,
        } => match kind {
            BoundKind::Extends => erasure(ctx, *inner),
            BoundKind::Super | BoundKind::Unbound => match bound {
                Some(b) => erasure(ctx, *b),
                None => ctx.symtab.object_type,
            },
        },
        TypeKind::ForAll { qtype, .. } => erasure(ctx, *qtype),
        TypeKind::UndetVar(u) => match u.inst {
            Some(inst) => erasure(ctx, inst),
            None => erasure(ctx, u.qtype),
        },
        TypeKind::Array { .. } | TypeKind::Method(_) => ty,
        TypeKind::Error { .. }
        | TypeKind::Deferred { .. }
        | TypeKind::Package
        | TypeKind::Module => ctx.symtab.object_type,
    }
}

/// Compute erased JVM descriptor for a field or method symbol.
pub(crate) fn symbol_descriptor(
    ctx: &CompilerContext<'_>,
    sym: SymId,
    inner_refs: &mut Vec<SymId>,
) -> String {
    let data = &ctx.syms[sym];
    if data.kind == Kind::Mth {
        let mut ty = data.erasure_field.unwrap_or(data.ty);
        if let TypeKind::ForAll { qtype, .. } = ctx.types[ty].kind {
            ty = qtype;
        }
        let mut out = String::new();
        out.push('(');
        if let Some(outer_ty) = ctor_implicit_outer_this(ctx, sym) {
            assemble_erased_sig(ctx, outer_ty, &mut out, inner_refs);
        }
        if let TypeKind::Method(ref mt) = ctx.types[ty].kind {
            for &arg in &mt.argtypes {
                assemble_erased_sig(ctx, arg, &mut out, inner_refs);
            }
            out.push(')');
            assemble_erased_sig(ctx, mt.restype, &mut out, inner_refs);
        } else {
            out.push_str(")V");
        }
        out
    } else {
        let mut out = String::new();
        assemble_erased_sig(ctx, data.ty, &mut out, inner_refs);
        out
    }
}

/// Assemble an erased JVM field/method descriptor string.
pub(crate) fn assemble_erased_sig(
    ctx: &CompilerContext<'_>,
    ty: TypeId,
    out: &mut String,
    inner_refs: &mut Vec<SymId>,
) {
    let e = erasure(ctx, ty);
    match ctx.types[e].tag {
        TypeTag::Byte => out.push('B'),
        TypeTag::Short => out.push('S'),
        TypeTag::Char => out.push('C'),
        TypeTag::Int => out.push('I'),
        TypeTag::Long => out.push('J'),
        TypeTag::Float => out.push('F'),
        TypeTag::Double => out.push('D'),
        TypeTag::Boolean => out.push('Z'),
        TypeTag::Void => out.push('V'),
        TypeTag::Array => {
            out.push('[');
            if let TypeKind::Array { elemtype } = ctx.types[e].kind {
                assemble_erased_sig(ctx, elemtype, out, inner_refs);
            }
        }
        TypeTag::Method => {
            if let TypeKind::Method(ref mt) = ctx.types[e].kind {
                out.push('(');
                for &arg in &mt.argtypes {
                    assemble_erased_sig(ctx, arg, out, inner_refs);
                }
                out.push(')');
                assemble_erased_sig(ctx, mt.restype, out, inner_refs);
            }
        }
        TypeTag::Class => {
            let csym = ctx.types[e]
                .tsym
                .unwrap_or_else(|| ctx.types[ctx.symtab.object_type].tsym.unwrap());
            inner_refs.push(csym);
            out.push('L');
            out.push_str(&class_internal_name(ctx, csym));
            out.push(';');
        }
        _ => {
            out.push_str("Ljava/lang/Object;");
        }
    }
}

/// Assemble a generic JVM type/method signature (`Types.SignatureGenerator.assembleSig`).
pub(crate) fn type_sig(
    ctx: &CompilerContext<'_>,
    ty: TypeId,
    inner_refs: &mut Vec<SymId>,
) -> String {
    let mut out = String::new();
    assemble_sig(ctx, ty, &mut out, inner_refs);
    out
}

/// Assemble a generic JVM class signature (`PoolWriter.classSig`).
pub(crate) fn class_sig(
    ctx: &CompilerContext<'_>,
    ty: TypeId,
    inner_refs: &mut Vec<SymId>,
) -> String {
    let mut out = String::new();
    if let TypeKind::Class(ref ct) = ctx.types[ty].kind {
        if !ct.typarams_field.is_empty() {
            assemble_params_sig(ctx, &ct.typarams_field, &mut out, inner_refs);
        }
        let sup = ct.supertype_field.unwrap_or(ctx.symtab.object_type);
        if ctx.types[sup].tag == TypeTag::Class {
            assemble_sig(ctx, sup, &mut out, inner_refs);
        } else {
            assemble_sig(ctx, ctx.symtab.object_type, &mut out, inner_refs);
        }
        if let Some(ref ifaces) = ct.interfaces_field {
            for &iface in ifaces {
                assemble_sig(ctx, iface, &mut out, inner_refs);
            }
        }
    }
    out
}

/// Check if a type/symbol requires a `Signature` attribute (`Types.hasGenericSignature` / `needsSignature`).
pub(crate) fn has_generic_signature(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    match &ctx.types[ty].kind {
        TypeKind::TypeVar { .. } | TypeKind::ForAll { .. } | TypeKind::Wildcard { .. } => true,
        TypeKind::Array { elemtype } => has_generic_signature(ctx, *elemtype),
        TypeKind::Class(ct) => {
            !ct.typarams_field.is_empty()
                || (ctx.types[ct.outer_field].tag == TypeTag::Class
                    && has_generic_signature(ctx, ct.outer_field))
        }
        TypeKind::Method(mt) => {
            mt.argtypes.iter().any(|&a| has_generic_signature(ctx, a))
                || has_generic_signature(ctx, mt.restype)
                || mt
                    .thrown
                    .iter()
                    .any(|&t| ctx.types[t].tag == TypeTag::TypeVar)
        }
        _ => false,
    }
}

/// Check if a class symbol requires a class-level `Signature` attribute (`ClassWriter.writeClassFile`).
pub(crate) fn class_needs_signature(ctx: &CompilerContext<'_>, csym: SymId) -> bool {
    let ty = ctx.syms[csym].ty;
    if let TypeKind::Class(ref ct) = ctx.types[ty].kind {
        if !ct.typarams_field.is_empty() {
            return true;
        }
        if let Some(sup) = ct.supertype_field
            && has_generic_signature(ctx, sup)
        {
            return true;
        }
        if let Some(ref ifaces) = ct.interfaces_field
            && ifaces.iter().any(|&i| has_generic_signature(ctx, i))
        {
            return true;
        }
    }
    false
}

fn assemble_sig(
    ctx: &CompilerContext<'_>,
    ty: TypeId,
    out: &mut String,
    inner_refs: &mut Vec<SymId>,
) {
    match ctx.types[ty].tag {
        TypeTag::Byte => out.push('B'),
        TypeTag::Short => out.push('S'),
        TypeTag::Char => out.push('C'),
        TypeTag::Int => out.push('I'),
        TypeTag::Long => out.push('J'),
        TypeTag::Float => out.push('F'),
        TypeTag::Double => out.push('D'),
        TypeTag::Boolean => out.push('Z'),
        TypeTag::Void => out.push('V'),
        TypeTag::UninitializedThis | TypeTag::UninitializedObject => {
            if let TypeKind::Uninitialized { qtype, .. } = ctx.types[ty].kind {
                let e = erasure(ctx, qtype);
                assemble_sig(ctx, e, out, inner_refs);
            }
        }
        TypeTag::Class => {
            out.push('L');
            assemble_class_sig(ctx, ty, out, inner_refs);
            out.push(';');
        }
        TypeTag::Array => {
            out.push('[');
            if let TypeKind::Array { elemtype } = ctx.types[ty].kind {
                assemble_sig(ctx, elemtype, out, inner_refs);
            }
        }
        TypeTag::Method => {
            if let TypeKind::Method(ref mt) = ctx.types[ty].kind {
                out.push('(');
                for &arg in &mt.argtypes {
                    assemble_sig(ctx, arg, out, inner_refs);
                }
                out.push(')');
                assemble_sig(ctx, mt.restype, out, inner_refs);
                if mt
                    .thrown
                    .iter()
                    .any(|&t| ctx.types[t].tag == TypeTag::TypeVar)
                {
                    for &th in &mt.thrown {
                        out.push('^');
                        assemble_sig(ctx, th, out, inner_refs);
                    }
                }
            }
        }
        TypeTag::Wildcard => {
            if let TypeKind::Wildcard {
                ty: inner, kind, ..
            } = ctx.types[ty].kind
            {
                match kind {
                    BoundKind::Super => {
                        out.push('-');
                        assemble_sig(ctx, inner, out, inner_refs);
                    }
                    BoundKind::Extends => {
                        out.push('+');
                        assemble_sig(ctx, inner, out, inner_refs);
                    }
                    BoundKind::Unbound => {
                        out.push('*');
                    }
                }
            }
        }
        TypeTag::TypeVar => {
            if let Some(tsym) = ctx.types[ty].tsym {
                out.push('T');
                out.push_str(ctx.names.as_str(ctx.syms[tsym].name));
                out.push(';');
            } else {
                out.push_str("Ljava/lang/Object;");
            }
        }
        TypeTag::ForAll => {
            if let TypeKind::ForAll { ref tvars, qtype } = ctx.types[ty].kind {
                assemble_params_sig(ctx, tvars, out, inner_refs);
                assemble_sig(ctx, qtype, out, inner_refs);
            }
        }
        _ => {
            out.push_str("Ljava/lang/Object;");
        }
    }
}

fn assemble_class_sig(
    ctx: &CompilerContext<'_>,
    ty: TypeId,
    out: &mut String,
    inner_refs: &mut Vec<SymId>,
) {
    let TypeKind::Class(ref ct) = ctx.types[ty].kind else {
        return;
    };
    let csym = ctx.types[ty]
        .tsym
        .unwrap_or_else(|| ctx.types[ctx.symtab.object_type].tsym.unwrap());
    inner_refs.push(csym);
    let outer = ct.outer_field;
    let outer_has_params = ctx.types[outer].tag == TypeTag::Class && has_all_params(ctx, outer);
    if outer_has_params {
        let is_local_or_anon = ctx.syms[csym]
            .owner
            .is_some_and(|o| ctx.syms[o].kind == Kind::Mth)
            || ctx.syms[csym].name == ctx.names.empty;
        if is_local_or_anon {
            let e_outer = erasure(ctx, outer);
            assemble_class_sig(ctx, e_outer, out, inner_refs);
            out.push('$');
            let flat = ctx.names.as_str(class_flat_name(ctx, csym));
            if let Some(encl) = ctx.syms[csym].owner.and_then(|o| encl_class(ctx, o)) {
                let encl_flat = ctx.names.as_str(class_flat_name(ctx, encl));
                if let Some(rest) = flat
                    .strip_prefix(encl_flat)
                    .and_then(|r| r.strip_prefix('$'))
                {
                    out.push_str(rest);
                } else {
                    out.push_str(ctx.names.as_str(ctx.syms[csym].name));
                }
            } else {
                out.push_str(ctx.names.as_str(ctx.syms[csym].name));
            }
        } else {
            assemble_class_sig(ctx, outer, out, inner_refs);
            out.push('.');
            out.push_str(ctx.names.as_str(ctx.syms[csym].name));
        }
    } else {
        out.push_str(&class_internal_name(ctx, csym));
    }
    if !ct.typarams_field.is_empty() {
        out.push('<');
        for &arg in &ct.typarams_field {
            assemble_sig(ctx, arg, out, inner_refs);
        }
        out.push('>');
    }
}

fn has_all_params(ctx: &CompilerContext<'_>, ty: TypeId) -> bool {
    if let TypeKind::Class(ref ct) = ctx.types[ty].kind {
        if !ct.typarams_field.is_empty() {
            return true;
        }
        if ctx.types[ct.outer_field].tag == TypeTag::Class {
            return has_all_params(ctx, ct.outer_field);
        }
    }
    false
}

fn assemble_params_sig(
    ctx: &CompilerContext<'_>,
    tvars: &[TypeId],
    out: &mut String,
    inner_refs: &mut Vec<SymId>,
) {
    out.push('<');
    for &tv in tvars {
        if let Some(tsym) = ctx.types[tv].tsym {
            out.push_str(ctx.names.as_str(ctx.syms[tsym].name));
        }
        let bounds = tvar_bounds(ctx, tv);
        if let Some(&first) = bounds.first()
            && let Some(bsym) = ctx.types[first].tsym
            && ctx.syms[bsym].is_interface()
        {
            out.push(':');
        }
        for b in bounds {
            out.push(':');
            assemble_sig(ctx, b, out, inner_refs);
        }
    }
    out.push('>');
}

fn tvar_bounds(ctx: &CompilerContext<'_>, tv: TypeId) -> Vec<TypeId> {
    let bound = match ctx.types[tv].kind {
        TypeKind::TypeVar { bound, .. } | TypeKind::Captured { bound, .. } => bound,
        _ => None,
    };
    let Some(b) = bound else {
        return vec![ctx.symtab.object_type];
    };
    if let TypeKind::Class(ref ct) = ctx.types[b].kind
        && ct.is_intersection
    {
        let mut res = Vec::new();
        let erased = erasure(ctx, tv);
        let erased_is_interface = ctx.types[erased]
            .tsym
            .is_some_and(|s| ctx.syms[s].is_interface());
        if !erased_is_interface && let Some(sup) = ct.supertype_field {
            res.push(sup);
        }
        if let Some(ref ifaces) = ct.interfaces_field {
            res.extend_from_slice(ifaces);
        }
        if res.is_empty() {
            res.push(ctx.symtab.object_type);
        }
        return res;
    }
    vec![b]
}
