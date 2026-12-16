/*
 * Copyright (c) 2015, 2024, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
// Rust port of OpenJDK javac 25.0.3 comp/Operators.java.

use crate::code::{Completer, Kind, SymData, SymId, SymKind, TypeId, TypeKind, TypeTag, types};
use crate::comp::check;
use crate::context::CompilerContext;
use crate::jvm::bytecodes as bc;
use crate::tree::{BinaryOp, UnaryOp};
use crate::util::Pos;

/// Unbox `ty` (following `TypeVar` / `Captured` / `Intersection` upper bounds) or return `ty`.
fn unboxed_or_type(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    if let Some(prim) = ctx.symtab.unboxed_type(ty, &ctx.types) {
        return prim;
    }
    let mut cur = ty;
    for _ in 0..16 {
        let next = match ctx.types[cur].kind {
            TypeKind::TypeVar { .. } | TypeKind::Captured { .. } | TypeKind::Wildcard { .. } => {
                types::upper_bound(ctx, cur)
            }
            TypeKind::Class(ref ct) if ct.is_intersection => match ct.supertype_field {
                Some(sup) => sup,
                None => break,
            },
            _ => break,
        };
        if next == cur {
            break;
        }
        if let Some(prim) = ctx.symtab.unboxed_type(next, &ctx.types) {
            return prim;
        }
        cur = next;
    }
    ty
}

/// Return the canonical non-constant primitive `TypeId` for a primitive `TypeTag`.
fn base_primitive_type(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    match ctx.types[ty].tag {
        TypeTag::Byte => ctx.symtab.byte_type,
        TypeTag::Char => ctx.symtab.char_type,
        TypeTag::Short => ctx.symtab.short_type,
        TypeTag::Int => ctx.symtab.int_type,
        TypeTag::Long => ctx.symtab.long_type,
        TypeTag::Float => ctx.symtab.float_type,
        TypeTag::Double => ctx.symtab.double_type,
        TypeTag::Boolean => ctx.symtab.boolean_type,
        _ => ty,
    }
}

/// JLS §5.6.1 unary numeric promotion (`Operators.unaryPromotion`).
pub(crate) fn unary_promotion(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    let unboxed = unboxed_or_type(ctx, ty);
    match ctx.types[unboxed].tag {
        TypeTag::Byte | TypeTag::Short | TypeTag::Char | TypeTag::Int => ctx.symtab.int_type,
        TypeTag::Long => ctx.symtab.long_type,
        TypeTag::Float => ctx.symtab.float_type,
        TypeTag::Double => ctx.symtab.double_type,
        TypeTag::Boolean => ctx.symtab.boolean_type,
        _ => unboxed,
    }
}

/// JLS §5.6.2 binary numeric promotion (`Operators.binaryPromotion`).
pub(crate) fn binary_promotion(ctx: &CompilerContext<'_>, t1: TypeId, t2: TypeId) -> TypeId {
    let u1 = unboxed_or_type(ctx, t1);
    let u2 = unboxed_or_type(ctx, t2);
    let tag1 = ctx.types[u1].tag;
    let tag2 = ctx.types[u2].tag;
    if tag1.is_numeric() && tag2.is_numeric() {
        if tag1 == TypeTag::Double || tag2 == TypeTag::Double {
            ctx.symtab.double_type
        } else if tag1 == TypeTag::Float || tag2 == TypeTag::Float {
            ctx.symtab.float_type
        } else if tag1 == TypeTag::Long || tag2 == TypeTag::Long {
            ctx.symtab.long_type
        } else {
            ctx.symtab.int_type
        }
    } else if tag1 == TypeTag::Boolean && tag2 == TypeTag::Boolean {
        ctx.symtab.boolean_type
    } else if u1 == u2 {
        base_primitive_type(ctx, u1)
    } else {
        ctx.symtab.object_type
    }
}

fn merge_opcodes(pre: u8, post: u8) -> i32 {
    (i32::from(pre) << bc::PRE_SHIFT) | i32::from(post)
}

fn make_op(
    ctx: &mut CompilerContext<'_>,
    name: &str,
    formals: Vec<TypeId>,
    res: TypeId,
    opcode: i32,
) -> SymId {
    let name_id = ctx.names.from_str(name);
    let mtype = ctx
        .types
        .alloc_method(formals, res, Vec::new(), ctx.symtab.method_class);
    ctx.syms.alloc(SymData {
        kind: Kind::Mth,
        flags: crate::code::flags::PUBLIC | crate::code::flags::STATIC,
        name: name_id,
        owner: Some(ctx.symtab.no_symbol),
        ty: mtype,
        erasure_field: None,
        completer: Completer::None,
        metadata: Default::default(),
        detail: SymKind::Operator { opcode },
    })
}

/// Resolve a unary operator (`Operators.resolveUnary`).
pub(crate) fn resolve_unary(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    op: UnaryOp,
    arg: TypeId,
) -> SymId {
    let unboxed = types::unboxed_type_or_type(ctx, arg);
    let utag = ctx.types[unboxed].tag;
    match op {
        UnaryOp::Pos => {
            if utag.is_numeric() {
                let p = unary_promotion(ctx, arg);
                return make_op(ctx, "+", vec![p], p, i32::from(bc::NOP));
            }
        }
        UnaryOp::Neg => {
            if utag.is_numeric() {
                let p = unary_promotion(ctx, arg);
                let code = match ctx.types[p].tag {
                    TypeTag::Int => bc::INEG,
                    TypeTag::Long => bc::LNEG,
                    TypeTag::Float => bc::FNEG,
                    TypeTag::Double => bc::DNEG,
                    _ => bc::NOP,
                };
                return make_op(ctx, "-", vec![p], p, i32::from(code));
            }
        }
        UnaryOp::Compl => {
            if utag.is_integral() {
                let p = unary_promotion(ctx, arg);
                let code = if ctx.types[p].tag == TypeTag::Long {
                    bc::LXOR
                } else {
                    bc::IXOR
                };
                return make_op(ctx, "~", vec![p], p, i32::from(code));
            }
        }
        UnaryOp::Not => {
            if utag == TypeTag::Boolean {
                let b = ctx.symtab.boolean_type;
                return make_op(ctx, "!", vec![b], b, bc::BOOL_NOT);
            }
        }
        UnaryOp::PreInc | UnaryOp::PostInc | UnaryOp::PreDec | UnaryOp::PostDec => {
            if utag.is_numeric() {
                let is_inc = matches!(op, UnaryOp::PreInc | UnaryOp::PostInc);
                let name = if is_inc { "++" } else { "--" };
                let code = match utag {
                    TypeTag::Byte | TypeTag::Char | TypeTag::Short | TypeTag::Int => {
                        if is_inc {
                            bc::IADD
                        } else {
                            bc::ISUB
                        }
                    }
                    TypeTag::Long => {
                        if is_inc {
                            bc::LADD
                        } else {
                            bc::LSUB
                        }
                    }
                    TypeTag::Float => {
                        if is_inc {
                            bc::FADD
                        } else {
                            bc::FSUB
                        }
                    }
                    TypeTag::Double => {
                        if is_inc {
                            bc::DADD
                        } else {
                            bc::DSUB
                        }
                    }
                    _ => bc::NOP,
                };
                let base = base_primitive_type(ctx, unboxed);
                return make_op(ctx, name, vec![base], base, i32::from(code));
            }
        }
        UnaryOp::NullChk => {
            let obj = ctx.symtab.object_type;
            return make_op(ctx, "<*nullchk*>", vec![obj], obj, bc::NULLCHK);
        }
    }

    if ctx.types[arg].tag != TypeTag::Error && ctx.types[arg].tag != TypeTag::None {
        let op_str = unary_op_str(op);
        let arg_str = check::type_display_name(ctx, arg);
        ctx.log.error(
            pos,
            "compiler.err.operator.cant.be.applied",
            vec![op_str.to_owned(), arg_str.clone()],
            format!("bad operand type {arg_str} for unary operator '{op_str}'"),
        );
    }
    make_op(ctx, "", Vec::new(), ctx.symtab.err_type, bc::ILLEGAL)
}

fn unary_op_str(op: UnaryOp) -> &'static str {
    match op {
        UnaryOp::Pos => "+",
        UnaryOp::Neg => "-",
        UnaryOp::Not => "!",
        UnaryOp::Compl => "~",
        UnaryOp::PreInc | UnaryOp::PostInc => "++",
        UnaryOp::PreDec | UnaryOp::PostDec => "--",
        UnaryOp::NullChk => "<*nullchk*>",
    }
}

fn binary_op_str(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Or => "||",
        BinaryOp::And => "&&",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
        BinaryOp::BitAnd => "&",
        BinaryOp::Eq => "==",
        BinaryOp::Ne => "!=",
        BinaryOp::Lt => "<",
        BinaryOp::Gt => ">",
        BinaryOp::Le => "<=",
        BinaryOp::Ge => ">=",
        BinaryOp::Sl => "<<",
        BinaryOp::Sr => ">>",
        BinaryOp::Usr => ">>>",
        BinaryOp::Plus => "+",
        BinaryOp::Minus => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Mod => "%",
    }
}

/// Resolve a binary operator (`Operators.resolveBinary`).
#[expect(
    clippy::too_many_lines,
    reason = "complete 1:1 javac Operators.resolveBinary"
)]
pub(crate) fn resolve_binary(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    op: BinaryOp,
    lhs: TypeId,
    rhs: TypeId,
) -> SymId {
    let string_sym = ctx.types[ctx.symtab.string_type].tsym;
    let is_lhs_string = ctx.types[lhs].tsym == string_sym && string_sym.is_some();
    let is_rhs_string = ctx.types[rhs].tsym == string_sym && string_sym.is_some();

    if op == BinaryOp::Plus && (is_lhs_string || is_rhs_string) {
        let str_t = ctx.symtab.string_type;
        let obj_t = ctx.symtab.object_type;
        let l_arg = if ctx.types[lhs].tag.is_primitive() {
            base_primitive_type(ctx, lhs)
        } else if is_lhs_string {
            str_t
        } else {
            obj_t
        };
        let r_arg = if ctx.types[rhs].tag.is_primitive() {
            base_primitive_type(ctx, rhs)
        } else if is_rhs_string {
            str_t
        } else {
            obj_t
        };
        return make_op(ctx, "+", vec![l_arg, r_arg], str_t, bc::STRING_ADD);
    }

    let u1 = types::unboxed_type_or_type(ctx, lhs);
    let u2 = types::unboxed_type_or_type(ctx, rhs);
    let t1 = ctx.types[u1].tag;
    let t2 = ctx.types[u2].tag;
    let bool_t = ctx.symtab.boolean_type;

    match op {
        BinaryOp::Or | BinaryOp::And => {
            if t1 == TypeTag::Boolean && t2 == TypeTag::Boolean {
                let (name, code) = if op == BinaryOp::Or {
                    ("||", bc::BOOL_OR)
                } else {
                    ("&&", bc::BOOL_AND)
                };
                return make_op(ctx, name, vec![bool_t, bool_t], bool_t, code);
            }
        }
        BinaryOp::BitOr | BinaryOp::BitXor | BinaryOp::BitAnd => {
            if t1 == TypeTag::Boolean && t2 == TypeTag::Boolean {
                let (name, code) = match op {
                    BinaryOp::BitOr => ("|", bc::IOR),
                    BinaryOp::BitXor => ("^", bc::IXOR),
                    _ => ("&", bc::IAND),
                };
                return make_op(ctx, name, vec![bool_t, bool_t], bool_t, i32::from(code));
            }
            if t1.is_integral() && t2.is_integral() {
                let p = binary_promotion(ctx, lhs, rhs);
                let is_long = ctx.types[p].tag == TypeTag::Long;
                let (name, code) = match op {
                    BinaryOp::BitOr => ("|", if is_long { bc::LOR } else { bc::IOR }),
                    BinaryOp::BitXor => ("^", if is_long { bc::LXOR } else { bc::IXOR }),
                    _ => ("&", if is_long { bc::LAND } else { bc::IAND }),
                };
                return make_op(ctx, name, vec![p, p], p, i32::from(code));
            }
        }
        BinaryOp::Plus | BinaryOp::Minus | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
            if t1.is_numeric() && t2.is_numeric() {
                let p = binary_promotion(ctx, lhs, rhs);
                let ptag = ctx.types[p].tag;
                let (name, code) = match (op, ptag) {
                    (BinaryOp::Plus, TypeTag::Int) => ("+", bc::IADD),
                    (BinaryOp::Plus, TypeTag::Long) => ("+", bc::LADD),
                    (BinaryOp::Plus, TypeTag::Float) => ("+", bc::FADD),
                    (BinaryOp::Plus, TypeTag::Double) => ("+", bc::DADD),
                    (BinaryOp::Minus, TypeTag::Int) => ("-", bc::ISUB),
                    (BinaryOp::Minus, TypeTag::Long) => ("-", bc::LSUB),
                    (BinaryOp::Minus, TypeTag::Float) => ("-", bc::FSUB),
                    (BinaryOp::Minus, TypeTag::Double) => ("-", bc::DSUB),
                    (BinaryOp::Mul, TypeTag::Int) => ("*", bc::IMUL),
                    (BinaryOp::Mul, TypeTag::Long) => ("*", bc::LMUL),
                    (BinaryOp::Mul, TypeTag::Float) => ("*", bc::FMUL),
                    (BinaryOp::Mul, TypeTag::Double) => ("*", bc::DMUL),
                    (BinaryOp::Div, TypeTag::Int) => ("/", bc::IDIV),
                    (BinaryOp::Div, TypeTag::Long) => ("/", bc::LDIV),
                    (BinaryOp::Div, TypeTag::Float) => ("/", bc::FDIV),
                    (BinaryOp::Div, TypeTag::Double) => ("/", bc::DDIV),
                    (BinaryOp::Mod, TypeTag::Int) => ("%", bc::IMOD),
                    (BinaryOp::Mod, TypeTag::Long) => ("%", bc::LMOD),
                    (BinaryOp::Mod, TypeTag::Float) => ("%", bc::FMOD),
                    (BinaryOp::Mod, TypeTag::Double) => ("%", bc::DMOD),
                    _ => ("+", bc::NOP),
                };
                return make_op(ctx, name, vec![p, p], p, i32::from(code));
            }
        }
        BinaryOp::Sl | BinaryOp::Sr | BinaryOp::Usr => {
            if t1.is_integral() && t2.is_integral() {
                let lp = unary_promotion(ctx, lhs);
                let rp = unary_promotion(ctx, rhs);
                let l_long = ctx.types[lp].tag == TypeTag::Long;
                let r_long = ctx.types[rp].tag == TypeTag::Long;
                let (name, code) = match (op, l_long, r_long) {
                    (BinaryOp::Sl, false, false) => ("<<", i32::from(bc::ISHL)),
                    (BinaryOp::Sl, false, true) => ("<<", bc::ISHLL),
                    (BinaryOp::Sl, true, false) => ("<<", i32::from(bc::LSHL)),
                    (BinaryOp::Sl, true, true) => ("<<", bc::LSHLL),
                    (BinaryOp::Sr, false, false) => (">>", i32::from(bc::ISHR)),
                    (BinaryOp::Sr, false, true) => (">>", bc::ISHRL),
                    (BinaryOp::Sr, true, false) => (">>", i32::from(bc::LSHR)),
                    (BinaryOp::Sr, true, true) => (">>", bc::LSHRL),
                    (BinaryOp::Usr, false, false) => (">>>", i32::from(bc::IUSHR)),
                    (BinaryOp::Usr, false, true) => (">>>", bc::IUSHRL),
                    (BinaryOp::Usr, true, false) => (">>>", i32::from(bc::LUSHR)),
                    (BinaryOp::Usr, true, true) => (">>>", bc::LUSHRL),
                    _ => unreachable!(),
                };
                return make_op(ctx, name, vec![lp, rp], lp, code);
            }
        }
        BinaryOp::Lt | BinaryOp::Gt | BinaryOp::Le | BinaryOp::Ge => {
            if t1.is_numeric() && t2.is_numeric() {
                let p = binary_promotion(ctx, lhs, rhs);
                let ptag = ctx.types[p].tag;
                let (name, code) = match (op, ptag) {
                    (BinaryOp::Lt, TypeTag::Int) => ("<", i32::from(bc::IF_ICMPLT)),
                    (BinaryOp::Gt, TypeTag::Int) => (">", i32::from(bc::IF_ICMPGT)),
                    (BinaryOp::Le, TypeTag::Int) => ("<=", i32::from(bc::IF_ICMPLE)),
                    (BinaryOp::Ge, TypeTag::Int) => (">=", i32::from(bc::IF_ICMPGE)),
                    (BinaryOp::Lt, TypeTag::Long) => ("<", merge_opcodes(bc::LCMP, bc::IFLT)),
                    (BinaryOp::Gt, TypeTag::Long) => (">", merge_opcodes(bc::LCMP, bc::IFGT)),
                    (BinaryOp::Le, TypeTag::Long) => ("<=", merge_opcodes(bc::LCMP, bc::IFLE)),
                    (BinaryOp::Ge, TypeTag::Long) => (">=", merge_opcodes(bc::LCMP, bc::IFGE)),
                    (BinaryOp::Lt, TypeTag::Float) => ("<", merge_opcodes(bc::FCMPG, bc::IFLT)),
                    (BinaryOp::Gt, TypeTag::Float) => (">", merge_opcodes(bc::FCMPL, bc::IFGT)),
                    (BinaryOp::Le, TypeTag::Float) => ("<=", merge_opcodes(bc::FCMPG, bc::IFLE)),
                    (BinaryOp::Ge, TypeTag::Float) => (">=", merge_opcodes(bc::FCMPL, bc::IFGE)),
                    (BinaryOp::Lt, TypeTag::Double) => ("<", merge_opcodes(bc::DCMPG, bc::IFLT)),
                    (BinaryOp::Gt, TypeTag::Double) => (">", merge_opcodes(bc::DCMPL, bc::IFGT)),
                    (BinaryOp::Le, TypeTag::Double) => ("<=", merge_opcodes(bc::DCMPG, bc::IFLE)),
                    (BinaryOp::Ge, TypeTag::Double) => (">=", merge_opcodes(bc::DCMPL, bc::IFGE)),
                    _ => ("<", bc::ILLEGAL),
                };
                return make_op(ctx, name, vec![p, p], bool_t, code);
            }
        }
        BinaryOp::Eq | BinaryOp::Ne => {
            let name = if op == BinaryOp::Eq { "==" } else { "!=" };
            let lhs_prim = ctx.types[lhs].tag.is_primitive();
            let rhs_prim = ctx.types[rhs].tag.is_primitive();
            if lhs_prim || rhs_prim {
                if t1 == TypeTag::Boolean && t2 == TypeTag::Boolean {
                    let code = if op == BinaryOp::Eq {
                        bc::IF_ICMPEQ
                    } else {
                        bc::IF_ICMPNE
                    };
                    return make_op(ctx, name, vec![bool_t, bool_t], bool_t, i32::from(code));
                }
                if t1.is_numeric() && t2.is_numeric() {
                    let p = binary_promotion(ctx, lhs, rhs);
                    let code = match ctx.types[p].tag {
                        TypeTag::Int => i32::from(if op == BinaryOp::Eq {
                            bc::IF_ICMPEQ
                        } else {
                            bc::IF_ICMPNE
                        }),
                        TypeTag::Long => merge_opcodes(
                            bc::LCMP,
                            if op == BinaryOp::Eq {
                                bc::IFEQ
                            } else {
                                bc::IFNE
                            },
                        ),
                        TypeTag::Float => merge_opcodes(
                            bc::FCMPL,
                            if op == BinaryOp::Eq {
                                bc::IFEQ
                            } else {
                                bc::IFNE
                            },
                        ),
                        TypeTag::Double => merge_opcodes(
                            bc::DCMPL,
                            if op == BinaryOp::Eq {
                                bc::IFEQ
                            } else {
                                bc::IFNE
                            },
                        ),
                        _ => bc::ILLEGAL,
                    };
                    return make_op(ctx, name, vec![p, p], bool_t, code);
                }
            } else if (types::is_reference(ctx, lhs) || ctx.types[lhs].tag == TypeTag::Bot)
                && (types::is_reference(ctx, rhs) || ctx.types[rhs].tag == TypeTag::Bot)
            {
                // Reference equality (JLS §15.21.3): at least one operand must be castable to the other.
                let cap_lhs = if ctx.types[lhs].tag == TypeTag::Class {
                    types::capture(ctx, lhs)
                } else {
                    lhs
                };
                let cap_rhs = if ctx.types[rhs].tag == TypeTag::Class {
                    types::capture(ctx, rhs)
                } else {
                    rhs
                };
                let mut warn = false;
                if !types::is_castable(ctx, cap_lhs, cap_rhs, &mut warn)
                    && !types::is_castable(ctx, cap_rhs, cap_lhs, &mut warn)
                {
                    let lhs_str = check::type_display_name(ctx, lhs);
                    let rhs_str = check::type_display_name(ctx, rhs);
                    ctx.log.error(
                        pos,
                        "compiler.err.incomparable.types",
                        vec![lhs_str.clone(), rhs_str.clone()],
                        format!("incomparable types: {lhs_str} and {rhs_str}"),
                    );
                }
                let obj = ctx.symtab.object_type;
                let code = if op == BinaryOp::Eq {
                    bc::IF_ACMPEQ
                } else {
                    bc::IF_ACMPNE
                };
                return make_op(ctx, name, vec![obj, obj], bool_t, i32::from(code));
            }
        }
    }

    if ctx.types[lhs].tag != TypeTag::Error
        && ctx.types[lhs].tag != TypeTag::None
        && ctx.types[rhs].tag != TypeTag::Error
        && ctx.types[rhs].tag != TypeTag::None
    {
        let op_str = binary_op_str(op);
        let lhs_str = check::type_display_name(ctx, lhs);
        let rhs_str = check::type_display_name(ctx, rhs);
        ctx.log.error(
            pos,
            "compiler.err.operator.cant.be.applied.1",
            vec![op_str.to_owned(), lhs_str.clone(), rhs_str.clone()],
            format!("bad operand types for binary operator '{op_str}': {lhs_str}, {rhs_str}"),
        );
    }
    make_op(ctx, "", Vec::new(), ctx.symtab.err_type, bc::ILLEGAL)
}
