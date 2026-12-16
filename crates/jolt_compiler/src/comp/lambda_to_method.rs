/*
 * Copyright (c) 2010, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
//! Rust port of OpenJDK javac 25.0.3 `comp/LambdaToMethod.java`.
//!
//! Desugars `JCLambda` and `JCMemberReference` expressions into JVM
//! `invokedynamic` calls targeting `java.lang.invoke.LambdaMetafactory`:
//! - Synthesizes `private [static] synthetic lambda$<encl>$<n>` methods with
//!   exact per-enclosing-method numbering (`flags::SYNTHETIC | flags::LAMBDA_METHOD`),
//!   capturing `this` and effectively-final locals as synthetic parameters.
//! - Uses `LambdaMetafactory.metafactory` for standard lambdas/member refs and
//!   `LambdaMetafactory.altMetafactory` when serializable, intersection marker
//!   interfaces, or SAM bridge signatures are required.
//! - Synthesizes bridge lambda methods for member references needing adaptation
//!   (array constructor `T[]::new`, varargs, `super`, void-discard / boxing /
//!   receiver capture).
//! - Synthesizes `private static Object $deserializeLambda$(SerializedLambda)`
//!   for classes containing serializable lambdas or method references.

use hashbrown::{HashMap, HashSet};

use crate::code::{
    BootstrapStaticArg, Completer, ConstValue, DynamicMeta, Kind, MethodSymData, SymData, SymId,
    SymKind, TypeId, TypeKind, TypeTag, VarSymData, flags, types,
};
use crate::comp::env::EnvId;
use crate::comp::operators;
use crate::context::CompilerContext;
use crate::jvm::class_file::{
    REF_INVOKEINTERFACE, REF_INVOKESTATIC, REF_INVOKEVIRTUAL, REF_NEWINVOKESPECIAL,
};
use crate::tree::{
    BinaryOp, CaseKind, PolyKind, RefMode, ReferenceKind, TreeId, TreeKind, TreeNode, UnaryOp,
};
use crate::util::{NameId, Pos};

const FLAG_SERIALIZABLE: i32 = 1 << 0;
const FLAG_MARKERS: i32 = 1 << 1;
const FLAG_BRIDGES: i32 = 1 << 2;

/// Entry point called by `JavaCompiler.desugar` (`LambdaToMethod.translateTopLevelClass`).
pub(crate) fn translate_toplevel_class(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    _env: EnvId,
) -> TreeId {
    // Local/anonymous classes are translated as part of their enclosing top-level class;
    // avoid prematurely desugaring them if `desugar_env` visited a local class dependency early.
    if let TreeKind::ClassDecl {
        sym: Some(csym), ..
    } = ctx.trees[tree].kind
        && ctx.syms[csym]
            .owner
            .is_some_and(|o| matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var))
    {
        return tree;
    }
    let mut l2m = LambdaToMethod::new();
    l2m.translate(ctx, tree)
}

/// Information recorded for each serializable lambda in a class, used to generate
/// `$deserializeLambda$(SerializedLambda)`.
struct DeserializeCase {
    impl_method_name: String,
    impl_method_kind: u8,
    impl_class_internal: String,
    impl_method_sig: String,
    fi_class_internal: String,
    fi_method_name: String,
    fi_method_sig: String,
    captured_types: Vec<TypeId>,
    indy_sym: SymId,
    target_ty: TypeId,
}

/// Per-class state during lambda desugaring (`LambdaToMethod.KlassInfo`).
struct KlassInfo {
    class_sym: SymId,
    appended_methods: Vec<TreeId>,
    /// Per-prefix synthetic lambda counters (`lambda$<encl>$<n>`).
    synthetic_names: HashMap<String, u32>,
    deserialize_cases: Vec<DeserializeCase>,
}

impl KlassInfo {
    fn new(class_sym: SymId) -> Self {
        Self {
            class_sym,
            appended_methods: Vec::new(),
            synthetic_names: HashMap::new(),
            deserialize_cases: Vec::new(),
        }
    }

    fn next_lambda_name(&mut self, ctx: &mut CompilerContext<'_>, encl_name: &str) -> NameId {
        let prefix = format!("lambda${encl_name}$");
        let idx = self.synthetic_names.entry(prefix.clone()).or_insert(0);
        let n = *idx;
        *idx += 1;
        ctx.names.from_str(&format!("{prefix}{n}"))
    }

    fn next_serialized_lambda_name(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        encl_name: &str,
        disam: &str,
    ) -> NameId {
        let hash = java_string_hash_code(disam);
        let prefix = format!("lambda${encl_name}${:x}$", hash as u32);
        let idx = self.synthetic_names.entry(prefix.clone()).or_insert(1);
        let n = *idx;
        *idx += 1;
        ctx.names.from_str(&format!("{prefix}{n}"))
    }
}

fn expr_start_pos(trees: &crate::tree::TreeArena, mut tree: TreeId) -> Pos {
    for _ in 0..64 {
        match trees[tree].kind {
            TreeKind::Binary { lhs, .. }
            | TreeKind::Assign { lhs, .. }
            | TreeKind::AssignOp { lhs, .. } => tree = lhs,
            TreeKind::Conditional { cond, .. } => tree = cond,
            TreeKind::Apply { meth, .. } => tree = meth,
            TreeKind::Select { selected, .. } => tree = selected,
            TreeKind::Indexed { indexed, .. } => tree = indexed,
            TreeKind::InstanceOf { expr, .. } => tree = expr,
            TreeKind::Unary {
                op: UnaryOp::PostInc | UnaryOp::PostDec,
                arg,
                ..
            } => tree = arg,
            _ => return trees[tree].pos,
        }
    }
    trees[tree].pos
}

fn java_string_hash_code(s: &str) -> i32 {
    let mut h: i32 = 0;
    for unit in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(i32::from(unit));
    }
    h
}

/// Reorder `(String, V)` entries to match OpenJDK `java.util.HashMap<String, V>` iteration order
/// (initial capacity 16, load factor 0.75, `(h ^ (h >>> 16)) & (cap - 1)` bucket hashing).
fn java_hashmap_order<V>(entries: Vec<(String, V)>) -> Vec<(String, V)> {
    let mut cap: usize = 16;
    let mut threshold: usize = 12;
    let mut size: usize = 0;
    let mut table: Vec<Vec<(u32, String, V)>> = (0..cap).map(|_| Vec::new()).collect();

    for (key, val) in entries {
        let raw = java_string_hash_code(&key) as u32;
        let spread = raw ^ (raw >> 16);
        let idx = (spread as usize) & (cap - 1);
        table[idx].push((spread, key, val));
        size += 1;
        if size > threshold {
            let old_cap = cap;
            cap <<= 1;
            threshold = (cap * 3) / 4;
            let mut new_table: Vec<Vec<(u32, String, V)>> = (0..cap).map(|_| Vec::new()).collect();
            for (j, bucket) in table.into_iter().enumerate() {
                for item in bucket {
                    if (item.0 as usize & old_cap) == 0 {
                        new_table[j].push(item);
                    } else {
                        new_table[j + old_cap].push(item);
                    }
                }
            }
            table = new_table;
        }
    }

    let mut out = Vec::with_capacity(size);
    for bucket in table {
        for (_, k, v) in bucket {
            out.push((k, v));
        }
    }
    out
}

/// Active lambda translation scope for rewriting captured vars and lambda locals.
struct LambdaScope {
    owner_class: SymId,
    translated_sym: SymId,
    /// Map from original local/param `SymId` -> synthetic method parameter or remapped local `SymId`.
    var_map: HashMap<SymId, SymId>,
    /// Synthetic enclosing-instance parameter `(encl_class_sym, param_sym)` when this lambda
    /// captures `Outer.this` on a `static` lambda method (e.g. JEP 513 early construction).
    outer_this_param: Option<(SymId, SymId)>,
}

struct CaptureFlags<'a> {
    own_this: bool,
    encl_this: bool,
    local_class_defs: &'a HashMap<SymId, TreeId>,
}

struct LambdaToMethod {
    klass_stack: Vec<KlassInfo>,
    /// Current enclosing method/initializer name used for `lambda$<encl>$<n>`.
    encl_method_name: String,
    encl_method_sym: Option<SymId>,
    /// Variable whose initializer is currently being translated (`LambdaToMethod.pendingVar`).
    pending_var: Option<SymId>,
    lambda_scopes: Vec<LambdaScope>,
    /// Local class `ClassDecl` trees indexed by class `SymId`, so lambdas instantiating a local
    /// class can transitively capture that local class's free variables.
    local_class_defs: HashMap<SymId, TreeId>,
}

impl LambdaToMethod {
    fn new() -> Self {
        Self {
            klass_stack: Vec::new(),
            encl_method_name: String::new(),
            encl_method_sym: None,
            pending_var: None,
            lambda_scopes: Vec::new(),
            local_class_defs: HashMap::new(),
        }
    }

    fn current_class_sym(&self, ctx: &CompilerContext<'_>) -> SymId {
        self.klass_stack
            .last()
            .map_or(ctx.symtab.no_symbol, |k| k.class_sym)
    }

    // ========================================================================
    // AST & symbol helpers
    // ========================================================================

    fn make_type_tree(ctx: &mut CompilerContext<'_>, pos: Pos, ty: TypeId) -> TreeId {
        match ctx.types[ty].kind {
            TypeKind::Primitive | TypeKind::Void => {
                let tag = ctx.types[ty].tag;
                ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ty),
                    kind: TreeKind::TypeIdent { typetag: tag },
                })
            }
            TypeKind::Array { elemtype } => {
                let et = Self::make_type_tree(ctx, pos, elemtype);
                ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ty),
                    kind: TreeKind::TypeArray { elemtype: et },
                })
            }
            _ => {
                let sym = ctx.types[ty].tsym;
                let name = sym.map_or(ctx.names.empty, |s| ctx.syms[s].name);
                ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ty),
                    kind: TreeKind::Ident { name, sym },
                })
            }
        }
    }

    fn make_ident(ctx: &mut CompilerContext<'_>, pos: Pos, sym: SymId) -> TreeId {
        let ty = ctx.syms[sym].ty;
        let name = ctx.syms[sym].name;
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::Ident {
                name,
                sym: Some(sym),
            },
        })
    }

    fn make_this(ctx: &mut CompilerContext<'_>, pos: Pos, class_sym: SymId) -> TreeId {
        let cty = types::erasure(ctx, ctx.syms[class_sym].ty);
        let this_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::FINAL | flags::HASINIT,
            name: ctx.names._this,
            owner: Some(class_sym),
            ty: cty,
            erasure_field: Some(cty),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                pos,
                ..Default::default()
            }),
        });
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(cty),
            kind: TreeKind::Ident {
                name: ctx.names._this,
                sym: Some(this_sym),
            },
        })
    }

    fn make_null_check(
        ctx: &mut CompilerContext<'_>,
        expr: TreeId,
        current_class: SymId,
    ) -> TreeId {
        // `Attr.makeNullCheck` (running after `Lower` in javac): skip null check for
        // `new C(...)`, bare `this`/`super`, and `CurrentClass.this`/`CurrentClass.super`.
        // Parenthesized `(this)` and enclosing `Outer.this` DO get a null check.
        let mut inner = expr;
        while let TreeKind::TypeCast { expr: e, .. } = ctx.trees[inner].kind {
            inner = e;
        }
        match ctx.trees[inner].kind {
            TreeKind::NewClass { .. } => return expr,
            TreeKind::Ident { name, .. } if name == ctx.names._this || name == ctx.names._super => {
                return expr;
            }
            TreeKind::Select { selected, name, .. }
                if (name == ctx.names._this || name == ctx.names._super)
                    && crate::tree::tree_info::symbol(&ctx.trees, selected)
                        == Some(current_class) =>
            {
                return expr;
            }
            _ => {}
        }
        let pos = ctx.trees[expr].pos;
        let ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
        let op = operators::resolve_unary(ctx, pos, UnaryOp::NullChk, ty);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::Unary {
                op: UnaryOp::NullChk,
                arg: expr,
                operator: Some(op),
            },
        })
    }

    fn make_cast(ctx: &mut CompilerContext<'_>, pos: Pos, expr: TreeId, target: TypeId) -> TreeId {
        let ety = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
        if types::is_same_type(ctx, ety, target) {
            return expr;
        }
        let clazz = Self::make_type_tree(ctx, pos, target);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(target),
            kind: TreeKind::TypeCast { clazz, expr },
        })
    }

    fn make_string_lit(ctx: &mut CompilerContext<'_>, pos: Pos, s: String) -> TreeId {
        let sty = ctx
            .types
            .alloc_const(ctx.symtab.string_type, ConstValue::String(s.clone()));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(sty),
            kind: TreeKind::Literal {
                typetag: TypeTag::Class,
                value: Some(ConstValue::String(s)),
            },
        })
    }

    fn make_int_lit(ctx: &mut CompilerContext<'_>, pos: Pos, v: i32) -> TreeId {
        let ity = ctx
            .types
            .alloc_const(ctx.symtab.int_type, ConstValue::Int(v));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ity),
            kind: TreeKind::Literal {
                typetag: TypeTag::Int,
                value: Some(ConstValue::Int(v)),
            },
        })
    }

    fn lookup_method(
        ctx: &mut CompilerContext<'_>,
        owner_ty: TypeId,
        name: NameId,
        param_tys: &[TypeId],
        ret_ty: TypeId,
        is_static: bool,
    ) -> SymId {
        if let Some(csym) = ctx.types[owner_ty].tsym {
            ctx.complete(csym);
            let members = types::members_closure_symbols(ctx, owner_ty, false);
            for msym in members {
                if ctx.syms[msym].kind == Kind::Mth
                    && ctx.syms[msym].name == name
                    && ctx.syms[msym].is_static() == is_static
                {
                    let p = types::param_types(ctx, ctx.syms[msym].ty);
                    if p.len() == param_tys.len() {
                        return msym;
                    }
                }
            }
            let mtype = ctx.types.alloc_method(
                param_tys.to_vec(),
                ret_ty,
                Vec::new(),
                ctx.symtab.method_class,
            );
            return ctx.syms.alloc(SymData {
                kind: Kind::Mth,
                flags: flags::PUBLIC | if is_static { flags::STATIC } else { 0 },
                name,
                owner: Some(csym),
                ty: mtype,
                erasure_field: Some(mtype),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Method(MethodSymData::default()),
            });
        }
        ctx.symtab.no_symbol
    }

    fn ref_kind_for_method(ctx: &CompilerContext<'_>, sym: SymId, _current_class: SymId) -> u8 {
        if ctx.syms[sym].name == ctx.names.init {
            return REF_NEWINVOKESPECIAL;
        }
        if ctx.syms[sym].is_static() {
            return REF_INVOKESTATIC;
        }
        // Java 11+ nestmates (`allowPrivateInvokeVirtual == true`): private instance
        // methods use `REF_invokeVirtual` / `REF_invokeInterface` rather than `REF_invokeSpecial`.
        if ctx.syms[sym]
            .owner
            .is_some_and(|o| ctx.syms[o].is_interface())
        {
            return REF_INVOKEINTERFACE;
        }
        REF_INVOKEVIRTUAL
    }

    // ========================================================================
    // Free variable / `this` capture analysis for lambdas
    // ========================================================================

    /// Check whether `ancestor` is a strictly enclosing class of `cls`.
    fn is_subtype_sym(ctx: &CompilerContext<'_>, sub: SymId, sup: SymId) -> bool {
        if sub == sup {
            return true;
        }
        let mut stack = vec![sub];
        let mut visited: HashSet<SymId> = HashSet::new();
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if cur == sup {
                return true;
            }
            if let TypeKind::Class(ref ct) = ctx.types[ctx.syms[cur].ty].kind {
                if let Some(st) = ct.supertype_field
                    && let Some(ss) = ctx.types[st].tsym
                {
                    stack.push(ss);
                }
                if let Some(ref intfs) = ct.interfaces_field {
                    for &it in intfs {
                        if let Some(is) = ctx.types[it].tsym {
                            stack.push(is);
                        }
                    }
                }
            }
        }
        false
    }

    fn is_enclosing_class(ctx: &CompilerContext<'_>, cls: SymId, ancestor: SymId) -> bool {
        let mut cur = ctx.syms[cls].owner;
        for _ in 0..64 {
            let Some(s) = cur else { break };
            if s == ancestor {
                return true;
            }
            cur = ctx.syms[s].owner;
        }
        false
    }

    /// Return the immediately enclosing class of `sym` (walking `owner` to the first `Kind::Typ`).
    fn enclosing_class_of(ctx: &CompilerContext<'_>, sym: SymId) -> Option<SymId> {
        let mut cur = ctx.syms[sym].owner;
        for _ in 0..64 {
            let Some(s) = cur else { break };
            if ctx.syms[s].kind == Kind::Typ {
                return Some(s);
            }
            cur = ctx.syms[s].owner;
        }
        None
    }

    fn analyze_lambda_captures(
        &self,
        ctx: &CompilerContext<'_>,
        lambda_params: &[TreeId],
        body: TreeId,
        current_class: SymId,
        encl_is_static: bool,
    ) -> (bool, bool, Vec<SymId>) {
        let mut declared: HashSet<SymId> = HashSet::new();
        for &p in lambda_params {
            if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[p].kind {
                declared.insert(s);
            }
        }
        let mut flags = CaptureFlags {
            own_this: false,
            encl_this: false,
            local_class_defs: &self.local_class_defs,
        };
        let mut captured_locals: Vec<SymId> = Vec::new();
        let mut seen_captured: HashSet<SymId> = HashSet::new();
        let mut seen_classes: HashSet<SymId> = HashSet::new();

        Self::scan_captures(
            ctx,
            body,
            current_class,
            encl_is_static,
            &mut declared,
            &mut seen_classes,
            &mut flags,
            &mut captured_locals,
            &mut seen_captured,
        );
        (flags.own_this, flags.encl_this, captured_locals)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "recursive capture scan carries visitor state matching javac LambdaToMethod"
    )]
    fn scan_captures(
        ctx: &CompilerContext<'_>,
        tree: TreeId,
        current_class: SymId,
        encl_is_static: bool,
        declared: &mut HashSet<SymId>,
        seen_classes: &mut HashSet<SymId>,
        captures_this: &mut CaptureFlags<'_>,
        captured_locals: &mut Vec<SymId>,
        seen_captured: &mut HashSet<SymId>,
    ) {
        match &ctx.trees[tree].kind {
            TreeKind::VarDecl { init, sym, .. } => {
                if let Some(s) = *sym {
                    declared.insert(s);
                }
                if let Some(e) = *init {
                    Self::scan_captures(
                        ctx,
                        e,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
            }
            TreeKind::Ident { name, sym } => {
                if *name == ctx.names._this || *name == ctx.names._super {
                    if seen_classes.is_empty() {
                        captures_this.own_this = true;
                    }
                    return;
                }
                let Some(s) = *sym else { return };
                // Lambda parameters and locals declared inside this lambda body never capture
                // `this` or outer locals (even in field initializers where a lambda parameter's
                // owner may be the enclosing class symbol rather than a method symbol).
                if declared.contains(&s) {
                    return;
                }
                // Compile-time constant vars are inlined by Gen and do not need capture.
                if ctx.syms[s].kind == Kind::Var
                    && let SymKind::Var(ref v) = ctx.syms[s].detail
                    && v.const_value.is_some()
                {
                    return;
                }
                let owner_kind = ctx.syms[s].owner.map(|o| ctx.syms[o].kind);
                // Parameters and locals of an enclosing lambda in a field initializer may still
                // have `owner = ClassSymbol` (`Kind::Typ`) rather than `Kind::Mth`, so also check
                // `PARAMETER` / `is_param` and whether `s` is actually a field in `owner.members_field`.
                let is_local_or_param = ctx.syms[s].kind == Kind::Var
                    && (matches!(owner_kind, Some(Kind::Mth | Kind::Var))
                        || (ctx.syms[s].flags & flags::PARAMETER) != 0
                        || matches!(&ctx.syms[s].detail, SymKind::Var(v) if v.is_param)
                        || ctx.syms[s].owner.is_some_and(|o| {
                            if let SymKind::Class(ref cdata) = ctx.syms[o].detail
                                && let Some(sc) = cdata.members_field
                            {
                                !ctx.scopes
                                    .get_symbols_by_name(sc, ctx.syms[s].name)
                                    .contains(&s)
                            } else {
                                false
                            }
                        }));
                if is_local_or_param {
                    if !declared.contains(&s) && seen_captured.insert(s) {
                        captured_locals.push(s);
                    }
                } else if matches!(ctx.syms[s].kind, Kind::Var | Kind::Mth)
                    && !ctx.syms[s].is_static()
                    && ctx.syms[s].owner.is_none_or(|o| {
                        let is_priv = (ctx.syms[s].flags & flags::PRIVATE) != 0;
                        !seen_classes
                            .iter()
                            .any(|&sc| sc == o || (!is_priv && Self::is_subtype_sym(ctx, sc, o)))
                    })
                {
                    // Implicit instance field/method access on `this` or enclosing class
                    // (not owned by or inherited by a local/anonymous class declared inside this lambda).
                    if let Some(owner) = ctx.syms[s].owner
                        && Self::is_enclosing_class(ctx, current_class, owner)
                    {
                        captures_this.encl_this = true;
                    } else if !encl_is_static {
                        captures_this.own_this = true;
                    }
                }
            }
            TreeKind::Select { selected, name, .. } => {
                if *name == ctx.names._this || *name == ctx.names._super {
                    let qual_sym = crate::tree::tree_info::symbol(&ctx.trees, *selected);
                    let qual_is_seen = qual_sym.is_some_and(|s| seen_classes.contains(&s));
                    if !qual_is_seen {
                        if qual_sym == Some(current_class) {
                            captures_this.own_this = true;
                        } else {
                            captures_this.encl_this = true;
                        }
                    }
                } else {
                    Self::scan_captures(
                        ctx,
                        *selected,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
            }
            TreeKind::ClassDecl { defs, sym, .. } => {
                if let Some(csym) = *sym {
                    // A non-static local/anonymous class directly inside a lambda captures the
                    // enclosing instance indicated by its `outer_field` (`current_class` -> `own_this`,
                    // outer enclosing class in early construction context -> `encl_this`).
                    if !encl_is_static
                        && seen_classes.is_empty()
                        && (ctx.syms[csym].flags & (flags::STATIC | flags::NOOUTERTHIS)) == 0
                        && !ctx.syms[csym].is_interface()
                        && !ctx.syms[csym].is_enum()
                        && !ctx.syms[csym].is_record()
                    {
                        let outer_ty = types::enclosing_type(ctx, ctx.syms[csym].ty);
                        if ctx.types[outer_ty].tag == TypeTag::Class
                            && let Some(outer_sym) = ctx.types[outer_ty].tsym
                        {
                            if outer_sym == current_class {
                                captures_this.own_this = true;
                            } else if Self::is_enclosing_class(ctx, current_class, outer_sym) {
                                captures_this.encl_this = true;
                            }
                        }
                    }
                    seen_classes.insert(csym);
                }
                // Local / anonymous class inside lambda may capture outer locals/this.
                for &d in defs {
                    Self::scan_captures(
                        ctx,
                        d,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
            }
            TreeKind::MethodDecl { params, body, .. } => {
                for &p in params {
                    if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[p].kind {
                        declared.insert(s);
                    }
                }
                if let Some(b) = *body {
                    Self::scan_captures(
                        ctx,
                        b,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
            }
            TreeKind::Block { stats, .. } => {
                for &s in stats {
                    Self::scan_captures(
                        ctx,
                        s,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
            }
            TreeKind::DoWhileLoop { body, cond } | TreeKind::WhileLoop { cond, body } => {
                Self::scan_captures(
                    ctx,
                    *cond,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
                Self::scan_captures(
                    ctx,
                    *body,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                for &i in init {
                    Self::scan_captures(
                        ctx,
                        i,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
                if let Some(c) = *cond {
                    Self::scan_captures(
                        ctx,
                        c,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
                for &s in step {
                    Self::scan_captures(
                        ctx,
                        s,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
                Self::scan_captures(
                    ctx,
                    *body,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[*var].kind {
                    declared.insert(s);
                }
                Self::scan_captures(
                    ctx,
                    *expr,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
                Self::scan_captures(
                    ctx,
                    *body,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
            }
            TreeKind::LabeledStatement { body, .. }
            | TreeKind::Exec { expr: body }
            | TreeKind::Throw { expr: body }
            | TreeKind::Yield { value: body, .. }
            | TreeKind::Parens { expr: body }
            | TreeKind::Unary { arg: body, .. }
            | TreeKind::TypeCast { expr: body, .. }
            | TreeKind::InstanceOf { expr: body, .. } => {
                Self::scan_captures(
                    ctx,
                    *body,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
            }
            TreeKind::MemberReference { expr, kind, .. } => {
                if matches!(
                    kind,
                    Some(ReferenceKind::Super | ReferenceKind::ImplicitInner)
                ) {
                    captures_this.own_this = true;
                }
                Self::scan_captures(
                    ctx,
                    *expr,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
            }
            TreeKind::Return { expr: Some(e) } => {
                Self::scan_captures(
                    ctx,
                    *e,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                Self::scan_captures(
                    ctx,
                    *cond,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
                Self::scan_captures(
                    ctx,
                    *thenpart,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
                if let Some(el) = *elsepart {
                    Self::scan_captures(
                        ctx,
                        el,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                Self::scan_captures(
                    ctx,
                    *cond,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
                Self::scan_captures(
                    ctx,
                    *truepart,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
                Self::scan_captures(
                    ctx,
                    *falsepart,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
            }
            TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Binary { lhs, rhs, .. }
            | TreeKind::Indexed {
                indexed: lhs,
                index: rhs,
            }
            | TreeKind::Synchronized {
                lock: lhs,
                body: rhs,
            } => {
                Self::scan_captures(
                    ctx,
                    *lhs,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
                Self::scan_captures(
                    ctx,
                    *rhs,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
            }
            TreeKind::Assert { cond, detail } => {
                Self::scan_captures(
                    ctx,
                    *cond,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
                if let Some(d) = *detail {
                    Self::scan_captures(
                        ctx,
                        d,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
            }
            TreeKind::Apply { meth, args, .. } => {
                Self::scan_captures(
                    ctx,
                    *meth,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
                for &a in args {
                    Self::scan_captures(
                        ctx,
                        a,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
            }
            TreeKind::NewClass {
                encl,
                args,
                def,
                constructor,
                ..
            } => {
                if let Some(e) = *encl {
                    Self::scan_captures(
                        ctx,
                        e,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                } else if let Some(ctor) = *constructor
                    && let Some(owner) = ctx.syms[ctor].owner
                    && (ctx.syms[owner].flags & flags::STATIC) == 0
                {
                    let outer_ty = types::enclosing_type(ctx, ctx.syms[owner].ty);
                    let owner_encl = if ctx.types[outer_ty].tag == TypeTag::Class {
                        ctx.types[outer_ty].tsym
                    } else {
                        ctx.syms[owner]
                            .owner
                            .filter(|&o| ctx.syms[o].kind == Kind::Typ)
                    };
                    if let Some(owner_encl) = owner_encl {
                        if owner_encl == current_class {
                            captures_this.own_this = true;
                        } else if Self::is_enclosing_class(ctx, current_class, owner_encl) {
                            captures_this.encl_this = true;
                        }
                    }
                }
                for &a in args {
                    Self::scan_captures(
                        ctx,
                        a,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
                if let Some(d) = *def {
                    Self::scan_captures(
                        ctx,
                        d,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
                // Transitively capture free variables of a local class (or superclass of an
                // anonymous class) instantiated inside this lambda (matching `Lower` running
                // before `LambdaToMethod` in javac).
                if let Some(ctor) = *constructor
                    && let Some(owner) = ctx.syms[ctor].owner
                {
                    let mut cur_opt = Some(owner);
                    for _ in 0..16 {
                        let Some(cur) = cur_opt else { break };
                        if !seen_classes.contains(&cur)
                            && let Some(&local_cdef) = captures_this.local_class_defs.get(&cur)
                            && let TreeKind::ClassDecl { ref defs, .. } = ctx.trees[local_cdef].kind
                        {
                            seen_classes.insert(cur);
                            for &ld in defs {
                                Self::scan_captures(
                                    ctx,
                                    ld,
                                    current_class,
                                    encl_is_static,
                                    declared,
                                    seen_classes,
                                    captures_this,
                                    captured_locals,
                                    seen_captured,
                                );
                            }
                        }
                        let sup_opt = match &ctx.types[ctx.syms[cur].ty].kind {
                            TypeKind::Class(ct) => ct.supertype_field,
                            _ => None,
                        };
                        if let Some(sup) = sup_opt
                            && ctx.types[sup].tag == TypeTag::Class
                        {
                            cur_opt = ctx.types[sup].tsym;
                        } else {
                            break;
                        }
                    }
                }
            }
            TreeKind::NewArray { dims, elems, .. } => {
                for &d in dims {
                    Self::scan_captures(
                        ctx,
                        d,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
                if let Some(el) = elems {
                    for &e in el {
                        Self::scan_captures(
                            ctx,
                            e,
                            current_class,
                            encl_is_static,
                            declared,
                            seen_classes,
                            captures_this,
                            captured_locals,
                            seen_captured,
                        );
                    }
                }
            }
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                Self::scan_captures(
                    ctx,
                    *selector,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
                for &c in cases {
                    if let TreeKind::Case {
                        labels,
                        guard,
                        stats,
                        ..
                    } = &ctx.trees[c].kind
                    {
                        for &l in labels {
                            if let TreeKind::ConstantCaseLabel { expr } = ctx.trees[l].kind {
                                Self::scan_captures(
                                    ctx,
                                    expr,
                                    current_class,
                                    encl_is_static,
                                    declared,
                                    seen_classes,
                                    captures_this,
                                    captured_locals,
                                    seen_captured,
                                );
                            }
                        }
                        if let Some(g) = *guard {
                            Self::scan_captures(
                                ctx,
                                g,
                                current_class,
                                encl_is_static,
                                declared,
                                seen_classes,
                                captures_this,
                                captured_locals,
                                seen_captured,
                            );
                        }
                        for &s in stats {
                            Self::scan_captures(
                                ctx,
                                s,
                                current_class,
                                encl_is_static,
                                declared,
                                seen_classes,
                                captures_this,
                                captured_locals,
                                seen_captured,
                            );
                        }
                    }
                }
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                for &r in resources {
                    Self::scan_captures(
                        ctx,
                        r,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
                Self::scan_captures(
                    ctx,
                    *body,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
                for &c in catchers {
                    if let TreeKind::Catch { param, body: cb } = ctx.trees[c].kind {
                        if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[param].kind {
                            declared.insert(s);
                        }
                        Self::scan_captures(
                            ctx,
                            cb,
                            current_class,
                            encl_is_static,
                            declared,
                            seen_classes,
                            captures_this,
                            captured_locals,
                            seen_captured,
                        );
                    }
                }
                if let Some(f) = *finalizer {
                    Self::scan_captures(
                        ctx,
                        f,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
            }
            TreeKind::Lambda { params, body, .. } => {
                for &p in params {
                    if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[p].kind {
                        declared.insert(s);
                    }
                }
                Self::scan_captures(
                    ctx,
                    *body,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
            }
            TreeKind::LetExpr { defs, expr } => {
                for &d in defs {
                    Self::scan_captures(
                        ctx,
                        d,
                        current_class,
                        encl_is_static,
                        declared,
                        seen_classes,
                        captures_this,
                        captured_locals,
                        seen_captured,
                    );
                }
                Self::scan_captures(
                    ctx,
                    *expr,
                    current_class,
                    encl_is_static,
                    declared,
                    seen_classes,
                    captures_this,
                    captured_locals,
                    seen_captured,
                );
            }
            _ => {}
        }
    }

    // ========================================================================
    // LambdaMetafactory invokedynamic call builder
    // ========================================================================

    #[expect(
        clippy::too_many_arguments,
        reason = "matches javac LambdaToMethod.makeMetafactoryIndyCall"
    )]
    fn make_metafactory_indy_call(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        target_ty: TypeId,
        targets: &[TypeId],
        impl_sym: SymId,
        impl_ref_kind: u8,
        indy_args: Vec<TreeId>,
    ) -> TreeId {
        let primary_target = targets.first().copied().unwrap_or(target_ty);
        let erased_target = types::erasure(ctx, target_ty);

        let sam_sym = ctx.types[primary_target]
            .tsym
            .and_then(|s| types::find_descriptor_symbol(ctx, s));
        let sam_name = sam_sym.map_or(ctx.names.invoke, |s| ctx.syms[s].name);
        let sam_erased = sam_sym
            .map(|s| types::erasure(ctx, ctx.syms[s].ty))
            .unwrap_or_else(|| {
                ctx.types.alloc_method(
                    Vec::new(),
                    ctx.symtab.void_type,
                    Vec::new(),
                    ctx.symtab.method_class,
                )
            });
        let inst_desc = types::find_descriptor_type(ctx, primary_target)
            .map(|d| types::erasure(ctx, d))
            .unwrap_or(sam_erased);

        // Determine if `altMetafactory` is required: serializable, intersection markers, or bridges.
        let is_serializable = targets
            .iter()
            .any(|&t| types::is_subtype(ctx, t, ctx.symtab.serializable_type))
            || types::is_subtype(ctx, primary_target, ctx.symtab.serializable_type);

        let mut markers: Vec<TypeId> = Vec::new();
        if targets.len() > 1 {
            for &t in &targets[1..] {
                let et = types::erasure(ctx, t);
                if !types::is_same_type(ctx, et, ctx.symtab.serializable_type)
                    && !types::is_same_type(ctx, et, erased_target)
                {
                    markers.push(et);
                }
            }
        }
        // Check intersection type bounds if targets only had 1 intersection type.
        if markers.is_empty() && types::is_intersection(ctx, primary_target) {
            let extra_intfs: Vec<TypeId> = match &ctx.types[primary_target].kind {
                TypeKind::Class(c) => c
                    .interfaces_field
                    .as_ref()
                    .map(|v| v.iter().skip(1).copied().collect())
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            for intf in extra_intfs {
                let et = types::erasure(ctx, intf);
                if !types::is_same_type(ctx, et, ctx.symtab.serializable_type)
                    && !types::is_same_type(ctx, et, erased_target)
                {
                    markers.push(et);
                }
            }
        }

        // Collect bridge signatures from superinterfaces of the functional interface whose erased
        // descriptor differs from `sam_erased` (`Types.functionalInterfaceBridges`).
        let mut bridges: Vec<TypeId> = Vec::new();
        if let Some(fi_sym) = ctx.types[primary_target].tsym
            && let Some(sam_s) = sam_sym
        {
            let closure = types::closure(ctx, primary_target);
            for sup in closure {
                let Some(ssym) = ctx.types[sup].tsym else {
                    continue;
                };
                if ssym == fi_sym {
                    continue;
                }
                ctx.complete(ssym);
                let members = match &ctx.syms[ssym].detail {
                    SymKind::Class(c) => c
                        .members_field
                        .map(|sc| ctx.scopes.get_symbols_by_name(sc, sam_name))
                        .unwrap_or_default(),
                    _ => Vec::new(),
                };
                for m in members {
                    if ctx.syms[m].kind == Kind::Mth
                        && m != sam_s
                        && (ctx.syms[m].flags & flags::SYNTHETIC) == 0
                        && types::overrides_ex(ctx, sam_s, m, fi_sym, false, false)
                    {
                        let em = types::erasure(ctx, ctx.syms[m].ty);
                        if !types::is_same_type(ctx, em, sam_erased)
                            && !bridges.iter().any(|&b| types::is_same_type(ctx, b, em))
                        {
                            bridges.push(em);
                        }
                    }
                }
            }
        }

        let use_alt = is_serializable || !markers.is_empty() || !bridges.is_empty();
        let mut static_args = vec![
            BootstrapStaticArg::MethodType(sam_erased),
            BootstrapStaticArg::MethodHandle {
                kind: impl_ref_kind,
                sym: impl_sym,
            },
            BootstrapStaticArg::MethodType(inst_desc),
        ];

        let bsm_sym = if use_alt {
            // Match `LambdaToMethod.makeMetafactoryIndyCall`: `bridges` always contains `samSym`
            // so `hasBridges` is always true for `altMetafactory`, emitting `FLAG_BRIDGES` and
            // `bridges.len()` (0 when only the SAM itself exists).
            let mut alt_flags = FLAG_BRIDGES;
            if is_serializable {
                alt_flags |= FLAG_SERIALIZABLE;
            }
            if !markers.is_empty() {
                alt_flags |= FLAG_MARKERS;
            }
            static_args.push(BootstrapStaticArg::Const(ConstValue::Int(alt_flags)));
            if !markers.is_empty() {
                static_args.push(BootstrapStaticArg::Const(ConstValue::Int(
                    markers.len() as i32
                )));
                for m in markers {
                    static_args.push(BootstrapStaticArg::Class(m));
                }
            }
            static_args.push(BootstrapStaticArg::Const(ConstValue::Int(
                bridges.len() as i32
            )));
            for b in bridges {
                static_args.push(BootstrapStaticArg::MethodType(b));
            }
            let obj_arr = types::make_array_type(ctx, ctx.symtab.object_type);
            Self::lookup_method(
                ctx,
                ctx.symtab.lambda_metafactory_type,
                ctx.names.alt_metafactory,
                &[
                    ctx.symtab.method_handles_lookup_type,
                    ctx.symtab.string_type,
                    ctx.symtab.method_type_type,
                    obj_arr,
                ],
                ctx.symtab.call_site_type,
                true,
            )
        } else {
            Self::lookup_method(
                ctx,
                ctx.symtab.lambda_metafactory_type,
                ctx.names.metafactory,
                &[
                    ctx.symtab.method_handles_lookup_type,
                    ctx.symtab.string_type,
                    ctx.symtab.method_type_type,
                    ctx.symtab.method_type_type,
                    ctx.symtab.method_handle_type,
                    ctx.symtab.method_type_type,
                ],
                ctx.symtab.call_site_type,
                true,
            )
        };

        let captured_types: Vec<TypeId> = indy_args
            .iter()
            .map(|&a| {
                ctx.trees[a]
                    .ty
                    .map(|t| types::erasure(ctx, t))
                    .unwrap_or(ctx.symtab.object_type)
            })
            .collect();

        let indy_type = ctx.types.alloc_method(
            captured_types.clone(),
            erased_target,
            Vec::new(),
            ctx.symtab.method_class,
        );
        let dyn_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC | flags::STATIC | flags::SYNTHETIC,
            name: sam_name,
            owner: Some(ctx.symtab.no_symbol),
            ty: indy_type,
            erasure_field: Some(indy_type),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData {
                dynamic: Some(DynamicMeta {
                    bsm: bsm_sym,
                    bsm_kind: REF_INVOKESTATIC,
                    static_args,
                }),
                ..Default::default()
            }),
        });

        // Record for `$deserializeLambda$` if serializable.
        if is_serializable {
            // For inherited `Object` methods referenced through an interface (e.g. `Marked::hashCode`),
            // `LambdaMetafactory` reveals the direct handle as `REF_invokeVirtual java/lang/Object.<m>`
            // at serialization time, while the BSM handle remains `REF_invokeInterface Marked.<m>`.
            let orig_impl_owner = ctx.syms[impl_sym]
                .owner
                .unwrap_or_else(|| self.current_class_sym(ctx));
            let is_iface_object_method = impl_ref_kind == REF_INVOKEINTERFACE
                && ctx.syms[orig_impl_owner].is_interface()
                && !ctx.syms[impl_sym].is_static()
                && matches!(
                    ctx.names.as_str(ctx.syms[impl_sym].name),
                    "hashCode" | "toString" | "equals" | "getClass"
                )
                && match &ctx.syms[orig_impl_owner].detail {
                    SymKind::Class(c) => c.members_field.is_none_or(|sc| {
                        ctx.scopes
                            .get_symbols_by_name(sc, ctx.syms[impl_sym].name)
                            .is_empty()
                    }),
                    _ => false,
                };
            let (deser_kind, deser_owner) = if is_iface_object_method {
                (
                    REF_INVOKEVIRTUAL,
                    ctx.types[ctx.symtab.object_type]
                        .tsym
                        .unwrap_or(orig_impl_owner),
                )
            } else {
                (impl_ref_kind, orig_impl_owner)
            };
            let impl_class_internal = types::binary_name(ctx, deser_owner);
            let impl_method_name = ctx.names.as_str(ctx.syms[impl_sym].name).to_owned();
            let impl_erased = types::erasure(ctx, ctx.syms[impl_sym].ty);
            let impl_method_sig = types::jvm_descriptor(ctx, impl_erased);
            let fi_class_internal = ctx.types[erased_target]
                .tsym
                .map(|s| types::binary_name(ctx, s))
                .unwrap_or_default();
            let fi_method_name = ctx.names.as_str(sam_name).to_owned();
            let fi_method_sig = types::jvm_descriptor(ctx, sam_erased);

            if let Some(kinfo) = self.klass_stack.last_mut() {
                kinfo.deserialize_cases.push(DeserializeCase {
                    impl_method_name,
                    impl_method_kind: deser_kind,
                    impl_class_internal,
                    impl_method_sig,
                    fi_class_internal,
                    fi_method_name,
                    fi_method_sig,
                    captured_types,
                    indy_sym: dyn_sym,
                    target_ty: erased_target,
                });
            }
        }

        let lm_owner = Self::make_type_tree(ctx, pos, ctx.symtab.lambda_metafactory_type);
        let select = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(indy_type),
            kind: TreeKind::Select {
                selected: lm_owner,
                name: sam_name,
                sym: Some(dyn_sym),
            },
        });
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(erased_target),
            kind: TreeKind::Apply {
                typeargs: Vec::new(),
                meth: select,
                args: indy_args,
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        })
    }

    // ========================================================================
    // `$deserializeLambda$(SerializedLambda)` synthesis
    // ========================================================================

    fn make_deserialize_method(
        &self,
        ctx: &mut CompilerContext<'_>,
        class_sym: SymId,
        pos: Pos,
        cases: &[DeserializeCase],
    ) -> TreeId {
        let sl_ty = ctx.symtab.serialized_lambda_type;
        let obj_ty = ctx.symtab.object_type;
        let str_ty = ctx.symtab.string_type;
        let int_ty = ctx.symtab.int_type;
        let bool_ty = ctx.symtab.boolean_type;

        let deser_mtype =
            ctx.types
                .alloc_method(vec![sl_ty], obj_ty, Vec::new(), ctx.symtab.method_class);
        let deser_flags = flags::PRIVATE | flags::STATIC | flags::SYNTHETIC;
        let deser_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: deser_flags,
            name: ctx.names.deserialize_lambda,
            owner: Some(class_sym),
            ty: deser_mtype,
            erasure_field: Some(deser_mtype),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });
        let param_name = ctx.names.from_str("lambda");
        let param_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::FINAL | flags::PARAMETER,
            name: param_name,
            owner: Some(deser_sym),
            ty: sl_ty,
            erasure_field: Some(sl_ty),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                pos,
                is_param: true,
                ..Default::default()
            }),
        });
        if let SymKind::Method(ref mut m) = ctx.syms[deser_sym].detail {
            m.params = vec![param_sym];
        }

        let call_sl_str = |ctx: &mut CompilerContext<'_>, mname: &str| -> TreeId {
            let n = ctx.names.from_str(mname);
            let msym = Self::lookup_method(ctx, sl_ty, n, &[], str_ty, false);
            let recv = Self::make_ident(ctx, pos, param_sym);
            let sel = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ctx.syms[msym].ty),
                kind: TreeKind::Select {
                    selected: recv,
                    name: n,
                    sym: Some(msym),
                },
            });
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(str_ty),
                kind: TreeKind::Apply {
                    typeargs: Vec::new(),
                    meth: sel,
                    args: Vec::new(),
                    varargs_element: None,
                    poly_kind: PolyKind::Standalone,
                },
            })
        };

        let call_sl_int = |ctx: &mut CompilerContext<'_>, mname: &str| -> TreeId {
            let n = ctx.names.from_str(mname);
            let msym = Self::lookup_method(ctx, sl_ty, n, &[], int_ty, false);
            let recv = Self::make_ident(ctx, pos, param_sym);
            let sel = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ctx.syms[msym].ty),
                kind: TreeKind::Select {
                    selected: recv,
                    name: n,
                    sym: Some(msym),
                },
            });
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(int_ty),
                kind: TreeKind::Apply {
                    typeargs: Vec::new(),
                    meth: sel,
                    args: Vec::new(),
                    varargs_element: None,
                    poly_kind: PolyKind::Standalone,
                },
            })
        };

        let eq_obj_sym =
            Self::lookup_method(ctx, obj_ty, ctx.names.equals, &[obj_ty], bool_ty, false);
        let get_cap_name = ctx.names.from_str("getCapturedArg");
        let get_cap_sym = Self::lookup_method(ctx, sl_ty, get_cap_name, &[int_ty], obj_ty, false);

        // Pre-allocate the switch tree so each case's trailing `break;` targets it.
        let sw_selector = call_sl_str(ctx, "getImplMethodName");
        let sw_tree = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Switch {
                selector: sw_selector,
                cases: Vec::new(),
                has_total_pattern: false,
                pattern_switch: false,
            },
        ));

        // Group cases by `impl_method_name` in insertion order (`KlassInfo.deserializeCases`).
        let mut grouped: Vec<(String, Vec<TreeId>)> = Vec::new();
        for dc in cases {
            let mut cond: Option<TreeId> = None;
            let mut add_cond = |ctx: &mut CompilerContext<'_>, c: TreeId| {
                cond = Some(match cond {
                    None => c,
                    Some(prev) => {
                        let op =
                            operators::resolve_binary(ctx, pos, BinaryOp::And, bool_ty, bool_ty);
                        ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(bool_ty),
                            kind: TreeKind::Binary {
                                op: BinaryOp::And,
                                lhs: prev,
                                rhs: c,
                                operator: Some(op),
                            },
                        })
                    }
                });
            };

            // `lambda.getImplMethodKind() == kind`
            let kind_call = call_sl_int(ctx, "getImplMethodKind");
            let kind_lit = Self::make_int_lit(ctx, pos, i32::from(dc.impl_method_kind));
            let eq_op = operators::resolve_binary(ctx, pos, BinaryOp::Eq, int_ty, int_ty);
            let kind_eq = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(bool_ty),
                kind: TreeKind::Binary {
                    op: BinaryOp::Eq,
                    lhs: kind_call,
                    rhs: kind_lit,
                    operator: Some(eq_op),
                },
            });
            add_cond(ctx, kind_eq);

            // String comparisons for FI class/name/sig and impl class/sig.
            let checks = [
                ("getFunctionalInterfaceClass", &dc.fi_class_internal),
                ("getFunctionalInterfaceMethodName", &dc.fi_method_name),
                ("getFunctionalInterfaceMethodSignature", &dc.fi_method_sig),
                ("getImplClass", &dc.impl_class_internal),
                ("getImplMethodSignature", &dc.impl_method_sig),
            ];
            for (getter, expected) in checks {
                let got = call_sl_str(ctx, getter);
                let exp = Self::make_string_lit(ctx, pos, expected.clone());
                let eq_sel = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ctx.syms[eq_obj_sym].ty),
                    kind: TreeKind::Select {
                        selected: got,
                        name: ctx.names.equals,
                        sym: Some(eq_obj_sym),
                    },
                });
                let eq_call = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(bool_ty),
                    kind: TreeKind::Apply {
                        typeargs: Vec::new(),
                        meth: eq_sel,
                        args: vec![exp],
                        varargs_element: None,
                        poly_kind: PolyKind::Standalone,
                    },
                });
                add_cond(ctx, eq_call);
            }

            // Reconstruct captured arguments from `lambda.getCapturedArg(i)`.
            let mut cap_args = Vec::with_capacity(dc.captured_types.len());
            for (i, &cty) in dc.captured_types.iter().enumerate() {
                let recv = Self::make_ident(ctx, pos, param_sym);
                let sel = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ctx.syms[get_cap_sym].ty),
                    kind: TreeKind::Select {
                        selected: recv,
                        name: get_cap_name,
                        sym: Some(get_cap_sym),
                    },
                });
                let idx_lit = Self::make_int_lit(ctx, pos, i as i32);
                let cap_call = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(obj_ty),
                    kind: TreeKind::Apply {
                        typeargs: Vec::new(),
                        meth: sel,
                        args: vec![idx_lit],
                        varargs_element: None,
                        poly_kind: PolyKind::Standalone,
                    },
                });
                let cast_target = types::boxed_type_or_type(ctx, cty);
                let cast_val = Self::make_cast(ctx, pos, cap_call, cast_target);
                cap_args.push(cast_val);
            }

            let lm_owner = Self::make_type_tree(ctx, pos, ctx.symtab.lambda_metafactory_type);
            let indy_sel = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ctx.syms[dc.indy_sym].ty),
                kind: TreeKind::Select {
                    selected: lm_owner,
                    name: ctx.syms[dc.indy_sym].name,
                    sym: Some(dc.indy_sym),
                },
            });
            let indy_call = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(dc.target_ty),
                kind: TreeKind::Apply {
                    typeargs: Vec::new(),
                    meth: indy_sel,
                    args: cap_args,
                    varargs_element: None,
                    poly_kind: PolyKind::Standalone,
                },
            });
            let ret_stmt = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Return {
                    expr: Some(indy_call),
                },
            ));
            let if_stmt = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::If {
                    cond: cond.unwrap(),
                    thenpart: ret_stmt,
                    elsepart: None,
                },
            ));
            if let Some((_, stmts)) = grouped.iter_mut().find(|(k, _)| *k == dc.impl_method_name) {
                stmts.push(if_stmt);
            } else {
                grouped.push((dc.impl_method_name.clone(), vec![if_stmt]));
            }
        }

        // Match OpenJDK `LambdaToMethod.KlassInfo.deserializeCases` (`java.util.HashMap<String, _>`).
        let grouped = java_hashmap_order(grouped);
        let mut switch_cases: Vec<TreeId> = Vec::with_capacity(grouped.len());
        for (impl_name, mut stmts) in grouped {
            let brk = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Break {
                    label: None,
                    target: Some(sw_tree),
                },
            ));
            stmts.push(brk);
            let case_lit = Self::make_string_lit(ctx, pos, impl_name);
            let case_lbl = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::ConstantCaseLabel { expr: case_lit },
            ));
            let case_tree = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Case {
                    case_kind: CaseKind::Statement,
                    labels: vec![case_lbl],
                    guard: None,
                    stats: stmts,
                    completes_normally: false,
                },
            ));
            switch_cases.push(case_tree);
        }

        if let TreeKind::Switch {
            cases: ref mut cs, ..
        } = ctx.trees[sw_tree].kind
        {
            *cs = switch_cases;
        }

        // `throw new IllegalArgumentException("Invalid lambda deserialization");`
        let iae_name = ctx.names.from_str("java.lang.IllegalArgumentException");
        let iae_sym = ctx.symtab.enter_class(
            ctx.symtab.java_base,
            iae_name,
            &mut ctx.names,
            &mut ctx.types,
            &mut ctx.syms,
            &mut ctx.scopes,
        );
        let iae_ty = ctx.syms[iae_sym].ty;
        let iae_ctor = Self::lookup_method(
            ctx,
            iae_ty,
            ctx.names.init,
            &[str_ty],
            ctx.symtab.void_type,
            false,
        );
        let iae_clazz = Self::make_type_tree(ctx, pos, iae_ty);
        let err_msg = Self::make_string_lit(ctx, pos, "Invalid lambda deserialization".to_owned());
        let new_iae = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(iae_ty),
            kind: TreeKind::NewClass {
                encl: None,
                typeargs: Vec::new(),
                clazz: iae_clazz,
                args: vec![err_msg],
                def: None,
                constructor: Some(iae_ctor),
                varargs_element: None,
                constructor_type: Some(ctx.syms[iae_ctor].ty),
                poly_kind: PolyKind::Standalone,
            },
        });
        let throw_iae = ctx
            .trees
            .alloc(TreeNode::new(pos, TreeKind::Throw { expr: new_iae }));

        let body = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![sw_tree, throw_iae],
                endpos: pos,
            },
        });
        let pmods = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Modifiers {
                flags: flags::FINAL | flags::PARAMETER | flags::SYNTHETIC,
                annotations: Vec::new(),
            },
        ));
        let ptype = Self::make_type_tree(ctx, pos, sl_ty);
        let pdecl = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(sl_ty),
            kind: TreeKind::VarDecl {
                mods: pmods,
                name: param_name,
                nameexpr: None,
                vartype: Some(ptype),
                init: None,
                sym: Some(param_sym),
            },
        });
        let mmods = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Modifiers {
                flags: deser_flags,
                annotations: Vec::new(),
            },
        ));
        let restype = Self::make_type_tree(ctx, pos, obj_ty);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(deser_mtype),
            kind: TreeKind::MethodDecl {
                mods: mmods,
                name: ctx.names.deserialize_lambda,
                restype: Some(restype),
                typarams: Vec::new(),
                recvparam: None,
                params: vec![pdecl],
                thrown: Vec::new(),
                body: Some(body),
                default_value: None,
                sym: Some(deser_sym),
            },
        })
    }

    // ========================================================================
    // AST translation
    // ========================================================================

    fn translate_list(&mut self, ctx: &mut CompilerContext<'_>, list: Vec<TreeId>) -> Vec<TreeId> {
        list.into_iter().map(|t| self.translate(ctx, t)).collect()
    }

    #[inline(never)]
    fn translate_class_decl(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        defs: Vec<TreeId>,
        sym: Option<SymId>,
    ) -> TreeId {
        let Some(csym) = sym else { return tree };
        // Record local classes so lambdas instantiating them can transitively capture
        // their free variables.
        if ctx.syms[csym]
            .owner
            .is_some_and(|o| ctx.syms[o].kind != Kind::Pck && ctx.syms[o].kind != Kind::Typ)
        {
            self.local_class_defs.insert(csym, tree);
        }
        let prev_encl_name = std::mem::take(&mut self.encl_method_name);
        let prev_encl_sym = self.encl_method_sym.take();
        // Match `LambdaToMethod.visitClassDef`: clear `pendingVar` across class boundaries.
        let prev_pending_var = self.pending_var.take();
        self.klass_stack.push(KlassInfo::new(csym));

        let mut new_defs = Vec::with_capacity(defs.len());
        for def in defs {
            // Class-level fields and initializer blocks belong to `"static"` or `"new"`
            // (`LambdaToMethod.syntheticMethodNameComponent`).
            let init_owner = match &ctx.trees[def].kind {
                TreeKind::VarDecl {
                    sym: Some(vsym), ..
                } => {
                    if ctx.syms[*vsym].is_static() {
                        Some("static")
                    } else {
                        Some("new")
                    }
                }
                TreeKind::Block { flags: bf, .. } => {
                    if (*bf & flags::STATIC) != 0 {
                        Some("static")
                    } else {
                        Some("new")
                    }
                }
                _ => None,
            };
            if let Some(owner_str) = init_owner {
                let saved = std::mem::replace(&mut self.encl_method_name, owner_str.to_owned());
                let saved_sym = self.encl_method_sym.take();
                if let TreeKind::VarDecl { init, sym, .. } = ctx.trees[def].kind {
                    // Field declarations are class members, not lambda-local variables;
                    // translate only their initializer expression.
                    let prev_pending = self.pending_var;
                    self.pending_var = sym;
                    let new_init = init.map(|e| self.translate(ctx, e));
                    self.pending_var = prev_pending;
                    if let TreeKind::VarDecl {
                        init: ref mut ini, ..
                    } = ctx.trees[def].kind
                    {
                        *ini = new_init;
                    }
                    new_defs.push(def);
                } else {
                    new_defs.push(self.translate(ctx, def));
                }
                self.encl_method_name = saved;
                self.encl_method_sym = saved_sym;
            } else {
                new_defs.push(self.translate(ctx, def));
            }
        }

        let kinfo = self.klass_stack.pop().unwrap();
        if !kinfo.deserialize_cases.is_empty() {
            let deser_decl = self.make_deserialize_method(
                ctx,
                csym,
                ctx.trees[tree].pos,
                &kinfo.deserialize_cases,
            );
            if let TreeKind::MethodDecl {
                sym: Some(dsym), ..
            } = ctx.trees[deser_decl].kind
                && let SymKind::Class(ref cdata) = ctx.syms[csym].detail
                && let Some(scope) = cdata.members_field
            {
                ctx.scopes.enter(scope, ctx.syms[dsym].name, dsym);
            }
            new_defs.push(deser_decl);
        }

        // Match `LambdaToMethod.KlassInfo.addMethod`: `appendedMethodList.prepend(decl)`
        // emits synthesized lambda methods in reverse completion order.
        for mdecl in kinfo.appended_methods.into_iter().rev() {
            if let TreeKind::MethodDecl {
                sym: Some(msym), ..
            } = ctx.trees[mdecl].kind
                && let SymKind::Class(ref cdata) = ctx.syms[csym].detail
                && let Some(scope) = cdata.members_field
            {
                ctx.scopes.enter(scope, ctx.syms[msym].name, msym);
            }
            new_defs.push(mdecl);
        }

        if let TreeKind::ClassDecl {
            defs: ref mut ds, ..
        } = ctx.trees[tree].kind
        {
            *ds = new_defs;
        }

        self.encl_method_name = prev_encl_name;
        self.encl_method_sym = prev_encl_sym;
        self.pending_var = prev_pending_var;
        tree
    }

    #[inline(never)]
    #[expect(
        clippy::too_many_lines,
        reason = "complete LambdaToMethod lambda lowering"
    )]
    fn translate_lambda(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        params: Vec<TreeId>,
        body: TreeId,
        targets: Vec<TypeId>,
    ) -> TreeId {
        let pos = ctx.trees[tree].pos;
        let class_sym = self.current_class_sym(ctx);
        let target_ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.object_type);
        let primary_target = targets.first().copied().unwrap_or(target_ty);

        // Analyze captures (`this`, enclosing `Outer.this`, and effectively-final outer locals).
        let encl_is_static = self
            .encl_method_sym
            .filter(|&s| s != ctx.symtab.no_symbol)
            .map(|s| ctx.syms[s].is_static())
            .unwrap_or_else(|| {
                self.encl_method_name == "static" || self.encl_method_name.is_empty()
            });
        let (own_this, encl_this, captured_locals) =
            self.analyze_lambda_captures(ctx, &params, body, class_sym, encl_is_static);
        // Inside a constructor of a non-static inner class, a lambda that only references
        // an enclosing instance (e.g. `Outer.super::id`, `Product::new`) captures the
        // constructor's synthetic `this$0` parameter on a `static` lambda method instead
        // of capturing uninitialized `this` (matching `Lower` before `LambdaToMethod`).
        let encl_cls_opt = if (ctx.syms[class_sym].flags & flags::STATIC) == 0
            && !ctx.syms[class_sym].is_interface()
            && !ctx.syms[class_sym].is_enum()
            && !ctx.syms[class_sym].is_record()
        {
            ctx.syms[class_sym]
                .owner
                .filter(|&o| ctx.syms[o].kind == Kind::Typ)
        } else {
            None
        };
        let encl_is_ctor = self.encl_method_name == "new"
            && self
                .encl_method_sym
                .is_some_and(|s| s != ctx.symtab.no_symbol && ctx.syms[s].name == ctx.names.init)
            && self.lambda_scopes.is_empty();
        let encl_outer_this = self
            .lambda_scopes
            .last()
            .filter(|s| s.owner_class == class_sym)
            .and_then(|s| s.outer_this_param);
        let (captures_this, captures_outer_this, outer_this_source) = if encl_this
            && !own_this
            && encl_is_ctor
            && let Some(ec) = encl_cls_opt
        {
            (false, Some(ec), None)
        } else if encl_this
            && !own_this
            && let Some((ec, outer_psym)) = encl_outer_this
        {
            (false, Some(ec), Some(outer_psym))
        } else {
            (own_this || encl_this, None, None)
        };

        // Determine lambda method signature: (captured_locals..., lambda_params...) -> desc_ret.
        let desc = types::find_descriptor_type(ctx, primary_target);
        let desc_ret = desc
            .map(|d| types::erasure(ctx, types::return_type(ctx, d)))
            .unwrap_or_else(|| {
                if matches!(ctx.trees[body].kind, TreeKind::Block { .. }) {
                    ctx.symtab.void_type
                } else {
                    ctx.trees[body]
                        .ty
                        .map(|t| types::erasure(ctx, t))
                        .unwrap_or(ctx.symtab.void_type)
                }
            });
        let desc_thrown = desc
            .map(|d| types::thrown_types(ctx, d))
            .unwrap_or_default();

        // A method reference bridged to a lambda by `TransTypes.MemberReferenceToLambda`
        // retains the field symbol as its owner (rather than the synthetic `BLOCK` init
        // method created by `Attr.lambdaEnv`), so `LambdaToMethod.syntheticMethodNameComponent`
        // names it `lambda$<field>$N` instead of `lambda$static$N` / `lambda$new$N`.
        let was_method_reference = if let Some(&first_p) = params.first() {
            matches!(
                ctx.trees[first_p].kind,
                TreeKind::VarDecl { sym: Some(ps), .. }
                    if (ctx.syms[ps].flags & flags::SYNTHETIC) != 0
            )
        } else {
            !matches!(ctx.trees[body].kind, TreeKind::Block { .. }) && ctx.trees[body].pos == pos
        };
        let encl_name = if was_method_reference
            && self.encl_method_sym.is_none()
            && let Some(pv) = self.pending_var
            && ctx.syms[pv]
                .owner
                .is_some_and(|o| ctx.syms[o].kind == Kind::Typ)
        {
            ctx.names.as_str(ctx.syms[pv].name).to_owned()
        } else if self.encl_method_name.is_empty() {
            "static".to_owned()
        } else {
            self.encl_method_name.clone()
        };
        let is_serializable = targets
            .iter()
            .any(|&t| types::is_subtype(ctx, t, ctx.symtab.serializable_type))
            || types::is_subtype(ctx, primary_target, ctx.symtab.serializable_type);
        let disam = if is_serializable {
            let mut buf = String::new();
            if let Some(owner_sym) = self.encl_method_sym
                && owner_sym != ctx.symtab.no_symbol
            {
                let sig =
                    crate::jvm::pool_writer::type_sig(ctx, ctx.syms[owner_sym].ty, &mut Vec::new());
                buf.push_str(&sig);
                buf.push(':');
            }
            if let Some(target_sym) = ctx.types[primary_target].tsym
                && let Some(sam_sym) = types::find_descriptor_symbol(ctx, target_sym)
                && let Some(sam_owner) = ctx.syms[sam_sym].owner
            {
                let flat = match &ctx.syms[sam_owner].detail {
                    SymKind::Class(c) => ctx.names.as_str(c.flatname),
                    _ => ctx.names.as_str(ctx.syms[sam_owner].name),
                };
                buf.push_str(flat);
            }
            buf.push(' ');
            if let Some(pv) = self.pending_var {
                buf.push_str(ctx.names.as_str(ctx.syms[pv].name));
                buf.push('=');
            }
            for &fv in &captured_locals {
                let fsig = crate::jvm::pool_writer::type_sig(ctx, ctx.syms[fv].ty, &mut Vec::new());
                buf.push_str(&fsig);
                buf.push(' ');
                // In javac, `Lower` runs before `LambdaToMethod`, so outer locals captured
                // by an enclosing local/anonymous class appear as `val$<name>` (`LOCAL_CAPTURE_FIELD`).
                if Self::enclosing_class_of(ctx, fv) != Some(class_sym) {
                    buf.push_str("val$");
                }
                buf.push_str(ctx.names.as_str(ctx.syms[fv].name));
                buf.push(',');
            }
            Some(buf)
        } else {
            None
        };
        let lambda_name = if let Some(kinfo) = self.klass_stack.last_mut() {
            if let Some(ref d) = disam {
                kinfo.next_serialized_lambda_name(ctx, &encl_name, d)
            } else {
                kinfo.next_lambda_name(ctx, &encl_name)
            }
        } else {
            ctx.names.from_str("lambda$0")
        };

        let method_flags = flags::PRIVATE
            | flags::SYNTHETIC
            | flags::LAMBDA_METHOD
            | if !captures_this { flags::STATIC } else { 0 };

        let mut all_param_types: Vec<TypeId> = Vec::with_capacity(
            usize::from(captures_outer_this.is_some()) + captured_locals.len() + params.len(),
        );
        if let Some(ec) = captures_outer_this {
            all_param_types.push(types::erasure(ctx, ctx.syms[ec].ty));
        }
        for &cv in &captured_locals {
            all_param_types.push(types::erasure(ctx, ctx.syms[cv].ty));
        }
        for &p in &params {
            let pty = match ctx.trees[p].kind {
                TreeKind::VarDecl { sym: Some(s), .. } => types::erasure(ctx, ctx.syms[s].ty),
                _ => ctx.trees[p]
                    .ty
                    .map(|t| types::erasure(ctx, t))
                    .unwrap_or(ctx.symtab.object_type),
            };
            all_param_types.push(pty);
        }

        let lambda_mtype = ctx.types.alloc_method(
            all_param_types.clone(),
            desc_ret,
            desc_thrown,
            ctx.symtab.method_class,
        );
        let lambda_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: method_flags,
            name: lambda_name,
            owner: Some(class_sym),
            ty: lambda_mtype,
            erasure_field: Some(lambda_mtype),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });

        // Build synthetic method parameter decls & symbol remap table.
        let mut var_map: HashMap<SymId, SymId> = HashMap::new();
        let mut synth_param_syms: Vec<SymId> = Vec::new();
        let mut synth_param_trees: Vec<TreeId> = Vec::new();

        let mut created_outer_this_param: Option<(SymId, SymId)> = None;
        if let Some(ec) = captures_outer_this {
            let ety = types::erasure(ctx, ctx.syms[ec].ty);
            let mut nesting_level = 0usize;
            let mut t = types::enclosing_type(ctx, ctx.syms[ec].ty);
            while ctx.types[t].tag == TypeTag::Class {
                t = types::enclosing_type(ctx, t);
                nesting_level += 1;
            }
            let ename = ctx.names.from_str(&format!("this${nesting_level}"));
            let psym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::FINAL | flags::SYNTHETIC | flags::PARAMETER,
                name: ename,
                owner: Some(lambda_sym),
                ty: ety,
                erasure_field: Some(ety),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos,
                    is_param: true,
                    ..Default::default()
                }),
            });
            created_outer_this_param = Some((ec, psym));
            synth_param_syms.push(psym);
            let pmods = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Modifiers {
                    flags: flags::FINAL | flags::SYNTHETIC | flags::PARAMETER,
                    annotations: Vec::new(),
                },
            ));
            let ptype = Self::make_type_tree(ctx, pos, ety);
            let pdecl = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ety),
                kind: TreeKind::VarDecl {
                    mods: pmods,
                    name: ename,
                    nameexpr: None,
                    vartype: Some(ptype),
                    init: None,
                    sym: Some(psym),
                },
            });
            synth_param_trees.push(pdecl);
        }

        for &cv in &captured_locals {
            let cty = types::erasure(ctx, ctx.syms[cv].ty);
            let cname = ctx.syms[cv].name;
            let psym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::FINAL | flags::SYNTHETIC | flags::PARAMETER,
                name: cname,
                owner: Some(lambda_sym),
                ty: cty,
                erasure_field: Some(cty),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos,
                    is_param: true,
                    ..Default::default()
                }),
            });
            var_map.insert(cv, psym);
            synth_param_syms.push(psym);

            let pmods = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Modifiers {
                    flags: flags::FINAL | flags::SYNTHETIC | flags::PARAMETER,
                    annotations: Vec::new(),
                },
            ));
            let ptype = Self::make_type_tree(ctx, pos, cty);
            let pdecl = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(cty),
                kind: TreeKind::VarDecl {
                    mods: pmods,
                    name: cname,
                    nameexpr: None,
                    vartype: Some(ptype),
                    init: None,
                    sym: Some(psym),
                },
            });
            synth_param_trees.push(pdecl);
        }

        for &p in &params {
            if let TreeKind::VarDecl {
                sym: Some(orig_psym),
                ..
            } = ctx.trees[p].kind
            {
                let pty = types::erasure(ctx, ctx.syms[orig_psym].ty);
                let pname = ctx.syms[orig_psym].name;
                let pflags = ctx.syms[orig_psym].flags | flags::PARAMETER;
                let psym = ctx.syms.alloc(SymData {
                    kind: Kind::Var,
                    flags: pflags,
                    name: pname,
                    owner: Some(lambda_sym),
                    ty: pty,
                    erasure_field: Some(pty),
                    completer: Completer::None,
                    metadata: Default::default(),
                    detail: SymKind::Var(VarSymData {
                        pos: ctx.trees[p].pos,
                        is_param: true,
                        ..Default::default()
                    }),
                });
                var_map.insert(orig_psym, psym);
                synth_param_syms.push(psym);

                let pmods = ctx.trees.alloc(TreeNode::new(
                    ctx.trees[p].pos,
                    TreeKind::Modifiers {
                        flags: pflags,
                        annotations: Vec::new(),
                    },
                ));
                let ptype = Self::make_type_tree(ctx, ctx.trees[p].pos, pty);
                let pdecl = ctx.trees.alloc(TreeNode {
                    pos: ctx.trees[p].pos,
                    end_pos: ctx.trees[p].pos,
                    ty: Some(pty),
                    kind: TreeKind::VarDecl {
                        mods: pmods,
                        name: pname,
                        nameexpr: None,
                        vartype: Some(ptype),
                        init: None,
                        sym: Some(psym),
                    },
                });
                synth_param_trees.push(pdecl);
            }
        }

        if let SymKind::Method(ref mut m) = ctx.syms[lambda_sym].detail {
            m.params = synth_param_syms;
        }

        // Migrate any type annotations attached to the enclosing method/class for this lambda
        // (lambda formal parameters and body code type annotations) onto `lambda_sym`.
        let mut sources = Vec::new();
        if let Some(emsym) = self.encl_method_sym
            && emsym != ctx.symtab.no_symbol
        {
            sources.push(emsym);
        }
        if let Some(scope) = self.lambda_scopes.last() {
            sources.push(scope.translated_sym);
        }
        sources.push(class_sym);
        let mut migrated = Vec::new();
        for src_sym in sources {
            let mut keep = Vec::new();
            let old = std::mem::take(&mut ctx.syms[src_sym].metadata.type_attributes);
            for mut tc in old {
                if tc.position.on_lambda == Some(tree) {
                    tc.position.on_lambda = None;
                    migrated.push(tc);
                } else {
                    keep.push(tc);
                }
            }
            ctx.syms[src_sym].metadata.type_attributes = keep;
        }
        ctx.syms[lambda_sym]
            .metadata
            .type_attributes
            .extend(migrated);

        // Prepare `indy_args` in the OUTER scope (before pushing `lambda_scope`!).
        let mut indy_args: Vec<TreeId> = Vec::new();
        if captures_this {
            indy_args.push(Self::make_this(ctx, pos, class_sym));
        } else if let Some(ec) = captures_outer_this {
            if let Some(outer_psym) = outer_this_source {
                indy_args.push(Self::make_ident(ctx, pos, outer_psym));
            } else {
                let ety = types::erasure(ctx, ctx.syms[ec].ty);
                let ec_type = Self::make_type_tree(ctx, pos, ety);
                let outer_this_expr = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ety),
                    kind: TreeKind::Select {
                        selected: ec_type,
                        name: ctx.names._this,
                        sym: Some(ec),
                    },
                });
                indy_args.push(outer_this_expr);
            }
        }
        for &cv in &captured_locals {
            let ident = Self::make_ident(ctx, pos, cv);
            let translated = self.translate(ctx, ident);
            indy_args.push(translated);
        }

        // Translate lambda body inside the new `LambdaScope`.
        // Match `LambdaToMethod.visitLambda`: preserve `pendingVar` across nested lambdas
        // (it is only cleared across class boundaries in `visitClassDef`).
        self.lambda_scopes.push(LambdaScope {
            owner_class: class_sym,
            translated_sym: lambda_sym,
            var_map,
            outer_this_param: created_outer_this_param,
        });
        let translated_body = self.translate(ctx, body);
        self.lambda_scopes.pop();

        let can_complete_normally = match ctx.trees[tree].kind {
            TreeKind::Lambda {
                can_complete_normally,
                ..
            } => can_complete_normally,
            _ => true,
        };
        let is_target_void = ctx.types[desc_ret].tag == TypeTag::Void;
        let is_target_boxed_void = types::is_same_type(ctx, desc_ret, ctx.symtab.boxed_void_type);

        let body_block = if matches!(ctx.trees[translated_body].kind, TreeKind::Block { .. }) {
            let block = if is_target_void {
                let make_pos = ctx
                    .type_envs
                    .get(&class_sym)
                    .map_or(pos, |&e| ctx.trees[ctx.envs[e].tree].pos);
                Self::rewrite_void_lambda_returns(ctx, translated_body, lambda_sym, make_pos)
            } else {
                translated_body
            };
            if can_complete_normally && is_target_boxed_void {
                let bpos = ctx.trees[block].end_pos;
                let null_lit = ctx.trees.alloc(TreeNode {
                    pos: bpos,
                    end_pos: bpos,
                    ty: Some(ctx.symtab.bot_type),
                    kind: TreeKind::Literal {
                        typetag: TypeTag::Bot,
                        value: None,
                    },
                });
                let ret = ctx.trees.alloc(TreeNode::new(
                    bpos,
                    TreeKind::Return {
                        expr: Some(null_lit),
                    },
                ));
                if let TreeKind::Block { ref mut stats, .. } = ctx.trees[block].kind {
                    stats.push(ret);
                }
            }
            block
        } else {
            let bpos = expr_start_pos(&ctx.trees, translated_body);
            let is_expr_void = ctx.trees[translated_body]
                .ty
                .is_some_and(|t| ctx.types[t].tag == TypeTag::Void);
            let stats = if is_target_void {
                vec![ctx.trees.alloc(TreeNode::new(
                    bpos,
                    TreeKind::Exec {
                        expr: translated_body,
                    },
                ))]
            } else if is_expr_void {
                let exec = ctx.trees.alloc(TreeNode::new(
                    bpos,
                    TreeKind::Exec {
                        expr: translated_body,
                    },
                ));
                let null_lit = ctx.trees.alloc(TreeNode {
                    pos: bpos,
                    end_pos: bpos,
                    ty: Some(ctx.symtab.bot_type),
                    kind: TreeKind::Literal {
                        typetag: TypeTag::Bot,
                        value: None,
                    },
                });
                let ret = ctx.trees.alloc(TreeNode::new(
                    bpos,
                    TreeKind::Return {
                        expr: Some(null_lit),
                    },
                ));
                vec![exec, ret]
            } else {
                vec![ctx.trees.alloc(TreeNode::new(
                    bpos,
                    TreeKind::Return {
                        expr: Some(translated_body),
                    },
                ))]
            };
            ctx.trees.alloc(TreeNode {
                pos: bpos,
                end_pos: bpos,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats,
                    endpos: bpos,
                },
            })
        };

        let mmods = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Modifiers {
                flags: method_flags,
                annotations: Vec::new(),
            },
        ));
        let restype = Self::make_type_tree(ctx, pos, desc_ret);
        let lambda_decl = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(lambda_mtype),
            kind: TreeKind::MethodDecl {
                mods: mmods,
                name: lambda_name,
                restype: Some(restype),
                typarams: Vec::new(),
                recvparam: None,
                params: synth_param_trees,
                thrown: Vec::new(),
                body: Some(body_block),
                default_value: None,
                sym: Some(lambda_sym),
            },
        });
        if let Some(kinfo) = self.klass_stack.last_mut() {
            kinfo.appended_methods.push(lambda_decl);
        }

        let ref_kind = Self::ref_kind_for_method(ctx, lambda_sym, class_sym);
        self.make_metafactory_indy_call(
            ctx, pos, target_ty, &targets, lambda_sym, ref_kind, indy_args,
        )
    }

    /// Match `LambdaToMethod.makeLambdaStatementBody`'s `LambdaBodyTranslator`:
    /// inside a `void`-returning statement lambda (or an expression lambda whose body was
    /// converted into a block by `TransPatterns`), rewrite `return expr;` into
    /// `{ TYPE $loc = expr; return; }` without descending into nested classes or lambdas.
    fn rewrite_void_lambda_returns(
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        lambda_sym: SymId,
        ret_pos: Pos,
    ) -> TreeId {
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl { .. } | TreeKind::Lambda { .. } => tree,
            TreeKind::Return {
                expr: Some(ret_expr),
            } => {
                let pos = ctx.trees[tree].pos;
                let expr_ty = ctx.trees[ret_expr].ty.unwrap_or(ctx.symtab.object_type);
                let loc_name = ctx.names.from_str("$loc");
                let loc_sym = ctx.syms.alloc(SymData {
                    kind: Kind::Var,
                    flags: flags::SYNTHETIC,
                    name: loc_name,
                    owner: Some(lambda_sym),
                    ty: expr_ty,
                    erasure_field: None,
                    completer: Completer::None,
                    metadata: Default::default(),
                    detail: SymKind::Var(VarSymData {
                        pos: 0,
                        adr: -1,
                        const_value: None,
                        is_record_component: false,
                        ..VarSymData::default()
                    }),
                });
                let vmods = ctx.trees.alloc(TreeNode::new(
                    pos,
                    TreeKind::Modifiers {
                        flags: flags::SYNTHETIC,
                        annotations: Vec::new(),
                    },
                ));
                let vartype = Self::make_type_tree(ctx, pos, expr_ty);
                let var_decl = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(expr_ty),
                    kind: TreeKind::VarDecl {
                        mods: vmods,
                        name: loc_name,
                        nameexpr: None,
                        vartype: Some(vartype),
                        init: Some(ret_expr),
                        sym: Some(loc_sym),
                    },
                });
                let ret_void = ctx
                    .trees
                    .alloc(TreeNode::new(ret_pos, TreeKind::Return { expr: None }));
                ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: None,
                    kind: TreeKind::Block {
                        flags: 0,
                        stats: vec![var_decl, ret_void],
                        endpos: pos,
                    },
                })
            }
            TreeKind::Block { stats, .. } => {
                let new_stats: Vec<TreeId> = stats
                    .into_iter()
                    .map(|s| Self::rewrite_void_lambda_returns(ctx, s, lambda_sym, ret_pos))
                    .collect();
                if let TreeKind::Block {
                    stats: ref mut s, ..
                } = ctx.trees[tree].kind
                {
                    *s = new_stats;
                }
                tree
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                let new_body = Self::rewrite_void_lambda_returns(ctx, body, lambda_sym, ret_pos);
                let new_catchers: Vec<TreeId> = catchers
                    .into_iter()
                    .map(|c| Self::rewrite_void_lambda_returns(ctx, c, lambda_sym, ret_pos))
                    .collect();
                let new_fin = finalizer
                    .map(|f| Self::rewrite_void_lambda_returns(ctx, f, lambda_sym, ret_pos));
                if let TreeKind::Try {
                    resources: ref mut r,
                    body: ref mut b,
                    catchers: ref mut c,
                    finalizer: ref mut f,
                    ..
                } = ctx.trees[tree].kind
                {
                    *r = resources;
                    *b = new_body;
                    *c = new_catchers;
                    *f = new_fin;
                }
                tree
            }
            TreeKind::Catch { body, .. } => {
                let new_body = Self::rewrite_void_lambda_returns(ctx, body, lambda_sym, ret_pos);
                if let TreeKind::Catch {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                }
                tree
            }
            TreeKind::If {
                thenpart, elsepart, ..
            } => {
                let new_then =
                    Self::rewrite_void_lambda_returns(ctx, thenpart, lambda_sym, ret_pos);
                let new_else = elsepart
                    .map(|e| Self::rewrite_void_lambda_returns(ctx, e, lambda_sym, ret_pos));
                if let TreeKind::If {
                    thenpart: ref mut t,
                    elsepart: ref mut e,
                    ..
                } = ctx.trees[tree].kind
                {
                    *t = new_then;
                    *e = new_else;
                }
                tree
            }
            TreeKind::WhileLoop { body, .. } => {
                let new_body = Self::rewrite_void_lambda_returns(ctx, body, lambda_sym, ret_pos);
                if let TreeKind::WhileLoop {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                }
                tree
            }
            TreeKind::DoWhileLoop { body, .. } => {
                let new_body = Self::rewrite_void_lambda_returns(ctx, body, lambda_sym, ret_pos);
                if let TreeKind::DoWhileLoop {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                }
                tree
            }
            TreeKind::ForLoop { body, .. } => {
                let new_body = Self::rewrite_void_lambda_returns(ctx, body, lambda_sym, ret_pos);
                if let TreeKind::ForLoop {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                }
                tree
            }
            TreeKind::EnhancedForLoop { body, .. } => {
                let new_body = Self::rewrite_void_lambda_returns(ctx, body, lambda_sym, ret_pos);
                if let TreeKind::EnhancedForLoop {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                }
                tree
            }
            TreeKind::LabeledStatement { body, .. } => {
                let new_body = Self::rewrite_void_lambda_returns(ctx, body, lambda_sym, ret_pos);
                if let TreeKind::LabeledStatement {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                }
                tree
            }
            TreeKind::Synchronized { body, .. } => {
                let new_body = Self::rewrite_void_lambda_returns(ctx, body, lambda_sym, ret_pos);
                if let TreeKind::Synchronized {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = new_body;
                }
                tree
            }
            TreeKind::Switch { cases, .. } => {
                let new_cases: Vec<TreeId> = cases
                    .into_iter()
                    .map(|c| Self::rewrite_void_lambda_returns(ctx, c, lambda_sym, ret_pos))
                    .collect();
                if let TreeKind::Switch {
                    cases: ref mut cs, ..
                } = ctx.trees[tree].kind
                {
                    *cs = new_cases;
                }
                tree
            }
            TreeKind::Case { stats, .. } => {
                let new_stats: Vec<TreeId> = stats
                    .into_iter()
                    .map(|s| Self::rewrite_void_lambda_returns(ctx, s, lambda_sym, ret_pos))
                    .collect();
                if let TreeKind::Case {
                    stats: ref mut s, ..
                } = ctx.trees[tree].kind
                {
                    *s = new_stats;
                }
                tree
            }
            _ => tree,
        }
    }

    #[inline(never)]
    #[expect(
        clippy::too_many_lines,
        reason = "complete LambdaToMethod member reference lowering"
    )]
    #[expect(
        clippy::too_many_arguments,
        reason = "extracted MemberReference fields"
    )]
    fn translate_member_reference(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        mode: RefMode,
        expr: TreeId,
        sym: Option<SymId>,
        kind: Option<ReferenceKind>,
        targets: Vec<TypeId>,
    ) -> TreeId {
        let pos = ctx.trees[tree].pos;
        let class_sym = self.current_class_sym(ctx);
        let target_ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.object_type);

        // If `ArrayCtor` (`T[]::new`) reached LambdaToMethod directly, synthesize a static
        // bridge lambda method `private static T[] lambda$...$(int n) { return new T[n]; }`.
        if kind == Some(ReferenceKind::ArrayCtor) {
            let arr_ty = ctx.trees[expr]
                .ty
                .map(|t| types::erasure(ctx, t))
                .unwrap_or(ctx.symtab.object_type);
            let elem_ty = types::elemtype(ctx, arr_ty).unwrap_or(ctx.symtab.object_type);
            let encl_name = if self.encl_method_sym.is_none()
                && let Some(pv) = self.pending_var
                && ctx.syms[pv]
                    .owner
                    .is_some_and(|o| ctx.syms[o].kind == Kind::Typ)
            {
                ctx.names.as_str(ctx.syms[pv].name).to_owned()
            } else if self.encl_method_name.is_empty() {
                "static".to_owned()
            } else {
                self.encl_method_name.clone()
            };
            let primary_target = targets.first().copied().unwrap_or(target_ty);
            let is_serializable = targets
                .iter()
                .any(|&t| types::is_subtype(ctx, t, ctx.symtab.serializable_type))
                || types::is_subtype(ctx, primary_target, ctx.symtab.serializable_type);
            let lambda_name = if let Some(kinfo) = self.klass_stack.last_mut() {
                if is_serializable {
                    let mut buf = String::new();
                    if let Some(owner_sym) = self.encl_method_sym
                        && owner_sym != ctx.symtab.no_symbol
                    {
                        let sig = crate::jvm::pool_writer::type_sig(
                            ctx,
                            ctx.syms[owner_sym].ty,
                            &mut Vec::new(),
                        );
                        buf.push_str(&sig);
                        buf.push(':');
                    }
                    if let Some(target_sym) = ctx.types[primary_target].tsym
                        && let Some(sam_sym) = types::find_descriptor_symbol(ctx, target_sym)
                        && let Some(sam_owner) = ctx.syms[sam_sym].owner
                    {
                        let flat = match &ctx.syms[sam_owner].detail {
                            SymKind::Class(c) => ctx.names.as_str(c.flatname),
                            _ => ctx.names.as_str(ctx.syms[sam_owner].name),
                        };
                        buf.push_str(flat);
                    }
                    buf.push(' ');
                    if let Some(pv) = self.pending_var {
                        buf.push_str(ctx.names.as_str(ctx.syms[pv].name));
                        buf.push('=');
                    }
                    kinfo.next_serialized_lambda_name(ctx, &encl_name, &buf)
                } else {
                    kinfo.next_lambda_name(ctx, &encl_name)
                }
            } else {
                ctx.names.from_str("lambda$0")
            };
            // Match `TransTypes.MemberReferenceToLambda` + `LambdaToMethod`:
            // `T[]::new` bridge uses the instantiated functional descriptor's erased
            // parameter type (e.g. `Integer` for `Function<Integer, String[]>`) and
            // erased return type (e.g. `Object` for `IntFunction<Object>`, `void` for
            // `IntConsumer`).
            let desc = types::find_descriptor_type(ctx, primary_target);
            let param_ty = desc
                .and_then(|d| types::param_types(ctx, d).first().copied())
                .map(|t| types::erasure(ctx, t))
                .unwrap_or(ctx.symtab.int_type);
            let ret_ty = desc
                .map(|d| types::erasure(ctx, types::return_type(ctx, d)))
                .unwrap_or(arr_ty);
            let mflags = flags::PRIVATE | flags::STATIC | flags::SYNTHETIC | flags::LAMBDA_METHOD;
            let mtype =
                ctx.types
                    .alloc_method(vec![param_ty], ret_ty, Vec::new(), ctx.symtab.method_class);
            let msym = ctx.syms.alloc(SymData {
                kind: Kind::Mth,
                flags: mflags,
                name: lambda_name,
                owner: Some(class_sym),
                ty: mtype,
                erasure_field: Some(mtype),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Method(MethodSymData::default()),
            });
            let pname = ctx.names.from_str("x$0");
            let psym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::PARAMETER | flags::SYNTHETIC,
                name: pname,
                owner: Some(msym),
                ty: param_ty,
                erasure_field: Some(param_ty),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos,
                    is_param: true,
                    ..Default::default()
                }),
            });
            if let SymKind::Method(ref mut m) = ctx.syms[msym].detail {
                m.params = vec![psym];
            }
            let elem_tree = Self::make_type_tree(ctx, pos, elem_ty);
            let dim_ident = Self::make_ident(ctx, pos, psym);
            let new_arr = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(arr_ty),
                kind: TreeKind::NewArray {
                    elemtype: Some(elem_tree),
                    dims: vec![dim_ident],
                    annotations: Vec::new(),
                    dim_annotations: Vec::new(),
                    elems: None,
                },
            });
            let body_stmt = if ctx.types[ret_ty].tag == TypeTag::Void {
                ctx.trees
                    .alloc(TreeNode::new(pos, TreeKind::Exec { expr: new_arr }))
            } else {
                ctx.trees.alloc(TreeNode::new(
                    pos,
                    TreeKind::Return {
                        expr: Some(new_arr),
                    },
                ))
            };
            let body = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: vec![body_stmt],
                    endpos: pos,
                },
            });
            let pmods = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Modifiers {
                    flags: flags::PARAMETER | flags::SYNTHETIC,
                    annotations: Vec::new(),
                },
            ));
            let ptype = Self::make_type_tree(ctx, pos, param_ty);
            let pdecl = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(param_ty),
                kind: TreeKind::VarDecl {
                    mods: pmods,
                    name: pname,
                    nameexpr: None,
                    vartype: Some(ptype),
                    init: None,
                    sym: Some(psym),
                },
            });
            let mmods = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Modifiers {
                    flags: mflags,
                    annotations: Vec::new(),
                },
            ));
            let restype = Self::make_type_tree(ctx, pos, ret_ty);
            let mdecl = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(mtype),
                kind: TreeKind::MethodDecl {
                    mods: mmods,
                    name: lambda_name,
                    restype: Some(restype),
                    typarams: Vec::new(),
                    recvparam: None,
                    params: vec![pdecl],
                    thrown: Vec::new(),
                    body: Some(body),
                    default_value: None,
                    sym: Some(msym),
                },
            });
            if let Some(kinfo) = self.klass_stack.last_mut() {
                kinfo.appended_methods.push(mdecl);
            }
            return self.make_metafactory_indy_call(
                ctx,
                pos,
                target_ty,
                &targets,
                msym,
                REF_INVOKESTATIC,
                Vec::new(),
            );
        }

        let Some(mut ref_sym) = sym else {
            return tree;
        };
        // When a method reference targets an `Object` method (e.g. `toString`, `hashCode`,
        // `getClass`) through an interface qualifier that does not redeclare it, javac
        // emits `REF_invokeInterface <Interface>.<method>` (matching `Resolve` + `LambdaToMethod`).
        let mut force_invoke_interface = false;
        let object_sym = ctx.types[ctx.symtab.object_type].tsym;
        if mode == RefMode::Invoke
            && !ctx.syms[ref_sym].is_static()
            && object_sym.is_some()
            && ctx.syms[ref_sym].owner == object_sym
            && let Some(qual_ty) = ctx.trees[expr].ty
        {
            let erased_qual = types::erasure(ctx, qual_ty);
            if let Some(qual_cls) = ctx.types[erased_qual].tsym
                && ctx.syms[qual_cls].is_interface()
            {
                let mut cloned = ctx.syms[ref_sym].clone();
                cloned.owner = Some(qual_cls);
                ref_sym = ctx.syms.alloc(cloned);
                force_invoke_interface = true;
            }
        }
        let indy_args = match kind {
            Some(ReferenceKind::ImplicitInner | ReferenceKind::Super) => {
                vec![Self::make_this(ctx, pos, class_sym)]
            }
            Some(ReferenceKind::Bound) => {
                let t_expr = self.translate(ctx, expr);
                let owner_erased = ctx.syms[ref_sym]
                    .owner
                    .map(|o| types::erasure(ctx, ctx.syms[o].ty))
                    .unwrap_or(ctx.symtab.object_type);
                // Match `LambdaToMethod.visitReference` -> `transTypes.coerce`:
                // only cast when `t_expr`'s type is not already assignable to `owner_erased`,
                // preserving the more specific receiver type for `invokedynamic`.
                let expr_ty = ctx.trees[t_expr].ty.unwrap_or(ctx.symtab.object_type);
                let cast_expr = if types::is_primitive(ctx, expr_ty)
                    == types::is_primitive(ctx, owner_erased)
                    && types::is_assignable(ctx, expr_ty, owner_erased, &mut false)
                {
                    t_expr
                } else {
                    Self::make_cast(ctx, pos, t_expr, owner_erased)
                };
                vec![Self::make_null_check(ctx, cast_expr, class_sym)]
            }
            _ => Vec::new(),
        };
        let ref_kind = if mode == RefMode::New {
            REF_NEWINVOKESPECIAL
        } else if force_invoke_interface {
            REF_INVOKEINTERFACE
        } else {
            Self::ref_kind_for_method(ctx, ref_sym, class_sym)
        };
        self.make_metafactory_indy_call(ctx, pos, target_ty, &targets, ref_sym, ref_kind, indy_args)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "complete 1:1 javac LambdaToMethod AST visitor"
    )]
    fn translate(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        match &ctx.trees[tree].kind {
            TreeKind::ClassDecl { defs, sym, .. } => {
                let defs = defs.clone();
                let sym = *sym;
                self.translate_class_decl(ctx, tree, defs, sym)
            }
            TreeKind::MethodDecl {
                name, body, sym, ..
            } => {
                let (name, body, sym) = (*name, *body, *sym);
                let prev_name = std::mem::replace(
                    &mut self.encl_method_name,
                    if name == ctx.names.init {
                        "new".to_owned()
                    } else if name == ctx.names.clinit {
                        "static".to_owned()
                    } else {
                        ctx.names.as_str(name).to_owned()
                    },
                );
                let prev_sym = self
                    .encl_method_sym
                    .replace(sym.unwrap_or(ctx.symtab.no_symbol));

                let new_body = body.map(|b| self.translate(ctx, b));
                if let TreeKind::MethodDecl {
                    body: ref mut bd, ..
                } = ctx.trees[tree].kind
                {
                    *bd = new_body;
                }

                self.encl_method_name = prev_name;
                self.encl_method_sym = prev_sym;
                tree
            }
            TreeKind::Lambda {
                params,
                body,
                targets,
                ..
            } => {
                let params = params.clone();
                let body = *body;
                let targets = targets.clone();
                self.translate_lambda(ctx, tree, params, body, targets)
            }
            TreeKind::MemberReference {
                mode,
                expr,
                sym,
                kind,
                targets,
                ..
            } => {
                let (mode, expr, sym, kind) = (*mode, *expr, *sym, *kind);
                let targets = targets.clone();
                self.translate_member_reference(ctx, tree, mode, expr, sym, kind, targets)
            }
            TreeKind::Ident { sym: Some(s), .. } => {
                let s = *s;
                if let Some(scope) = self.lambda_scopes.last()
                    && let Some(&mapped) = scope.var_map.get(&s)
                {
                    return Self::make_ident(ctx, ctx.trees[tree].pos, mapped);
                }
                tree
            }
            TreeKind::VarDecl { init, sym, .. } => {
                let (init, sym) = (*init, *sym);
                // Re-own local variable declarations inside a lambda body to the synthetic lambda method!
                if let Some(scope) = self.lambda_scopes.last_mut()
                    && self
                        .klass_stack
                        .last()
                        .is_some_and(|k| k.class_sym == scope.owner_class)
                    && let Some(orig_sym) = sym
                    && ctx.syms[orig_sym].kind == Kind::Var
                {
                    ctx.syms[orig_sym].owner = Some(scope.translated_sym);
                }
                let prev_pending = self.pending_var;
                self.pending_var = sym;
                let new_init = init.map(|e| self.translate(ctx, e));
                self.pending_var = prev_pending;
                if let TreeKind::VarDecl {
                    init: ref mut ini, ..
                } = ctx.trees[tree].kind
                {
                    *ini = new_init;
                }
                tree
            }
            TreeKind::Block { stats, .. } => {
                let stats = stats.clone();
                let new_stats = self.translate_list(ctx, stats);
                if let TreeKind::Block {
                    stats: ref mut ss, ..
                } = ctx.trees[tree].kind
                {
                    *ss = new_stats;
                }
                tree
            }
            TreeKind::DoWhileLoop { body, cond } => {
                let (body, cond) = (*body, *cond);
                let nb = self.translate(ctx, body);
                let nc = self.translate(ctx, cond);
                if let TreeKind::DoWhileLoop {
                    body: ref mut b,
                    cond: ref mut c,
                } = ctx.trees[tree].kind
                {
                    *b = nb;
                    *c = nc;
                }
                tree
            }
            TreeKind::WhileLoop { cond, body } => {
                let (cond, body) = (*cond, *body);
                let nc = self.translate(ctx, cond);
                let nb = self.translate(ctx, body);
                if let TreeKind::WhileLoop {
                    cond: ref mut c,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *c = nc;
                    *b = nb;
                }
                tree
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                let init = init.clone();
                let cond = *cond;
                let step = step.clone();
                let body = *body;
                let ni = self.translate_list(ctx, init);
                let nc = cond.map(|c| self.translate(ctx, c));
                let ns = self.translate_list(ctx, step);
                let nb = self.translate(ctx, body);
                if let TreeKind::ForLoop {
                    init: ref mut i,
                    cond: ref mut c,
                    step: ref mut s,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *i = ni;
                    *c = nc;
                    *s = ns;
                    *b = nb;
                }
                tree
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                let (var, expr, body) = (*var, *expr, *body);
                let nv = self.translate(ctx, var);
                let ne = self.translate(ctx, expr);
                let nb = self.translate(ctx, body);
                if let TreeKind::EnhancedForLoop {
                    var: ref mut v,
                    expr: ref mut e,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *v = nv;
                    *e = ne;
                    *b = nb;
                }
                tree
            }
            TreeKind::LabeledStatement { body, .. } => {
                let body = *body;
                let nb = self.translate(ctx, body);
                if let TreeKind::LabeledStatement {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = nb;
                }
                tree
            }
            TreeKind::Switch {
                selector, cases, ..
            } => {
                let selector = *selector;
                let cases = cases.clone();
                let ns = self.translate(ctx, selector);
                let ncs = self.translate_list(ctx, cases);
                if let TreeKind::Switch {
                    selector: ref mut s,
                    cases: ref mut cs,
                    ..
                } = ctx.trees[tree].kind
                {
                    *s = ns;
                    *cs = ncs;
                }
                tree
            }
            TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                let selector = *selector;
                let cases = cases.clone();
                let ns = self.translate(ctx, selector);
                let ncs = self.translate_list(ctx, cases);
                if let TreeKind::SwitchExpression {
                    selector: ref mut s,
                    cases: ref mut cs,
                    ..
                } = ctx.trees[tree].kind
                {
                    *s = ns;
                    *cs = ncs;
                }
                tree
            }
            TreeKind::Case {
                labels,
                guard,
                stats,
                ..
            } => {
                let labels = labels.clone();
                let guard = *guard;
                let stats = stats.clone();
                let nl = self.translate_list(ctx, labels);
                let ng = guard.map(|g| self.translate(ctx, g));
                let ns = self.translate_list(ctx, stats);
                if let TreeKind::Case {
                    labels: ref mut ls,
                    guard: ref mut g,
                    stats: ref mut ss,
                    ..
                } = ctx.trees[tree].kind
                {
                    *ls = nl;
                    *g = ng;
                    *ss = ns;
                }
                tree
            }
            TreeKind::Synchronized { lock, body } => {
                let (lock, body) = (*lock, *body);
                let nl = self.translate(ctx, lock);
                let nb = self.translate(ctx, body);
                if let TreeKind::Synchronized {
                    lock: ref mut l,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *l = nl;
                    *b = nb;
                }
                tree
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                let resources = resources.clone();
                let body = *body;
                let catchers = catchers.clone();
                let finalizer = *finalizer;
                let nr = self.translate_list(ctx, resources);
                let nb = self.translate(ctx, body);
                let nc = self.translate_list(ctx, catchers);
                let nf = finalizer.map(|f| self.translate(ctx, f));
                if let TreeKind::Try {
                    resources: ref mut r,
                    body: ref mut b,
                    catchers: ref mut c,
                    finalizer: ref mut f,
                    ..
                } = ctx.trees[tree].kind
                {
                    *r = nr;
                    *b = nb;
                    *c = nc;
                    *f = nf;
                }
                tree
            }
            TreeKind::Catch { param, body } => {
                let (param, body) = (*param, *body);
                let np = self.translate(ctx, param);
                let nb = self.translate(ctx, body);
                if let TreeKind::Catch {
                    param: ref mut p,
                    body: ref mut b,
                } = ctx.trees[tree].kind
                {
                    *p = np;
                    *b = nb;
                }
                tree
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let (cond, truepart, falsepart) = (*cond, *truepart, *falsepart);
                let nc = self.translate(ctx, cond);
                let nt = self.translate(ctx, truepart);
                let nf = self.translate(ctx, falsepart);
                if let TreeKind::Conditional {
                    cond: ref mut c,
                    truepart: ref mut t,
                    falsepart: ref mut f,
                    ..
                } = ctx.trees[tree].kind
                {
                    *c = nc;
                    *t = nt;
                    *f = nf;
                }
                tree
            }
            TreeKind::If { .. } => {
                let mut frames = Vec::new();
                let mut cur = tree;
                let mut tail_else: Option<TreeId> = None;
                loop {
                    let TreeKind::If {
                        cond,
                        thenpart,
                        elsepart,
                    } = ctx.trees[cur].kind
                    else {
                        unreachable!();
                    };
                    let nc = self.translate(ctx, cond);
                    let nt = self.translate(ctx, thenpart);
                    if let TreeKind::If {
                        cond: ref mut c,
                        thenpart: ref mut t,
                        ..
                    } = ctx.trees[cur].kind
                    {
                        *c = nc;
                        *t = nt;
                    }
                    frames.push(cur);
                    match elsepart {
                        Some(e) if matches!(ctx.trees[e].kind, TreeKind::If { .. }) => {
                            cur = e;
                        }
                        Some(e) => {
                            tail_else = Some(self.translate(ctx, e));
                            break;
                        }
                        None => break,
                    }
                }
                let mut acc = tail_else;
                for if_tree in frames.into_iter().rev() {
                    if let TreeKind::If {
                        elsepart: ref mut e,
                        ..
                    } = ctx.trees[if_tree].kind
                    {
                        *e = acc;
                    }
                    acc = Some(if_tree);
                }
                tree
            }
            TreeKind::Exec { expr } => {
                let expr = *expr;
                let ne = self.translate(ctx, expr);
                if let TreeKind::Exec { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                tree
            }
            TreeKind::Return { expr } => {
                let expr = *expr;
                let ne = expr.map(|e| self.translate(ctx, e));
                if let TreeKind::Return { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                tree
            }
            TreeKind::Yield { value, .. } => {
                let value = *value;
                let nv = self.translate(ctx, value);
                if let TreeKind::Yield {
                    value: ref mut v, ..
                } = ctx.trees[tree].kind
                {
                    *v = nv;
                }
                tree
            }
            TreeKind::Throw { expr } => {
                let expr = *expr;
                let ne = self.translate(ctx, expr);
                if let TreeKind::Throw { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                tree
            }
            TreeKind::Assert { cond, detail } => {
                let (cond, detail) = (*cond, *detail);
                let nc = self.translate(ctx, cond);
                let nd = detail.map(|d| self.translate(ctx, d));
                if let TreeKind::Assert {
                    cond: ref mut c,
                    detail: ref mut d,
                } = ctx.trees[tree].kind
                {
                    *c = nc;
                    *d = nd;
                }
                tree
            }
            TreeKind::Apply { .. }
            | TreeKind::Binary { .. }
            | TreeKind::Indexed { .. }
            | TreeKind::Select { .. } => {
                let mut steps = Vec::new();
                let mut cur = tree;
                let base = loop {
                    match ctx.trees[cur].kind {
                        TreeKind::Apply { meth, .. } => {
                            steps.push(cur);
                            cur = meth;
                        }
                        TreeKind::Binary { lhs, .. } => {
                            steps.push(cur);
                            cur = lhs;
                        }
                        TreeKind::Indexed { indexed, .. } => {
                            steps.push(cur);
                            cur = indexed;
                        }
                        TreeKind::Select { selected, .. } => {
                            steps.push(cur);
                            cur = selected;
                        }
                        _ => break cur,
                    }
                };
                let mut acc = self.translate(ctx, base);
                for step in steps.into_iter().rev() {
                    match &ctx.trees[step].kind {
                        TreeKind::Apply { args, .. } => {
                            let args = args.clone();
                            let na = self.translate_list(ctx, args);
                            if let TreeKind::Apply {
                                meth: ref mut m,
                                args: ref mut a,
                                ..
                            } = ctx.trees[step].kind
                            {
                                *m = acc;
                                *a = na;
                            }
                        }
                        TreeKind::Binary { rhs, .. } => {
                            let rhs = *rhs;
                            let nr = self.translate(ctx, rhs);
                            if let TreeKind::Binary {
                                lhs: ref mut l,
                                rhs: ref mut r,
                                ..
                            } = ctx.trees[step].kind
                            {
                                *l = acc;
                                *r = nr;
                            }
                        }
                        TreeKind::Indexed { index, .. } => {
                            let index = *index;
                            let ni = self.translate(ctx, index);
                            if let TreeKind::Indexed {
                                indexed: ref mut a,
                                index: ref mut i,
                            } = ctx.trees[step].kind
                            {
                                *a = acc;
                                *i = ni;
                            }
                        }
                        TreeKind::Select { .. } => {
                            if let TreeKind::Select {
                                selected: ref mut s,
                                ..
                            } = ctx.trees[step].kind
                            {
                                *s = acc;
                            }
                        }
                        _ => {}
                    }
                    acc = step;
                }
                acc
            }
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                let encl = *encl;
                let args = args.clone();
                let def = *def;
                let nen = encl.map(|e| self.translate(ctx, e));
                let na = self.translate_list(ctx, args);
                let nd = def.map(|d| self.translate(ctx, d));
                if let TreeKind::NewClass {
                    encl: ref mut en,
                    args: ref mut a,
                    def: ref mut d,
                    ..
                } = ctx.trees[tree].kind
                {
                    *en = nen;
                    *a = na;
                    *d = nd;
                }
                tree
            }
            TreeKind::NewArray { dims, elems, .. } => {
                let dims = dims.clone();
                let elems = elems.clone();
                let nd = self.translate_list(ctx, dims);
                let ne = elems.map(|es| self.translate_list(ctx, es));
                if let TreeKind::NewArray {
                    dims: ref mut d,
                    elems: ref mut e,
                    ..
                } = ctx.trees[tree].kind
                {
                    *d = nd;
                    *e = ne;
                }
                tree
            }
            TreeKind::Parens { expr } => {
                let expr = *expr;
                let ne = self.translate(ctx, expr);
                if let TreeKind::Parens { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                tree
            }
            TreeKind::Assign { lhs, rhs } => {
                let (lhs, rhs) = (*lhs, *rhs);
                let nl = self.translate(ctx, lhs);
                let nr = self.translate(ctx, rhs);
                if let TreeKind::Assign {
                    lhs: ref mut l,
                    rhs: ref mut r,
                } = ctx.trees[tree].kind
                {
                    *l = nl;
                    *r = nr;
                }
                tree
            }
            TreeKind::AssignOp { lhs, rhs, .. } => {
                let (lhs, rhs) = (*lhs, *rhs);
                let nl = self.translate(ctx, lhs);
                let nr = self.translate(ctx, rhs);
                if let TreeKind::AssignOp {
                    lhs: ref mut l,
                    rhs: ref mut r,
                    ..
                } = ctx.trees[tree].kind
                {
                    *l = nl;
                    *r = nr;
                }
                tree
            }
            TreeKind::Unary { arg, .. } => {
                let arg = *arg;
                let na = self.translate(ctx, arg);
                if let TreeKind::Unary { arg: ref mut a, .. } = ctx.trees[tree].kind {
                    *a = na;
                }
                tree
            }
            TreeKind::TypeCast { expr, .. } => {
                let expr = *expr;
                let ne = self.translate(ctx, expr);
                if let TreeKind::TypeCast {
                    expr: ref mut e, ..
                } = ctx.trees[tree].kind
                {
                    *e = ne;
                }
                tree
            }
            TreeKind::InstanceOf { expr, .. } => {
                let expr = *expr;
                let ne = self.translate(ctx, expr);
                if let TreeKind::InstanceOf {
                    expr: ref mut e, ..
                } = ctx.trees[tree].kind
                {
                    *e = ne;
                }
                tree
            }
            TreeKind::LetExpr { defs, expr } => {
                let defs = defs.clone();
                let expr = *expr;
                let nd = self.translate_list(ctx, defs);
                let ne = self.translate(ctx, expr);
                if let TreeKind::LetExpr {
                    defs: ref mut d,
                    expr: ref mut e,
                } = ctx.trees[tree].kind
                {
                    *d = nd;
                    *e = ne;
                }
                tree
            }
            _ => tree,
        }
    }
}
