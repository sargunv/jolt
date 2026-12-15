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
//! Rust port of OpenJDK javac 25.0.3 `jvm/Code.java`.

#![expect(dead_code, reason = "complete 1:1 javac Code.java API")]

use crate::code::{SymId, SymKind, TargetType, TypeCompound, TypeId, TypeKind, TypeTag, flags};
use crate::context::CompilerContext;
use crate::jvm::bytecodes::*;
use crate::jvm::class_file::{MAX_CODE, MAX_LOCALS, MAX_STACK};
use crate::jvm::pool_writer::{LoadableConstant, PoolWriter, class_internal_name, erasure};
use crate::util::{LineMap, NOPOS, Pos};

/// StackMapTable frame constants (JVMS §4.7.4).
pub(crate) const SAME_FRAME_SIZE: u8 = 64;
pub(crate) const SAME_LOCALS_1_STACK_ITEM_EXTENDED: u8 = 247;
pub(crate) const SAME_FRAME_EXTENDED: u8 = 251;
pub(crate) const FULL_FRAME: u8 = 255;
pub(crate) const MAX_LOCAL_LENGTH_DIFF: isize = 4;

/// Verification type tags (JVMS §4.7.4).
pub(crate) const ITEM_TOP: u8 = 0;
pub(crate) const ITEM_INTEGER: u8 = 1;
pub(crate) const ITEM_FLOAT: u8 = 2;
pub(crate) const ITEM_DOUBLE: u8 = 3;
pub(crate) const ITEM_LONG: u8 = 4;
pub(crate) const ITEM_NULL: u8 = 5;
pub(crate) const ITEM_UNINITIALIZED_THIS: u8 = 6;
pub(crate) const ITEM_OBJECT: u8 = 7;
pub(crate) const ITEM_UNINITIALIZED: u8 = 8;

/// Abstract JVM verification type used in `State` and `StackMapTable` frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VerificationType {
    Top,
    Int,
    Float,
    Double,
    Long,
    Null,
    UninitializedThis(TypeId),
    Object(TypeId),
    Array(u8, TypeId),
    Uninitialized(TypeId, u16),
}

impl VerificationType {
    pub(crate) fn from_type(ctx: &CompilerContext<'_>, ty: TypeId) -> Self {
        match ctx.types[ty].tag {
            TypeTag::UninitializedThis => {
                if let TypeKind::Uninitialized { qtype, .. } = ctx.types[ty].kind {
                    return Self::UninitializedThis(qtype);
                }
                return Self::UninitializedThis(ctx.symtab.object_type);
            }
            TypeTag::UninitializedObject => {
                if let TypeKind::Uninitialized { qtype, offset, .. } = ctx.types[ty].kind {
                    return Self::Uninitialized(qtype, offset as u16);
                }
                return Self::Uninitialized(ctx.symtab.object_type, 0);
            }
            _ => {}
        }
        let e = erasure(ctx, ty);
        match ctx.types[e].tag {
            TypeTag::Byte | TypeTag::Char | TypeTag::Short | TypeTag::Int | TypeTag::Boolean => {
                Self::Int
            }
            TypeTag::Float => Self::Float,
            TypeTag::Long => Self::Long,
            TypeTag::Double => Self::Double,
            TypeTag::Bot => Self::Null,
            TypeTag::Void => Self::Top,
            _ => Self::Object(e),
        }
    }

    pub(crate) fn width(self) -> usize {
        match self {
            Self::Long | Self::Double => 2,
            _ => 1,
        }
    }

    pub(crate) fn initialized_type(self) -> Self {
        match self {
            Self::UninitializedThis(t) | Self::Uninitialized(t, _) => Self::Object(t),
            other => other,
        }
    }

    pub(crate) fn same_verification_type(self, other: Self, ctx: &CompilerContext<'_>) -> bool {
        match (self, other) {
            (Self::Top, Self::Top)
            | (Self::Int, Self::Int)
            | (Self::Float, Self::Float)
            | (Self::Double, Self::Double)
            | (Self::Long, Self::Long)
            | (Self::Null, Self::Null)
            | (Self::UninitializedThis(_), Self::UninitializedThis(_)) => true,
            (Self::Uninitialized(_, o1), Self::Uninitialized(_, o2)) => o1 == o2,
            (Self::Object(t1), Self::Object(t2)) => same_erased_type(ctx, t1, t2),
            (Self::Array(d1, b1), Self::Array(d2, b2)) => d1 == d2 && same_erased_type(ctx, b1, b2),
            (Self::Array(d1, b1), Self::Object(t2)) | (Self::Object(t2), Self::Array(d1, b1)) => {
                decompose_array_type(ctx, t2)
                    .is_some_and(|(d2, b2)| d1 == d2 && same_erased_type(ctx, b1, b2))
            }
            _ => false,
        }
    }
}

/// Resolve a class type to its canonical symbol type (`tsym.ty`), which holds
/// `supertype_field` and `interfaces_field` (unlike cached `erasure_field` copies).
fn canonical_erased_class(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    let e = erasure(ctx, ty);
    if ctx.types[e].tag == TypeTag::Class
        && let Some(sym) = ctx.types[e].tsym
    {
        return ctx.syms[sym].ty;
    }
    e
}

fn decompose_array_type(ctx: &CompilerContext<'_>, ty: TypeId) -> Option<(u8, TypeId)> {
    let mut cur = erasure(ctx, ty);
    let mut dims: u8 = 0;
    while let TypeKind::Array { elemtype } = ctx.types[cur].kind {
        dims = dims.saturating_add(1);
        cur = erasure(ctx, elemtype);
    }
    if dims > 0 { Some((dims, cur)) } else { None }
}

fn decompose_array_vtype(ctx: &CompilerContext<'_>, vt: VerificationType) -> Option<(u8, TypeId)> {
    match vt {
        VerificationType::Array(d, b) => Some((d, erasure(ctx, b))),
        VerificationType::Object(t) => decompose_array_type(ctx, t),
        _ => None,
    }
}

fn same_erased_type(ctx: &CompilerContext<'_>, t1: TypeId, t2: TypeId) -> bool {
    if t1 == t2 {
        return true;
    }
    let e1 = erasure(ctx, t1);
    let e2 = erasure(ctx, t2);
    if e1 == e2 {
        return true;
    }
    match (ctx.types[e1].tag, ctx.types[e2].tag) {
        (TypeTag::Class, TypeTag::Class) => {
            if let (Some(s1), Some(s2)) = (ctx.types[e1].tsym, ctx.types[e2].tsym) {
                if s1 == s2 {
                    return true;
                }
                return class_internal_name(ctx, s1) == class_internal_name(ctx, s2);
            }
            false
        }
        (TypeTag::Array, TypeTag::Array) => {
            if let (TypeKind::Array { elemtype: a1 }, TypeKind::Array { elemtype: a2 }) =
                (&ctx.types[e1].kind, &ctx.types[e2].kind)
            {
                return same_erased_type(ctx, *a1, *a2);
            }
            false
        }
        (a, b) => a == b,
    }
}

fn is_erased_subtype(ctx: &CompilerContext<'_>, sub: TypeId, sup: TypeId) -> bool {
    if same_erased_type(ctx, sub, sup) {
        return true;
    }
    if same_erased_type(ctx, sup, ctx.symtab.object_type) {
        return true;
    }
    let e_sub = erasure(ctx, sub);
    let e_sup = erasure(ctx, sup);
    if ctx.types[e_sub].tag == TypeTag::Bot {
        return true;
    }
    if ctx.types[e_sub].tag == TypeTag::Array {
        if ctx.types[e_sup].tag == TypeTag::Array {
            if let (TypeKind::Array { elemtype: a1 }, TypeKind::Array { elemtype: a2 }) =
                (&ctx.types[e_sub].kind, &ctx.types[e_sup].kind)
            {
                if ctx.types[*a1].tag.is_primitive() || ctx.types[*a2].tag.is_primitive() {
                    return same_erased_type(ctx, *a1, *a2);
                }
                return is_erased_subtype(ctx, *a1, *a2);
            }
            return false;
        }
        return same_erased_type(ctx, e_sup, ctx.symtab.cloneable_type)
            || same_erased_type(ctx, e_sup, ctx.symtab.serializable_type);
    }
    if ctx.types[e_sub].tag == TypeTag::Class && ctx.types[e_sup].tag == TypeTag::Class {
        let mut cur = canonical_erased_class(ctx, e_sub);
        let mut depth = 0;
        while depth < 64 {
            depth += 1;
            if same_erased_type(ctx, cur, e_sup) {
                return true;
            }
            let TypeKind::Class(ref ct) = ctx.types[cur].kind else {
                break;
            };
            if let Some(ref ifaces) = ct.interfaces_field {
                for &iface in ifaces {
                    if is_erased_subtype(ctx, iface, e_sup) {
                        return true;
                    }
                }
            }
            match ct.supertype_field {
                Some(next)
                    if ctx.types[next].tag == TypeTag::Class
                        && !same_erased_type(ctx, next, cur) =>
                {
                    cur = canonical_erased_class(ctx, next);
                }
                _ => break,
            }
        }
    }
    false
}

fn erased_class_rank(ctx: &CompilerContext<'_>, ty: TypeId, depth: usize) -> i32 {
    if depth >= 64 || same_erased_type(ctx, ty, ctx.symtab.object_type) {
        return 0;
    }
    let e = canonical_erased_class(ctx, ty);
    let TypeKind::Class(ref ct) = ctx.types[e].kind else {
        return 0;
    };
    let mut best = 0;
    if let Some(sup) = ct.supertype_field
        && ctx.types[sup].tag == TypeTag::Class
        && !same_erased_type(ctx, sup, e)
    {
        best = best.max(erased_class_rank(ctx, sup, depth + 1));
    }
    if let Some(ref ifaces) = ct.interfaces_field {
        for &iface in ifaces {
            if !same_erased_type(ctx, iface, e) {
                best = best.max(erased_class_rank(ctx, iface, depth + 1));
            }
        }
    }
    best + 1
}

fn erased_qualified_name<'a>(ctx: &'a CompilerContext<'_>, ty: TypeId) -> &'a str {
    let e = erasure(ctx, ty);
    let Some(sym) = ctx.types[e].tsym else {
        return "";
    };
    match &ctx.syms[sym].detail {
        SymKind::Class(c) => ctx.names.as_str(c.fullname),
        _ => ctx.names.as_str(ctx.syms[sym].name),
    }
}

fn collect_erased_supertypes(
    ctx: &CompilerContext<'_>,
    ty: TypeId,
    out: &mut Vec<TypeId>,
    depth: usize,
) {
    if depth >= 64 {
        return;
    }
    let e = canonical_erased_class(ctx, ty);
    if ctx.types[e].tag == TypeTag::Array {
        for sup in [
            ctx.symtab.serializable_type,
            ctx.symtab.cloneable_type,
            ctx.symtab.object_type,
        ] {
            if !out.iter().any(|&x| same_erased_type(ctx, x, sup)) {
                out.push(sup);
            }
        }
        return;
    }
    if ctx.types[e].tag != TypeTag::Class {
        return;
    }
    if out.iter().any(|&x| same_erased_type(ctx, x, e)) {
        return;
    }
    out.push(e);
    if same_erased_type(ctx, e, ctx.symtab.object_type) {
        return;
    }
    let TypeKind::Class(ref ct) = ctx.types[e].kind else {
        return;
    };
    if let Some(sup) = ct.supertype_field
        && ctx.types[sup].tag == TypeTag::Class
    {
        collect_erased_supertypes(ctx, sup, out, depth + 1);
    } else if !out
        .iter()
        .any(|&x| same_erased_type(ctx, x, ctx.symtab.object_type))
    {
        out.push(ctx.symtab.object_type);
    }
    if let Some(ref ifaces) = ct.interfaces_field {
        for &iface in ifaces {
            collect_erased_supertypes(ctx, iface, out, depth + 1);
        }
    }
}

fn erased_lub_from_closures(
    ctx: &CompilerContext<'_>,
    cl1: Vec<TypeId>,
    cl2: Vec<TypeId>,
) -> TypeId {
    // Intersect supertype closures and order by `TypeSymbol.precedes` (rank desc, qname asc).
    let mut common: Vec<TypeId> = cl1
        .into_iter()
        .filter(|&a| cl2.iter().any(|&b| same_erased_type(ctx, a, b)))
        .collect();
    if common.is_empty() {
        return ctx.symtab.object_type;
    }
    common.sort_by(|&a, &b| {
        let ra = erased_class_rank(ctx, a, 0);
        let rb = erased_class_rank(ctx, b, 0);
        rb.cmp(&ra)
            .then_with(|| erased_qualified_name(ctx, a).cmp(erased_qualified_name(ctx, b)))
    });

    // Minimal erased candidate set (`Types.closureMin`): non-interface classes precede interfaces.
    let mut classes = Vec::new();
    let mut intfs = Vec::new();
    let mut skipped = vec![false; common.len()];
    for i in 0..common.len() {
        if skipped[i] {
            continue;
        }
        let cur = common[i];
        let is_iface = ctx.types[cur]
            .tsym
            .is_some_and(|s| (ctx.syms[s].flags & flags::INTERFACE) != 0);
        if is_iface {
            intfs.push(cur);
        } else {
            classes.push(cur);
        }
        for j in (i + 1)..common.len() {
            if !skipped[j] && is_erased_subtype(ctx, cur, common[j]) {
                skipped[j] = true;
            }
        }
    }
    classes.extend(intfs);
    classes.first().copied().unwrap_or(ctx.symtab.object_type)
}

fn erased_lub_class(ctx: &CompilerContext<'_>, t1: TypeId, t2: TypeId) -> TypeId {
    let mut cl1 = Vec::new();
    let mut cl2 = Vec::new();
    collect_erased_supertypes(ctx, t1, &mut cl1, 0);
    collect_erased_supertypes(ctx, t2, &mut cl2, 0);
    erased_lub_from_closures(ctx, cl1, cl2)
}

fn array_lub_with_class(ctx: &CompilerContext<'_>, cls: TypeId) -> TypeId {
    let e_cls = canonical_erased_class(ctx, cls);
    if same_erased_type(ctx, e_cls, ctx.symtab.object_type)
        || same_erased_type(ctx, e_cls, ctx.symtab.serializable_type)
        || same_erased_type(ctx, e_cls, ctx.symtab.cloneable_type)
    {
        return e_cls;
    }
    let cl1 = vec![
        ctx.symtab.serializable_type,
        ctx.symtab.cloneable_type,
        ctx.symtab.object_type,
    ];
    let mut cl2 = Vec::new();
    collect_erased_supertypes(ctx, e_cls, &mut cl2, 0);
    erased_lub_from_closures(ctx, cl1, cl2)
}

fn common_super_vtype(
    ctx: &CompilerContext<'_>,
    v1: VerificationType,
    v2: VerificationType,
) -> VerificationType {
    if v1.same_verification_type(v2, ctx) {
        return v1;
    }
    match (v1, v2) {
        (VerificationType::Null, VerificationType::Object(t))
        | (VerificationType::Object(t), VerificationType::Null) => VerificationType::Object(t),
        (VerificationType::Null, VerificationType::Array(d, b))
        | (VerificationType::Array(d, b), VerificationType::Null) => VerificationType::Array(d, b),
        (
            VerificationType::Object(_) | VerificationType::Array(_, _),
            VerificationType::Object(_) | VerificationType::Array(_, _),
        ) => match (
            decompose_array_vtype(ctx, v1),
            decompose_array_vtype(ctx, v2),
        ) {
            (Some((d1, b1)), Some((d2, b2))) => {
                if d1 == d2 {
                    if ctx.types[b1].tag.is_primitive() || ctx.types[b2].tag.is_primitive() {
                        if same_erased_type(ctx, b1, b2) {
                            VerificationType::Array(d1, b1)
                        } else if d1 > 1 {
                            VerificationType::Array(d1 - 1, ctx.symtab.serializable_type)
                        } else {
                            VerificationType::Object(ctx.symtab.serializable_type)
                        }
                    } else {
                        let elem = if is_erased_subtype(ctx, b1, b2) {
                            b2
                        } else if is_erased_subtype(ctx, b2, b1) {
                            b1
                        } else {
                            erased_lub_class(ctx, b1, b2)
                        };
                        VerificationType::Array(d1, elem)
                    }
                } else {
                    let (min_d, shallow_b) = if d1 < d2 { (d1, b1) } else { (d2, b2) };
                    if ctx.types[shallow_b].tag.is_primitive() {
                        if min_d > 1 {
                            VerificationType::Array(min_d - 1, ctx.symtab.serializable_type)
                        } else {
                            VerificationType::Object(ctx.symtab.serializable_type)
                        }
                    } else {
                        VerificationType::Array(min_d, array_lub_with_class(ctx, shallow_b))
                    }
                }
            }
            (Some(_), None) => {
                let VerificationType::Object(t2) = v2 else {
                    return VerificationType::Object(ctx.symtab.object_type);
                };
                VerificationType::Object(array_lub_with_class(ctx, t2))
            }
            (None, Some(_)) => {
                let VerificationType::Object(t1) = v1 else {
                    return VerificationType::Object(ctx.symtab.object_type);
                };
                VerificationType::Object(array_lub_with_class(ctx, t1))
            }
            (None, None) => {
                let (VerificationType::Object(t1), VerificationType::Object(t2)) = (v1, v2) else {
                    return VerificationType::Object(ctx.symtab.object_type);
                };
                if is_erased_subtype(ctx, t1, t2) {
                    return VerificationType::Object(t2);
                }
                if is_erased_subtype(ctx, t2, t1) {
                    return VerificationType::Object(t1);
                }
                VerificationType::Object(erased_lub_class(ctx, t1, t2))
            }
        },
        _ => VerificationType::Top,
    }
}

/// Uncompressed stack map frame snapshot (`Code.StackMapFrame`).
#[derive(Debug, Clone)]
pub(crate) struct StackMapFrame {
    pub(crate) pc: i32,
    pub(crate) locals: Vec<VerificationType>,
    pub(crate) stack: Vec<VerificationType>,
}

/// Delta-compressed JVMS `StackMapTable` frame (`ClassWriter.StackMapTableFrame`).
#[derive(Debug, Clone)]
pub(crate) enum StackMapTableFrame {
    Same {
        offset_delta: u16,
    },
    SameLocals1StackItem {
        offset_delta: u16,
        stack: VerificationType,
    },
    Chop {
        frame_type: u8,
        offset_delta: u16,
    },
    Append {
        frame_type: u8,
        offset_delta: u16,
        locals: Vec<VerificationType>,
    },
    Full {
        offset_delta: u16,
        locals: Vec<VerificationType>,
        stack: Vec<VerificationType>,
    },
}

impl StackMapTableFrame {
    /// Compute delta-compressed frame comparing `this_frame` against `prev_pc` / `prev_locals`
    /// (`ClassWriter.StackMapTableFrame.getInstance`).
    pub(crate) fn from_delta(
        ctx: &CompilerContext<'_>,
        this_frame: &StackMapFrame,
        prev_pc: i32,
        prev_locals: &[VerificationType],
    ) -> Self {
        let locals = &this_frame.locals;
        let stack = &this_frame.stack;
        let offset_delta = (this_frame.pc - prev_pc - 1) as u16;
        if stack.len() == 1 {
            if locals.len() == prev_locals.len() && compare_locals(ctx, prev_locals, locals) == 0 {
                return Self::SameLocals1StackItem {
                    offset_delta,
                    stack: stack[0],
                };
            }
        } else if stack.is_empty() {
            let diff_length = compare_locals(ctx, prev_locals, locals);
            if diff_length == 0 {
                return Self::Same { offset_delta };
            } else if -MAX_LOCAL_LENGTH_DIFF < diff_length && diff_length < 0 {
                let added = locals[prev_locals.len()..].to_vec();
                return Self::Append {
                    frame_type: (i16::from(SAME_FRAME_EXTENDED) - diff_length as i16) as u8,
                    offset_delta,
                    locals: added,
                };
            } else if 0 < diff_length && diff_length < MAX_LOCAL_LENGTH_DIFF {
                return Self::Chop {
                    frame_type: (i16::from(SAME_FRAME_EXTENDED) - diff_length as i16) as u8,
                    offset_delta,
                };
            }
        }
        Self::Full {
            offset_delta,
            locals: locals.clone(),
            stack: stack.clone(),
        }
    }
}

fn compare_locals(
    ctx: &CompilerContext<'_>,
    arr1: &[VerificationType],
    arr2: &[VerificationType],
) -> isize {
    let diff_length = arr1.len() as isize - arr2.len() as isize;
    if !(-MAX_LOCAL_LENGTH_DIFF..=MAX_LOCAL_LENGTH_DIFF).contains(&diff_length) {
        return isize::MAX;
    }
    let len = arr1.len().min(arr2.len());
    for i in 0..len {
        if !arr1[i].same_verification_type(arr2[i], ctx) {
            return isize::MAX;
        }
    }
    diff_length
}

/// Exception table entry (`Code.catchInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CatchEntry {
    pub(crate) start_pc: u16,
    pub(crate) end_pc: u16,
    pub(crate) handler_pc: u16,
    pub(crate) catch_type: u16,
}

/// Line number table entry (`Code.lineInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineEntry {
    pub(crate) start_pc: u16,
    pub(crate) line_number: u16,
}

/// Live range of a local variable (`Code.LocalVar.Range`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalVarRange {
    pub(crate) start_pc: u16,
    pub(crate) length: u16,
}

impl LocalVarRange {
    pub(crate) fn closed(self) -> bool {
        self.start_pc != u16::MAX && self.length != u16::MAX
    }
}

/// Local variable metadata (`Code.LocalVar`).
#[derive(Debug, Clone)]
pub(crate) struct LocalVar {
    pub(crate) sym: SymId,
    pub(crate) vtype: VerificationType,
    pub(crate) reg: u16,
    pub(crate) alive_ranges: Vec<LocalVarRange>,
}

impl LocalVar {
    pub(crate) fn new(sym: SymId, vtype: VerificationType, reg: u16) -> Self {
        Self {
            sym,
            vtype,
            reg,
            alive_ranges: Vec::new(),
        }
    }

    pub(crate) fn dup(&self) -> Self {
        Self {
            sym: self.sym,
            vtype: self.vtype,
            reg: self.reg,
            alive_ranges: Vec::new(),
        }
    }

    pub(crate) fn has_open_range(&self) -> bool {
        self.alive_ranges
            .last()
            .is_some_and(|r| r.length == u16::MAX)
    }

    pub(crate) fn is_last_range_initialized(&self) -> bool {
        self.alive_ranges
            .last()
            .is_some_and(|r| r.start_pc != u16::MAX)
    }

    pub(crate) fn open_range(&mut self, start: u16) {
        if !self.has_open_range() {
            self.alive_ranges.push(LocalVarRange {
                start_pc: start,
                length: u16::MAX,
            });
        }
    }

    pub(crate) fn close_range(&mut self, length: u16) {
        if self.is_last_range_initialized() && length > 0 {
            if let Some(last) = self.alive_ranges.last_mut()
                && last.length == u16::MAX
            {
                last.length = length;
            }
        } else {
            self.alive_ranges.pop();
        }
    }
}

/// Simulated JVM stack & register state (`Code.State`).
#[derive(Debug, Clone)]
pub(crate) struct State {
    /// Bitset of defined local variable slots (`Bits defined`).
    pub(crate) defined: Vec<u64>,
    /// Operand stack entries (`None` occupies the second slot of a `long`/`double`).
    pub(crate) stack: Vec<Option<VerificationType>>,
    /// Number of occupied stack slots.
    pub(crate) stacksize: usize,
    /// Local variable slots holding locked monitors.
    pub(crate) locks: Vec<u16>,
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            defined: Vec::new(),
            stack: Vec::with_capacity(16),
            stacksize: 0,
            locks: Vec::new(),
        }
    }

    pub(crate) fn is_defined(&self, adr: usize) -> bool {
        let word = adr / 64;
        let bit = adr % 64;
        self.defined
            .get(word)
            .is_some_and(|&w| (w & (1u64 << bit)) != 0)
    }

    pub(crate) fn incl_defined(&mut self, adr: usize) {
        let word = adr / 64;
        if word >= self.defined.len() {
            self.defined.resize(word + 1, 0);
        }
        self.defined[word] |= 1u64 << (adr % 64);
    }

    pub(crate) fn excl_defined(&mut self, adr: usize) {
        let word = adr / 64;
        if word < self.defined.len() {
            self.defined[word] &= !(1u64 << (adr % 64));
        }
    }

    pub(crate) fn exclude_from(&mut self, start: usize) {
        let word = start / 64;
        if word >= self.defined.len() {
            return;
        }
        let bit = start % 64;
        if bit == 0 {
            self.defined.truncate(word);
        } else {
            self.defined[word] &= (1u64 << bit) - 1;
            self.defined.truncate(word + 1);
        }
    }

    pub(crate) fn and_defined(&mut self, other: &Self) {
        let min_len = self.defined.len().min(other.defined.len());
        self.defined.truncate(min_len);
        for i in 0..min_len {
            self.defined[i] &= other.defined[i];
        }
    }

    pub(crate) fn lock(&mut self, reg: u16) {
        self.locks.push(reg);
    }

    pub(crate) fn unlock(&mut self, reg: u16) {
        let popped = self.locks.pop();
        debug_assert_eq!(popped, Some(reg));
    }

    pub(crate) fn nlocks(&self) -> usize {
        self.locks.len()
    }

    pub(crate) fn push_vtype(&mut self, vtype: VerificationType, max_stack: &mut usize) {
        if matches!(vtype, VerificationType::Top) {
            return;
        }
        let w = vtype.width();
        if self.stack.len() < self.stacksize + w {
            self.stack.resize(self.stacksize + w, None);
        }
        self.stack[self.stacksize] = Some(vtype);
        self.stacksize += 1;
        if w == 2 {
            self.stack[self.stacksize] = None;
            self.stacksize += 1;
        }
        if self.stacksize > *max_stack {
            *max_stack = self.stacksize;
        }
    }

    pub(crate) fn push(&mut self, ctx: &CompilerContext<'_>, ty: TypeId, max_stack: &mut usize) {
        if ctx.types[ty].tag == TypeTag::Void {
            return;
        }
        let vt = VerificationType::from_type(ctx, ty);
        self.push_vtype(vt, max_stack);
    }

    pub(crate) fn pop1(&mut self) -> VerificationType {
        debug_assert!(self.stacksize >= 1);
        self.stacksize -= 1;
        let res = self.stack[self.stacksize].take();
        res.unwrap_or(VerificationType::Top)
    }

    pub(crate) fn pop2(&mut self) -> VerificationType {
        debug_assert!(self.stacksize >= 2);
        self.stacksize -= 2;
        self.stack[self.stacksize + 1] = None;
        let res = self.stack[self.stacksize].take();
        res.unwrap_or(VerificationType::Top)
    }

    pub(crate) fn peek(&self) -> Option<VerificationType> {
        if self.stacksize > 0 {
            self.stack[self.stacksize - 1]
        } else {
            None
        }
    }

    pub(crate) fn pop(&mut self, n: usize) {
        let count = n.min(self.stacksize);
        for _ in 0..count {
            self.stacksize -= 1;
            self.stack[self.stacksize] = None;
        }
    }

    pub(crate) fn force_stack_top(&mut self, ctx: &CompilerContext<'_>, ty: TypeId) {
        let e = erasure(ctx, ty);
        match ctx.types[e].tag {
            TypeTag::Class | TypeTag::Array if self.stacksize >= 1 => {
                self.stack[self.stacksize - 1] = Some(VerificationType::Object(e));
            }
            _ => {}
        }
    }

    pub(crate) fn mark_initialized(
        &mut self,
        old: VerificationType,
        lvar: &mut [Option<LocalVar>],
    ) {
        let new_vt = old.initialized_type();
        for slot in self.stack.iter_mut().take(self.stacksize) {
            if *slot == Some(old) {
                *slot = Some(new_vt);
            }
        }
        for entry in lvar.iter_mut() {
            if let Some(lv) = entry
                && lv.vtype == old
            {
                lv.vtype = new_vt;
            }
        }
    }

    pub(crate) fn join(&mut self, ctx: &CompilerContext<'_>, other: &Self) {
        self.and_defined(other);
        let len = self.stacksize.min(other.stacksize);
        let mut i = 0;
        while i < len {
            let v1 = self.stack[i].unwrap_or(VerificationType::Top);
            let v2 = other.stack[i].unwrap_or(VerificationType::Top);
            let merged = common_super_vtype(ctx, v1, v2);
            self.stack[i] = Some(merged);
            let w = merged.width();
            if w == 2 && i + 1 < self.stack.len() {
                self.stack[i + 1] = None;
            }
            i += w;
        }
    }
}

/// Linked list of unresolved jump instructions sorted by decreasing `pc` (`Code.Chain`).
#[derive(Debug)]
pub(crate) struct Chain {
    pub(crate) pc: usize,
    pub(crate) state: State,
    pub(crate) next: Option<Box<Chain>>,
}

impl Clone for Chain {
    fn clone(&self) -> Self {
        let mut nodes = Vec::new();
        let mut cur = self.next.as_deref();
        while let Some(node) = cur {
            nodes.push((node.pc, node.state.clone()));
            cur = node.next.as_deref();
        }
        let mut tail: Option<Box<Self>> = None;
        for (pc, state) in nodes.into_iter().rev() {
            tail = Some(Box::new(Self {
                pc,
                state,
                next: tail,
            }));
        }
        Self {
            pc: self.pc,
            state: self.state.clone(),
            next: tail,
        }
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        let mut cur = self.next.take();
        while let Some(mut node) = cur {
            cur = node.next.take();
        }
    }
}

impl Chain {
    pub(crate) fn new(pc: usize, next: Option<Box<Chain>>, state: State) -> Box<Self> {
        Box::new(Self { pc, state, next })
    }
}

/// Finished bytecode output for a single method, consumed by `ClassWriter`.
#[derive(Debug, Clone)]
pub(crate) struct MethodCode {
    pub(crate) max_stack: u16,
    pub(crate) max_locals: u16,
    pub(crate) code: Vec<u8>,
    pub(crate) exception_table: Vec<CatchEntry>,
    pub(crate) line_number_table: Vec<LineEntry>,
    pub(crate) stack_map_table: Vec<StackMapTableFrame>,
    pub(crate) local_var_table: Vec<LocalVar>,
    pub(crate) var_debug_info: bool,
    pub(crate) code_type_annotations: Vec<TypeCompound>,
}

/// Bytecode emitter and verifier-state tracker (`com.sun.tools.javac.jvm.Code`).
pub(crate) struct Code {
    pub(crate) meth: SymId,
    pub(crate) max_stack: usize,
    pub(crate) max_locals: usize,
    pub(crate) code: Vec<u8>,
    pub(crate) cp: usize,
    pub(crate) catch_info: Vec<CatchEntry>,
    /// Line info stored in reverse (prepend) order during emission, matching `Code.lineInfo`.
    pub(crate) line_info: Vec<LineEntry>,
    pub(crate) fatcode: bool,
    pub(crate) alive: bool,
    pub(crate) state: State,
    pub(crate) fixed_pc: bool,
    pub(crate) nextreg: usize,
    pub(crate) pending_jumps: Option<Box<Chain>>,
    pub(crate) pending_stat_pos: Pos,
    pub(crate) pending_stack_map: bool,
    pub(crate) need_stack_map: bool,
    pub(crate) var_debug_info: bool,
    pub(crate) line_debug_info: bool,
    pub(crate) line_map: Option<LineMap>,
    pub(crate) let_expr_stack_pos: usize,
    pub(crate) lvar: Vec<Option<LocalVar>>,
    pub(crate) var_buffer: Vec<LocalVar>,
    pub(crate) stack_map_table: Vec<StackMapTableFrame>,
    pub(crate) last_frame: Option<StackMapFrame>,
    pub(crate) frame_before_last: Option<StackMapFrame>,
    pub(crate) code_type_annotations: Vec<TypeCompound>,
}

impl Code {
    pub(crate) fn new(
        meth: SymId,
        fatcode: bool,
        line_map: Option<LineMap>,
        var_debug_info: bool,
        need_stack_map: bool,
    ) -> Self {
        let line_debug_info = line_map.is_some();
        Self {
            meth,
            max_stack: 0,
            max_locals: 0,
            code: Vec::with_capacity(64),
            cp: 0,
            catch_info: Vec::new(),
            line_info: Vec::new(),
            fatcode,
            alive: true,
            state: State::new(),
            fixed_pc: false,
            nextreg: 0,
            pending_jumps: None,
            pending_stat_pos: NOPOS,
            pending_stack_map: false,
            need_stack_map,
            var_debug_info,
            line_debug_info,
            line_map,
            let_expr_stack_pos: 0,
            lvar: vec![None; 20],
            var_buffer: Vec::new(),
            stack_map_table: Vec::new(),
            last_frame: None,
            frame_before_last: None,
            code_type_annotations: Vec::new(),
        }
    }

    pub(crate) fn check_limits(&self) -> bool {
        self.cp > MAX_CODE || self.max_locals > MAX_LOCALS || self.max_stack > MAX_STACK
    }

    pub(crate) fn into_method_code(mut self, ctx: &CompilerContext<'_>) -> MethodCode {
        self.compress_catch_table();
        self.fill_exception_parameter_positions(ctx);
        // Preserve AST declaration order for local/resource variable type annotations
        // (matching javac, where `TypeAnnotations` appends them in source order and
        // `Code.fillLocalVarPosition` fills their ranges in place).
        self.code_type_annotations.sort_by_key(|ta| {
            let first_pc = ta.position.lvar_offset.first().copied().unwrap_or(i32::MAX);
            let pos_ord = if ta.position.pos >= 0 {
                (0u8, ta.position.pos)
            } else {
                (1u8, 0)
            };
            (pos_ord, first_pc)
        });
        MethodCode {
            max_stack: self.max_stack as u16,
            max_locals: self.max_locals as u16,
            code: self.code,
            exception_table: self.catch_info,
            line_number_table: self.line_info,
            stack_map_table: self.stack_map_table,
            local_var_table: self.var_buffer,
            var_debug_info: self.var_debug_info,
            code_type_annotations: self.code_type_annotations,
        }
    }

    // -----------------------------------------------------------------------
    // Typecodes & widths (`Code.typecode`, `truncate`, `width`, `arraycode`)
    // -----------------------------------------------------------------------

    pub(crate) fn typecode(ctx: &CompilerContext<'_>, ty: TypeId) -> u8 {
        match ctx.types[ty].tag {
            TypeTag::Byte | TypeTag::Boolean => BYTE_CODE,
            TypeTag::Short => SHORT_CODE,
            TypeTag::Char => CHAR_CODE,
            TypeTag::Int => INT_CODE,
            TypeTag::Long => LONG_CODE,
            TypeTag::Float => FLOAT_CODE,
            TypeTag::Double => DOUBLE_CODE,
            TypeTag::Void => VOID_CODE,
            TypeTag::Class
            | TypeTag::Array
            | TypeTag::Method
            | TypeTag::Bot
            | TypeTag::TypeVar
            | TypeTag::Wildcard
            | TypeTag::ForAll
            | TypeTag::UndetVar
            | TypeTag::Error
            | TypeTag::UninitializedThis
            | TypeTag::UninitializedObject => OBJECT_CODE,
            _ => OBJECT_CODE,
        }
    }

    pub(crate) fn truncate(tc: u8) -> u8 {
        match tc {
            BYTE_CODE | SHORT_CODE | CHAR_CODE => INT_CODE,
            _ => tc,
        }
    }

    pub(crate) fn width_of_code(tc: u8) -> usize {
        match tc {
            LONG_CODE | DOUBLE_CODE => 2,
            VOID_CODE => 0,
            _ => 1,
        }
    }

    pub(crate) fn width(ctx: &CompilerContext<'_>, ty: TypeId) -> usize {
        Self::width_of_code(Self::typecode(ctx, ty))
    }

    pub(crate) fn width_of_types(ctx: &CompilerContext<'_>, tys: &[TypeId]) -> usize {
        tys.iter().map(|&t| Self::width(ctx, t)).sum()
    }

    pub(crate) fn arraycode(ctx: &CompilerContext<'_>, ty: TypeId) -> u8 {
        match ctx.types[ty].tag {
            TypeTag::Boolean => 4,
            TypeTag::Char => 5,
            TypeTag::Float => 6,
            TypeTag::Double => 7,
            TypeTag::Byte => 8,
            TypeTag::Short => 9,
            TypeTag::Int => 10,
            TypeTag::Long => 11,
            TypeTag::Class | TypeTag::TypeVar => 0,
            TypeTag::Array => 1,
            _ => 0,
        }
    }

    // -----------------------------------------------------------------------
    // Low-level emission (`emit1`, `emit2`, `emit4`, `emitop`)
    // -----------------------------------------------------------------------

    pub(crate) fn cur_cp(&mut self, ctx: &CompilerContext<'_>) -> usize {
        if self.pending_jumps.is_some() {
            self.resolve_pending(ctx);
        }
        if self.pending_stat_pos != NOPOS {
            self.mark_stat_begin();
        }
        self.fixed_pc = true;
        self.cp
    }

    pub(crate) fn emit1(&mut self, od: u8) {
        if !self.alive {
            return;
        }
        self.code.push(od);
        self.cp = self.code.len();
    }

    pub(crate) fn emit2(&mut self, od: u16) {
        if !self.alive {
            return;
        }
        self.code.extend_from_slice(&od.to_be_bytes());
        self.cp = self.code.len();
    }

    pub(crate) fn emit4(&mut self, od: i32) {
        if !self.alive {
            return;
        }
        self.code.extend_from_slice(&od.to_be_bytes());
        self.cp = self.code.len();
    }

    fn emitop(&mut self, ctx: &CompilerContext<'_>, op: u8) {
        if self.pending_jumps.is_some() {
            self.resolve_pending(ctx);
        }
        if self.alive {
            if self.pending_stat_pos != NOPOS {
                self.mark_stat_begin();
            }
            if self.pending_stack_map {
                self.pending_stack_map = false;
                self.emit_stack_map(ctx);
            }
            self.emit1(op);
        }
    }

    // -----------------------------------------------------------------------
    // High-level instruction emitters
    // -----------------------------------------------------------------------

    pub(crate) fn emit_ldc(
        &mut self,
        ctx: &CompilerContext<'_>,
        pool: &mut PoolWriter,
        constant: &LoadableConstant,
    ) {
        let od = pool.put_loadable(ctx, constant);
        let vtype = loadable_vtype(ctx, constant);
        match vtype {
            VerificationType::Long | VerificationType::Double => {
                self.emitop2_vtype(ctx, LDC2W, od, Some(vtype));
            }
            _ if od <= 255 => {
                self.emitop1_vtype(ctx, LDC1, od as u8, Some(vtype));
            }
            _ => {
                self.emitop2_vtype(ctx, LDC2, od, Some(vtype));
            }
        }
    }

    pub(crate) fn emit_multianewarray(
        &mut self,
        ctx: &CompilerContext<'_>,
        ndims: u8,
        pool_idx: u16,
        array_type: TypeId,
    ) {
        self.emitop(ctx, MULTIANEWARRAY);
        if !self.alive {
            return;
        }
        self.emit2(pool_idx);
        self.emit1(ndims);
        self.state.pop(usize::from(ndims));
        self.state.push(ctx, array_type, &mut self.max_stack);
    }

    pub(crate) fn emit_newarray(
        &mut self,
        ctx: &CompilerContext<'_>,
        elemcode: u8,
        array_type: TypeId,
    ) {
        self.emitop(ctx, NEWARRAY);
        if !self.alive {
            return;
        }
        self.emit1(elemcode);
        self.state.pop(1);
        self.state.push(ctx, array_type, &mut self.max_stack);
    }

    pub(crate) fn emit_anewarray(
        &mut self,
        ctx: &CompilerContext<'_>,
        pool_idx: u16,
        array_type: TypeId,
    ) {
        self.emitop(ctx, ANEWARRAY);
        if !self.alive {
            return;
        }
        self.emit2(pool_idx);
        self.state.pop(1);
        self.state.push(ctx, array_type, &mut self.max_stack);
    }

    pub(crate) fn emit_invokeinterface(
        &mut self,
        ctx: &CompilerContext<'_>,
        pool: &mut PoolWriter,
        member: SymId,
        mtype: TypeId,
    ) {
        let (argsize, restype) = method_arg_ret(ctx, mtype);
        self.emitop(ctx, INVOKEINTERFACE);
        if !self.alive {
            return;
        }
        let idx = pool.put_member_ref(ctx, member);
        self.emit2(idx);
        self.emit1((argsize + 1) as u8);
        self.emit1(0);
        self.state.pop(argsize + 1);
        self.state.push(ctx, restype, &mut self.max_stack);
    }

    pub(crate) fn emit_invokespecial(
        &mut self,
        ctx: &CompilerContext<'_>,
        pool: &mut PoolWriter,
        member: SymId,
        mtype: TypeId,
    ) {
        let (mut argsize, restype) = method_arg_ret(ctx, mtype);
        if crate::jvm::pool_writer::ctor_implicit_outer_this(ctx, member).is_some() {
            argsize += 1;
        }
        self.emitop(ctx, INVOKESPECIAL);
        if !self.alive {
            return;
        }
        let idx = pool.put_member_ref(ctx, member);
        self.emit2(idx);
        self.state.pop(argsize);
        if ctx.syms[member].is_constructor(ctx.names.init)
            && let Some(top) = self.state.peek()
            && matches!(
                top,
                VerificationType::UninitializedThis(_) | VerificationType::Uninitialized(_, _)
            )
        {
            self.state.mark_initialized(top, &mut self.lvar);
        }
        self.state.pop(1);
        self.state.push(ctx, restype, &mut self.max_stack);
    }

    pub(crate) fn emit_invokestatic(
        &mut self,
        ctx: &CompilerContext<'_>,
        pool: &mut PoolWriter,
        member: SymId,
        mtype: TypeId,
    ) {
        let (argsize, restype) = method_arg_ret(ctx, mtype);
        self.emitop(ctx, INVOKESTATIC);
        if !self.alive {
            return;
        }
        let idx = pool.put_member_ref(ctx, member);
        self.emit2(idx);
        self.state.pop(argsize);
        self.state.push(ctx, restype, &mut self.max_stack);
    }

    pub(crate) fn emit_invokevirtual(
        &mut self,
        ctx: &CompilerContext<'_>,
        pool: &mut PoolWriter,
        member: SymId,
        mtype: TypeId,
    ) {
        let (argsize, restype) = method_arg_ret(ctx, mtype);
        self.emitop(ctx, INVOKEVIRTUAL);
        if !self.alive {
            return;
        }
        let idx = pool.put_member_ref(ctx, member);
        self.emit2(idx);
        self.state.pop(argsize + 1);
        self.state.push(ctx, restype, &mut self.max_stack);
    }

    pub(crate) fn emit_invokedynamic(
        &mut self,
        ctx: &CompilerContext<'_>,
        pool: &mut PoolWriter,
        dyn_member: SymId,
        mtype: TypeId,
    ) {
        let (argsize, restype) = method_arg_ret(ctx, mtype);
        self.emitop(ctx, INVOKEDYNAMIC);
        if !self.alive {
            return;
        }
        let idx = pool.put_invoke_dynamic(ctx, dyn_member);
        self.emit2(idx);
        self.emit2(0);
        self.state.pop(argsize);
        self.state.push(ctx, restype, &mut self.max_stack);
    }

    pub(crate) fn emitop0(&mut self, ctx: &CompilerContext<'_>, op: u8) {
        self.emitop(ctx, op);
        if !self.alive {
            return;
        }
        match op {
            AALOAD => {
                self.state.pop(1);
                let arr_vt = self.state.pop1();
                let elem_vt = match arr_vt {
                    VerificationType::Object(arr_ty) => {
                        if let TypeKind::Array { elemtype } = ctx.types[arr_ty].kind {
                            VerificationType::from_type(ctx, erasure(ctx, elemtype))
                        } else {
                            VerificationType::Object(ctx.symtab.object_type)
                        }
                    }
                    VerificationType::Array(dims, base) => {
                        if dims <= 1 {
                            VerificationType::from_type(ctx, base)
                        } else {
                            VerificationType::Array(dims - 1, base)
                        }
                    }
                    _ => VerificationType::Object(ctx.symtab.object_type),
                };
                self.state.push_vtype(elem_vt, &mut self.max_stack);
            }
            GOTO => self.mark_dead(),
            NOP | INEG | LNEG | FNEG | DNEG | INT2BYTE | INT2CHAR | INT2SHORT => {}
            ACONST_NULL => {
                self.state
                    .push_vtype(VerificationType::Null, &mut self.max_stack);
            }
            ICONST_M1 | ICONST_0 | ICONST_1 | ICONST_2 | ICONST_3 | ICONST_4 | ICONST_5
            | ILOAD_0 | ILOAD_1 | ILOAD_2 | ILOAD_3 => {
                self.state
                    .push_vtype(VerificationType::Int, &mut self.max_stack);
            }
            LCONST_0 | LCONST_1 | LLOAD_0 | LLOAD_1 | LLOAD_2 | LLOAD_3 => {
                self.state
                    .push_vtype(VerificationType::Long, &mut self.max_stack);
            }
            FCONST_0 | FCONST_1 | FCONST_2 | FLOAD_0 | FLOAD_1 | FLOAD_2 | FLOAD_3 => {
                self.state
                    .push_vtype(VerificationType::Float, &mut self.max_stack);
            }
            DCONST_0 | DCONST_1 | DLOAD_0 | DLOAD_1 | DLOAD_2 | DLOAD_3 => {
                self.state
                    .push_vtype(VerificationType::Double, &mut self.max_stack);
            }
            ALOAD_0 | ALOAD_1 | ALOAD_2 | ALOAD_3 => {
                let slot = usize::from(op - ALOAD_0);
                let vt = self
                    .lvar
                    .get(slot)
                    .and_then(|v| v.as_ref())
                    .map_or(VerificationType::Object(ctx.symtab.object_type), |v| {
                        v.vtype
                    });
                self.state.push_vtype(vt, &mut self.max_stack);
            }
            IALOAD | BALOAD | CALOAD | SALOAD => {
                self.state.pop(2);
                self.state
                    .push_vtype(VerificationType::Int, &mut self.max_stack);
            }
            LALOAD => {
                self.state.pop(2);
                self.state
                    .push_vtype(VerificationType::Long, &mut self.max_stack);
            }
            FALOAD => {
                self.state.pop(2);
                self.state
                    .push_vtype(VerificationType::Float, &mut self.max_stack);
            }
            DALOAD => {
                self.state.pop(2);
                self.state
                    .push_vtype(VerificationType::Double, &mut self.max_stack);
            }
            ISTORE_0 | ISTORE_1 | ISTORE_2 | ISTORE_3 | FSTORE_0 | FSTORE_1 | FSTORE_2
            | FSTORE_3 | ASTORE_0 | ASTORE_1 | ASTORE_2 | ASTORE_3 | POP | LSHR | LSHL | LUSHR
            | MONITORENTER | MONITOREXIT => {
                self.state.pop(1);
            }
            ARETURN | IRETURN | FRETURN => {
                self.state.pop(1);
                self.mark_dead();
            }
            ATHROW => {
                let sz = self.state.stacksize;
                self.state.pop(sz);
                self.mark_dead();
            }
            LSTORE_0 | LSTORE_1 | LSTORE_2 | LSTORE_3 | DSTORE_0 | DSTORE_1 | DSTORE_2
            | DSTORE_3 | POP2 => {
                self.state.pop(2);
            }
            LRETURN | DRETURN => {
                self.state.pop(2);
                self.mark_dead();
            }
            RETURN => {
                self.mark_dead();
            }
            DUP => {
                if let Some(top) = self.state.peek() {
                    self.state.push_vtype(top, &mut self.max_stack);
                }
            }
            ARRAYLENGTH => {
                self.state.pop(1);
                self.state
                    .push_vtype(VerificationType::Int, &mut self.max_stack);
            }
            ISUB | IADD | IMUL | IDIV | IMOD | ISHL | ISHR | IUSHR | IAND | IOR | IXOR | FMUL
            | FADD | FSUB | FDIV | FMOD => {
                self.state.pop(1);
            }
            LAND | LOR | LXOR | LMOD | LDIV | LMUL | LSUB | LADD | DADD | DSUB | DMUL | DDIV
            | DMOD => {
                self.state.pop(2);
            }
            AASTORE | BASTORE | CASTORE | IASTORE | FASTORE | SASTORE => {
                self.state.pop(3);
            }
            LASTORE | DASTORE => {
                self.state.pop(4);
            }
            LCMP | DCMPL | DCMPG => {
                self.state.pop(4);
                self.state
                    .push_vtype(VerificationType::Int, &mut self.max_stack);
            }
            FCMPL | FCMPG => {
                self.state.pop(2);
                self.state
                    .push_vtype(VerificationType::Int, &mut self.max_stack);
            }
            L2I | D2I => {
                self.state.pop(2);
                self.state
                    .push_vtype(VerificationType::Int, &mut self.max_stack);
            }
            I2L | F2L => {
                self.state.pop(1);
                self.state
                    .push_vtype(VerificationType::Long, &mut self.max_stack);
            }
            I2F => {
                self.state.pop(1);
                self.state
                    .push_vtype(VerificationType::Float, &mut self.max_stack);
            }
            I2D | F2D => {
                self.state.pop(1);
                self.state
                    .push_vtype(VerificationType::Double, &mut self.max_stack);
            }
            L2F | D2F => {
                self.state.pop(2);
                self.state
                    .push_vtype(VerificationType::Float, &mut self.max_stack);
            }
            L2D => {
                self.state.pop(2);
                self.state
                    .push_vtype(VerificationType::Double, &mut self.max_stack);
            }
            F2I => {
                self.state.pop(1);
                self.state
                    .push_vtype(VerificationType::Int, &mut self.max_stack);
            }
            D2L => {
                self.state.pop(2);
                self.state
                    .push_vtype(VerificationType::Long, &mut self.max_stack);
            }
            TABLESWITCH | LOOKUPSWITCH => {
                self.state.pop(1);
            }
            DUP_X1 => {
                let v1 = self.state.pop1();
                let v2 = self.state.pop1();
                self.state.push_vtype(v1, &mut self.max_stack);
                self.state.push_vtype(v2, &mut self.max_stack);
                self.state.push_vtype(v1, &mut self.max_stack);
            }
            DUP_X2 => {
                let v1 = self.state.pop1();
                if self.state.peek().is_some() {
                    let v2 = self.state.pop1();
                    let v3 = self.state.pop1();
                    self.state.push_vtype(v1, &mut self.max_stack);
                    self.state.push_vtype(v3, &mut self.max_stack);
                    self.state.push_vtype(v2, &mut self.max_stack);
                    self.state.push_vtype(v1, &mut self.max_stack);
                } else {
                    let v2 = self.state.pop2();
                    self.state.push_vtype(v1, &mut self.max_stack);
                    self.state.push_vtype(v2, &mut self.max_stack);
                    self.state.push_vtype(v1, &mut self.max_stack);
                }
            }
            DUP2 => {
                if self.state.peek().is_some() {
                    let v1 = self.state.pop1();
                    let v2 = self.state.pop1();
                    self.state.push_vtype(v2, &mut self.max_stack);
                    self.state.push_vtype(v1, &mut self.max_stack);
                    self.state.push_vtype(v2, &mut self.max_stack);
                    self.state.push_vtype(v1, &mut self.max_stack);
                } else {
                    let v = self.state.pop2();
                    self.state.push_vtype(v, &mut self.max_stack);
                    self.state.push_vtype(v, &mut self.max_stack);
                }
            }
            DUP2_X1 => {
                if self.state.peek().is_some() {
                    let v1 = self.state.pop1();
                    let v2 = self.state.pop1();
                    let v3 = self.state.pop1();
                    self.state.push_vtype(v2, &mut self.max_stack);
                    self.state.push_vtype(v1, &mut self.max_stack);
                    self.state.push_vtype(v3, &mut self.max_stack);
                    self.state.push_vtype(v2, &mut self.max_stack);
                    self.state.push_vtype(v1, &mut self.max_stack);
                } else {
                    let v1 = self.state.pop2();
                    let v2 = self.state.pop1();
                    self.state.push_vtype(v1, &mut self.max_stack);
                    self.state.push_vtype(v2, &mut self.max_stack);
                    self.state.push_vtype(v1, &mut self.max_stack);
                }
            }
            DUP2_X2 => {
                if self.state.peek().is_some() {
                    let v1 = self.state.pop1();
                    let v2 = self.state.pop1();
                    if self.state.peek().is_some() {
                        let v3 = self.state.pop1();
                        let v4 = self.state.pop1();
                        self.state.push_vtype(v2, &mut self.max_stack);
                        self.state.push_vtype(v1, &mut self.max_stack);
                        self.state.push_vtype(v4, &mut self.max_stack);
                        self.state.push_vtype(v3, &mut self.max_stack);
                        self.state.push_vtype(v2, &mut self.max_stack);
                        self.state.push_vtype(v1, &mut self.max_stack);
                    } else {
                        let v3 = self.state.pop2();
                        self.state.push_vtype(v2, &mut self.max_stack);
                        self.state.push_vtype(v1, &mut self.max_stack);
                        self.state.push_vtype(v3, &mut self.max_stack);
                        self.state.push_vtype(v2, &mut self.max_stack);
                        self.state.push_vtype(v1, &mut self.max_stack);
                    }
                } else {
                    let v1 = self.state.pop2();
                    if self.state.peek().is_some() {
                        let v2 = self.state.pop1();
                        let v3 = self.state.pop1();
                        self.state.push_vtype(v1, &mut self.max_stack);
                        self.state.push_vtype(v3, &mut self.max_stack);
                        self.state.push_vtype(v2, &mut self.max_stack);
                        self.state.push_vtype(v1, &mut self.max_stack);
                    } else {
                        let v2 = self.state.pop2();
                        self.state.push_vtype(v1, &mut self.max_stack);
                        self.state.push_vtype(v2, &mut self.max_stack);
                        self.state.push_vtype(v1, &mut self.max_stack);
                    }
                }
            }
            SWAP => {
                let v1 = self.state.pop1();
                let v2 = self.state.pop1();
                self.state.push_vtype(v1, &mut self.max_stack);
                self.state.push_vtype(v2, &mut self.max_stack);
            }
            RET => self.mark_dead(),
            WIDE => {}
            _ => unreachable!("unexpected emitop0 opcode {op}"),
        }
    }

    pub(crate) fn emitop1(&mut self, ctx: &CompilerContext<'_>, op: u8, od: u8) {
        self.emitop1_vtype(ctx, op, od, None);
    }

    fn emitop1_vtype(
        &mut self,
        ctx: &CompilerContext<'_>,
        op: u8,
        od: u8,
        vtype: Option<VerificationType>,
    ) {
        self.emitop(ctx, op);
        if !self.alive {
            return;
        }
        self.emit1(od);
        match op {
            BIPUSH => {
                self.state
                    .push_vtype(VerificationType::Int, &mut self.max_stack);
            }
            LDC1 => {
                if let Some(vt) = vtype {
                    self.state.push_vtype(vt, &mut self.max_stack);
                }
            }
            _ => unreachable!("unexpected emitop1 opcode {op}"),
        }
    }

    pub(crate) fn emitop1w(&mut self, ctx: &CompilerContext<'_>, op: u8, od: u16) {
        if od > 0xFF {
            self.emitop(ctx, WIDE);
            self.emitop(ctx, op);
            self.emit2(od);
        } else {
            self.emitop(ctx, op);
            self.emit1(od as u8);
        }
        if !self.alive {
            return;
        }
        match op {
            ILOAD => self
                .state
                .push_vtype(VerificationType::Int, &mut self.max_stack),
            LLOAD => self
                .state
                .push_vtype(VerificationType::Long, &mut self.max_stack),
            FLOAD => self
                .state
                .push_vtype(VerificationType::Float, &mut self.max_stack),
            DLOAD => self
                .state
                .push_vtype(VerificationType::Double, &mut self.max_stack),
            ALOAD => {
                let vt = self
                    .lvar
                    .get(usize::from(od))
                    .and_then(|v| v.as_ref())
                    .map_or(VerificationType::Object(ctx.symtab.object_type), |v| {
                        v.vtype
                    });
                self.state.push_vtype(vt, &mut self.max_stack);
            }
            LSTORE | DSTORE => self.state.pop(2),
            ISTORE | FSTORE | ASTORE => self.state.pop(1),
            RET => self.mark_dead(),
            _ => unreachable!("unexpected emitop1w opcode {op}"),
        }
    }

    pub(crate) fn emitop1w_iinc(&mut self, ctx: &CompilerContext<'_>, od1: u16, od2: i16) {
        if od1 > 0xFF || !(-128..=127).contains(&od2) {
            self.emitop(ctx, WIDE);
            self.emitop(ctx, IINC);
            self.emit2(od1);
            self.emit2(od2 as u16);
        } else {
            self.emitop(ctx, IINC);
            self.emit1(od1 as u8);
            self.emit1(od2 as i8 as u8);
        }
    }

    pub(crate) fn emitop2(&mut self, ctx: &CompilerContext<'_>, op: u8, od: u16) {
        self.emitop2_vtype(ctx, op, od, None);
    }

    pub(crate) fn emitop2_type(&mut self, ctx: &CompilerContext<'_>, op: u8, od: u16, ty: TypeId) {
        let vt = VerificationType::from_type(ctx, erasure(ctx, ty));
        self.emitop2_vtype(ctx, op, od, Some(vt));
    }

    pub(crate) fn emitop2_field(
        &mut self,
        ctx: &CompilerContext<'_>,
        pool: &mut PoolWriter,
        op: u8,
        field_sym: SymId,
    ) {
        let od = pool.put_member_ref(ctx, field_sym);
        let ty = erasure(ctx, ctx.syms[field_sym].ty);
        self.emitop2_type(ctx, op, od, ty);
    }

    pub(crate) fn emitop2_new(
        &mut self,
        ctx: &CompilerContext<'_>,
        pool: &mut PoolWriter,
        ty: TypeId,
    ) {
        let od = pool.put_class_type(ctx, ty);
        let e = erasure(ctx, ty);
        self.emitop(ctx, NEW);
        if !self.alive {
            return;
        }
        self.emit2(od);
        let new_pc = (self.cp - 3) as u16;
        self.state.push_vtype(
            VerificationType::Uninitialized(e, new_pc),
            &mut self.max_stack,
        );
    }

    fn emitop2_vtype(
        &mut self,
        ctx: &CompilerContext<'_>,
        op: u8,
        od: u16,
        vtype: Option<VerificationType>,
    ) {
        self.emitop(ctx, op);
        if !self.alive {
            return;
        }
        self.emit2(od);
        match op {
            GETSTATIC => {
                if let Some(vt) = vtype {
                    self.state.push_vtype(vt, &mut self.max_stack);
                }
            }
            PUTSTATIC => {
                if let Some(vt) = vtype {
                    self.state.pop(vt.width());
                }
            }
            GETFIELD => {
                self.state.pop(1);
                if let Some(vt) = vtype {
                    self.state.push_vtype(vt, &mut self.max_stack);
                }
            }
            PUTFIELD => {
                if let Some(vt) = vtype {
                    self.state.pop(vt.width());
                }
                self.state.pop(1);
            }
            NEW => {
                let new_pc = (self.cp - 3) as u16;
                let t = match vtype {
                    Some(VerificationType::Object(ty)) => ty,
                    _ => ctx.symtab.object_type,
                };
                self.state.push_vtype(
                    VerificationType::Uninitialized(t, new_pc),
                    &mut self.max_stack,
                );
            }
            SIPUSH => {
                self.state
                    .push_vtype(VerificationType::Int, &mut self.max_stack);
            }
            IF_ACMP_NULL | IF_ACMP_NONNULL | IFEQ | IFNE | IFLT | IFGE | IFGT | IFLE => {
                self.state.pop(1);
            }
            IF_ICMPEQ | IF_ICMPNE | IF_ICMPLT | IF_ICMPGE | IF_ICMPGT | IF_ICMPLE | IF_ACMPEQ
            | IF_ACMPNE => {
                self.state.pop(2);
            }
            GOTO => self.mark_dead(),
            CHECKCAST => {
                self.state.pop(1);
                if let Some(vt) = vtype {
                    self.state.push_vtype(vt, &mut self.max_stack);
                }
            }
            LDC2 | LDC2W => {
                if let Some(vt) = vtype {
                    self.state.push_vtype(vt, &mut self.max_stack);
                }
            }
            INSTANCEOF => {
                self.state.pop(1);
                self.state
                    .push_vtype(VerificationType::Int, &mut self.max_stack);
            }
            JSR => {}
            _ => unreachable!("unexpected emitop2 opcode {op}"),
        }
    }

    pub(crate) fn emitop4(&mut self, ctx: &CompilerContext<'_>, op: u8, od: i32) {
        self.emitop(ctx, op);
        if !self.alive {
            return;
        }
        self.emit4(od);
        match op {
            GOTO_W => self.mark_dead(),
            JSR_W => {}
            _ => unreachable!("unexpected emitop4 opcode {op}"),
        }
    }

    pub(crate) fn align(&mut self, ctx: &CompilerContext<'_>, incr: usize) {
        if self.alive {
            while !self.cp.is_multiple_of(incr) {
                self.emitop0(ctx, NOP);
            }
        }
    }

    fn put1(&mut self, pc: usize, v: u8) {
        self.code[pc] = v;
    }

    fn put2(&mut self, pc: usize, v: i16) {
        let bytes = v.to_be_bytes();
        self.code[pc] = bytes[0];
        self.code[pc + 1] = bytes[1];
    }

    pub(crate) fn put4(&mut self, pc: usize, v: i32) {
        let bytes = v.to_be_bytes();
        self.code[pc..pc + 4].copy_from_slice(&bytes);
    }

    fn get1(&self, pc: usize) -> u8 {
        self.code[pc]
    }

    fn get2_signed(&self, pc: usize) -> i32 {
        i32::from(i16::from_be_bytes([self.code[pc], self.code[pc + 1]]))
    }

    pub(crate) fn get4(&self, pc: usize) -> i32 {
        i32::from_be_bytes([
            self.code[pc],
            self.code[pc + 1],
            self.code[pc + 2],
            self.code[pc + 3],
        ])
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.alive || self.pending_jumps.is_some()
    }

    pub(crate) fn mark_dead(&mut self) {
        self.alive = false;
    }

    pub(crate) fn entry_point(&mut self, ctx: &CompilerContext<'_>) -> usize {
        let pc = self.cur_cp(ctx);
        self.alive = true;
        self.pending_stack_map = self.need_stack_map;
        pc
    }

    pub(crate) fn entry_point_state(&mut self, ctx: &CompilerContext<'_>, st: &State) -> usize {
        let pc = self.cur_cp(ctx);
        self.alive = true;
        let new_state = st.clone();
        self.set_defined_bits(ctx, &new_state.defined);
        self.state = new_state;
        self.pending_stack_map = self.need_stack_map;
        pc
    }

    pub(crate) fn entry_point_pushed(
        &mut self,
        ctx: &CompilerContext<'_>,
        st: &State,
        pushed: TypeId,
    ) -> usize {
        let pc = self.cur_cp(ctx);
        self.alive = true;
        let new_state = st.clone();
        self.set_defined_bits(ctx, &new_state.defined);
        self.state = new_state;
        self.state.push(ctx, pushed, &mut self.max_stack);
        self.pending_stack_map = self.need_stack_map;
        pc
    }

    pub(crate) fn set_let_expr_stack_pos(&mut self, pos: usize) -> usize {
        std::mem::replace(&mut self.let_expr_stack_pos, pos)
    }

    pub(crate) fn is_statement_start(&self) -> bool {
        !self.alive || self.state.stacksize == self.let_expr_stack_pos
    }

    // -----------------------------------------------------------------------
    // StackMapTable emission (`Code.emitStackMap`, `emitStackMapFrame`, `getInitialFrame`)
    // -----------------------------------------------------------------------

    pub(crate) fn emit_stack_map(&mut self, ctx: &CompilerContext<'_>) {
        let pc = self.cur_cp(ctx);
        if !self.need_stack_map {
            return;
        }
        let locals_size = self.get_locals_size();
        self.emit_stack_map_frame(ctx, pc as i32, locals_size);
    }

    fn get_locals_size(&self) -> usize {
        for i in (0..self.max_locals).rev() {
            if self.state.is_defined(i)
                && let Some(Some(lv)) = self.lvar.get(i)
            {
                return i + lv.vtype.width();
            }
        }
        0
    }

    fn emit_stack_map_frame(&mut self, ctx: &CompilerContext<'_>, pc: i32, locals_size: usize) {
        if self.last_frame.is_none() {
            self.last_frame = Some(self.get_initial_frame(ctx));
        } else if self.last_frame.as_ref().is_some_and(|f| f.pc == pc) {
            self.stack_map_table.pop();
            self.last_frame = self.frame_before_last.take();
        }

        let mut locals = Vec::new();
        let mut i = 0;
        while i < locals_size {
            if self.state.is_defined(i)
                && let Some(Some(lv)) = self.lvar.get(i)
            {
                let vt = lv.vtype;
                locals.push(vt);
                i += vt.width();
            } else {
                locals.push(VerificationType::Top);
                i += 1;
            }
        }

        let mut stack = Vec::new();
        for slot in self.state.stack.iter().take(self.state.stacksize) {
            if let Some(vt) = *slot {
                stack.push(vt);
            }
        }

        let frame = StackMapFrame { pc, locals, stack };
        let prev = self.last_frame.as_ref().expect("last_frame initialized");
        let compressed = StackMapTableFrame::from_delta(ctx, &frame, prev.pc, &prev.locals);
        self.stack_map_table.push(compressed);
        self.frame_before_last = self.last_frame.replace(frame);
    }

    fn get_initial_frame(&self, ctx: &CompilerContext<'_>) -> StackMapFrame {
        let mut locals = Vec::new();
        let sym = &ctx.syms[self.meth];
        if !sym.is_static()
            && let Some(owner) = sym.owner
        {
            let this_ty = erasure(ctx, ctx.syms[owner].ty);
            if sym.is_constructor(ctx.names.init)
                && !same_erased_type(ctx, this_ty, ctx.symtab.object_type)
            {
                locals.push(VerificationType::UninitializedThis(this_ty));
            } else {
                locals.push(VerificationType::Object(this_ty));
            }
        }
        let mut mty = sym.ty;
        if let TypeKind::ForAll { qtype, .. } = ctx.types[mty].kind {
            mty = qtype;
        }
        if let TypeKind::Method(ref mt) = ctx.types[mty].kind {
            for &arg_ty in &mt.argtypes {
                locals.push(VerificationType::from_type(ctx, erasure(ctx, arg_ty)));
            }
        }
        StackMapFrame {
            pc: -1,
            locals,
            stack: Vec::new(),
        }
    }

    // -----------------------------------------------------------------------
    // Jumps & Chains (`negate`, `emitJump`, `branch`, `resolve`, `resolvePending`, `mergeChains`)
    // -----------------------------------------------------------------------

    /// Negate a conditional branch opcode (`Code.negate`).
    pub(crate) fn negate(opcode: u8) -> u8 {
        if opcode == IF_ACMP_NULL {
            IF_ACMP_NONNULL
        } else if opcode == IF_ACMP_NONNULL {
            IF_ACMP_NULL
        } else {
            ((opcode + 1) ^ 1) - 1
        }
    }

    /// Emit a jump instruction and return the pc to patch (`Code.emitJump`).
    pub(crate) fn emit_jump(&mut self, ctx: &CompilerContext<'_>, opcode: u8) -> usize {
        if self.fatcode {
            if opcode == GOTO || opcode == JSR {
                self.emitop4(ctx, opcode + GOTO_W - GOTO, 0);
            } else {
                self.emitop2(ctx, Self::negate(opcode), 8);
                self.emitop4(ctx, GOTO_W, 0);
                self.alive = true;
                self.pending_stack_map = self.need_stack_map;
            }
            self.cp - 5
        } else {
            self.emitop2(ctx, opcode, 0);
            self.cp - 3
        }
    }

    /// Emit a branch with given opcode and return its chain (`Code.branch`).
    pub(crate) fn branch(&mut self, ctx: &CompilerContext<'_>, opcode: u8) -> Option<Box<Chain>> {
        let mut result = None;
        if opcode == GOTO {
            result = self.pending_jumps.take();
        }
        if opcode != DONTGOTO && self.is_alive() {
            let pc = self.emit_jump(ctx, opcode);
            result = Some(Chain::new(pc, result, self.state.clone()));
            self.fixed_pc = self.fatcode;
            if opcode == GOTO {
                self.alive = false;
            }
        }
        result
    }

    /// Resolve every jump in `chain` to point to `target` (`Code.resolve(Chain, int)`).
    pub(crate) fn resolve(
        &mut self,
        ctx: &CompilerContext<'_>,
        mut chain: Option<Box<Chain>>,
        mut target: usize,
    ) {
        let mut changed = false;
        let mut new_state = self.state.clone();
        while let Some(mut node) = chain {
            chain = node.next.take();
            if target >= self.cp {
                target = self.cp;
            } else if self.get1(target) == GOTO {
                let off = self.get2_signed(target + 1);
                target = (target as isize + off as isize) as usize;
            } else if self.fatcode && self.get1(target) == GOTO_W {
                let off = self.get4(target + 1);
                target = (target as isize + off as isize) as usize;
            }

            if self.get1(node.pc) == GOTO
                && node.pc + 3 == target
                && target == self.cp
                && !self.fixed_pc
            {
                // Goto to the immediately following instruction: compact the code.
                if self.var_debug_info {
                    self.adjust_alive_ranges(self.cp as u16, -3);
                }
                self.cp -= 3;
                self.code.truncate(self.cp);
                target -= 3;
                if chain.is_none() {
                    self.alive = true;
                    break;
                }
            } else {
                let delta = target as isize - node.pc as isize;
                if self.fatcode {
                    self.put4(node.pc + 1, delta as i32);
                } else if delta < isize::from(i16::MIN) || delta > isize::from(i16::MAX) {
                    self.fatcode = true;
                } else {
                    self.put2(node.pc + 1, delta as i16);
                }
            }

            self.fixed_pc = true;
            if self.cp == target {
                changed = true;
                if self.alive {
                    node.state.join(ctx, &new_state);
                    std::mem::swap(&mut new_state, &mut node.state);
                } else {
                    std::mem::swap(&mut new_state, &mut node.state);
                    self.alive = true;
                }
            }
        }
        if changed {
            self.set_defined_bits(ctx, &new_state.defined);
            self.state = new_state;
            self.pending_stack_map = self.need_stack_map;
        }
    }

    /// Resolve `chain` lazily to the current code pointer (`Code.resolve(Chain)`).
    pub(crate) fn resolve_here(&mut self, chain: Option<Box<Chain>>) {
        let pending = self.pending_jumps.take();
        self.pending_jumps = Self::merge_chains(chain, pending);
    }

    /// Resolve all pending jumps to `self.cp` (`Code.resolvePending`).
    pub(crate) fn resolve_pending(&mut self, ctx: &CompilerContext<'_>) {
        let x = self.pending_jumps.take();
        let target = self.cp;
        self.resolve(ctx, x, target);
    }

    /// Merge two jump chains sorted by decreasing `pc` (`Code.mergeChains`).
    pub(crate) fn merge_chains(
        mut chain1: Option<Box<Chain>>,
        mut chain2: Option<Box<Chain>>,
    ) -> Option<Box<Chain>> {
        let mut head: Option<Box<Chain>> = None;
        let mut tail = &mut head;
        loop {
            match (chain1, chain2) {
                (c1, None) => {
                    *tail = c1;
                    break;
                }
                (None, c2) => {
                    *tail = c2;
                    break;
                }
                (Some(mut c1), Some(mut c2)) => {
                    if c1.pc < c2.pc {
                        chain2 = c2.next.take();
                        chain1 = Some(c1);
                        let slot = tail.insert(c2);
                        tail = &mut slot.next;
                    } else {
                        chain1 = c1.next.take();
                        chain2 = Some(c2);
                        let slot = tail.insert(c1);
                        tail = &mut slot.next;
                    }
                }
            }
        }
        head
    }

    // -----------------------------------------------------------------------
    // Exception table (`addCatch`, `compressCatchTable`)
    // -----------------------------------------------------------------------

    pub(crate) fn add_catch(
        &mut self,
        start_pc: u16,
        end_pc: u16,
        handler_pc: u16,
        catch_type: u16,
    ) {
        self.catch_info.push(CatchEntry {
            start_pc,
            end_pc,
            handler_pc,
            catch_type,
        });
    }

    pub(crate) fn compress_catch_table(&mut self) {
        let handler_pcs: Vec<u16> = self.catch_info.iter().map(|e| e.handler_pc).collect();
        self.catch_info.retain(|e| {
            !(e.start_pc == e.end_pc
                || (e.start_pc + 1 == e.end_pc && handler_pcs.contains(&e.start_pc)))
        });
    }

    // -----------------------------------------------------------------------
    // Line number table (`statBegin`, `markStatBegin`, `addLineNumber`)
    // -----------------------------------------------------------------------

    pub(crate) fn stat_begin(&mut self, pos: Pos) {
        if pos != NOPOS {
            self.pending_stat_pos = pos;
        }
    }

    pub(crate) fn mark_stat_begin(&mut self) {
        if self.alive
            && self.line_debug_info
            && let Some(ref map) = self.line_map
        {
            let line = map.line_number(self.pending_stat_pos);
            if self.cp <= usize::from(u16::MAX) && line > 0 && line <= u32::from(u16::MAX) {
                self.add_line_number(self.cp as u16, line as u16);
            }
        }
        self.pending_stat_pos = NOPOS;
    }

    pub(crate) fn add_line_number(&mut self, start_pc: u16, line_number: u16) {
        if self.line_debug_info {
            if self
                .line_info
                .last()
                .is_some_and(|e| e.start_pc == start_pc)
            {
                self.line_info.pop();
            }
            if self
                .line_info
                .last()
                .is_none_or(|e| e.line_number != line_number)
            {
                self.line_info.push(LineEntry {
                    start_pc,
                    line_number,
                });
            }
        }
    }

    // -----------------------------------------------------------------------
    // Local variable slots & scopes (`newLocal`, `setDefined`, `endScopes`)
    // -----------------------------------------------------------------------

    fn alloc_local_slot(&mut self, width: usize) -> usize {
        let reg = self.nextreg;
        self.nextreg = reg + width;
        if self.nextreg > self.max_locals {
            self.max_locals = self.nextreg;
        }
        reg
    }

    pub(crate) fn new_local_temp(&mut self, ctx: &CompilerContext<'_>, ty: TypeId) -> usize {
        let w = Self::width(ctx, ty);
        self.alloc_local_slot(w)
    }

    pub(crate) fn new_local(&mut self, ctx: &mut CompilerContext<'_>, var_sym: SymId) -> usize {
        let ty = ctx.syms[var_sym].ty;
        let w = Self::width(ctx, ty);
        let reg = self.alloc_local_slot(w);
        if let SymKind::Var(ref mut v) = ctx.syms[var_sym].detail {
            v.adr = reg as i32;
        }
        let vt = VerificationType::from_type(ctx, ty);
        self.add_local_var(ctx, var_sym, vt, reg);
        reg
    }

    pub(crate) fn new_local_with_vtype(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        var_sym: SymId,
        vtype: VerificationType,
    ) -> usize {
        let reg = self.alloc_local_slot(vtype.width());
        if let SymKind::Var(ref mut v) = ctx.syms[var_sym].detail {
            v.adr = reg as i32;
        }
        self.add_local_var(ctx, var_sym, vtype, reg);
        reg
    }

    fn add_local_var(
        &mut self,
        ctx: &CompilerContext<'_>,
        var_sym: SymId,
        vtype: VerificationType,
        adr: usize,
    ) {
        if adr >= self.lvar.len() {
            self.lvar.resize(adr + 1, None);
        }
        if self.pending_jumps.is_some() {
            self.resolve_pending(ctx);
        }
        self.lvar[adr] = Some(LocalVar::new(var_sym, vtype, adr as u16));
        self.state.excl_defined(adr);
    }

    fn adjust_alive_ranges(&mut self, old_cp: u16, delta: i32) {
        for lv in self.lvar.iter_mut().flatten() {
            for r in &mut lv.alive_ranges {
                if r.closed() && u32::from(r.start_pc) + u32::from(r.length) >= u32::from(old_cp) {
                    r.length = (i32::from(r.length) + delta).max(0) as u16;
                }
            }
        }
    }

    pub(crate) fn set_defined_bits(&mut self, ctx: &CompilerContext<'_>, new_defined: &[u64]) {
        if !self.alive {
            return;
        }
        let max_words = self.state.defined.len().max(new_defined.len());
        for word in 0..max_words {
            let old_w = self.state.defined.get(word).copied().unwrap_or(0);
            let new_w = new_defined.get(word).copied().unwrap_or(0);
            let mut diff = old_w ^ new_w;
            while diff != 0 {
                let bit = diff.trailing_zeros() as usize;
                diff &= diff - 1;
                let adr = word * 64 + bit;
                if adr >= self.nextreg {
                    self.state.excl_defined(adr);
                } else if self.state.is_defined(adr) {
                    self.set_undefined(ctx, adr);
                } else {
                    self.set_defined(adr);
                }
            }
        }
    }

    pub(crate) fn set_defined(&mut self, adr: usize) {
        if let Some(Some(lv)) = self.lvar.get_mut(adr) {
            self.state.incl_defined(adr);
            if self.cp < usize::from(u16::MAX) {
                lv.open_range(self.cp as u16);
            }
        } else {
            self.state.excl_defined(adr);
        }
    }

    pub(crate) fn set_undefined(&mut self, ctx: &CompilerContext<'_>, adr: usize) {
        self.state.excl_defined(adr);
        if adr < self.lvar.len()
            && self.lvar[adr]
                .as_ref()
                .is_some_and(LocalVar::is_last_range_initialized)
        {
            let cur = self.cur_cp(ctx);
            let Some(mut v) = self.lvar[adr].take() else {
                return;
            };
            let start = v.alive_ranges.last().map_or(0, |r| r.start_pc);
            let len = cur.saturating_sub(usize::from(start));
            if len < usize::from(u16::MAX) {
                self.lvar[adr] = Some(v.dup());
                v.close_range(len as u16);
                self.fill_local_var_position(ctx, &v);
                self.put_var(ctx, v);
            } else {
                v.alive_ranges.pop();
                self.lvar[adr] = Some(v);
            }
        }
    }

    fn end_scope(&mut self, ctx: &CompilerContext<'_>, adr: usize) {
        if adr < self.lvar.len() && self.lvar[adr].is_some() {
            let needs_close = self.lvar[adr]
                .as_ref()
                .is_some_and(LocalVar::is_last_range_initialized);
            if needs_close {
                let cur = self.cur_cp(ctx);
                if let Some(mut v) = self.lvar[adr].take() {
                    let start = v.alive_ranges.last().map_or(0, |r| r.start_pc);
                    let len = cur.saturating_sub(usize::from(start));
                    if len < usize::from(u16::MAX) {
                        v.close_range(len as u16);
                        self.fill_local_var_position(ctx, &v);
                        self.put_var(ctx, v);
                    }
                }
            } else {
                self.lvar[adr] = None;
            }
        }
        self.state.excl_defined(adr);
    }

    fn fill_local_var_position(&mut self, ctx: &CompilerContext<'_>, lv: &LocalVar) {
        let sym = &ctx.syms[lv.sym];
        if sym.metadata.type_attributes.is_empty() {
            return;
        }
        let valid_ranges: Vec<LocalVarRange> = lv
            .alive_ranges
            .iter()
            .copied()
            .filter(|r| r.closed() && r.length > 0)
            .collect();
        if valid_ranges.is_empty() {
            return;
        }
        for ta in &sym.metadata.type_attributes {
            if !matches!(
                ta.position.target_type,
                TargetType::LocalVariable | TargetType::ResourceVariable
            ) {
                continue;
            }
            let mut filled = ta.clone();
            for r in &valid_ranges {
                filled.position.lvar_offset.push(i32::from(r.start_pc));
                filled.position.lvar_length.push(i32::from(r.length));
                filled.position.lvar_index.push(i32::from(lv.reg));
            }
            filled.position.is_valid_offset = true;
            if let Some(existing) = self.code_type_annotations.iter_mut().find(|e| {
                e.position.pos == filled.position.pos
                    && e.position.target_type == filled.position.target_type
                    && e.position.location == filled.position.location
                    && e.compound.ty == filled.compound.ty
            }) {
                existing
                    .position
                    .lvar_offset
                    .extend_from_slice(&filled.position.lvar_offset);
                existing
                    .position
                    .lvar_length
                    .extend_from_slice(&filled.position.lvar_length);
                existing
                    .position
                    .lvar_index
                    .extend_from_slice(&filled.position.lvar_index);
                existing.position.is_valid_offset = true;
            } else {
                self.code_type_annotations.push(filled);
            }
        }
    }

    pub(crate) fn fill_exception_parameter_positions(&mut self, ctx: &CompilerContext<'_>) {
        let vars = self.var_buffer.clone();
        for lv in &vars {
            let sym = &ctx.syms[lv.sym];
            if sym.metadata.type_attributes.is_empty() {
                continue;
            }
            for ta in &sym.metadata.type_attributes {
                if ta.position.target_type != TargetType::ExceptionParameter {
                    continue;
                }
                let mut filled = ta.clone();
                if filled.position.type_index >= 0 {
                    let catch_type = filled.position.type_index as u16;
                    let start_pos = filled.position.offset;
                    if let Some(idx) = self.catch_info.iter().position(|c| {
                        c.catch_type == catch_type && i32::from(c.start_pc) == start_pos
                    }) {
                        filled.position.exception_index = idx as i32;
                        self.code_type_annotations.push(filled);
                    }
                }
            }
        }
    }

    fn put_var(&mut self, ctx: &CompilerContext<'_>, var: LocalVar) {
        let sym = &ctx.syms[var.sym];
        let keep_for_exc_ta = sym
            .metadata
            .type_attributes
            .iter()
            .any(|ta| ta.position.target_type == TargetType::ExceptionParameter);
        if !self.var_debug_info && !keep_for_exc_ta {
            return;
        }
        let is_synth = (sym.flags & flags::SYNTHETIC) != 0;
        let is_lambda_param = (sym.flags & flags::PARAMETER) != 0
            && sym
                .owner
                .is_some_and(|o| (ctx.syms[o].flags & flags::LAMBDA_METHOD) != 0);
        if is_synth && !is_lambda_param {
            return;
        }
        if sym.name == ctx.names.empty {
            return;
        }
        if !var.alive_ranges.is_empty() {
            self.var_buffer.push(var);
        }
    }

    pub(crate) fn new_reg_segment(&mut self) {
        self.nextreg = self.max_locals;
    }

    pub(crate) fn end_scopes(&mut self, ctx: &CompilerContext<'_>, first: usize) {
        let prev_next = self.nextreg;
        self.nextreg = first;
        for i in first..prev_next {
            self.end_scope(ctx, i);
        }
    }
}

fn method_arg_ret(ctx: &CompilerContext<'_>, mtype: TypeId) -> (usize, TypeId) {
    let mut ty = mtype;
    if let TypeKind::ForAll { qtype, .. } = ctx.types[ty].kind {
        ty = qtype;
    }
    if let TypeKind::Method(ref mt) = ctx.types[ty].kind {
        (Code::width_of_types(ctx, &mt.argtypes), mt.restype)
    } else {
        (0, ctx.symtab.void_type)
    }
}

fn loadable_vtype(ctx: &CompilerContext<'_>, c: &LoadableConstant) -> VerificationType {
    match c {
        LoadableConstant::Int(_) => VerificationType::Int,
        LoadableConstant::Float(_) => VerificationType::Float,
        LoadableConstant::Long(_) => VerificationType::Long,
        LoadableConstant::Double(_) => VerificationType::Double,
        LoadableConstant::String(_) | LoadableConstant::Utf16(_) => {
            VerificationType::Object(ctx.symtab.string_type)
        }
        LoadableConstant::Class(_) => VerificationType::Object(ctx.symtab.class_type),
        LoadableConstant::MethodType(_) => VerificationType::Object(ctx.symtab.method_type_type),
        LoadableConstant::MethodHandle { .. } => {
            VerificationType::Object(ctx.symtab.method_handle_type)
        }
        LoadableConstant::Dynamic(sym) => {
            VerificationType::from_type(ctx, erasure(ctx, ctx.syms[*sym].ty))
        }
    }
}
