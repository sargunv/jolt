/*
 * Copyright (c) 1999, 2021, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
// Rust port of OpenJDK javac 25.0.3 comp/ConstFold.java.

use crate::code::{ConstValue, TypeId, TypeTag};
use crate::context::CompilerContext;
use crate::jvm::bytecodes as bc;

fn canon_f32(v: f32) -> f32 {
    if v.is_nan() {
        f32::from_bits(0x7fc0_0000)
    } else {
        v
    }
}

fn canon_f64(v: f64) -> f64 {
    if v.is_nan() {
        f64::from_bits(0x7ff8_0000_0000_0000)
    } else {
        v
    }
}

fn b2i(b: bool) -> i32 {
    i32::from(b)
}

fn int_val(cv: &ConstValue) -> Option<i32> {
    match *cv {
        ConstValue::Int(v) => Some(v),
        ConstValue::Long(v) => Some(v as i32),
        ConstValue::Float(v) => Some(v as i32),
        ConstValue::Double(v) => Some(v as i32),
        _ => None,
    }
}

fn long_val(cv: &ConstValue) -> Option<i64> {
    match *cv {
        ConstValue::Int(v) => Some(i64::from(v)),
        ConstValue::Long(v) => Some(v),
        ConstValue::Float(v) => Some(v as i64),
        ConstValue::Double(v) => Some(v as i64),
        _ => None,
    }
}

fn float_val(cv: &ConstValue) -> Option<f32> {
    match *cv {
        ConstValue::Int(v) => Some(v as f32),
        ConstValue::Long(v) => Some(v as f32),
        ConstValue::Float(v) => Some(v),
        ConstValue::Double(v) => Some(v as f32),
        _ => None,
    }
}

fn double_val(cv: &ConstValue) -> Option<f64> {
    match *cv {
        ConstValue::Int(v) => Some(f64::from(v)),
        ConstValue::Long(v) => Some(v as f64),
        ConstValue::Float(v) => Some(f64::from(v)),
        ConstValue::Double(v) => Some(v),
        _ => None,
    }
}

fn needs_utf16(ty_tag: TypeTag, cv: &ConstValue) -> bool {
    match (ty_tag, cv) {
        (_, ConstValue::Utf16(_)) => true,
        (TypeTag::Char, ConstValue::Int(v)) => matches!(*v as u16, 0xD800..=0xDFFF),
        _ => false,
    }
}

fn append_utf16(ty_tag: TypeTag, cv: &ConstValue, out: &mut Vec<u16>) {
    match (ty_tag, cv) {
        (_, ConstValue::Utf16(u)) => out.extend_from_slice(u),
        (TypeTag::Char, ConstValue::Int(v)) => out.push(*v as u16),
        _ => out.extend(string_val(ty_tag, cv).encode_utf16()),
    }
}

fn const_string_eq(l: &ConstValue, r: &ConstValue) -> bool {
    match (l, r) {
        (ConstValue::String(a), ConstValue::Utf16(b))
        | (ConstValue::Utf16(b), ConstValue::String(a)) => a.encode_utf16().eq(b.iter().copied()),
        _ => l == r,
    }
}

fn string_val(ty_tag: TypeTag, cv: &ConstValue) -> String {
    match (ty_tag, cv) {
        (TypeTag::Boolean, ConstValue::Int(v)) => {
            if *v != 0 {
                "true".into()
            } else {
                "false".into()
            }
        }
        (TypeTag::Char, ConstValue::Int(v)) => char::from_u32((*v as u16) as u32)
            .map(|c| c.to_string())
            .unwrap_or_default(),
        (_, ConstValue::Int(v)) => v.to_string(),
        (_, ConstValue::Long(v)) => v.to_string(),
        (_, ConstValue::Float(v)) => java_float_string(*v),
        (_, ConstValue::Double(v)) => java_double_string(*v),
        (_, ConstValue::String(s)) => s.clone(),
        (_, ConstValue::Utf16(u)) => String::from_utf16_lossy(u),
    }
}

/// Format a finite, non-zero shortest-round-trip scientific string from Rust's `{:E}`
/// (e.g. `"3.25E0"`, `"1E-4"`, `"1E7"`, `"4.9E-324"`) according to Java's
/// `Double.toString` / `Float.toString` specification:
/// - Plain decimal when `1e-3 <= |v| < 1e7` (exponent `-3..=6`), always with a decimal point
///   and at least one digit before and after `.`.
/// - Scientific notation `d.dddEexp` otherwise (no `+` on positive exponents, and `.0` if
///   there is only one significant digit).
fn format_java_decimal(neg: bool, sci: &str) -> String {
    let (mantissa, exp_str) = sci.split_once('E').unwrap_or((sci, "0"));
    let exp: i32 = exp_str.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|&c| c != '.').collect();
    let mut out = String::with_capacity(digits.len() + 12);
    if neg {
        out.push('-');
    }
    if (-3..7).contains(&exp) {
        let len = digits.len() as i32;
        if exp < 0 {
            out.push_str("0.");
            for _ in 0..(-exp - 1) {
                out.push('0');
            }
            out.push_str(&digits);
        } else if exp + 1 >= len {
            out.push_str(&digits);
            for _ in 0..(exp + 1 - len) {
                out.push('0');
            }
            out.push_str(".0");
        } else {
            let split = (exp + 1) as usize;
            out.push_str(&digits[..split]);
            out.push('.');
            out.push_str(&digits[split..]);
        }
    } else {
        let mut chars = digits.chars();
        if let Some(first) = chars.next() {
            out.push(first);
        }
        out.push('.');
        let rest: &str = &digits[1..];
        if rest.is_empty() {
            out.push('0');
        } else {
            out.push_str(rest);
        }
        out.push('E');
        out.push_str(&exp.to_string());
    }
    out
}

pub(crate) fn java_float_string(v: f32) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v.is_sign_negative() {
            "-Infinity".into()
        } else {
            "Infinity".into()
        };
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0.0".into()
        } else {
            "0.0".into()
        };
    }
    let abs = v.abs();
    let mut sci = format!("{abs:E}");
    if abs.is_subnormal()
        && let Some((mantissa, _)) = sci.split_once('E')
        && !mantissa.contains('.')
    {
        sci = format!("{abs:.1E}");
    }
    format_java_decimal(v.is_sign_negative(), &sci)
}

pub(crate) fn java_double_string(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v.is_sign_negative() {
            "-Infinity".into()
        } else {
            "Infinity".into()
        };
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0.0".into()
        } else {
            "0.0".into()
        };
    }
    let abs = v.abs();
    let mut sci = format!("{abs:E}");
    if abs.is_subnormal()
        && let Some((mantissa, _)) = sci.split_once('E')
        && !mantissa.contains('.')
    {
        sci = format!("{abs:.1E}");
    }
    format_java_decimal(v.is_sign_negative(), &sci)
}

/// Fold unary operation (`ConstFold.fold1`).
pub(crate) fn fold1(ctx: &mut CompilerContext<'_>, opcode: i32, operand: TypeId) -> Option<TypeId> {
    let od = ctx.types[operand].metadata.const_value.clone()?;
    let int_t = ctx.symtab.int_type;
    let bool_t = ctx.symtab.boolean_type;
    let long_t = ctx.symtab.long_type;
    let float_t = ctx.symtab.float_type;
    let double_t = ctx.symtab.double_type;
    match opcode {
        x if x == i32::from(bc::NOP) => Some(operand),
        x if x == i32::from(bc::INEG) => Some(
            ctx.types
                .alloc_const(int_t, ConstValue::Int(int_val(&od)?.wrapping_neg())),
        ),
        x if x == i32::from(bc::IXOR) => Some(
            ctx.types
                .alloc_const(int_t, ConstValue::Int(!int_val(&od)?)),
        ),
        x if x == bc::BOOL_NOT || x == i32::from(bc::IFEQ) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&od)? == 0))),
        ),
        x if x == i32::from(bc::IFNE) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&od)? != 0))),
        ),
        x if x == i32::from(bc::IFLT) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&od)? < 0))),
        ),
        x if x == i32::from(bc::IFGT) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&od)? > 0))),
        ),
        x if x == i32::from(bc::IFLE) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&od)? <= 0))),
        ),
        x if x == i32::from(bc::IFGE) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&od)? >= 0))),
        ),
        x if x == i32::from(bc::LNEG) => Some(
            ctx.types
                .alloc_const(long_t, ConstValue::Long(long_val(&od)?.wrapping_neg())),
        ),
        x if x == i32::from(bc::LXOR) => Some(
            ctx.types
                .alloc_const(long_t, ConstValue::Long(!long_val(&od)?)),
        ),
        x if x == i32::from(bc::FNEG) => Some(
            ctx.types
                .alloc_const(float_t, ConstValue::Float(canon_f32(-float_val(&od)?))),
        ),
        x if x == i32::from(bc::DNEG) => Some(
            ctx.types
                .alloc_const(double_t, ConstValue::Double(canon_f64(-double_val(&od)?))),
        ),
        _ => None,
    }
}

/// Fold binary operation (`ConstFold.fold2`).
#[expect(
    clippy::too_many_lines,
    reason = "1:1 switch table from javac ConstFold.fold2"
)]
pub(crate) fn fold2(
    ctx: &mut CompilerContext<'_>,
    opcode: i32,
    left: TypeId,
    right: TypeId,
) -> Option<TypeId> {
    if opcode > bc::PRE_MASK {
        let t1 = fold2(ctx, opcode >> bc::PRE_SHIFT, left, right)?;
        if ctx.types[t1].metadata.const_value.is_none() {
            return Some(t1);
        }
        return fold1(ctx, opcode & bc::PRE_MASK, t1);
    }

    let l = ctx.types[left].metadata.const_value.clone()?;
    let r = ctx.types[right].metadata.const_value.clone()?;
    let l_tag = ctx.types[left].tag;
    let r_tag = ctx.types[right].tag;

    let int_t = ctx.symtab.int_type;
    let bool_t = ctx.symtab.boolean_type;
    let long_t = ctx.symtab.long_type;
    let float_t = ctx.symtab.float_type;
    let double_t = ctx.symtab.double_type;
    let str_t = ctx.symtab.string_type;

    match opcode {
        x if x == i32::from(bc::IADD) => Some(ctx.types.alloc_const(
            int_t,
            ConstValue::Int(int_val(&l)?.wrapping_add(int_val(&r)?)),
        )),
        x if x == i32::from(bc::ISUB) => Some(ctx.types.alloc_const(
            int_t,
            ConstValue::Int(int_val(&l)?.wrapping_sub(int_val(&r)?)),
        )),
        x if x == i32::from(bc::IMUL) => Some(ctx.types.alloc_const(
            int_t,
            ConstValue::Int(int_val(&l)?.wrapping_mul(int_val(&r)?)),
        )),
        x if x == i32::from(bc::IDIV) => {
            let rv = int_val(&r)?;
            if rv == 0 {
                return None;
            }
            Some(
                ctx.types
                    .alloc_const(int_t, ConstValue::Int(int_val(&l)?.wrapping_div(rv))),
            )
        }
        x if x == i32::from(bc::IMOD) => {
            let rv = int_val(&r)?;
            if rv == 0 {
                return None;
            }
            Some(
                ctx.types
                    .alloc_const(int_t, ConstValue::Int(int_val(&l)?.wrapping_rem(rv))),
            )
        }
        x if x == i32::from(bc::IAND) => {
            let res_t = if l_tag == TypeTag::Boolean {
                bool_t
            } else {
                int_t
            };
            Some(
                ctx.types
                    .alloc_const(res_t, ConstValue::Int(int_val(&l)? & int_val(&r)?)),
            )
        }
        x if x == bc::BOOL_AND => Some(ctx.types.alloc_const(
            bool_t,
            ConstValue::Int(b2i((int_val(&l)? & int_val(&r)?) != 0)),
        )),
        x if x == i32::from(bc::IOR) => {
            let res_t = if l_tag == TypeTag::Boolean {
                bool_t
            } else {
                int_t
            };
            Some(
                ctx.types
                    .alloc_const(res_t, ConstValue::Int(int_val(&l)? | int_val(&r)?)),
            )
        }
        x if x == bc::BOOL_OR => Some(ctx.types.alloc_const(
            bool_t,
            ConstValue::Int(b2i((int_val(&l)? | int_val(&r)?) != 0)),
        )),
        x if x == i32::from(bc::IXOR) => {
            let res_t = if l_tag == TypeTag::Boolean {
                bool_t
            } else {
                int_t
            };
            Some(
                ctx.types
                    .alloc_const(res_t, ConstValue::Int(int_val(&l)? ^ int_val(&r)?)),
            )
        }
        x if x == i32::from(bc::ISHL) || x == bc::ISHLL => Some(ctx.types.alloc_const(
            int_t,
            ConstValue::Int(int_val(&l)?.wrapping_shl(int_val(&r)? as u32)),
        )),
        x if x == i32::from(bc::ISHR) || x == bc::ISHRL => Some(ctx.types.alloc_const(
            int_t,
            ConstValue::Int(int_val(&l)?.wrapping_shr(int_val(&r)? as u32)),
        )),
        x if x == i32::from(bc::IUSHR) || x == bc::IUSHRL => Some(ctx.types.alloc_const(
            int_t,
            ConstValue::Int(((int_val(&l)? as u32).wrapping_shr(int_val(&r)? as u32)) as i32),
        )),
        x if x == i32::from(bc::IF_ICMPEQ) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&l)? == int_val(&r)?))),
        ),
        x if x == i32::from(bc::IF_ICMPNE) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&l)? != int_val(&r)?))),
        ),
        x if x == i32::from(bc::IF_ICMPLT) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&l)? < int_val(&r)?))),
        ),
        x if x == i32::from(bc::IF_ICMPGT) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&l)? > int_val(&r)?))),
        ),
        x if x == i32::from(bc::IF_ICMPLE) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&l)? <= int_val(&r)?))),
        ),
        x if x == i32::from(bc::IF_ICMPGE) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(int_val(&l)? >= int_val(&r)?))),
        ),
        x if x == i32::from(bc::LADD) => Some(ctx.types.alloc_const(
            long_t,
            ConstValue::Long(long_val(&l)?.wrapping_add(long_val(&r)?)),
        )),
        x if x == i32::from(bc::LSUB) => Some(ctx.types.alloc_const(
            long_t,
            ConstValue::Long(long_val(&l)?.wrapping_sub(long_val(&r)?)),
        )),
        x if x == i32::from(bc::LMUL) => Some(ctx.types.alloc_const(
            long_t,
            ConstValue::Long(long_val(&l)?.wrapping_mul(long_val(&r)?)),
        )),
        x if x == i32::from(bc::LDIV) => {
            let rv = long_val(&r)?;
            if rv == 0 {
                return None;
            }
            Some(
                ctx.types
                    .alloc_const(long_t, ConstValue::Long(long_val(&l)?.wrapping_div(rv))),
            )
        }
        x if x == i32::from(bc::LMOD) => {
            let rv = long_val(&r)?;
            if rv == 0 {
                return None;
            }
            Some(
                ctx.types
                    .alloc_const(long_t, ConstValue::Long(long_val(&l)?.wrapping_rem(rv))),
            )
        }
        x if x == i32::from(bc::LAND) => Some(
            ctx.types
                .alloc_const(long_t, ConstValue::Long(long_val(&l)? & long_val(&r)?)),
        ),
        x if x == i32::from(bc::LOR) => Some(
            ctx.types
                .alloc_const(long_t, ConstValue::Long(long_val(&l)? | long_val(&r)?)),
        ),
        x if x == i32::from(bc::LXOR) => Some(
            ctx.types
                .alloc_const(long_t, ConstValue::Long(long_val(&l)? ^ long_val(&r)?)),
        ),
        x if x == i32::from(bc::LSHL) || x == bc::LSHLL => Some(ctx.types.alloc_const(
            long_t,
            ConstValue::Long(long_val(&l)?.wrapping_shl(int_val(&r)? as u32)),
        )),
        x if x == i32::from(bc::LSHR) || x == bc::LSHRL => Some(ctx.types.alloc_const(
            long_t,
            ConstValue::Long(long_val(&l)?.wrapping_shr(int_val(&r)? as u32)),
        )),
        // Matches javac 25.0.3 ConstFold.java line 230: `lushr` only (omits `lushrl`).
        x if x == i32::from(bc::LUSHR) => Some(ctx.types.alloc_const(
            long_t,
            ConstValue::Long(((long_val(&l)? as u64).wrapping_shr(int_val(&r)? as u32)) as i64),
        )),
        x if x == i32::from(bc::LCMP) => {
            let lv = long_val(&l)?;
            let rv = long_val(&r)?;
            let c = if lv < rv {
                -1
            } else if lv > rv {
                1
            } else {
                0
            };
            Some(ctx.types.alloc_const(int_t, ConstValue::Int(c)))
        }
        x if x == i32::from(bc::FADD) => Some(ctx.types.alloc_const(
            float_t,
            ConstValue::Float(canon_f32(float_val(&l)? + float_val(&r)?)),
        )),
        x if x == i32::from(bc::FSUB) => Some(ctx.types.alloc_const(
            float_t,
            ConstValue::Float(canon_f32(float_val(&l)? - float_val(&r)?)),
        )),
        x if x == i32::from(bc::FMUL) => Some(ctx.types.alloc_const(
            float_t,
            ConstValue::Float(canon_f32(float_val(&l)? * float_val(&r)?)),
        )),
        x if x == i32::from(bc::FDIV) => Some(ctx.types.alloc_const(
            float_t,
            ConstValue::Float(canon_f32(float_val(&l)? / float_val(&r)?)),
        )),
        x if x == i32::from(bc::FMOD) => Some(ctx.types.alloc_const(
            float_t,
            ConstValue::Float(canon_f32(float_val(&l)? % float_val(&r)?)),
        )),
        x if x == i32::from(bc::FCMPG) || x == i32::from(bc::FCMPL) => {
            let lv = float_val(&l)?;
            let rv = float_val(&r)?;
            let c = if lv < rv {
                -1
            } else if lv > rv {
                1
            } else if lv == rv {
                0
            } else if x == i32::from(bc::FCMPG) {
                1
            } else {
                -1
            };
            Some(ctx.types.alloc_const(int_t, ConstValue::Int(c)))
        }
        x if x == i32::from(bc::DADD) => Some(ctx.types.alloc_const(
            double_t,
            ConstValue::Double(canon_f64(double_val(&l)? + double_val(&r)?)),
        )),
        x if x == i32::from(bc::DSUB) => Some(ctx.types.alloc_const(
            double_t,
            ConstValue::Double(canon_f64(double_val(&l)? - double_val(&r)?)),
        )),
        x if x == i32::from(bc::DMUL) => Some(ctx.types.alloc_const(
            double_t,
            ConstValue::Double(canon_f64(double_val(&l)? * double_val(&r)?)),
        )),
        x if x == i32::from(bc::DDIV) => Some(ctx.types.alloc_const(
            double_t,
            ConstValue::Double(canon_f64(double_val(&l)? / double_val(&r)?)),
        )),
        x if x == i32::from(bc::DMOD) => Some(ctx.types.alloc_const(
            double_t,
            ConstValue::Double(canon_f64(double_val(&l)? % double_val(&r)?)),
        )),
        x if x == i32::from(bc::DCMPG) || x == i32::from(bc::DCMPL) => {
            let lv = double_val(&l)?;
            let rv = double_val(&r)?;
            let c = if lv < rv {
                -1
            } else if lv > rv {
                1
            } else if lv == rv {
                0
            } else if x == i32::from(bc::DCMPG) {
                1
            } else {
                -1
            };
            Some(ctx.types.alloc_const(int_t, ConstValue::Int(c)))
        }
        x if x == i32::from(bc::IF_ACMPEQ) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(const_string_eq(&l, &r)))),
        ),
        x if x == i32::from(bc::IF_ACMPNE) => Some(
            ctx.types
                .alloc_const(bool_t, ConstValue::Int(b2i(!const_string_eq(&l, &r)))),
        ),
        x if x == bc::STRING_ADD => {
            if needs_utf16(l_tag, &l) || needs_utf16(r_tag, &r) {
                let mut units = Vec::new();
                append_utf16(l_tag, &l, &mut units);
                append_utf16(r_tag, &r, &mut units);
                let cv =
                    String::from_utf16(&units).map_or(ConstValue::Utf16(units), ConstValue::String);
                Some(ctx.types.alloc_const(str_t, cv))
            } else {
                let combined = format!("{}{}", string_val(l_tag, &l), string_val(r_tag, &r));
                Some(ctx.types.alloc_const(str_t, ConstValue::String(combined)))
            }
        }
        _ => None,
    }
}

/// Coerce a constant type to a target type (`ConstFold.coerce`).
pub(crate) fn coerce(ctx: &mut CompilerContext<'_>, etype: TypeId, ttype: TypeId) -> TypeId {
    let etag = ctx.types[etype].tag;
    let ttag = ctx.types[ttype].tag;
    if etag == ttag && ctx.types[etype].tsym == ctx.types[ttype].tsym {
        return etype;
    }
    if etag.is_numeric()
        && let Some(cv) = ctx.types[etype].metadata.const_value.clone()
    {
        match ttag {
            TypeTag::Byte => {
                if let Some(v) = int_val(&cv) {
                    return ctx
                        .types
                        .alloc_const(ctx.symtab.byte_type, ConstValue::Int(i32::from(v as i8)));
                }
            }
            TypeTag::Char => {
                if let Some(v) = int_val(&cv) {
                    return ctx
                        .types
                        .alloc_const(ctx.symtab.char_type, ConstValue::Int(i32::from(v as u16)));
                }
            }
            TypeTag::Short => {
                if let Some(v) = int_val(&cv) {
                    return ctx
                        .types
                        .alloc_const(ctx.symtab.short_type, ConstValue::Int(i32::from(v as i16)));
                }
            }
            TypeTag::Int => {
                if let Some(v) = int_val(&cv) {
                    return ctx
                        .types
                        .alloc_const(ctx.symtab.int_type, ConstValue::Int(v));
                }
            }
            TypeTag::Long => {
                if let Some(v) = long_val(&cv) {
                    return ctx
                        .types
                        .alloc_const(ctx.symtab.long_type, ConstValue::Long(v));
                }
            }
            TypeTag::Float => {
                if let Some(v) = float_val(&cv) {
                    return ctx
                        .types
                        .alloc_const(ctx.symtab.float_type, ConstValue::Float(canon_f32(v)));
                }
            }
            TypeTag::Double => {
                if let Some(v) = double_val(&cv) {
                    return ctx
                        .types
                        .alloc_const(ctx.symtab.double_type, ConstValue::Double(canon_f64(v)));
                }
            }
            _ => {}
        }
    }
    ttype
}
