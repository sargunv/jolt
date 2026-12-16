/*
 * Copyright (c) 1999, 2022, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
//! Rust port of OpenJDK javac 25.0.3 `jvm/Items.java`.

#![expect(dead_code, reason = "complete 1:1 javac Items.java API")]

use crate::code::{ConstValue, Kind, SymId, SymKind, TypeId, TypeKind, flags};
use crate::context::CompilerContext;
use crate::jvm::bytecodes::*;
use crate::jvm::code::{Chain, Code};
use crate::jvm::pool_writer::{LoadableConstant, PoolWriter, erasure};

/// Conditional jump item (`Items.CondItem`).
#[derive(Debug, Clone)]
pub(crate) struct CondItem {
    pub(crate) opcode: u8,
    pub(crate) true_jumps: Option<Box<Chain>>,
    pub(crate) false_jumps: Option<Box<Chain>>,
}

impl CondItem {
    pub(crate) fn new(
        opcode: u8,
        true_jumps: Option<Box<Chain>>,
        false_jumps: Option<Box<Chain>>,
    ) -> Self {
        Self {
            opcode,
            true_jumps,
            false_jumps,
        }
    }

    pub(crate) fn is_true(&self) -> bool {
        self.false_jumps.is_none() && self.opcode == GOTO
    }

    pub(crate) fn is_false(&self) -> bool {
        self.true_jumps.is_none() && self.opcode == DONTGOTO
    }

    pub(crate) fn negate(self) -> Self {
        Self {
            opcode: Code::negate(self.opcode),
            true_jumps: self.false_jumps,
            false_jumps: self.true_jumps,
        }
    }

    /// Emit jump on true (`CondItem.jumpTrue`).
    pub(crate) fn mk_true_jump(
        mut self,
        ctx: &CompilerContext<'_>,
        code: &mut Code,
    ) -> Option<Box<Chain>> {
        let br = code.branch(ctx, self.opcode);
        Code::merge_chains(self.true_jumps.take(), br)
    }

    /// Emit jump on false (`CondItem.jumpFalse`).
    pub(crate) fn mk_false_jump(
        mut self,
        ctx: &CompilerContext<'_>,
        code: &mut Code,
    ) -> Option<Box<Chain>> {
        let br = code.branch(ctx, Code::negate(self.opcode));
        Code::merge_chains(self.false_jumps.take(), br)
    }

    /// Emit jump on true while keeping `true_jumps` available for subsequent fallthrough (`jumpTrue` variant).
    pub(crate) fn jump_true(
        &mut self,
        ctx: &CompilerContext<'_>,
        code: &mut Code,
    ) -> Option<Box<Chain>> {
        let br = code.branch(ctx, self.opcode);
        Code::merge_chains(self.true_jumps.take(), br)
    }

    /// Emit jump on false while keeping `true_jumps` available for fallthrough (`jumpFalse` variant).
    pub(crate) fn jump_false(
        &mut self,
        ctx: &CompilerContext<'_>,
        code: &mut Code,
    ) -> Option<Box<Chain>> {
        let br = code.branch(ctx, Code::negate(self.opcode));
        Code::merge_chains(self.false_jumps.take(), br)
    }

    /// Materialize this condition as a `0` or `1` integer on the stack (`CondItem.load`).
    pub(crate) fn load(mut self, ctx: &CompilerContext<'_>, code: &mut Code) -> Item {
        let mut true_chain = None;
        let is_false = self.is_false();
        let false_chain = self.jump_false(ctx, code);
        if !is_false {
            code.resolve_here(self.true_jumps.take());
            code.emitop0(ctx, ICONST_1);
            true_chain = code.branch(ctx, GOTO);
        }
        if false_chain.is_some() {
            code.resolve_here(false_chain);
            code.emitop0(ctx, ICONST_0);
        }
        code.resolve_here(true_chain);
        Item::Stack {
            typecode: BYTE_CODE,
        }
    }
}

/// Addressable JVM bytecode value (`com.sun.tools.javac.jvm.Items.Item`).
#[derive(Debug, Clone)]
#[expect(
    clippy::enum_variant_names,
    reason = "matches javac Items.SelfItem; Self is a Rust keyword"
)]
pub(crate) enum Item {
    Void,
    Stack {
        typecode: u8,
    },
    Immediate {
        typecode: u8,
        value: ConstValue,
    },
    Local {
        typecode: u8,
        ty: TypeId,
        reg: u16,
    },
    Static {
        typecode: u8,
        member: SymId,
    },
    Member {
        typecode: u8,
        member: SymId,
        nonvirtual: bool,
    },
    Indexed {
        typecode: u8,
    },
    SelfItem {
        is_super: bool,
    },
    Cond(CondItem),
    Assign {
        typecode: u8,
        lhs: Box<Item>,
    },
    Dynamic {
        typecode: u8,
        member: SymId,
    },
}

impl Item {
    // -----------------------------------------------------------------------
    // Constructors matching `Items.make*Item`
    // -----------------------------------------------------------------------

    pub(crate) fn make_void() -> Self {
        Self::Void
    }

    pub(crate) fn make_this() -> Self {
        Self::SelfItem { is_super: false }
    }

    pub(crate) fn make_super() -> Self {
        Self::SelfItem { is_super: true }
    }

    pub(crate) fn make_stack(ctx: &CompilerContext<'_>, ty: TypeId) -> Self {
        let tc = Code::typecode(ctx, ty);
        Self::make_stack_code(tc)
    }

    pub(crate) fn make_stack_code(typecode: u8) -> Self {
        if typecode == VOID_CODE {
            Self::Void
        } else {
            Self::Stack { typecode }
        }
    }

    pub(crate) fn make_indexed(ctx: &CompilerContext<'_>, ty: TypeId) -> Self {
        Self::Indexed {
            typecode: Code::typecode(ctx, ty),
        }
    }

    pub(crate) fn make_local(ctx: &CompilerContext<'_>, var_sym: SymId) -> Self {
        let ty = erasure(ctx, ctx.syms[var_sym].ty);
        let reg = match &ctx.syms[var_sym].detail {
            SymKind::Var(v) => v.adr.max(0) as u16,
            _ => 0,
        };
        Self::Local {
            typecode: Code::typecode(ctx, ty),
            ty,
            reg,
        }
    }

    pub(crate) fn make_local_reg(ctx: &CompilerContext<'_>, ty: TypeId, reg: u16) -> Self {
        let e = erasure(ctx, ty);
        Self::Local {
            typecode: Code::typecode(ctx, e),
            ty: e,
            reg,
        }
    }

    pub(crate) fn make_static(ctx: &CompilerContext<'_>, member: SymId) -> Self {
        let ty = erasure(ctx, ctx.syms[member].ty);
        Self::Static {
            typecode: Code::typecode(ctx, ty),
            member,
        }
    }

    pub(crate) fn make_dynamic(ctx: &CompilerContext<'_>, member: SymId) -> Self {
        let ty = erasure(ctx, ctx.syms[member].ty);
        Self::Dynamic {
            typecode: Code::typecode(ctx, ty),
            member,
        }
    }

    pub(crate) fn make_member(ctx: &CompilerContext<'_>, member: SymId, nonvirtual: bool) -> Self {
        let ty = erasure(ctx, ctx.syms[member].ty);
        Self::Member {
            typecode: Code::typecode(ctx, ty),
            member,
            nonvirtual,
        }
    }

    pub(crate) fn make_immediate(ctx: &CompilerContext<'_>, ty: TypeId, value: ConstValue) -> Self {
        Self::Immediate {
            typecode: Code::typecode(ctx, ty),
            value,
        }
    }

    pub(crate) fn make_assign(lhs: Self) -> Self {
        let tc = lhs.typecode();
        Self::Assign {
            typecode: tc,
            lhs: Box::new(lhs),
        }
    }

    pub(crate) fn make_cond(
        opcode: u8,
        true_jumps: Option<Box<Chain>>,
        false_jumps: Option<Box<Chain>>,
    ) -> Self {
        Self::Cond(CondItem::new(opcode, true_jumps, false_jumps))
    }

    // -----------------------------------------------------------------------
    // Properties
    // -----------------------------------------------------------------------

    pub(crate) fn typecode(&self) -> u8 {
        match self {
            Self::Void => VOID_CODE,
            Self::Stack { typecode }
            | Self::Immediate { typecode, .. }
            | Self::Local { typecode, .. }
            | Self::Static { typecode, .. }
            | Self::Member { typecode, .. }
            | Self::Indexed { typecode }
            | Self::Assign { typecode, .. }
            | Self::Dynamic { typecode, .. } => *typecode,
            Self::SelfItem { .. } => OBJECT_CODE,
            Self::Cond(_) => BYTE_CODE,
        }
    }

    /// Number of stack slots currently occupied by this item (`Item.width`).
    pub(crate) fn width(&self) -> usize {
        match self {
            Self::Stack { typecode } => Code::width_of_code(*typecode),
            Self::Indexed { .. } => 2,
            Self::Member { .. } => 1,
            Self::Assign { typecode, lhs } => lhs.width() + Code::width_of_code(*typecode),
            Self::Void
            | Self::Immediate { .. }
            | Self::Local { .. }
            | Self::Static { .. }
            | Self::SelfItem { .. }
            | Self::Dynamic { .. } => 0,
            Self::Cond(_) => 0,
        }
    }

    // -----------------------------------------------------------------------
    // Operations (`load`, `store`, `invoke`, `duplicate`, `drop`, `stash`, `coerce`, `mk_cond`, `incr`)
    // -----------------------------------------------------------------------

    /// Generate code to load this item onto the stack (`Item.load`).
    pub(crate) fn load(
        self,
        ctx: &CompilerContext<'_>,
        code: &mut Code,
        pool: &mut PoolWriter,
    ) -> Self {
        match self {
            Self::Void => Self::Void,
            Self::Stack { typecode } => Self::Stack { typecode },
            Self::Indexed { typecode } => {
                code.emitop0(ctx, IALOAD + typecode);
                Self::make_stack_code(typecode)
            }
            Self::SelfItem { .. } => {
                code.emitop0(ctx, ALOAD_0);
                Self::Stack {
                    typecode: OBJECT_CODE,
                }
            }
            Self::Local { typecode, reg, .. } => {
                if reg <= 3 {
                    code.emitop0(ctx, ILOAD_0 + Code::truncate(typecode) * 4 + reg as u8);
                } else {
                    code.emitop1w(ctx, ILOAD + Code::truncate(typecode), reg);
                }
                Self::make_stack_code(typecode)
            }
            Self::Static { typecode, member } => {
                code.emitop2_field(ctx, pool, GETSTATIC, member);
                Self::make_stack_code(typecode)
            }
            Self::Dynamic { typecode, member } => {
                debug_assert_eq!(ctx.syms[member].kind, Kind::Var);
                code.emit_ldc(ctx, pool, &LoadableConstant::Dynamic(member));
                Self::make_stack_code(typecode)
            }
            Self::Member {
                typecode, member, ..
            } => {
                code.emitop2_field(ctx, pool, GETFIELD, member);
                Self::make_stack_code(typecode)
            }
            Self::Immediate { typecode, value } => {
                match typecode {
                    INT_CODE | BYTE_CODE | SHORT_CODE | CHAR_CODE => {
                        let ival = value.as_int().unwrap_or(0);
                        if (-1..=5).contains(&ival) {
                            code.emitop0(ctx, (i32::from(ICONST_0) + ival) as u8);
                        } else if (i32::from(i8::MIN)..=i32::from(i8::MAX)).contains(&ival) {
                            code.emitop1(ctx, BIPUSH, ival as i8 as u8);
                        } else if (i32::from(i16::MIN)..=i32::from(i16::MAX)).contains(&ival) {
                            code.emitop2(ctx, SIPUSH, ival as i16 as u16);
                        } else {
                            code.emit_ldc(ctx, pool, &LoadableConstant::Int(ival));
                        }
                    }
                    LONG_CODE => {
                        let lval = value.as_long().unwrap_or(0);
                        if lval == 0 || lval == 1 {
                            code.emitop0(ctx, LCONST_0 + lval as u8);
                        } else {
                            code.emit_ldc(ctx, pool, &LoadableConstant::Long(lval));
                        }
                    }
                    FLOAT_CODE => {
                        let fval = value.as_float().unwrap_or(0.0);
                        if is_pos_zero_f32(fval) || fval == 1.0 || fval == 2.0 {
                            code.emitop0(ctx, FCONST_0 + fval as u8);
                        } else {
                            code.emit_ldc(ctx, pool, &LoadableConstant::Float(fval));
                        }
                    }
                    DOUBLE_CODE => {
                        let dval = value.as_double().unwrap_or(0.0);
                        if is_pos_zero_f64(dval) || dval == 1.0 {
                            code.emitop0(ctx, DCONST_0 + dval as u8);
                        } else {
                            code.emit_ldc(ctx, pool, &LoadableConstant::Double(dval));
                        }
                    }
                    OBJECT_CODE => {
                        let lc = LoadableConstant::from_const_value(&value);
                        code.emit_ldc(ctx, pool, &lc);
                    }
                    _ => unreachable!("unexpected immediate typecode {typecode}"),
                }
                Self::make_stack_code(typecode)
            }
            Self::Assign { typecode, lhs } => {
                lhs.stash(ctx, code, typecode);
                lhs.store(ctx, code, pool);
                Self::make_stack_code(typecode)
            }
            Self::Cond(cond) => cond.load(ctx, code),
        }
    }

    /// Generate code to store top of stack into this item (`Item.store`).
    pub(crate) fn store(&self, ctx: &CompilerContext<'_>, code: &mut Code, pool: &mut PoolWriter) {
        match self {
            Self::Indexed { typecode } => {
                code.emitop0(ctx, IASTORE + *typecode);
            }
            Self::Local { typecode, reg, .. } => {
                if *reg <= 3 {
                    code.emitop0(ctx, ISTORE_0 + Code::truncate(*typecode) * 4 + *reg as u8);
                } else {
                    code.emitop1w(ctx, ISTORE + Code::truncate(*typecode), *reg);
                }
                code.set_defined(usize::from(*reg));
            }
            Self::Static { member, .. } => {
                code.emitop2_field(ctx, pool, PUTSTATIC, *member);
            }
            Self::Member { member, .. } => {
                code.emitop2_field(ctx, pool, PUTFIELD, *member);
            }
            _ => panic!("store unsupported for item {self:?}"),
        }
    }

    /// Generate code to invoke the method represented by this item (`Item.invoke`).
    pub(crate) fn invoke(
        &self,
        ctx: &CompilerContext<'_>,
        code: &mut Code,
        pool: &mut PoolWriter,
    ) -> Self {
        match self {
            Self::Static { member, .. } => {
                let mtype = method_erased_type(ctx, *member);
                let rescode = method_return_typecode(ctx, mtype);
                code.emit_invokestatic(ctx, pool, *member, mtype);
                Self::make_stack_code(rescode)
            }
            Self::Dynamic { member, .. } => {
                let mtype = method_erased_type(ctx, *member);
                let rescode = method_return_typecode(ctx, mtype);
                code.emit_invokedynamic(ctx, pool, *member, mtype);
                Self::make_stack_code(rescode)
            }
            Self::Member {
                member, nonvirtual, ..
            } => {
                let mtype = method_erased_type(ctx, *member);
                let rescode = method_return_typecode(ctx, mtype);
                let owner_is_iface = ctx.syms[*member]
                    .owner
                    .is_some_and(|o| (ctx.syms[o].flags & flags::INTERFACE) != 0);
                if owner_is_iface && !*nonvirtual {
                    code.emit_invokeinterface(ctx, pool, *member, mtype);
                } else if *nonvirtual {
                    code.emit_invokespecial(ctx, pool, *member, mtype);
                } else {
                    code.emit_invokevirtual(ctx, pool, *member, mtype);
                }
                Self::make_stack_code(rescode)
            }
            _ => panic!("invoke unsupported for item {self:?}"),
        }
    }

    /// Duplicate this item on the operand stack (`Item.duplicate`).
    pub(crate) fn duplicate(
        &self,
        ctx: &CompilerContext<'_>,
        code: &mut Code,
        pool: &mut PoolWriter,
    ) {
        match self {
            Self::Stack { typecode } => {
                code.emitop0(
                    ctx,
                    if Code::width_of_code(*typecode) == 2 {
                        DUP2
                    } else {
                        DUP
                    },
                );
            }
            Self::Indexed { .. } => {
                code.emitop0(ctx, DUP2);
            }
            Self::Member { .. } => {
                code.emitop0(ctx, DUP);
            }
            Self::Assign { .. } | Self::Cond(_) => {
                let loaded = self.clone().load(ctx, code, pool);
                loaded.duplicate(ctx, code, pool);
            }
            _ => {}
        }
    }

    /// Drop/discard this item (`Item.drop`).
    pub(crate) fn drop(self, ctx: &CompilerContext<'_>, code: &mut Code, pool: &mut PoolWriter) {
        match self {
            Self::Stack { typecode } => {
                code.emitop0(
                    ctx,
                    if Code::width_of_code(typecode) == 2 {
                        POP2
                    } else {
                        POP
                    },
                );
            }
            Self::Indexed { .. } => {
                code.emitop0(ctx, POP2);
            }
            Self::Member { .. } => {
                code.emitop0(ctx, POP);
            }
            Self::Assign { lhs, .. } => {
                lhs.store(ctx, code, pool);
            }
            Self::Cond(cond) => {
                let loaded = cond.load(ctx, code);
                loaded.drop(ctx, code, pool);
            }
            _ => {}
        }
    }

    /// Stash a copy of top-of-stack (with `toscode`) underneath this item (`Item.stash`).
    pub(crate) fn stash(&self, ctx: &CompilerContext<'_>, code: &mut Code, toscode: u8) {
        let tos_w = Code::width_of_code(toscode);
        match self {
            Self::Stack { typecode } => {
                let base = if Code::width_of_code(*typecode) == 2 {
                    DUP_X2
                } else {
                    DUP_X1
                };
                code.emitop0(ctx, base + 3 * (tos_w - 1) as u8);
            }
            Self::Indexed { .. } => {
                code.emitop0(ctx, DUP_X2 + 3 * (tos_w - 1) as u8);
            }
            Self::Member { .. } => {
                code.emitop0(ctx, DUP_X1 + 3 * (tos_w - 1) as u8);
            }
            Self::Void
            | Self::Immediate { .. }
            | Self::Local { .. }
            | Self::Static { .. }
            | Self::SelfItem { .. }
            | Self::Dynamic { .. } => {
                code.emitop0(ctx, if tos_w == 2 { DUP2 } else { DUP });
            }
            Self::Assign { .. } | Self::Cond(_) => {
                panic!("stash unsupported for item {self:?}");
            }
        }
    }

    /// Increment a local variable item (`LocalItem.incr`).
    pub(crate) fn incr(
        &self,
        ctx: &CompilerContext<'_>,
        code: &mut Code,
        pool: &mut PoolWriter,
        x: i32,
    ) {
        if let Self::Local { typecode, reg, .. } = *self {
            if typecode == INT_CODE && (i32::from(i16::MIN)..=i32::from(i16::MAX)).contains(&x) {
                code.emitop1w_iinc(ctx, reg, x as i16);
            } else {
                let _ = self.clone().load(ctx, code, pool);
                if x >= 0 {
                    Self::make_immediate(ctx, ctx.symtab.int_type, ConstValue::Int(x))
                        .load(ctx, code, pool);
                    code.emitop0(ctx, IADD);
                } else {
                    Self::make_immediate(
                        ctx,
                        ctx.symtab.int_type,
                        ConstValue::Int(x.wrapping_neg()),
                    )
                    .load(ctx, code, pool);
                    code.emitop0(ctx, ISUB);
                }
                Self::make_stack_code(INT_CODE).coerce_code(ctx, code, pool, typecode);
                self.store(ctx, code, pool);
            }
        } else {
            panic!("incr called on non-local item {self:?}");
        }
    }

    /// Turn this item into a testable `CondItem` (`Item.mkCond`).
    pub(crate) fn mk_cond(
        self,
        ctx: &CompilerContext<'_>,
        code: &mut Code,
        pool: &mut PoolWriter,
    ) -> CondItem {
        match self {
            Self::Cond(c) => c,
            Self::Immediate { value, .. } => {
                let ival = value.as_int().unwrap_or(0);
                CondItem::new(if ival != 0 { GOTO } else { DONTGOTO }, None, None)
            }
            other => {
                other.load(ctx, code, pool);
                CondItem::new(IFNE, None, None)
            }
        }
    }

    /// Coerce item to target type (`Item.coerce(Type)`).
    pub(crate) fn coerce(
        self,
        ctx: &CompilerContext<'_>,
        code: &mut Code,
        pool: &mut PoolWriter,
        target_type: TypeId,
    ) -> Self {
        self.coerce_code(ctx, code, pool, Code::typecode(ctx, target_type))
    }

    /// Coerce item to target typecode (`Item.coerce(int)`).
    pub(crate) fn coerce_code(
        self,
        ctx: &CompilerContext<'_>,
        code: &mut Code,
        pool: &mut PoolWriter,
        targetcode: u8,
    ) -> Self {
        let typecode = self.typecode();
        if typecode == targetcode {
            return self;
        }
        if let Self::Immediate { ref value, .. } = self {
            let num = numeric_convert(value, targetcode);
            if let Some(converted) = num {
                if targetcode == INT_CODE
                    && Code::truncate(typecode) == INT_CODE
                    && typecode != CHAR_CODE
                {
                    return self;
                }
                return Self::Immediate {
                    typecode: targetcode,
                    value: converted,
                };
            }
        }
        self.load(ctx, code, pool);
        let typecode1 = Code::truncate(typecode);
        let targetcode1 = Code::truncate(targetcode);
        if typecode1 != targetcode1 && typecode1 <= DOUBLE_CODE && targetcode1 <= DOUBLE_CODE {
            let offset = if targetcode1 > typecode1 {
                targetcode1 - 1
            } else {
                targetcode1
            };
            code.emitop0(ctx, I2L + typecode1 * 3 + offset);
        }
        if targetcode != targetcode1 && (BYTE_CODE..=SHORT_CODE).contains(&targetcode) {
            code.emitop0(ctx, INT2BYTE + targetcode - BYTE_CODE);
        }
        Self::make_stack_code(targetcode)
    }
}

fn is_pos_zero_f32(x: f32) -> bool {
    x == 0.0f32 && x.is_sign_positive()
}

fn is_pos_zero_f64(x: f64) -> bool {
    x == 0.0f64 && x.is_sign_positive()
}

fn numeric_convert(val: &ConstValue, targetcode: u8) -> Option<ConstValue> {
    let as_i32 = match *val {
        ConstValue::Int(v) => Some(v),
        ConstValue::Long(v) => Some(v as i32),
        ConstValue::Float(v) => Some(v as i32),
        ConstValue::Double(v) => Some(v as i32),
        _ => None,
    }?;
    let as_i64 = match *val {
        ConstValue::Int(v) => i64::from(v),
        ConstValue::Long(v) => v,
        ConstValue::Float(v) => v as i64,
        ConstValue::Double(v) => v as i64,
        _ => 0,
    };
    let as_f32 = match *val {
        ConstValue::Int(v) => v as f32,
        ConstValue::Long(v) => v as f32,
        ConstValue::Float(v) => v,
        ConstValue::Double(v) => v as f32,
        _ => 0.0,
    };
    let as_f64 = match *val {
        ConstValue::Int(v) => f64::from(v),
        ConstValue::Long(v) => v as f64,
        ConstValue::Float(v) => f64::from(v),
        ConstValue::Double(v) => v,
        _ => 0.0,
    };
    match targetcode {
        INT_CODE => Some(ConstValue::Int(as_i32)),
        LONG_CODE => Some(ConstValue::Long(as_i64)),
        FLOAT_CODE => Some(ConstValue::Float(as_f32)),
        DOUBLE_CODE => Some(ConstValue::Double(as_f64)),
        BYTE_CODE => Some(ConstValue::Int(i32::from(as_i32 as i8))),
        CHAR_CODE => Some(ConstValue::Int(i32::from(as_i32 as u16))),
        SHORT_CODE => Some(ConstValue::Int(i32::from(as_i32 as i16))),
        _ => None,
    }
}

fn method_erased_type(ctx: &CompilerContext<'_>, member: SymId) -> TypeId {
    ctx.syms[member]
        .erasure_field
        .unwrap_or_else(|| erasure(ctx, ctx.syms[member].ty))
}

fn method_return_typecode(ctx: &CompilerContext<'_>, mtype: TypeId) -> u8 {
    let mut ty = mtype;
    if let TypeKind::ForAll { qtype, .. } = ctx.types[ty].kind {
        ty = qtype;
    }
    if let TypeKind::Method(ref mt) = ctx.types[ty].kind {
        Code::typecode(ctx, erasure(ctx, mt.restype))
    } else {
        VOID_CODE
    }
}
