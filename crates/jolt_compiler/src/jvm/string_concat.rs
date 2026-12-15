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
//! Rust port of OpenJDK javac 25.0.3 `jvm/StringConcat.java` (`IndyConstants`).

use crate::code::{
    BootstrapStaticArg, Completer, ConstValue, DynamicMeta, Kind, MethodSymData, SymData, SymId,
    SymKind, TypeId, TypeTag, flags,
};
use crate::context::CompilerContext;
use crate::jvm::bytecodes::STRING_ADD;
use crate::jvm::class_file::REF_INVOKESTATIC;
use crate::jvm::codegen::Gen;
use crate::jvm::items::Item;
use crate::tree::{BinaryOp, TreeArena, TreeId, TreeKind, tree_info};

/// Maximum number of argument stack slots per `StringConcatFactory` call (`MAX_INDY_CONCAT_ARG_SLOTS`).
const MAX_INDY_CONCAT_ARG_SLOTS: usize = 200;

/// Recipe placeholder for a dynamic argument (`TAG_ARG`).
const TAG_ARG: u16 = 0x0001;

/// Recipe placeholder for a detached constant (`TAG_CONST`).
const TAG_CONST: u16 = 0x0002;

/// Emit `invokedynamic` string concatenation for a binary `lhs + rhs` expression (`Indy.makeConcat(JCBinary)`).
pub(crate) fn make_concat_binary(
    g: &mut Gen,
    ctx: &mut CompilerContext<'_>,
    lhs: TreeId,
    rhs: TreeId,
    result_type: TypeId,
) -> Item {
    let args = collect_pair(&ctx.trees, &ctx.types, &ctx.syms, lhs, rhs);
    emit(g, ctx, &args, true, result_type);
    Item::make_stack(ctx, ctx.symtab.string_type)
}

/// Emit `invokedynamic` string concatenation for a compound `lhs += rhs` expression (`Indy.makeConcat(JCAssignOp)`).
pub(crate) fn make_concat_assign_op(
    g: &mut Gen,
    ctx: &mut CompilerContext<'_>,
    lhs: TreeId,
    rhs: TreeId,
    result_type: TypeId,
) -> Item {
    let args = collect_pair(&ctx.trees, &ctx.types, &ctx.syms, lhs, rhs);
    let lhs_ty = ctx.trees[lhs].ty.unwrap_or(ctx.symtab.string_type);
    let l = g.gen_expr(ctx, lhs, lhs_ty);
    l.duplicate(ctx, g.code.as_mut().unwrap(), &mut g.pool);
    let _ = l.clone().load(ctx, g.code.as_mut().unwrap(), &mut g.pool);
    emit(g, ctx, &args, false, result_type);
    l
}

fn collect_pair(
    trees: &TreeArena,
    types: &crate::code::TypeArena,
    syms: &crate::code::SymArena,
    lhs: TreeId,
    rhs: TreeId,
) -> Vec<TreeId> {
    let mut out = Vec::new();
    collect(trees, types, syms, lhs, &mut out);
    collect(trees, types, syms, rhs, &mut out);
    out
}

fn collect(
    trees: &TreeArena,
    types: &crate::code::TypeArena,
    syms: &crate::code::SymArena,
    tree: TreeId,
    out: &mut Vec<TreeId>,
) {
    let mut stack = vec![tree];
    while let Some(cur) = stack.pop() {
        let cur = tree_info::skip_parens(trees, cur);
        let is_const = trees[cur]
            .ty
            .is_some_and(|t| types[t].metadata.const_value.is_some());
        if !is_const
            && let TreeKind::Binary {
                op: BinaryOp::Plus,
                lhs,
                rhs,
                operator,
            } = trees[cur].kind
            && operator.is_some_and(|op_sym| {
                matches!(
                    syms[op_sym].detail,
                    SymKind::Operator { opcode: STRING_ADD }
                )
            })
        {
            stack.push(rhs);
            stack.push(lhs);
            continue;
        }
        out.push(cur);
    }
}

fn split_args(ctx: &CompilerContext<'_>, args: &[TreeId]) -> Vec<Vec<TreeId>> {
    let mut splits: Vec<Vec<TreeId>> = Vec::new();
    let mut current: Vec<TreeId> = Vec::new();
    let mut slots: usize = 0;

    for &t in args {
        let tag = ctx.trees[t]
            .ty
            .map_or(TypeTag::Class, |ty| ctx.types[ty].tag);
        let need_slots = match tag {
            TypeTag::Long | TypeTag::Double => 2,
            _ => 1,
        };
        if slots + need_slots >= MAX_INDY_CONCAT_ARG_SLOTS {
            splits.push(std::mem::take(&mut current));
            slots = 0;
        }
        current.push(t);
        slots += need_slots;
    }

    if !current.is_empty() {
        splits.push(current);
    }
    splits
}

fn should_convert_to_string_eagerly(ctx: &CompilerContext<'_>, arg_type: TypeId) -> bool {
    let tag = ctx.types[arg_type].tag;
    if tag.is_primitive() {
        return false;
    }
    if ctx.symtab.unboxed_type(arg_type, &ctx.types).is_some() {
        return false;
    }
    if ctx.types[arg_type].tsym == ctx.types[ctx.symtab.string_type].tsym {
        return false;
    }
    true
}

fn emit(
    g: &mut Gen,
    ctx: &mut CompilerContext<'_>,
    args: &[TreeId],
    generate_first_arg: bool,
    result_type: TypeId,
) {
    let splits = split_args(ctx, args);
    let mut first = true;

    for chunk in &splits {
        let mut recipe: Vec<u16> = Vec::with_capacity(chunk.len());
        let mut dynamic_args: Vec<TypeId> = Vec::new();
        let mut static_args: Vec<BootstrapStaticArg> = Vec::new();

        for &arg in chunk {
            let arg_ty = ctx.trees[arg].ty.unwrap_or(ctx.symtab.object_type);
            let const_val = ctx.types[arg_ty].metadata.const_value.clone();
            if matches!(const_val, Some(ConstValue::String(ref s)) if s.is_empty())
                || matches!(const_val, Some(ConstValue::Utf16(ref u)) if u.is_empty())
            {
                continue;
            }
            if ctx.types[arg_ty].tag == TypeTag::Bot
                && matches!(ctx.trees[arg].kind, TreeKind::Literal { .. })
            {
                recipe.extend("null".encode_utf16());
            } else if let Some(cv) = const_val {
                let units = const_value_to_utf16(&cv, ctx.types[arg_ty].tag);
                if units.contains(&TAG_CONST) || units.contains(&TAG_ARG) {
                    recipe.push(TAG_CONST);
                    static_args.push(BootstrapStaticArg::Const(utf16_to_const_value(units)));
                } else {
                    recipe.extend_from_slice(&units);
                }
            } else {
                recipe.push(TAG_ARG);
                let mut dy_ty = arg_ty;
                if !first || generate_first_arg {
                    let loaded = g.gen_expr(ctx, arg, arg_ty);
                    let _ = loaded.load(ctx, g.code.as_mut().unwrap(), &mut g.pool);
                }
                if should_convert_to_string_eagerly(ctx, dy_ty) {
                    g.call_string_value_of(ctx);
                    dy_ty = ctx.symtab.string_type;
                }
                dynamic_args.push(dy_ty);
                first = false;
            }
        }

        do_call(g, ctx, result_type, recipe, static_args, dynamic_args);
    }

    if splits.len() > 1 {
        let arg_types = vec![ctx.symtab.string_type; splits.len()];
        let recipe: Vec<u16> = vec![TAG_ARG; splits.len()];
        do_call(g, ctx, result_type, recipe, Vec::new(), arg_types);
    }
}

fn do_call(
    g: &mut Gen,
    ctx: &mut CompilerContext<'_>,
    result_type: TypeId,
    recipe: Vec<u16>,
    detached_constants: Vec<BootstrapStaticArg>,
    dynamic_arg_types: Vec<TypeId>,
) {
    let indy_type = ctx.types.alloc_method(
        dynamic_arg_types,
        result_type,
        Vec::new(),
        ctx.symtab.method_class,
    );

    let bsm_sym = make_concat_with_constants_bsm(ctx);
    let mut bsm_static_args = Vec::with_capacity(1 + detached_constants.len());
    bsm_static_args.push(BootstrapStaticArg::Const(utf16_to_const_value(recipe)));
    bsm_static_args.extend(detached_constants);

    let dyn_sym = ctx.syms.alloc(SymData {
        kind: Kind::Mth,
        flags: flags::STATIC | flags::SYNTHETIC,
        name: ctx.names.make_concat_with_constants,
        owner: Some(ctx.symtab.no_symbol),
        ty: indy_type,
        erasure_field: Some(indy_type),
        completer: Completer::None,
        metadata: Default::default(),
        detail: SymKind::Method(MethodSymData {
            dynamic: Some(DynamicMeta {
                bsm: bsm_sym,
                bsm_kind: REF_INVOKESTATIC,
                static_args: bsm_static_args,
            }),
            ..Default::default()
        }),
    });

    let item = Item::make_dynamic(ctx, dyn_sym);
    let _ = item.invoke(ctx, g.code.as_mut().unwrap(), &mut g.pool);
}

fn make_concat_with_constants_bsm(ctx: &mut CompilerContext<'_>) -> SymId {
    if let Some(lookup_sym) = ctx.types[ctx.symtab.method_handles_lookup_type].tsym {
        ctx.complete(lookup_sym);
    }
    let owner = ctx.types[ctx.symtab.string_concat_factory_type]
        .tsym
        .expect("StringConcatFactory symbol");
    let obj_array = ctx
        .types
        .alloc_array(ctx.symtab.object_type, ctx.symtab.array_class);
    let bsm_type = ctx.types.alloc_method(
        vec![
            ctx.symtab.method_handles_lookup_type,
            ctx.symtab.string_type,
            ctx.symtab.method_type_type,
            ctx.symtab.string_type,
            obj_array,
        ],
        ctx.symtab.call_site_type,
        Vec::new(),
        ctx.symtab.method_class,
    );
    ctx.syms.alloc(SymData {
        kind: Kind::Mth,
        flags: flags::PUBLIC | flags::STATIC | flags::VARARGS,
        name: ctx.names.make_concat_with_constants,
        owner: Some(owner),
        ty: bsm_type,
        erasure_field: Some(bsm_type),
        completer: Completer::None,
        metadata: Default::default(),
        detail: SymKind::Method(MethodSymData::default()),
    })
}

fn utf16_to_const_value(units: Vec<u16>) -> ConstValue {
    match String::from_utf16(&units) {
        Ok(s) => ConstValue::String(s),
        Err(_) => ConstValue::Utf16(units),
    }
}

fn const_value_to_utf16(cv: &ConstValue, tag: TypeTag) -> Vec<u16> {
    match cv {
        ConstValue::Int(v) => match tag {
            TypeTag::Boolean => if *v != 0 { "true" } else { "false" }
                .encode_utf16()
                .collect(),
            TypeTag::Char => vec![*v as u16],
            _ => v.to_string().encode_utf16().collect(),
        },
        ConstValue::Long(v) => v.to_string().encode_utf16().collect(),
        ConstValue::Float(v) => {
            let s = if v.is_nan() {
                "NaN".to_owned()
            } else if v.is_infinite() {
                if v.is_sign_positive() {
                    "Infinity".to_owned()
                } else {
                    "-Infinity".to_owned()
                }
            } else if *v == 0.0 {
                if v.is_sign_negative() {
                    "-0.0".to_owned()
                } else {
                    "0.0".to_owned()
                }
            } else {
                let s = v.to_string();
                if s.contains('.') || s.contains('E') || s.contains('e') {
                    s
                } else {
                    format!("{s}.0")
                }
            };
            s.encode_utf16().collect()
        }
        ConstValue::Double(v) => {
            let s = if v.is_nan() {
                "NaN".to_owned()
            } else if v.is_infinite() {
                if v.is_sign_positive() {
                    "Infinity".to_owned()
                } else {
                    "-Infinity".to_owned()
                }
            } else if *v == 0.0 {
                if v.is_sign_negative() {
                    "-0.0".to_owned()
                } else {
                    "0.0".to_owned()
                }
            } else {
                let s = v.to_string();
                if s.contains('.') || s.contains('E') || s.contains('e') {
                    s
                } else {
                    format!("{s}.0")
                }
            };
            s.encode_utf16().collect()
        }
        ConstValue::String(s) => s.encode_utf16().collect(),
        ConstValue::Utf16(u) => u.clone(),
    }
}
