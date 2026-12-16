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
//! Rust port of OpenJDK javac 25.0.3 `jvm/Gen.java`.

#![expect(dead_code, reason = "complete 1:1 javac Gen.java code generator")]

use hashbrown::HashMap;

use crate::code::{
    ClassSymData, Completer, ConstValue, Kind, MethodSymData, SymData, SymId, SymKind, TypeId,
    TypeKind, TypeTag, VarSymData, flags,
};
use crate::comp::env::EnvId;
use crate::context::CompilerContext;
use crate::jvm::bytecodes::*;
use crate::jvm::class_file::{MAX_DIMENSIONS, MAX_PARAMETERS};
use crate::jvm::code::{Chain, Code, MethodCode, State, VerificationType};
use crate::jvm::items::{CondItem, Item};
use crate::jvm::pool_writer::{
    LoadableConstant, MAX_ENTRIES, MAX_STRING_LENGTH, PoolWriter, erasure,
};
use crate::jvm::string_concat;
use crate::tree::{AssignOp, BinaryOp, TreeId, TreeKind, TreeNode, UnaryOp, tree_info};
use crate::util::{LineMap, NOPOS, Pos};

/// Generated constant pool and method code for a class, passed from `Gen` to `ClassWriter`.
#[derive(Debug, Clone)]
pub(crate) struct GeneratedClass {
    pub(crate) pool: PoolWriter,
    pub(crate) methods: HashMap<SymId, MethodCode>,
}

/// Finalizer action associated with a `Try` or `Synchronized` environment frame (`Gen.GenFinalizer`).
#[derive(Debug, Clone)]
enum GenFinalizer {
    Synchronized {
        lock_reg: u16,
    },
    Try {
        finalizer: Option<TreeId>,
        old_env_idx: usize,
        body_only: bool,
    },
}

/// Code generation environment frame (`Env<GenContext>`).
#[derive(Debug, Clone)]
struct GenEnvFrame {
    tree: TreeId,
    next: Option<usize>,
    limit: usize,
    exit: Option<Box<Chain>>,
    cont: Option<Box<Chain>>,
    finalize: Option<GenFinalizer>,
    is_switch: bool,
    gaps: Vec<usize>,
}

impl GenEnvFrame {
    fn new(tree: TreeId, next: Option<usize>, limit: usize) -> Self {
        Self {
            tree,
            next,
            limit,
            exit: None,
            cont: None,
            finalize: None,
            is_switch: false,
            gaps: Vec::new(),
        }
    }

    fn add_exit(&mut self, mut c: Option<Box<Chain>>) {
        if let Some(ref mut chain) = c {
            chain.state.exclude_from(self.limit);
        }
        self.exit = Code::merge_chains(c, self.exit.take());
    }

    fn add_cont(&mut self, mut c: Option<Box<Chain>>) {
        if let Some(ref mut chain) = c {
            chain.state.exclude_from(self.limit);
        }
        self.cont = Code::merge_chains(c, self.cont.take());
    }
}

/// Active shared `MatchException` handler state for the current block
/// (`Gen.PatternMatchingCatchConfiguration`).
#[derive(Default)]
struct PatternMatchingCatchConfig {
    invocations: Vec<TreeId>,
    ranges: Vec<(usize, usize)>,
    handler: Option<TreeId>,
    start_state: Option<State>,
}

/// Bytecode generator state for a single class (`com.sun.tools.javac.jvm.Gen`).
pub(crate) struct Gen {
    pub(crate) pool: PoolWriter,
    pub(crate) code: Option<Code>,
    pub(crate) methods: HashMap<SymId, MethodCode>,
    line_map: Option<LineMap>,
    line_debug_info: bool,
    var_debug_info: bool,
    nerrs: usize,
    encl_class_sym: SymId,
    encl_class_tree: TreeId,
    encl_method_tree: Option<TreeId>,
    encl_method_sym: Option<SymId>,
    pt: TypeId,
    method_type_sentinel: TypeId,
    frames: Vec<GenEnvFrame>,
    current_env: usize,
    in_cond_switch_expr: bool,
    switch_expr_true_chain: Option<Box<Chain>>,
    switch_expr_false_chain: Option<Box<Chain>>,
    stack_before_switch_expr: Vec<Item>,
    switch_result: Option<Item>,
    pmc_config: PatternMatchingCatchConfig,
    qualified_array_cache: HashMap<TypeId, SymId>,
}

/// Entry point called by `JavaCompiler.generate` (`Gen.genClass`).
pub(crate) fn gen_class(ctx: &mut CompilerContext<'_>, env: EnvId, cdef: TreeId) -> bool {
    match ctx.trees[cdef].kind {
        TreeKind::ModuleDecl { .. } | TreeKind::PackageDecl { .. } => return true,
        TreeKind::ClassDecl {
            sym: Some(csym), ..
        } if (ctx.syms[csym].flags & flags::MODULE) != 0
            || ctx.syms[csym].name == ctx.names.package_info =>
        {
            return true;
        }
        _ => {}
    }
    let TreeKind::ClassDecl {
        sym: Some(csym), ..
    } = ctx.trees[cdef].kind
    else {
        return false;
    };

    let toplevel = ctx.envs[env].toplevel;
    let line_map = match ctx.trees[toplevel].kind {
        TreeKind::CompilationUnit { source_index, .. } => {
            ctx.log.sources.get(source_index).map(|s| s.lines.clone())
        }
        _ => None,
    };

    let method_type_sentinel = ctx.types.alloc_method(
        Vec::new(),
        ctx.symtab.void_type,
        Vec::new(),
        ctx.symtab.method_class,
    );

    let mut g = Gen {
        pool: PoolWriter::new(),
        code: None,
        methods: HashMap::new(),
        line_map,
        line_debug_info: true,
        var_debug_info: false,
        nerrs: 0,
        encl_class_sym: csym,
        encl_class_tree: cdef,
        encl_method_tree: None,
        encl_method_sym: None,
        pt: ctx.symtab.void_type,
        method_type_sentinel,
        frames: Vec::new(),
        current_env: 0,
        in_cond_switch_expr: false,
        switch_expr_true_chain: None,
        switch_expr_false_chain: None,
        stack_before_switch_expr: Vec::new(),
        switch_result: None,
        pmc_config: PatternMatchingCatchConfig::default(),
        qualified_array_cache: HashMap::new(),
    };

    let defs = match &ctx.trees[cdef].kind {
        TreeKind::ClassDecl { defs, .. } => defs.clone(),
        _ => Vec::new(),
    };
    let _ = toplevel;
    let initial_make_pos = ctx.trees.root_make_pos;
    let method_defs = g.normalize_defs(ctx, &defs, csym, initial_make_pos);
    g.generate_references_to_pruned_consts(ctx, &method_defs, csym);

    let root_frame = GenEnvFrame::new(cdef, None, 0);
    g.frames.push(root_frame);
    g.current_env = 0;

    for mdef in method_defs {
        g.gen_def(ctx, mdef, 0);
    }

    if g.pool.size() > MAX_ENTRIES {
        let pos = ctx.trees[cdef].pos;
        ctx.log.error(
            pos,
            "compiler.err.limit.pool",
            Vec::new(),
            "too many constants".to_owned(),
        );
        g.nerrs += 1;
    }

    if g.nerrs == 0 {
        ctx.generated_classes.insert(
            csym,
            GeneratedClass {
                pool: g.pool,
                methods: g.methods,
            },
        );
        true
    } else {
        false
    }
}

impl Gen {
    pub(crate) fn code_mut(&mut self) -> &mut Code {
        self.code.as_mut().expect("active Code buffer")
    }

    fn code_ref(&self) -> &Code {
        self.code.as_ref().expect("active Code buffer")
    }

    fn push_env(&mut self, tree: TreeId, parent: usize) -> usize {
        let limit = self.code.as_ref().map_or(0, |c| c.nextreg);
        let idx = self.frames.len();
        self.frames
            .push(GenEnvFrame::new(tree, Some(parent), limit));
        idx
    }

    // -----------------------------------------------------------------------
    // Helper operations (`zero`, `one`, `emitMinusOne`, `makeTemp`, `binaryQualifier`, etc.)
    // -----------------------------------------------------------------------

    fn zero(tc: u8) -> u8 {
        match tc {
            INT_CODE | BYTE_CODE | SHORT_CODE | CHAR_CODE => ICONST_0,
            LONG_CODE => LCONST_0,
            FLOAT_CODE => FCONST_0,
            DOUBLE_CODE => DCONST_0,
            _ => panic!("zero called with typecode {tc}"),
        }
    }

    fn one(tc: u8) -> u8 {
        Self::zero(tc) + 1
    }

    fn emit_minus_one(&mut self, ctx: &CompilerContext<'_>, tc: u8) {
        if tc == LONG_CODE {
            let item = Item::make_immediate(ctx, ctx.symtab.long_type, ConstValue::Long(-1));
            let _ = item.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        } else {
            self.code_mut().emitop0(ctx, ICONST_M1);
        }
    }

    fn load_int_const(&mut self, ctx: &CompilerContext<'_>, n: i32) {
        let item = Item::make_immediate(ctx, ctx.symtab.int_type, ConstValue::Int(n));
        let _ = item.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
    }

    fn make_temp(&mut self, ctx: &mut CompilerContext<'_>, ty: TypeId) -> Item {
        let owner = self.encl_method_sym.unwrap_or(self.encl_class_sym);
        let vsym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::SYNTHETIC,
            name: ctx.names.empty,
            owner: Some(owner),
            ty,
            erasure_field: None,
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData::default()),
        });
        let reg = self.code_mut().new_local(ctx, vsym);
        Item::make_local_reg(ctx, ty, reg as u16)
    }

    pub(crate) fn call_string_value_of(&mut self, ctx: &mut CompilerContext<'_>) {
        let str_owner = ctx.types[ctx.symtab.string_type]
            .tsym
            .expect("String class sym");
        let mtype = ctx.types.alloc_method(
            vec![ctx.symtab.object_type],
            ctx.symtab.string_type,
            Vec::new(),
            ctx.symtab.method_class,
        );
        let msym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC | flags::STATIC,
            name: ctx.names.value_of,
            owner: Some(str_owner),
            ty: mtype,
            erasure_field: Some(mtype),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });
        let _ =
            Item::make_static(ctx, msym).invoke(ctx, self.code.as_mut().unwrap(), &mut self.pool);
    }

    fn gen_null_check(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos) {
        self.code_mut().stat_begin(pos);
        let objects_owner = ctx.types[ctx.symtab.objects_type]
            .tsym
            .expect("Objects class sym");
        let mtype = ctx.types.alloc_method(
            vec![ctx.symtab.object_type],
            ctx.symtab.object_type,
            Vec::new(),
            ctx.symtab.method_class,
        );
        let msym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC | flags::STATIC,
            name: ctx.names.require_non_null,
            owner: Some(objects_owner),
            ty: mtype,
            erasure_field: Some(mtype),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });
        let _ =
            Item::make_static(ctx, msym).invoke(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        self.code_mut().emitop0(ctx, POP);
    }

    fn make_ref(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, ty: TypeId) -> u16 {
        self.check_dimension(ctx, pos, ty);
        self.pool.put_class_type(ctx, ty)
    }

    fn check_dimension(&mut self, ctx: &mut CompilerContext<'_>, pos: Pos, ty: TypeId) {
        match &ctx.types[ty].kind {
            TypeKind::Method(mt) => {
                let restype = mt.restype;
                let args = mt.argtypes.clone();
                self.check_dimension(ctx, pos, restype);
                for a in args {
                    self.check_dimension(ctx, pos, a);
                }
            }
            TypeKind::Array { .. } if array_dimensions(ctx, ty) > MAX_DIMENSIONS => {
                ctx.log.error(
                    pos,
                    "compiler.err.limit.dimensions",
                    Vec::new(),
                    "array type has too many dimensions".to_owned(),
                );
                self.nerrs += 1;
            }
            _ => {}
        }
    }

    fn check_string_constant(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        cv: Option<&ConstValue>,
    ) {
        if self.nerrs != 0 {
            return;
        }
        let too_long = match cv {
            Some(ConstValue::String(s)) => s.encode_utf16().count() >= MAX_STRING_LENGTH,
            Some(ConstValue::Utf16(u)) => u.len() >= MAX_STRING_LENGTH,
            _ => false,
        };
        if too_long {
            ctx.log.error(
                pos,
                "compiler.err.limit.string",
                Vec::new(),
                "constant string too long".to_owned(),
            );
            self.nerrs += 1;
        }
    }

    fn binary_qualifier(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        sym: SymId,
        site: TypeId,
    ) -> SymId {
        let erased_site = erasure(ctx, site);
        if ctx.types[erased_site].tag == TypeTag::Array {
            if sym == ctx.symtab.length_var || ctx.syms[sym].owner != Some(ctx.symtab.array_class) {
                return sym;
            }
            let qual = if let Some(&cached) = self.qualified_array_cache.get(&erased_site) {
                cached
            } else {
                let q = ctx.syms.alloc(SymData {
                    kind: Kind::Typ,
                    flags: flags::PUBLIC,
                    name: ctx.names.array,
                    owner: Some(ctx.symtab.no_symbol),
                    ty: erased_site,
                    erasure_field: Some(erased_site),
                    completer: Completer::None,
                    metadata: Default::default(),
                    detail: SymKind::Class(ClassSymData {
                        members_field: None,
                        fullname: ctx.names.array,
                        flatname: ctx.names.array,
                        sourcefile: None,
                        is_binary: false,
                        trans_local: None,
                        record_components: Vec::new(),
                        permitted: Vec::new(),
                        nest_host: None,
                        nest_members: Vec::new(),
                        enclosing_method: None,
                        annotation_type_metadata: None,
                    }),
                });
                self.qualified_array_cache.insert(erased_site, q);
                q
            };
            let mut cloned = ctx.syms[sym].clone();
            cloned.owner = Some(qual);
            return ctx.syms.alloc(cloned);
        }

        let site_tsym = ctx.types[erased_site].tsym;
        let sym_owner = ctx.syms[sym].owner;
        if sym_owner == site_tsym
            || (ctx.syms[sym].flags & (flags::STATIC | flags::SYNTHETIC))
                == (flags::STATIC | flags::SYNTHETIC)
        {
            return sym;
        }
        let obj_tsym = ctx.types[ctx.symtab.object_type].tsym;
        if sym_owner == obj_tsym {
            return sym;
        }
        // JLS §13.1 / `Gen.binaryQualifier`: when a concrete or abstract class inherits an
        // interface declaration of a public `java.lang.Object` method (`equals`, `hashCode`,
        // `toString`) without overriding it in any class (e.g. `Ordering implements Comparator`),
        // the resolved binary method is `java.lang.Object.<m>`, not `<Class>.<m>`.
        if let Some(site_s) = site_tsym
            && !ctx.syms[site_s].is_interface()
            && let Some(owner_s) = sym_owner
            && ctx.syms[owner_s].is_interface()
            && ctx.syms[sym].kind == Kind::Mth
            && (ctx.syms[sym].flags & flags::STATIC) == 0
            && let Some(obj_s) = obj_tsym
            && crate::code::types::overrides_object_method(ctx, site_s, sym)
        {
            let mut cloned = ctx.syms[sym].clone();
            cloned.owner = Some(obj_s);
            return ctx.syms.alloc(cloned);
        }
        if let Some(new_owner) = site_tsym {
            let mut cloned = ctx.syms[sym].clone();
            cloned.owner = Some(new_owner);
            return ctx.syms.alloc(cloned);
        }
        sym
    }

    fn is_access_super(&self, ctx: &CompilerContext<'_>) -> bool {
        let Some(msym) = self.encl_method_sym else {
            return false;
        };
        if (ctx.syms[msym].flags & flags::SYNTHETIC) == 0 {
            return false;
        }
        let s = ctx.names.as_str(ctx.syms[msym].name);
        s.starts_with("access$")
            && s.as_bytes()
                .last()
                .is_some_and(|&b| b.is_ascii_digit() && ((b - b'0') & 1) != 0)
    }

    fn is_invoke_dynamic(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
        ctx.syms[sym].kind == Kind::Mth
            && matches!(&ctx.syms[sym].detail, SymKind::Method(m) if m.dynamic.is_some())
    }

    fn is_constant_dynamic(ctx: &CompilerContext<'_>, sym: SymId) -> bool {
        ctx.syms[sym].kind == Kind::Var
            && matches!(&ctx.syms[sym].detail, SymKind::Var(v) if v.dynamic.is_some())
    }

    // -----------------------------------------------------------------------
    // Normalize class members (`Gen.normalizeDefs`, `normalizeMethod`)
    // -----------------------------------------------------------------------

    fn normalize_defs(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        defs: &[TreeId],
        csym: SymId,
        initial_make_pos: Pos,
    ) -> Vec<TreeId> {
        let mut init_code: Vec<TreeId> = Vec::new();
        let mut clinit_code: Vec<TreeId> = Vec::new();
        let mut method_defs: Vec<TreeId> = Vec::new();
        let mut last_make_pos: Pos = initial_make_pos;

        for &def in defs {
            match &ctx.trees[def].kind {
                TreeKind::Block { flags: bflags, .. } => {
                    if (*bflags & flags::STATIC) != 0 {
                        clinit_code.push(def);
                    } else if (*bflags & flags::SYNTHETIC) == 0 {
                        init_code.push(def);
                    }
                }
                TreeKind::MethodDecl { .. } => {
                    method_defs.push(def);
                }
                TreeKind::VarDecl {
                    init,
                    sym: Some(vsym),
                    ..
                } => {
                    let (init, vsym) = (*init, *vsym);
                    let pos = ctx.trees[def].pos;
                    let vty = ctx.syms[vsym].ty;
                    self.check_dimension(ctx, pos, vty);
                    if let Some(init_expr) = init {
                        let is_static = (ctx.syms[vsym].flags & flags::STATIC) != 0;
                        let cv = match &ctx.syms[vsym].detail {
                            SymKind::Var(v) => v.const_value.clone(),
                            _ => None,
                        };
                        if !is_static {
                            // Match `Gen.normalizeDefs`: instance field initializers use
                            // `make.at(vdef.pos())` -> `getStartPosition()` (modifiers/type start),
                            // whereas static field initializers use `make.at(vdef.pos)`.
                            let start_pos = tree_start_pos(ctx, def);
                            last_make_pos = start_pos;
                            let stmt = make_field_assignment(ctx, start_pos, vsym, init_expr);
                            init_code.push(stmt);
                        } else if cv.is_none() {
                            last_make_pos = pos;
                            let stmt = make_field_assignment(ctx, pos, vsym, init_expr);
                            clinit_code.push(stmt);
                        } else {
                            let init_pos = ctx.trees[init_expr].pos;
                            self.check_string_constant(ctx, init_pos, cv.as_ref());
                            self.visit_class_references(ctx, init_expr);
                        }
                    }
                }
                _ => {}
            }
        }

        if !init_code.is_empty() {
            for &mdef in &method_defs {
                normalize_method(ctx, mdef, &init_code, last_make_pos);
            }
        }

        if !clinit_code.is_empty() {
            let clinit_mtype = ctx.types.alloc_method(
                Vec::new(),
                ctx.symtab.void_type,
                Vec::new(),
                ctx.symtab.method_class,
            );
            let strict = ctx.syms[csym].flags & flags::STRICTFP;
            let clinit_sym = ctx.syms.alloc(SymData {
                kind: Kind::Mth,
                flags: flags::STATIC | strict,
                name: ctx.names.clinit,
                owner: Some(csym),
                ty: clinit_mtype,
                erasure_field: Some(clinit_mtype),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Method(MethodSymData::default()),
            });
            if let SymKind::Class(ref cdata) = ctx.syms[csym].detail
                && let Some(scope) = cdata.members_field
            {
                ctx.scopes.enter(scope, ctx.names.clinit, clinit_sym);
            }
            let start_pos = ctx.trees[clinit_code[0]].pos;
            last_make_pos = start_pos;
            let end_pos = end_pos_of(ctx, *clinit_code.last().unwrap());
            let block = ctx.trees.alloc(TreeNode {
                pos: start_pos,
                end_pos,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: clinit_code,
                    endpos: end_pos,
                },
            });
            let mods = ctx.trees.alloc(TreeNode::new(
                start_pos,
                TreeKind::Modifiers {
                    flags: flags::STATIC | strict,
                    annotations: Vec::new(),
                },
            ));
            let mdecl = ctx.trees.alloc(TreeNode {
                pos: start_pos,
                end_pos,
                ty: Some(clinit_mtype),
                kind: TreeKind::MethodDecl {
                    mods,
                    name: ctx.names.clinit,
                    restype: None,
                    typarams: Vec::new(),
                    recvparam: None,
                    params: Vec::new(),
                    thrown: Vec::new(),
                    body: Some(block),
                    default_value: None,
                    sym: Some(clinit_sym),
                },
            });
            method_defs.push(mdecl);
        }

        ctx.trees.root_make_pos = last_make_pos;
        method_defs
    }

    fn visit_class_references(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        let mut stack = vec![tree];
        while let Some(cur) = stack.pop() {
            match ctx.trees[cur].kind {
                TreeKind::Binary { lhs, rhs, .. } => {
                    stack.push(rhs);
                    stack.push(lhs);
                }
                TreeKind::Select { selected, .. } => {
                    if let Some(ty) = ctx.trees[selected].ty
                        && ctx.types[ty].tag == TypeTag::Class
                    {
                        let pos = ctx.trees[selected].pos;
                        let _ = self.make_ref(ctx, pos, ty);
                    }
                }
                TreeKind::Ident { sym: Some(s), .. } => {
                    if let Some(owner) = ctx.syms[s].owner
                        && matches!(ctx.syms[owner].detail, SymKind::Class(_))
                    {
                        self.pool.put_class(ctx, owner);
                    }
                }
                TreeKind::Conditional {
                    cond,
                    truepart,
                    falsepart,
                    ..
                } => {
                    stack.push(falsepart);
                    stack.push(truepart);
                    stack.push(cond);
                }
                TreeKind::Unary { arg, .. }
                | TreeKind::Parens { expr: arg }
                | TreeKind::TypeCast { expr: arg, .. } => {
                    stack.push(arg);
                }
                _ => {}
            }
        }
    }

    /// Enter class references for unqualified static-imported compile-time constants
    /// (matching `Lower.addPrunedInfo` + `Gen.generateReferencesToPrunedTree`).
    fn generate_references_to_pruned_consts(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        method_defs: &[TreeId],
        csym: SymId,
    ) {
        let mut pruned: Vec<TreeId> = Vec::new();
        for &mdef in method_defs {
            collect_pruned_const_idents(ctx, mdef, csym, &mut pruned);
        }
        // `Lower.addPrunedInfo` prepends each pruned tree, so `Gen.generateReferencesToPrunedTree`
        // visits them in reverse order.
        for &tree in pruned.iter().rev() {
            self.visit_class_references(ctx, tree);
        }
    }

    fn set_type_annotation_positions(&mut self, ctx: &mut CompilerContext<'_>, tree_pos: Pos) {
        let Some(msym) = self.encl_method_sym else {
            return;
        };
        let cp = self.code_ref().cp as i32;
        for ta in &mut ctx.syms[msym].metadata.type_attributes {
            if ta.position.pos != NOPOS && ta.position.pos == tree_pos {
                ta.position.offset = cp;
                ta.position.is_valid_offset = true;
            }
        }
        let is_init_or_clinit = ctx.syms[msym].is_constructor(ctx.names.init)
            || ctx.syms[msym].name == ctx.names.clinit;
        if !is_init_or_clinit {
            return;
        }
        if let Some(owner) = ctx.syms[msym].owner {
            let mut matched_tas = Vec::new();
            for ta in &mut ctx.syms[owner].metadata.type_attributes {
                if ta.position.pos != NOPOS && ta.position.pos == tree_pos {
                    let mut filled = ta.clone();
                    filled.position.offset = cp;
                    filled.position.is_valid_offset = true;
                    matched_tas.push(filled);
                }
            }
            if !matched_tas.is_empty() {
                let code = self.code_mut();
                for filled in matched_tas {
                    if let Some(existing) = code.code_type_annotations.iter_mut().find(|e| {
                        e.compound.ty == filled.compound.ty
                            && e.position.pos == filled.position.pos
                            && e.position.target_type == filled.position.target_type
                            && e.position.type_index == filled.position.type_index
                            && e.position.bound_index == filled.position.bound_index
                            && e.position.parameter_index == filled.position.parameter_index
                            && e.position.exception_index == filled.position.exception_index
                            && e.position.location == filled.position.location
                    }) {
                        existing.position.offset = cp;
                        existing.position.is_valid_offset = true;
                    } else {
                        code.code_type_annotations.push(filled);
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Non-local exits & finalizers (`genFinalizer`, `unwind`, `endFinalizerGaps`, `hasFinally`)
    // -----------------------------------------------------------------------

    fn gen_finalizer(&mut self, ctx: &mut CompilerContext<'_>, env_idx: usize) {
        if !self.code_ref().is_alive() {
            return;
        }
        let Some(fin) = self.frames[env_idx].finalize.clone() else {
            return;
        };
        match fin {
            GenFinalizer::Synchronized { lock_reg } => {
                self.gen_finalizer_last(ctx, &GenFinalizer::Synchronized { lock_reg });
                let cp = self.code_mut().cur_cp(ctx);
                self.frames[env_idx].gaps.push(cp);
            }
            GenFinalizer::Try {
                finalizer,
                old_env_idx,
                body_only,
            } => {
                let cp = self.code_mut().cur_cp(ctx);
                self.frames[env_idx].gaps.push(cp);
                self.gen_finalizer_last(
                    ctx,
                    &GenFinalizer::Try {
                        finalizer,
                        old_env_idx,
                        body_only,
                    },
                );
            }
        }
    }

    fn gen_finalizer_last(&mut self, ctx: &mut CompilerContext<'_>, fin: &GenFinalizer) {
        match *fin {
            GenFinalizer::Synchronized { lock_reg } => {
                if self.code_ref().is_alive() {
                    let lock_item = Item::make_local_reg(ctx, ctx.symtab.object_type, lock_reg);
                    let _ = lock_item.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                    self.code_mut().emitop0(ctx, MONITOREXIT);
                    self.code_mut().state.unlock(lock_reg);
                }
            }
            GenFinalizer::Try {
                finalizer,
                old_env_idx,
                ..
            } => {
                if let Some(fin_tree) = finalizer {
                    self.gen_stat(ctx, fin_tree, old_env_idx);
                }
            }
        }
    }

    fn unwind(&mut self, ctx: &mut CompilerContext<'_>, target: TreeId, env_idx: usize) -> usize {
        let mut cur = env_idx;
        loop {
            self.gen_finalizer(ctx, cur);
            if self.frames[cur].tree == target {
                return cur;
            }
            match self.frames[cur].next {
                Some(next) => cur = next,
                None => return cur,
            }
        }
    }

    fn end_finalizer_gap(&mut self, ctx: &CompilerContext<'_>, env_idx: usize) {
        if self.frames[env_idx].gaps.len() % 2 == 1 {
            let cp = self.code_mut().cur_cp(ctx);
            self.frames[env_idx].gaps.push(cp);
        }
    }

    fn end_finalizer_gaps(&mut self, ctx: &CompilerContext<'_>, from: usize, to: usize) {
        let mut cur = Some(from);
        let mut last = None;
        while last != Some(to) {
            let Some(idx) = cur else { break };
            self.end_finalizer_gap(ctx, idx);
            last = Some(idx);
            cur = self.frames[idx].next;
        }
    }

    fn has_finally(&self, target: TreeId, mut env_idx: usize) -> bool {
        while self.frames[env_idx].tree != target {
            if let Some(GenFinalizer::Try {
                finalizer: Some(_), ..
            }) = self.frames[env_idx].finalize
            {
                return true;
            }
            match self.frames[env_idx].next {
                Some(next) => env_idx = next,
                None => break,
            }
        }
        false
    }

    // -----------------------------------------------------------------------
    // Traversal entry points (`genDef`, `genStat`, `genStats`, `genCond`, `genExpr`, `genArgs`)
    // -----------------------------------------------------------------------

    fn gen_def(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId, env_idx: usize) {
        let prev = self.current_env;
        self.current_env = env_idx;
        self.visit_stmt(ctx, tree);
        self.current_env = prev;
    }

    fn gen_stat(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId, env_idx: usize) {
        if self.code_ref().is_alive() {
            let pos = ctx.trees[tree].pos;
            self.code_mut().stat_begin(pos);
            self.gen_def(ctx, tree, env_idx);
        } else if self.frames[env_idx].is_switch
            && let TreeKind::VarDecl {
                sym: Some(vsym), ..
            } = ctx.trees[tree].kind
        {
            self.code_mut().new_local(ctx, vsym);
        }
    }

    fn gen_stats(&mut self, ctx: &mut CompilerContext<'_>, trees: &[TreeId], env_idx: usize) {
        for &t in trees {
            self.gen_stat(ctx, t, env_idx);
        }
    }

    fn gen_cond(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> CondItem {
        let inner = tree_info::skip_parens(&ctx.trees, tree);
        match &ctx.trees[inner].kind {
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let (cond, truepart, falsepart) = (*cond, *truepart, *falsepart);
                let mut c = self.gen_cond(ctx, cond);
                if c.is_true() {
                    self.code_mut().resolve_here(c.true_jumps.take());
                    return self.gen_cond(ctx, truepart);
                }
                if c.is_false() {
                    self.code_mut().resolve_here(c.false_jumps.take());
                    return self.gen_cond(ctx, falsepart);
                }
                let second_jumps = c.jump_false(ctx, self.code.as_mut().unwrap());
                self.code_mut().resolve_here(c.true_jumps.take());
                let mut first = self.gen_cond(ctx, truepart);
                let false_jumps = first.jump_false(ctx, self.code.as_mut().unwrap());
                self.code_mut().resolve_here(first.true_jumps.take());
                let true_jumps = self.code_mut().branch(ctx, GOTO);
                self.code_mut().resolve_here(second_jumps);
                let second = self.gen_cond(ctx, falsepart);
                CondItem::new(
                    second.opcode,
                    Code::merge_chains(true_jumps, second.true_jumps),
                    Code::merge_chains(false_jumps, second.false_jumps),
                )
            }
            TreeKind::SwitchExpression { .. } => {
                self.code_mut().resolve_pending(ctx);
                let prev_in = self.in_cond_switch_expr;
                let prev_t = self.switch_expr_true_chain.take();
                let prev_f = self.switch_expr_false_chain.take();
                self.in_cond_switch_expr = true;
                self.do_handle_switch_expression(ctx, inner);
                let res = CondItem::new(
                    GOTO,
                    self.switch_expr_true_chain.take(),
                    self.switch_expr_false_chain.take(),
                );
                self.in_cond_switch_expr = prev_in;
                self.switch_expr_true_chain = prev_t;
                self.switch_expr_false_chain = prev_f;
                res
            }
            TreeKind::LetExpr { defs, expr } if !ctx.trees.non_cond_let_exprs.contains(&inner) => {
                let defs = defs.clone();
                let expr = *expr;
                // Match `Lower.visitStringSwitch`, whose synthetic inner `SwitchExpression`
                // has `endpos = NOPOS` (so `end_pos_of` resolves to `pos`, not the closing `}`).
                if matches!(
                    ctx.trees[expr].kind,
                    TreeKind::SwitchExpression {
                        pattern_switch: false,
                        ..
                    }
                ) {
                    ctx.trees[expr].end_pos = NOPOS;
                }
                self.code_mut().resolve_pending(ctx);
                let limit = self.code_ref().nextreg;
                let stack_sz = self.code_ref().state.stacksize;
                let prev_let = self.code_mut().set_let_expr_stack_pos(stack_sz);
                let env = self.current_env;
                self.gen_stats(ctx, &defs, env);
                self.code_mut().set_let_expr_stack_pos(prev_let);
                let mut res = self.gen_cond(ctx, expr);
                self.code_mut().end_scopes(ctx, limit);
                undefine_variables_in_chain(&mut res.false_jumps, limit);
                undefine_variables_in_chain(&mut res.true_jumps, limit);
                res
            }
            _ => {
                let item = self.gen_expr(ctx, tree, ctx.symtab.boolean_type);
                item.mk_cond(ctx, self.code.as_mut().unwrap(), &mut self.pool)
            }
        }
    }

    pub(crate) fn gen_expr(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        pt: TypeId,
    ) -> Item {
        if !self.code_ref().is_alive() {
            return Item::make_stack(ctx, pt);
        }

        let prev_pt = self.pt;
        let tree_ty = ctx.trees[tree].ty;
        let item = if let Some(tty) = tree_ty
            && let Some(cv) = ctx.types[tty].metadata.const_value.clone()
        {
            self.visit_class_references(ctx, tree);
            let pos = ctx.trees[tree].pos;
            self.check_string_constant(ctx, pos, Some(&cv));
            if let Some(sym) = tree_info::symbol(&ctx.trees, tree)
                && Self::is_constant_dynamic(ctx, sym)
            {
                Item::make_dynamic(ctx, sym)
            } else {
                Item::make_immediate(ctx, tty, cv)
            }
        } else {
            self.pt = pt;
            self.visit_expr(ctx, tree)
        };
        self.pt = prev_pt;
        if pt == self.method_type_sentinel {
            item
        } else {
            item.coerce(ctx, self.code.as_mut().unwrap(), &mut self.pool, pt)
        }
    }

    fn gen_args(&mut self, ctx: &mut CompilerContext<'_>, args: &[TreeId], param_types: &[TypeId]) {
        for (i, &arg) in args.iter().enumerate() {
            let expected = param_types
                .get(i)
                .copied()
                .or(ctx.trees[arg].ty)
                .unwrap_or(ctx.symtab.object_type);
            let item = self.gen_expr(ctx, arg, expected);
            let _ = item.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        }
    }

    // -----------------------------------------------------------------------
    // Statement & Method visitors
    // -----------------------------------------------------------------------

    fn visit_stmt(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        match &ctx.trees[tree].kind {
            TreeKind::MethodDecl { .. } => self.visit_method_decl(ctx, tree),
            TreeKind::VarDecl { init, sym, .. } => {
                let (init, sym) = (*init, *sym);
                self.visit_var_decl(ctx, tree, init, sym);
            }
            TreeKind::Skip => {}
            TreeKind::Block { stats, endpos, .. } => {
                let stats = stats.clone();
                let endpos = *endpos;
                self.visit_block(ctx, tree, &stats, endpos);
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                let (cond, thenpart, elsepart) = (*cond, *thenpart, *elsepart);
                self.visit_if(ctx, cond, thenpart, elsepart);
            }
            TreeKind::WhileLoop { cond, body } => {
                let (cond, body) = (*cond, *body);
                self.gen_loop(ctx, tree, body, Some(cond), &[], true);
            }
            TreeKind::DoWhileLoop { body, cond } => {
                let (body, cond) = (*body, *cond);
                self.gen_loop(ctx, tree, body, Some(cond), &[], false);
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
                let limit = self.code_ref().nextreg;
                let env = self.current_env;
                self.gen_stats(ctx, &init, env);
                self.gen_loop(ctx, tree, body, cond, &step, true);
                self.code_mut().end_scopes(ctx, limit);
            }
            TreeKind::LabeledStatement { body, .. } => {
                let body = *body;
                let local_env = self.push_env(tree, self.current_env);
                self.gen_stat(ctx, body, local_env);
                let exit = self.frames[local_env].exit.take();
                self.code_mut().resolve_here(exit);
            }
            TreeKind::Switch {
                selector,
                cases,
                pattern_switch,
                ..
            } => {
                let selector = *selector;
                let cases = cases.clone();
                let pattern_switch = *pattern_switch;
                self.handle_switch(ctx, tree, selector, &cases, pattern_switch, false);
            }
            TreeKind::Synchronized { lock, body } => {
                let (lock, body) = (*lock, *body);
                self.visit_synchronized(ctx, tree, lock, body);
            }
            TreeKind::Try {
                body,
                catchers,
                finalizer,
                ..
            } => {
                let body = *body;
                let catchers = catchers.clone();
                let finalizer = *finalizer;
                self.visit_try(ctx, tree, body, &catchers, finalizer);
            }
            TreeKind::Return { expr } => {
                let expr = *expr;
                self.visit_return(ctx, expr);
            }
            TreeKind::Throw { expr } => {
                let expr = *expr;
                let ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.throwable_type);
                let _ = self.gen_expr(ctx, expr, ty).load(
                    ctx,
                    self.code.as_mut().unwrap(),
                    &mut self.pool,
                );
                self.code_mut().emitop0(ctx, ATHROW);
            }
            TreeKind::Break { target, .. } => {
                let target = *target;
                self.visit_break(ctx, target);
            }
            TreeKind::Continue { target, .. } => {
                let target = *target;
                self.visit_continue(ctx, target);
            }
            TreeKind::Yield { value, target } => {
                let (value, target) = (*value, *target);
                self.visit_yield(ctx, value, target);
            }
            TreeKind::Exec { expr } => {
                let expr = *expr;
                self.visit_exec(ctx, expr);
            }
            _ => {}
        }
    }

    fn visit_method_decl(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        let TreeKind::MethodDecl {
            sym: Some(msym), ..
        } = ctx.trees[tree].kind
        else {
            return;
        };

        let local_env = self.push_env(tree, self.current_env);
        let prev_method_tree = self.encl_method_tree.replace(tree);
        let prev_method_sym = self.encl_method_sym.replace(msym);

        let erased_mtype = ctx.syms[msym]
            .erasure_field
            .unwrap_or_else(|| erasure(ctx, ctx.syms[msym].ty));
        let ret_ty = match &ctx.types[erased_mtype].kind {
            TypeKind::Method(mt) => mt.restype,
            _ => ctx.symtab.void_type,
        };
        self.pt = ret_ty;
        let pos = ctx.trees[tree].pos;
        self.check_dimension(ctx, pos, erased_mtype);

        self.gen_method(ctx, tree, msym, local_env, false);

        self.encl_method_tree = prev_method_tree;
        self.encl_method_sym = prev_method_sym;
    }

    fn gen_method(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        msym: SymId,
        env_idx: usize,
        fatcode: bool,
    ) {
        let (mods, params, body) = match &ctx.trees[tree].kind {
            TreeKind::MethodDecl {
                mods, params, body, ..
            } => (*mods, params.clone(), *body),
            _ => return,
        };

        let mflags = tree_info::flags(&ctx.trees, mods) | ctx.syms[msym].flags;
        let mut extras = 0usize;
        if ctx.syms[msym].is_constructor(ctx.names.init) || (mflags & flags::STATIC) == 0 {
            extras += 1;
        }
        let erased_mtype = ctx.syms[msym]
            .erasure_field
            .unwrap_or_else(|| erasure(ctx, ctx.syms[msym].ty));
        let param_width = match &ctx.types[erased_mtype].kind {
            TypeKind::Method(mt) => Code::width_of_types(ctx, &mt.argtypes),
            _ => 0,
        };
        if param_width + extras > MAX_PARAMETERS {
            let pos = ctx.trees[tree].pos;
            ctx.log.error(
                pos,
                "compiler.err.limit.parameters",
                Vec::new(),
                "too many parameters".to_owned(),
            );
            self.nerrs += 1;
            return;
        }

        let Some(body_tree) = body else {
            return;
        };

        // Initialize Code buffer
        let mut code = Code::new(
            msym,
            fatcode,
            if self.line_debug_info {
                self.line_map.clone()
            } else {
                None
            },
            self.var_debug_info,
            true,
        );

        // Allocate `this` in slot 0 for instance methods & constructors
        if (mflags & flags::STATIC) == 0 {
            let owner = ctx.syms[msym].owner.unwrap_or(self.encl_class_sym);
            let owner_ty = erasure(ctx, ctx.syms[owner].ty);
            let is_ctor = ctx.syms[msym].is_constructor(ctx.names.init);
            let is_object = ctx.types[owner_ty].tsym == ctx.types[ctx.symtab.object_type].tsym;
            let self_vt = if is_ctor && !is_object {
                VerificationType::UninitializedThis(owner_ty)
            } else {
                VerificationType::Object(owner_ty)
            };
            let this_sym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::FINAL,
                name: ctx.names._this,
                owner: Some(owner),
                ty: owner_ty,
                erasure_field: Some(owner_ty),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData::default()),
            });
            let reg = code.new_local_with_vtype(ctx, this_sym, self_vt);
            code.set_defined(reg);
        }

        // Allocate parameters
        for &p in &params {
            if let TreeKind::VarDecl {
                sym: Some(psym), ..
            } = ctx.trees[p].kind
            {
                let ppos = ctx.trees[p].pos;
                let pty = ctx.syms[psym].ty;
                self.check_dimension(ctx, ppos, pty);
                let reg = code.new_local(ctx, psym);
                code.set_defined(reg);
            }
        }

        code.entry_point(ctx);
        code.pending_stack_map = false;
        self.code = Some(code);

        // Generate body
        self.gen_stat(ctx, body_tree, env_idx);

        // Implicit return if still alive
        if self.code_ref().is_alive() {
            let end_pos = end_pos_of(ctx, body_tree);
            self.code_mut().stat_begin(end_pos);
            let ret_is_void = match &ctx.types[erased_mtype].kind {
                TypeKind::Method(mt) => ctx.types[mt.restype].tag == TypeTag::Void,
                _ => true,
            };
            if ret_is_void {
                self.code_mut().emitop0(ctx, RETURN);
            } else {
                let startpc = self.code_mut().entry_point(ctx);
                let c = CondItem::new(GOTO, None, None);
                let br = c.mk_true_jump(ctx, self.code.as_mut().unwrap());
                self.code_mut().resolve(ctx, br, startpc);
            }
        }

        self.code_mut().end_scopes(ctx, 0);

        let finished = self.code.take().unwrap();
        if finished.check_limits() {
            let pos = ctx.trees[tree].pos;
            ctx.log.error(
                pos,
                "compiler.err.limit.code",
                Vec::new(),
                "code too large".to_owned(),
            );
            self.nerrs += 1;
            return;
        }

        if !fatcode && finished.fatcode {
            self.gen_method(ctx, tree, msym, env_idx, true);
            return;
        }

        self.methods.insert(msym, finished.into_method_code(ctx));
    }

    fn visit_var_decl(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        init: Option<TreeId>,
        sym: Option<SymId>,
    ) {
        let Some(vsym) = sym else { return };
        let vty = ctx.syms[vsym].ty;
        let cv = match &ctx.syms[vsym].detail {
            SymKind::Var(v) => v.const_value.clone(),
            _ => None,
        };
        if let Some(init_expr) = init {
            let init_pos = ctx.trees[init_expr].pos;
            self.check_string_constant(ctx, init_pos, cv.as_ref());
            if cv.is_none() || self.var_debug_info {
                self.code_mut().new_local(ctx, vsym);
                let erased = erasure(ctx, vty);
                let _ = self.gen_expr(ctx, init_expr, erased).load(
                    ctx,
                    self.code.as_mut().unwrap(),
                    &mut self.pool,
                );
                let local = Item::make_local(ctx, vsym);
                local.store(ctx, self.code.as_mut().unwrap(), &mut self.pool);
            }
        } else {
            self.code_mut().new_local(ctx, vsym);
        }
        let pos = ctx.trees[tree].pos;
        self.check_dimension(ctx, pos, vty);
    }

    fn visit_block(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        stats: &[TreeId],
        endpos: Pos,
    ) {
        if let Some(pmc) = ctx.trees.pattern_matching_catches.get(&tree).cloned() {
            let start_state = self.code_ref().state.clone();
            let prev = std::mem::replace(
                &mut self.pmc_config,
                PatternMatchingCatchConfig {
                    invocations: pmc.calls_to_handle,
                    ranges: Vec::new(),
                    handler: Some(pmc.handler),
                    start_state: Some(start_state),
                },
            );
            self.internal_visit_block(ctx, tree, stats, endpos);
            let cur_env = self.current_env;
            self.generate_pattern_matching_catch(ctx, cur_env);
            self.pmc_config = prev;
        } else {
            self.internal_visit_block(ctx, tree, stats, endpos);
        }
    }

    fn internal_visit_block(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        stats: &[TreeId],
        endpos: Pos,
    ) {
        let limit = self.code_ref().nextreg;
        let local_env = self.push_env(tree, self.current_env);
        self.gen_stats(ctx, stats, local_env);
        let parent_is_method = matches!(
            ctx.trees[self.frames[self.current_env].tree].kind,
            TreeKind::MethodDecl { .. }
        );
        if !parent_is_method {
            self.code_mut().stat_begin(endpos);
            self.code_mut().end_scopes(ctx, limit);
            self.code_mut().pending_stat_pos = NOPOS;
        }
    }

    fn generate_pattern_matching_catch(&mut self, ctx: &mut CompilerContext<'_>, env_idx: usize) {
        let Some(handler) = self.pmc_config.handler else {
            return;
        };
        if self.pmc_config.ranges.is_empty() {
            return;
        }
        let ranges = std::mem::take(&mut self.pmc_config.ranges);
        let Some(start_state) = self.pmc_config.start_state.clone() else {
            return;
        };
        let TreeKind::Catch { param, body } = ctx.trees[handler].kind else {
            return;
        };
        let param_ty = match ctx.trees[param].kind {
            TreeKind::VarDecl { sym: Some(s), .. } => ctx.syms[s].ty,
            _ => ctx.symtab.throwable_type,
        };
        let skip_catch = self.code_mut().branch(ctx, GOTO);
        let handler_pc = self
            .code_mut()
            .entry_point_pushed(ctx, &start_state, param_ty);
        let catch_pos = ctx.trees[handler].pos;
        for (start, end) in ranges {
            let catch_type_idx = self.make_ref(ctx, catch_pos, param_ty);
            self.register_catch(ctx, catch_pos, start, end, handler_pc, catch_type_idx);
        }
        self.code_mut().stat_begin(catch_pos);
        self.code_mut().mark_stat_begin();
        let limit = self.code_ref().nextreg;
        if let TreeKind::VarDecl {
            sym: Some(exparam), ..
        } = ctx.trees[param].kind
        {
            self.code_mut().new_local(ctx, exparam);
            let local = Item::make_local(ctx, exparam);
            local.store(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        } else {
            self.code_mut().emitop0(ctx, POP);
        }
        let first_pos = first_stat_pos(ctx, body);
        self.code_mut().stat_begin(first_pos);
        self.gen_stat(ctx, body, env_idx);
        self.code_mut().end_scopes(ctx, limit);
        let body_end = end_pos_of(ctx, body);
        self.code_mut().stat_begin(body_end);
        self.code_mut().resolve_here(skip_catch);
    }

    fn visit_if(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        mut cond: TreeId,
        mut thenpart: TreeId,
        mut elsepart: Option<TreeId>,
    ) {
        let mut pending: Vec<(Option<Box<Chain>>, usize)> = Vec::new();
        loop {
            let limit = self.code_ref().nextreg;
            let mut then_exit = None;
            let cond_inner = tree_info::skip_parens(&ctx.trees, cond);
            let mut c = self.gen_cond(ctx, cond_inner);
            let is_false = c.is_false();
            let else_chain = c.jump_false(ctx, self.code.as_mut().unwrap());
            if !is_false {
                self.code_mut().resolve_here(c.true_jumps.take());
                let env = self.current_env;
                self.gen_stat(ctx, thenpart, env);
                then_exit = self.code_mut().branch(ctx, GOTO);
            }
            pending.push((then_exit, limit));
            if else_chain.is_some() {
                self.code_mut().resolve_here(else_chain);
                if let Some(ep) = elsepart {
                    if let TreeKind::If {
                        cond: next_cond,
                        thenpart: next_then,
                        elsepart: next_else,
                    } = ctx.trees[ep].kind
                    {
                        if self.code_ref().is_alive() {
                            let pos = ctx.trees[ep].pos;
                            self.code_mut().stat_begin(pos);
                            cond = next_cond;
                            thenpart = next_then;
                            elsepart = next_else;
                            continue;
                        }
                    } else {
                        let env = self.current_env;
                        self.gen_stat(ctx, ep, env);
                    }
                }
            }
            break;
        }
        while let Some((then_exit, limit)) = pending.pop() {
            self.code_mut().resolve_here(then_exit);
            self.code_mut().end_scopes(ctx, limit);
        }
    }

    fn gen_loop(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        loop_tree: TreeId,
        body: TreeId,
        cond: Option<TreeId>,
        step: &[TreeId],
        test_first: bool,
    ) {
        let loop_env = self.push_env(loop_tree, self.current_env);
        let startpc = self.code_mut().entry_point(ctx);
        if test_first {
            let mut c = if let Some(cond_tree) = cond {
                let pos = ctx.trees[cond_tree].pos;
                self.code_mut().stat_begin(pos);
                let inner = tree_info::skip_parens(&ctx.trees, cond_tree);
                self.gen_cond(ctx, inner)
            } else {
                CondItem::new(GOTO, None, None)
            };
            let loop_done = c.jump_false(ctx, self.code.as_mut().unwrap());
            self.code_mut().resolve_here(c.true_jumps.take());
            self.gen_stat(ctx, body, loop_env);
            let cont = self.frames[loop_env].cont.take();
            self.code_mut().resolve_here(cont);
            self.gen_stats(ctx, step, loop_env);
            let back = self.code_mut().branch(ctx, GOTO);
            self.code_mut().resolve(ctx, back, startpc);
            self.code_mut().resolve_here(loop_done);
        } else {
            self.gen_stat(ctx, body, loop_env);
            let cont = self.frames[loop_env].cont.take();
            self.code_mut().resolve_here(cont);
            self.gen_stats(ctx, step, loop_env);
            if self.code_ref().is_alive() {
                let mut c = if let Some(cond_tree) = cond {
                    let pos = ctx.trees[cond_tree].pos;
                    self.code_mut().stat_begin(pos);
                    let inner = tree_info::skip_parens(&ctx.trees, cond_tree);
                    self.gen_cond(ctx, inner)
                } else {
                    CondItem::new(GOTO, None, None)
                };
                let back = c.jump_true(ctx, self.code.as_mut().unwrap());
                self.code_mut().resolve(ctx, back, startpc);
                self.code_mut().resolve_here(c.false_jumps.take());
            }
        }
        let exit = self.frames[loop_env].exit.take();
        self.code_mut().resolve_here(exit);
    }

    fn do_handle_switch_expression(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) {
        let (selector, cases, pattern_switch) = match &ctx.trees[tree].kind {
            TreeKind::SwitchExpression {
                selector,
                cases,
                pattern_switch,
                ..
            } => (*selector, cases.clone(), *pattern_switch),
            _ => return,
        };

        let prev_stack = std::mem::take(&mut self.stack_before_switch_expr);
        let prev_res = self.switch_result.take();
        let limit = self.code_ref().nextreg;

        if has_try_or_sync(&ctx.trees, tree) {
            while self.code_ref().state.stacksize > 0 {
                let state = &self.code_ref().state;
                let top_vt = state.peek().or_else(|| {
                    (state.stacksize >= 2)
                        .then(|| state.stack[state.stacksize - 2])
                        .flatten()
                });
                let top_ty = top_vt.map_or(ctx.symtab.object_type, |vt| vtype_to_type(ctx, vt));
                let temp = self.make_temp(ctx, top_ty);
                temp.store(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                self.stack_before_switch_expr.insert(0, temp);
            }
            let sw_ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.object_type);
            self.switch_result = Some(self.make_temp(ctx, sw_ty));
        }

        let stack_sz = self.code_ref().state.stacksize;
        let prev_let = self.code_mut().set_let_expr_stack_pos(stack_sz);
        self.handle_switch(ctx, tree, selector, &cases, pattern_switch, true);
        self.code_mut().set_let_expr_stack_pos(prev_let);

        self.stack_before_switch_expr = prev_stack;
        self.switch_result = prev_res;
        self.code_mut().end_scopes(ctx, limit);
    }

    fn handle_switch(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        swtch: TreeId,
        selector: TreeId,
        cases: &[TreeId],
        pattern_switch: bool,
        is_expr: bool,
    ) {
        let limit = self.code_ref().nextreg;
        let switch_start = if pattern_switch {
            Some(self.code_mut().entry_point(ctx))
        } else {
            None
        };
        let sel = self.gen_expr(ctx, selector, ctx.symtab.int_type);
        if cases.is_empty() {
            let loaded = sel.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
            loaded.drop(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        } else {
            let _ = sel.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
            let switch_env = self.push_env(swtch, self.current_env);
            self.frames[switch_env].is_switch = true;

            let mut lo = i32::MAX;
            let mut hi = i32::MIN;
            let mut nlabels: usize = 0;
            let mut labels: Vec<i32> = vec![0; cases.len()];
            let mut default_index: Option<usize> = None;

            for (i, &case_tree) in cases.iter().enumerate() {
                if let TreeKind::Case {
                    labels: ref clabels,
                    ..
                } = ctx.trees[case_tree].kind
                {
                    if let Some(&first_lbl) = clabels.first()
                        && let TreeKind::ConstantCaseLabel { expr } = ctx.trees[first_lbl].kind
                    {
                        let val = ctx.trees[expr]
                            .ty
                            .and_then(|t| ctx.types[t].metadata.const_value.as_ref())
                            .and_then(ConstValue::as_int)
                            .unwrap_or(0);
                        labels[i] = val;
                        if val < lo {
                            lo = val;
                        }
                        if val > hi {
                            hi = val;
                        }
                        nlabels += 1;
                    } else {
                        default_index = Some(i);
                    }
                }
            }

            let table_space_cost: i64 = 4 + (i64::from(hi) - i64::from(lo) + 1);
            let table_time_cost: i64 = 3;
            let lookup_space_cost: i64 = 3 + 2 * (nlabels as i64);
            let lookup_time_cost: i64 = nlabels as i64;
            let opcode = if nlabels > 0
                && table_space_cost + 3 * table_time_cost
                    <= lookup_space_cost + 3 * lookup_time_cost
            {
                TABLESWITCH
            } else {
                LOOKUPSWITCH
            };

            let startpc = self.code_mut().cur_cp(ctx);
            self.code_mut().emitop0(ctx, opcode);
            self.code_mut().align(ctx, 4);
            let table_base = self.code_mut().cur_cp(ctx);
            let mut offsets: Vec<i32> = Vec::new();
            self.code_mut().emit4(-1); // default offset placeholder

            if opcode == TABLESWITCH {
                self.code_mut().emit4(lo);
                self.code_mut().emit4(hi);
                for _ in i64::from(lo)..=i64::from(hi) {
                    self.code_mut().emit4(-1);
                }
            } else {
                self.code_mut().emit4(nlabels as i32);
                for _ in 0..nlabels {
                    self.code_mut().emit4(-1);
                    self.code_mut().emit4(-1);
                }
                offsets = vec![0; cases.len()];
            }

            let state_switch = self.code_ref().state.clone();
            self.code_mut().mark_dead();

            for (i, &case_tree) in cases.iter().enumerate() {
                let pc = self.code_mut().entry_point_state(ctx, &state_switch);
                let rel = (pc as isize - startpc as isize) as i32;
                if Some(i) != default_index {
                    if opcode == TABLESWITCH {
                        let slot =
                            table_base + 4 * ((i64::from(labels[i]) - i64::from(lo) + 3) as usize);
                        self.code_mut().put4(slot, rel);
                    } else {
                        offsets[i] = rel;
                    }
                } else {
                    self.code_mut().put4(table_base, rel);
                }

                if let TreeKind::Case { stats, .. } = &ctx.trees[case_tree].kind {
                    let stats = stats.clone();
                    self.gen_stats(ctx, &stats, switch_env);
                }
            }

            if let Some(cont) = self.frames[switch_env].cont.take()
                && let Some(sw_start) = switch_start
            {
                self.code_mut().resolve(ctx, Some(cont), sw_start);
            }

            let exit = self.frames[switch_env].exit.take();
            self.code_mut().resolve_here(exit);

            if self.code_ref().get4(table_base) == -1 {
                let def_pc = self.code_mut().entry_point_state(ctx, &state_switch);
                self.code_mut()
                    .put4(table_base, (def_pc as isize - startpc as isize) as i32);
            }

            if opcode == TABLESWITCH {
                let def_off = self.code_ref().get4(table_base);
                for v in i64::from(lo)..=i64::from(hi) {
                    let slot = table_base + 4 * ((v - i64::from(lo) + 3) as usize);
                    if self.code_ref().get4(slot) == -1 {
                        self.code_mut().put4(slot, def_off);
                    }
                }
            } else {
                let mut pairs: Vec<(i32, i32)> = Vec::with_capacity(nlabels);
                for i in 0..cases.len() {
                    if Some(i) != default_index {
                        pairs.push((labels[i], offsets[i]));
                    }
                }
                pairs.sort_by_key(|&(k, _)| k);
                for (i, (k, off)) in pairs.into_iter().enumerate() {
                    let case_idx = table_base + 8 * (i + 1);
                    self.code_mut().put4(case_idx, k);
                    self.code_mut().put4(case_idx + 4, off);
                }
            }

            if is_expr {
                let end_pos = end_pos_of(ctx, swtch);
                self.code_mut().stat_begin(end_pos);
            }
        }
        self.code_mut().end_scopes(ctx, limit);
    }

    fn visit_synchronized(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        lock: TreeId,
        body: TreeId,
    ) {
        let limit = self.code_ref().nextreg;
        let lock_var = self.make_temp(ctx, ctx.symtab.object_type);
        let lock_reg = match lock_var {
            Item::Local { reg, .. } => reg,
            _ => unreachable!(),
        };
        let lock_ty = ctx.trees[lock].ty.unwrap_or(ctx.symtab.object_type);
        let loaded = self.gen_expr(ctx, lock, lock_ty).load(
            ctx,
            self.code.as_mut().unwrap(),
            &mut self.pool,
        );
        loaded.duplicate(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        lock_var.store(ctx, self.code.as_mut().unwrap(), &mut self.pool);

        self.code_mut().emitop0(ctx, MONITORENTER);
        self.code_mut().state.lock(lock_reg);

        let sync_env = self.push_env(tree, self.current_env);
        self.frames[sync_env].finalize = Some(GenFinalizer::Synchronized { lock_reg });
        self.gen_try(ctx, body, &[], sync_env, false);
        self.code_mut().end_scopes(ctx, limit);
    }

    fn visit_try(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        body: TreeId,
        catchers: &[TreeId],
        finalizer: Option<TreeId>,
    ) {
        // Match `Lower.visitTry`: elide empty try bodies and empty `finally {}` blocks.
        let has_body = !is_empty_block(&ctx.trees, body);
        let has_catchers = !catchers.is_empty();
        let has_finally = finalizer.is_some_and(|f| !is_empty_block(&ctx.trees, f));

        if !has_catchers && !has_finally {
            let env = self.current_env;
            self.gen_stat(ctx, body, env);
            return;
        }
        if !has_body {
            let env = self.current_env;
            if has_finally && let Some(fin) = finalizer {
                self.gen_stat(ctx, fin, env);
            } else {
                self.gen_stat(ctx, body, env);
            }
            return;
        }

        // Match `Lower.visitTry`: once catchers are present, keep `finalizer` as-is
        // even if it is an empty block (`finally {}`).
        let old_env_idx = self.current_env;
        let try_env = self.push_env(tree, old_env_idx);
        let body_only = finalizer.is_some_and(|f| {
            matches!(ctx.trees[f].kind, TreeKind::Block { flags: fflags, .. } if (fflags & flags::BODY_ONLY_FINALIZE) != 0)
        });
        self.frames[try_env].finalize = Some(GenFinalizer::Try {
            finalizer,
            old_env_idx,
            body_only,
        });
        self.gen_try(ctx, body, catchers, try_env, true);
    }

    fn gen_try(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        body: TreeId,
        catchers: &[TreeId],
        try_env: usize,
        actual_try: bool,
    ) {
        let limit = self.code_ref().nextreg;
        let startpc = self.code_mut().cur_cp(ctx);
        let state_try = self.code_ref().state.clone();
        self.gen_stat(ctx, body, try_env);
        let endpc = self.code_mut().cur_cp(ctx);
        let body_gaps = self.frames[try_env].gaps.clone();

        let body_end_pos = end_pos_of(ctx, body);
        self.code_mut().stat_begin(body_end_pos);
        self.gen_finalizer(ctx, try_env);

        let try_tree = self.frames[try_env].tree;
        let try_end_pos = end_pos_of(ctx, try_tree);
        self.code_mut().stat_begin(try_end_pos);

        let mut exit_chain = if startpc == endpc && actual_try {
            self.code_mut().branch(ctx, DONTGOTO)
        } else {
            self.code_mut().branch(ctx, GOTO)
        };
        self.end_finalizer_gap(ctx, try_env);

        // Handle BODY_ONLY_FINALIZE (`afterBody()`)
        if matches!(
            self.frames[try_env].finalize,
            Some(GenFinalizer::Try {
                body_only: true,
                ..
            })
        ) {
            self.frames[try_env].finalize = None;
        }

        let has_finalizer = matches!(
            self.frames[try_env].finalize,
            Some(
                GenFinalizer::Synchronized { .. }
                    | GenFinalizer::Try {
                        finalizer: Some(_),
                        ..
                    }
            )
        );

        if startpc != endpc {
            for (idx, &catch_tree) in catchers.iter().enumerate() {
                let TreeKind::Catch { param, body: cbody } = ctx.trees[catch_tree].kind else {
                    continue;
                };
                let param_ty = ctx.trees[param]
                    .ty
                    .or_else(|| match ctx.trees[param].kind {
                        TreeKind::VarDecl { sym: Some(s), .. } => Some(ctx.syms[s].ty),
                        _ => None,
                    })
                    .unwrap_or(ctx.symtab.throwable_type);

                let handler_pc = self
                    .code_mut()
                    .entry_point_pushed(ctx, &state_try, param_ty);
                self.gen_catch(
                    ctx, catch_tree, param, cbody, try_env, startpc, endpc, handler_pc, &body_gaps,
                );
                self.gen_finalizer(ctx, try_env);
                if has_finalizer || idx + 1 < catchers.len() {
                    self.code_mut().stat_begin(try_end_pos);
                    let br = self.code_mut().branch(ctx, GOTO);
                    exit_chain = Code::merge_chains(exit_chain, br);
                }
                self.end_finalizer_gap(ctx, try_env);
            }
        }

        if has_finalizer && (startpc != endpc || !actual_try) {
            self.code_mut().new_reg_segment();
            let catchall_pc =
                self.code_mut()
                    .entry_point_pushed(ctx, &state_try, ctx.symtab.throwable_type);

            let gaps = std::mem::take(&mut self.frames[try_env].gaps);
            let mut startseg = startpc;
            let mut gi = 0;
            while gi + 1 < gaps.len() {
                let endseg = gaps[gi];
                let body_pos = ctx.trees[body].pos;
                self.register_catch(ctx, body_pos, startseg, endseg, catchall_pc, 0);
                startseg = gaps[gi + 1];
                gi += 2;
            }
            let fin_start_pos = finalizer_pos(ctx, try_tree, FinalizerPosKind::FirstStat);
            self.code_mut().stat_begin(fin_start_pos);
            self.code_mut().mark_stat_begin();

            let exc_var = self.make_temp(ctx, ctx.symtab.throwable_type);
            exc_var.store(ctx, self.code.as_mut().unwrap(), &mut self.pool);
            self.gen_finalizer(ctx, try_env);
            self.code_mut().resolve_pending(ctx);

            let fin_end_pos = finalizer_pos(ctx, try_tree, FinalizerPosKind::End);
            self.code_mut().stat_begin(fin_end_pos);
            self.code_mut().mark_stat_begin();

            let _ = exc_var.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
            let tail_end = self.frames[try_env]
                .gaps
                .first()
                .copied()
                .unwrap_or(catchall_pc);
            let body_pos = ctx.trees[body].pos;
            self.register_catch(ctx, body_pos, startseg, tail_end, catchall_pc, 0);
            self.code_mut().emitop0(ctx, ATHROW);
            self.code_mut().mark_dead();
        }

        self.code_mut().resolve_here(exit_chain);
        self.code_mut().end_scopes(ctx, limit);
    }

    #[expect(clippy::too_many_arguments, reason = "matches Gen.genCatch parameters")]
    fn gen_catch(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        catch_tree: TreeId,
        param: TreeId,
        cbody: TreeId,
        env_idx: usize,
        mut startpc: usize,
        endpc: usize,
        handler_pc: usize,
        gaps: &[usize],
    ) {
        if startpc == endpc {
            return;
        }
        let catch_types = collect_catch_types(ctx, param);
        let catch_pos = ctx.trees[catch_tree].pos;
        let exparam_sym = match ctx.trees[param].kind {
            TreeKind::VarDecl { sym, .. } => sym,
            _ => None,
        };

        let mut gi = 0;
        while gi + 1 < gaps.len() {
            let end = gaps[gi];
            for (alt_idx, &cty) in catch_types.iter().enumerate() {
                let catch_type_idx = self.make_ref(ctx, catch_pos, cty);
                let prev_len = self.code_ref().catch_info.len();
                self.register_catch(ctx, catch_pos, startpc, end, handler_pc, catch_type_idx);
                if self.code_ref().catch_info.len() > prev_len {
                    self.emit_exception_param_type_annotations(
                        ctx,
                        exparam_sym,
                        alt_idx,
                        catch_type_idx,
                        startpc,
                    );
                }
            }
            startpc = gaps[gi + 1];
            gi += 2;
        }
        if startpc < endpc {
            for (alt_idx, &cty) in catch_types.iter().enumerate() {
                let catch_type_idx = self.make_ref(ctx, catch_pos, cty);
                let prev_len = self.code_ref().catch_info.len();
                self.register_catch(ctx, catch_pos, startpc, endpc, handler_pc, catch_type_idx);
                if self.code_ref().catch_info.len() > prev_len {
                    self.emit_exception_param_type_annotations(
                        ctx,
                        exparam_sym,
                        alt_idx,
                        catch_type_idx,
                        startpc,
                    );
                }
            }
        }

        self.code_mut().stat_begin(catch_pos);
        self.code_mut().mark_stat_begin();
        let limit = self.code_ref().nextreg;
        if let TreeKind::VarDecl {
            sym: Some(exparam), ..
        } = ctx.trees[param].kind
        {
            self.code_mut().new_local(ctx, exparam);
            let local = Item::make_local(ctx, exparam);
            local.store(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        } else {
            self.code_mut().emitop0(ctx, POP);
        }
        self.gen_stat(ctx, cbody, env_idx);
        self.code_mut().end_scopes(ctx, limit);
        let cbody_end = end_pos_of(ctx, cbody);
        self.code_mut().stat_begin(cbody_end);
    }

    fn emit_exception_param_type_annotations(
        &mut self,
        ctx: &CompilerContext<'_>,
        exparam_sym: Option<SymId>,
        alt_idx: usize,
        catch_type_idx: u16,
        startpc: usize,
    ) {
        let Some(sym) = exparam_sym else { return };
        let tas = &ctx.syms[sym].metadata.type_attributes;
        if tas.is_empty() {
            return;
        }
        let mut to_push = Vec::new();
        for ta in tas {
            if ta.position.target_type != crate::code::TargetType::ExceptionParameter {
                continue;
            }
            let matches_alt = ta.position.type_index == alt_idx as i32
                || (ta.position.type_index < 0 && alt_idx == 0);
            if matches_alt {
                let mut filled = ta.clone();
                filled.position.type_index = i32::from(catch_type_idx);
                filled.position.offset = startpc as i32;
                filled.position.exception_index = -1;
                to_push.push(filled);
            }
        }
        if !to_push.is_empty() {
            self.code_mut().code_type_annotations.extend(to_push);
        }
    }

    fn register_catch(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        startpc: usize,
        endpc: usize,
        handler_pc: usize,
        catch_type: u16,
    ) {
        if startpc <= usize::from(u16::MAX)
            && endpc <= usize::from(u16::MAX)
            && handler_pc <= usize::from(u16::MAX)
        {
            self.code_mut()
                .add_catch(startpc as u16, endpc as u16, handler_pc as u16, catch_type);
        } else {
            ctx.log.error(
                pos,
                "compiler.err.limit.code.too.large.for.try.stmt",
                Vec::new(),
                "code too large for try statement".to_owned(),
            );
            self.nerrs += 1;
        }
    }

    fn visit_exec(&mut self, ctx: &mut CompilerContext<'_>, expr: TreeId) {
        // Optimize x++ -> ++x and x-- -> --x in expression statement position
        if let TreeKind::Unary { ref mut op, .. } = ctx.trees[expr].kind {
            match *op {
                UnaryOp::PostInc => *op = UnaryOp::PreInc,
                UnaryOp::PostDec => *op = UnaryOp::PreDec,
                _ => {}
            }
        }
        let expr_ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.void_type);
        let item = self.gen_expr(ctx, expr, expr_ty);
        item.drop(ctx, self.code.as_mut().unwrap(), &mut self.pool);
    }

    fn visit_break(&mut self, ctx: &mut CompilerContext<'_>, target: Option<TreeId>) {
        let Some(target_tree) = target else { return };
        let tmp_pos = self.code_ref().pending_stat_pos;
        let cur = self.current_env;
        let target_env = self.unwind(ctx, target_tree, cur);
        self.code_mut().pending_stat_pos = tmp_pos;
        let br = self.code_mut().branch(ctx, GOTO);
        self.frames[target_env].add_exit(br);
        self.end_finalizer_gaps(ctx, cur, target_env);
    }

    fn visit_continue(&mut self, ctx: &mut CompilerContext<'_>, target: Option<TreeId>) {
        let Some(target_tree) = target else { return };
        let tmp_pos = self.code_ref().pending_stat_pos;
        let cur = self.current_env;
        let target_env = self.unwind(ctx, target_tree, cur);
        self.code_mut().pending_stat_pos = tmp_pos;
        let br = self.code_mut().branch(ctx, GOTO);
        self.frames[target_env].add_cont(br);
        self.end_finalizer_gaps(ctx, cur, target_env);
    }

    fn visit_yield(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        value: TreeId,
        target: Option<TreeId>,
    ) {
        let Some(target_tree) = target else { return };
        let cur = self.current_env;
        if self.in_cond_switch_expr {
            let mut c = self.gen_cond(ctx, value);
            let mut false_jumps = c.jump_false(ctx, self.code.as_mut().unwrap());
            self.code_mut().resolve_here(c.true_jumps.take());
            let tmp_pos = self.code_ref().pending_stat_pos;
            let local_env = self.unwind(ctx, target_tree, cur);
            self.code_mut().pending_stat_pos = tmp_pos;
            self.reload_stack_before_switch_expr(ctx);
            let true_jumps = self.code_mut().branch(ctx, GOTO);
            self.end_finalizer_gaps(ctx, cur, local_env);

            self.code_mut().resolve_here(false_jumps);
            let tmp_pos2 = self.code_ref().pending_stat_pos;
            let target_env = self.unwind(ctx, target_tree, cur);
            self.code_mut().pending_stat_pos = tmp_pos2;
            self.reload_stack_before_switch_expr(ctx);
            false_jumps = self.code_mut().branch(ctx, GOTO);

            self.switch_expr_true_chain =
                Code::merge_chains(self.switch_expr_true_chain.take(), true_jumps);
            self.switch_expr_false_chain =
                Code::merge_chains(self.switch_expr_false_chain.take(), false_jumps);
            self.end_finalizer_gaps(ctx, cur, target_env);
        } else {
            let pt = self.pt;
            let _ = self.gen_expr(ctx, value, pt).load(
                ctx,
                self.code.as_mut().unwrap(),
                &mut self.pool,
            );
            if let Some(ref sw_res) = self.switch_result {
                sw_res.store(ctx, self.code.as_mut().unwrap(), &mut self.pool);
            }
            let tmp_pos = self.code_ref().pending_stat_pos;
            let target_env = self.unwind(ctx, target_tree, cur);
            self.code_mut().pending_stat_pos = tmp_pos;
            if self.code_ref().is_alive() {
                self.reload_stack_before_switch_expr(ctx);
                if let Some(sw_res) = self.switch_result.clone() {
                    let _ = sw_res.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                }
                let br = self.code_mut().branch(ctx, GOTO);
                self.frames[target_env].add_exit(br);
                self.code_mut().mark_dead();
            }
            self.end_finalizer_gaps(ctx, cur, target_env);
        }
    }

    fn reload_stack_before_switch_expr(&mut self, ctx: &CompilerContext<'_>) {
        let items = self.stack_before_switch_expr.clone();
        for item in items {
            let _ = item.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        }
    }

    fn visit_return(&mut self, ctx: &mut CompilerContext<'_>, expr: Option<TreeId>) {
        let limit = self.code_ref().nextreg;
        let tmp_pos = self.code_ref().pending_stat_pos;
        let cur = self.current_env;
        let encl_m = self.encl_method_tree.unwrap_or(self.frames[0].tree);

        let target_env = if let Some(ret_expr) = expr {
            let pt = self.pt;
            let mut r = self.gen_expr(ctx, ret_expr, pt).load(
                ctx,
                self.code.as_mut().unwrap(),
                &mut self.pool,
            );
            if self.has_finally(encl_m, cur) {
                let tmp = self.make_temp(ctx, pt);
                tmp.store(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                r = tmp;
            }
            let te = self.unwind(ctx, encl_m, cur);
            self.code_mut().pending_stat_pos = tmp_pos;
            let _ = r.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
            let tc = Code::truncate(Code::typecode(ctx, pt));
            self.code_mut().emitop0(ctx, IRETURN + tc);
            te
        } else {
            let te = self.unwind(ctx, encl_m, cur);
            self.code_mut().pending_stat_pos = tmp_pos;
            self.code_mut().emitop0(ctx, RETURN);
            te
        };

        self.end_finalizer_gaps(ctx, cur, target_env);
        self.code_mut().end_scopes(ctx, limit);
    }

    // -----------------------------------------------------------------------
    // Expression visitors
    // -----------------------------------------------------------------------

    fn visit_expr(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> Item {
        match &ctx.trees[tree].kind {
            TreeKind::Apply { .. } | TreeKind::Indexed { .. } | TreeKind::Select { .. } => {
                self.visit_postfix_chain(ctx, tree)
            }
            TreeKind::NewClass {
                args, constructor, ..
            } => {
                let args = args.clone();
                let constructor = *constructor;
                self.visit_new_class(ctx, tree, &args, constructor)
            }
            TreeKind::NewArray { dims, elems, .. } => {
                let dims = dims.clone();
                let elems = elems.clone();
                self.visit_new_array(ctx, tree, &dims, elems.as_deref())
            }
            TreeKind::Assign { lhs, rhs } => {
                let (lhs, rhs) = (*lhs, *rhs);
                self.visit_assign(ctx, lhs, rhs)
            }
            TreeKind::AssignOp {
                op,
                lhs,
                rhs,
                operator,
            } => {
                let (op, lhs, rhs, operator) = (*op, *lhs, *rhs, *operator);
                self.visit_assign_op(ctx, tree, op, lhs, rhs, operator)
            }
            TreeKind::Unary { op, arg, operator } => {
                let (op, arg, operator) = (*op, *arg, *operator);
                self.visit_unary(ctx, tree, op, arg, operator)
            }
            TreeKind::Binary {
                op,
                lhs,
                rhs,
                operator,
            } => {
                let (op, lhs, rhs, operator) = (*op, *lhs, *rhs, *operator);
                self.visit_binary(ctx, tree, op, lhs, rhs, operator)
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let (cond, truepart, falsepart) = (*cond, *truepart, *falsepart);
                self.visit_conditional(ctx, cond, truepart, falsepart)
            }
            TreeKind::TypeCast { clazz, expr } => {
                let (clazz, expr) = (*clazz, *expr);
                self.visit_type_cast(ctx, tree, clazz, expr)
            }
            TreeKind::InstanceOf { expr, pattern } => {
                let (expr, pattern) = (*expr, *pattern);
                self.visit_instance_of(ctx, tree, expr, pattern)
            }
            TreeKind::Ident { name, sym } => {
                let (name, sym) = (*name, *sym);
                self.visit_ident(ctx, name, sym)
            }
            TreeKind::Literal { value, .. } => {
                let value = value.clone();
                self.visit_literal(ctx, tree, value)
            }
            TreeKind::Parens { expr } => {
                let expr = *expr;
                let ety = ctx.trees[expr].ty.unwrap_or(self.pt);
                self.gen_expr(ctx, expr, ety)
            }
            TreeKind::LetExpr { defs, expr } => {
                let defs = defs.clone();
                let expr = *expr;
                // Match `Lower.visitStringSwitch`, whose synthetic inner `SwitchExpression`
                // has `endpos = NOPOS` (so `end_pos_of` resolves to `pos`, not the closing `}`).
                if matches!(
                    ctx.trees[expr].kind,
                    TreeKind::SwitchExpression {
                        pattern_switch: false,
                        ..
                    }
                ) {
                    ctx.trees[expr].end_pos = NOPOS;
                }
                self.code_mut().resolve_pending(ctx);
                let limit = self.code_ref().nextreg;
                let stack_sz = self.code_ref().state.stacksize;
                let prev_let = self.code_mut().set_let_expr_stack_pos(stack_sz);
                let env = self.current_env;
                self.gen_stats(ctx, &defs, env);
                self.code_mut().set_let_expr_stack_pos(prev_let);
                let ety = ctx.trees[expr].ty.unwrap_or(self.pt);
                let res = self.gen_expr(ctx, expr, ety).load(
                    ctx,
                    self.code.as_mut().unwrap(),
                    &mut self.pool,
                );
                self.code_mut().end_scopes(ctx, limit);
                res
            }
            TreeKind::SwitchExpression { .. } => {
                self.code_mut().resolve_pending(ctx);
                let prev_in = self.in_cond_switch_expr;
                self.in_cond_switch_expr = false;
                self.do_handle_switch_expression(ctx, tree);
                self.in_cond_switch_expr = prev_in;
                Item::make_stack(ctx, self.pt)
            }
            _ => Item::make_void(),
        }
    }

    #[inline(never)]
    fn visit_postfix_chain(&mut self, ctx: &mut CompilerContext<'_>, root: TreeId) -> Item {
        enum PostfixStep {
            Apply {
                tree: TreeId,
                meth: TreeId,
                args: Vec<TreeId>,
                expected_pt: Option<TypeId>,
            },
            Indexed {
                tree: TreeId,
                indexed: TreeId,
                index: TreeId,
                expected_pt: Option<TypeId>,
            },
            Select {
                selected: TreeId,
                sym: SymId,
                select_super: bool,
                selected_is_type: bool,
                expected_pt: Option<TypeId>,
            },
            Parens {
                expected_pt: Option<TypeId>,
            },
        }

        let mut steps: Vec<PostfixStep> = Vec::new();
        let mut cur = root;
        let mut expected_pt: Option<TypeId> = None;

        loop {
            if cur != root && tree_has_const_value(ctx, cur) {
                break;
            }
            match &ctx.trees[cur].kind {
                TreeKind::Apply { meth, args, .. } => {
                    let meth = *meth;
                    let args = args.clone();
                    let pos = ctx.trees[cur].pos;
                    self.set_type_annotation_positions(ctx, pos);
                    steps.push(PostfixStep::Apply {
                        tree: cur,
                        meth,
                        args,
                        expected_pt,
                    });
                    cur = meth;
                    expected_pt = Some(self.method_type_sentinel);
                }
                TreeKind::Indexed { indexed, index } => {
                    let (indexed, index) = (*indexed, *index);
                    let arr_ty = ctx.trees[indexed].ty.unwrap_or(ctx.symtab.object_type);
                    steps.push(PostfixStep::Indexed {
                        tree: cur,
                        indexed,
                        index,
                        expected_pt,
                    });
                    cur = indexed;
                    expected_pt = Some(arr_ty);
                }
                TreeKind::Select {
                    selected,
                    name,
                    sym,
                } => {
                    let (selected, name, sym) = (*selected, *name, *sym);
                    if name == ctx.names._class {
                        if steps.is_empty() {
                            return self.visit_select(ctx, cur, selected, name, sym);
                        }
                        break;
                    }
                    let Some(sym) = sym else {
                        if steps.is_empty() {
                            return Item::make_void();
                        }
                        break;
                    };
                    let sel_inner = tree_info::skip_parens(&ctx.trees, selected);
                    let is_this_or_class = matches!(
                        ctx.trees[sel_inner].kind,
                        TreeKind::Ident { name, .. } | TreeKind::Select { name, .. }
                            if name == ctx.names._this || name == ctx.names._class
                    );
                    let ssym = tree_info::symbol(&ctx.trees, selected);
                    let selected_is_type =
                        !is_this_or_class && ssym.is_some_and(|s| ctx.syms[s].kind == Kind::Typ);
                    let select_super = selected_is_type
                        || (!is_this_or_class
                            && ssym.is_some_and(|s| ctx.syms[s].name == ctx.names._super));
                    if select_super {
                        if steps.is_empty() {
                            return self.visit_select(ctx, cur, selected, name, Some(sym));
                        }
                        break;
                    }
                    let sel_ty = ctx.trees[selected].ty.unwrap_or(ctx.symtab.object_type);
                    steps.push(PostfixStep::Select {
                        selected,
                        sym,
                        select_super,
                        selected_is_type,
                        expected_pt,
                    });
                    cur = selected;
                    expected_pt = Some(sel_ty);
                }
                TreeKind::Parens { expr } if cur != root => {
                    let expr = *expr;
                    let ety = ctx.trees[expr].ty.or(expected_pt).unwrap_or(self.pt);
                    steps.push(PostfixStep::Parens { expected_pt });
                    cur = expr;
                    expected_pt = Some(ety);
                }
                _ => break,
            }
        }

        let mut item = self.gen_expr(ctx, cur, expected_pt.unwrap_or(self.pt));

        for step in steps.into_iter().rev() {
            match step {
                PostfixStep::Apply {
                    tree,
                    meth,
                    args,
                    expected_pt,
                } => {
                    let pos = ctx.trees[tree].pos;
                    let msym = tree_info::symbol(&ctx.trees, meth);
                    let param_types = msym.map(|s| method_param_types(ctx, s)).unwrap_or_default();
                    self.gen_args(ctx, &args, &param_types);
                    if msym.is_none_or(|s| !Self::is_invoke_dynamic(ctx, s)) {
                        self.code_mut().stat_begin(pos);
                    }
                    item = if self.pmc_config.invocations.contains(&tree) {
                        let start = self.code_mut().cur_cp(ctx);
                        let res = item.invoke(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                        let end = self.code_mut().cur_cp(ctx);
                        self.pmc_config.ranges.push((start, end));
                        res
                    } else if msym.is_some_and(|s| ctx.syms[s].is_constructor(ctx.names.init))
                        && matches!(
                            ctx.trees[meth].kind,
                            TreeKind::Ident { name, .. }
                                if name == ctx.names._this || name == ctx.names._super
                        )
                    {
                        let cur_env = self.current_env;
                        self.generate_pattern_matching_catch(ctx, cur_env);
                        let res = item.invoke(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                        if self.pmc_config.handler.is_some() {
                            self.pmc_config.ranges.clear();
                            self.pmc_config.start_state = Some(self.code_ref().state.clone());
                        }
                        res
                    } else {
                        item.invoke(ctx, self.code.as_mut().unwrap(), &mut self.pool)
                    };
                    if let Some(pt) = expected_pt
                        && pt != self.method_type_sentinel
                    {
                        item = item.coerce(ctx, self.code.as_mut().unwrap(), &mut self.pool, pt);
                    }
                }
                PostfixStep::Indexed {
                    tree,
                    indexed,
                    index,
                    expected_pt,
                } => {
                    let _ = item.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                    let _ = self.gen_expr(ctx, index, ctx.symtab.int_type).load(
                        ctx,
                        self.code.as_mut().unwrap(),
                        &mut self.pool,
                    );
                    let arr_ty = ctx.trees[indexed].ty.unwrap_or(ctx.symtab.object_type);
                    let elem_ty = ctx.trees[tree]
                        .ty
                        .unwrap_or_else(|| array_elemtype(ctx, arr_ty));
                    item = Item::make_indexed(ctx, elem_ty);
                    if let Some(pt) = expected_pt
                        && pt != self.method_type_sentinel
                    {
                        item = item.coerce(ctx, self.code.as_mut().unwrap(), &mut self.pool, pt);
                    }
                }
                PostfixStep::Select {
                    selected,
                    mut sym,
                    select_super,
                    selected_is_type,
                    expected_pt,
                } => {
                    let access_super = self.is_access_super(ctx);
                    item = self.finish_select(
                        ctx,
                        selected,
                        sym,
                        select_super,
                        selected_is_type,
                        access_super,
                        item,
                    );
                    let _ = &mut sym;
                    if let Some(pt) = expected_pt
                        && pt != self.method_type_sentinel
                    {
                        item = item.coerce(ctx, self.code.as_mut().unwrap(), &mut self.pool, pt);
                    }
                }
                PostfixStep::Parens { expected_pt } => {
                    if let Some(pt) = expected_pt
                        && pt != self.method_type_sentinel
                    {
                        item = item.coerce(ctx, self.code.as_mut().unwrap(), &mut self.pool, pt);
                    }
                }
            }
        }

        item
    }

    fn visit_new_class(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        args: &[TreeId],
        constructor: Option<SymId>,
    ) -> Item {
        let ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.object_type);
        let pos = ctx.trees[tree].pos;
        self.set_type_annotation_positions(ctx, pos);
        self.check_dimension(ctx, pos, ty);
        self.code
            .as_mut()
            .unwrap()
            .emitop2_new(ctx, &mut self.pool, ty);
        self.code_mut().emitop0(ctx, DUP);
        if let Some(ctor) = constructor {
            let param_types = method_param_types(ctx, ctor);
            self.gen_args(ctx, args, &param_types);
            let _ = Item::make_member(ctx, ctor, true).invoke(
                ctx,
                self.code.as_mut().unwrap(),
                &mut self.pool,
            );
        }
        Item::make_stack(ctx, ty)
    }

    fn visit_new_array(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        dims: &[TreeId],
        elems: Option<&[TreeId]>,
    ) -> Item {
        let ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.object_type);
        let pos = ctx.trees[tree].pos;
        self.set_type_annotation_positions(ctx, pos);
        if let Some(elems_slice) = elems {
            let elemtype = array_elemtype(ctx, ty);
            self.load_int_const(ctx, elems_slice.len() as i32);
            let arr = self.make_new_array(ctx, pos, ty, 1);
            for (i, &elem) in elems_slice.iter().enumerate() {
                arr.duplicate(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                self.load_int_const(ctx, i as i32);
                let _ = self.gen_expr(ctx, elem, elemtype).load(
                    ctx,
                    self.code.as_mut().unwrap(),
                    &mut self.pool,
                );
                Item::make_indexed(ctx, elemtype).store(
                    ctx,
                    self.code.as_mut().unwrap(),
                    &mut self.pool,
                );
            }
            arr
        } else {
            for &d in dims {
                let _ = self.gen_expr(ctx, d, ctx.symtab.int_type).load(
                    ctx,
                    self.code.as_mut().unwrap(),
                    &mut self.pool,
                );
            }
            self.make_new_array(ctx, pos, ty, dims.len())
        }
    }

    fn make_new_array(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        ty: TypeId,
        ndims: usize,
    ) -> Item {
        let elemtype = array_elemtype(ctx, ty);
        if array_dimensions(ctx, ty) > MAX_DIMENSIONS {
            ctx.log.error(
                pos,
                "compiler.err.limit.dimensions",
                Vec::new(),
                "array type has too many dimensions".to_owned(),
            );
            self.nerrs += 1;
        }
        let elemcode = Code::arraycode(ctx, elemtype);
        if elemcode == 0 || (elemcode == 1 && ndims == 1) {
            let ref_idx = self.make_ref(ctx, pos, elemtype);
            self.code_mut().emit_anewarray(ctx, ref_idx, ty);
        } else if elemcode == 1 {
            let ref_idx = self.make_ref(ctx, pos, ty);
            self.code_mut()
                .emit_multianewarray(ctx, ndims as u8, ref_idx, ty);
        } else {
            self.code_mut().emit_newarray(ctx, elemcode, ty);
        }
        Item::make_stack(ctx, ty)
    }

    fn visit_assign(&mut self, ctx: &mut CompilerContext<'_>, lhs: TreeId, rhs: TreeId) -> Item {
        let lhs_inner = strip_lvalue_wrappers(&ctx.trees, lhs);
        let lhs_ty = ctx.trees[lhs_inner].ty.unwrap_or(ctx.symtab.object_type);
        let l = self.gen_expr(ctx, lhs_inner, lhs_ty);
        let _ =
            self.gen_expr(ctx, rhs, lhs_ty)
                .load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        if ctx.trees[rhs]
            .ty
            .is_some_and(|t| ctx.types[t].tag == TypeTag::Bot)
        {
            self.code_mut().state.force_stack_top(ctx, lhs_ty);
        }
        Item::make_assign(l)
    }

    fn visit_assign_op(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        op: AssignOp,
        lhs: TreeId,
        rhs: TreeId,
        operator: Option<SymId>,
    ) -> Item {
        let opcode =
            resolve_operator_opcode(ctx, operator, Some(op.no_assign_op()), lhs, Some(rhs));
        if opcode == STRING_ADD {
            let res_ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.string_type);
            let l = string_concat::make_concat_assign_op(self, ctx, lhs, rhs, res_ty);
            return Item::make_assign(l);
        }

        let lhs_inner = strip_lvalue_wrappers(&ctx.trees, lhs);
        let lhs_ty = ctx.trees[lhs_inner].ty.unwrap_or(ctx.symtab.int_type);
        let rhs_ty = ctx.trees[rhs].ty.unwrap_or(ctx.symtab.int_type);
        let l = self.gen_expr(ctx, lhs_inner, lhs_ty);

        // Optimize local int `x += const` / `x -= const` to `iinc`
        if matches!(op, AssignOp::PlusAsg | AssignOp::MinusAsg)
            && matches!(l, Item::Local { .. })
            && ctx.types[lhs_ty].tag.is_sub_range_of(TypeTag::Int)
            && ctx.types[rhs_ty].tag.is_sub_range_of(TypeTag::Int)
            && let Some(cv) = ctx.types[rhs_ty].metadata.const_value.as_ref()
            && let Some(mut ival) = cv.as_int()
        {
            if op == AssignOp::MinusAsg {
                ival = ival.wrapping_neg();
            }
            l.incr(ctx, self.code.as_mut().unwrap(), &mut self.pool, ival);
            return l;
        }

        l.duplicate(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        let op_lhs_ty = operator_param_type(ctx, operator, 0).unwrap_or(lhs_ty);
        let _ = l
            .clone()
            .coerce(ctx, self.code.as_mut().unwrap(), &mut self.pool, op_lhs_ty)
            .load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        let res = self.complete_binop(ctx, lhs, rhs, operator, Some(op.no_assign_op()));
        let _ = res.coerce(ctx, self.code.as_mut().unwrap(), &mut self.pool, lhs_ty);
        Item::make_assign(l)
    }

    fn visit_unary(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        op: UnaryOp,
        arg: TreeId,
        operator: Option<SymId>,
    ) -> Item {
        if op == UnaryOp::Not {
            let od = self.gen_cond(ctx, arg);
            return Item::Cond(od.negate());
        }
        let arg_node = if matches!(
            op,
            UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec
        ) {
            strip_lvalue_wrappers(&ctx.trees, arg)
        } else {
            arg
        };
        let arg_ty = operator_param_type(ctx, operator, 0)
            .or(ctx.trees[arg_node].ty)
            .unwrap_or(ctx.symtab.int_type);
        let opcode = resolve_unary_opcode(ctx, operator, op, arg_ty);
        let od = self.gen_expr(ctx, arg_node, arg_ty);
        match op {
            UnaryOp::Pos => od.load(ctx, self.code.as_mut().unwrap(), &mut self.pool),
            UnaryOp::Neg => {
                let res = od.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                self.code_mut().emitop0(ctx, opcode as u8);
                res
            }
            UnaryOp::Compl => {
                let tc = od.typecode();
                let res = od.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                self.emit_minus_one(ctx, tc);
                self.code_mut().emitop0(ctx, opcode as u8);
                res
            }
            UnaryOp::PreInc | UnaryOp::PreDec => {
                od.duplicate(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                if matches!(od, Item::Local { .. })
                    && (opcode == i32::from(IADD) || opcode == i32::from(ISUB))
                {
                    od.incr(
                        ctx,
                        self.code.as_mut().unwrap(),
                        &mut self.pool,
                        if op == UnaryOp::PreInc { 1 } else { -1 },
                    );
                    od
                } else {
                    let tc = od.typecode();
                    let _ = od
                        .clone()
                        .load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                    self.code_mut().emitop0(ctx, Self::one(tc));
                    self.code_mut().emitop0(ctx, opcode as u8);
                    if tc != INT_CODE && Code::truncate(tc) == INT_CODE {
                        self.code_mut().emitop0(ctx, INT2BYTE + tc - BYTE_CODE);
                    }
                    Item::make_assign(od)
                }
            }
            UnaryOp::PostInc | UnaryOp::PostDec => {
                od.duplicate(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                if matches!(od, Item::Local { .. })
                    && (opcode == i32::from(IADD) || opcode == i32::from(ISUB))
                {
                    let res = od
                        .clone()
                        .load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                    od.incr(
                        ctx,
                        self.code.as_mut().unwrap(),
                        &mut self.pool,
                        if op == UnaryOp::PostInc { 1 } else { -1 },
                    );
                    res
                } else {
                    let tc = od.typecode();
                    let res = od
                        .clone()
                        .load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                    od.stash(ctx, self.code.as_mut().unwrap(), tc);
                    self.code_mut().emitop0(ctx, Self::one(tc));
                    self.code_mut().emitop0(ctx, opcode as u8);
                    if tc != INT_CODE && Code::truncate(tc) == INT_CODE {
                        self.code_mut().emitop0(ctx, INT2BYTE + tc - BYTE_CODE);
                    }
                    od.store(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                    res
                }
            }
            UnaryOp::NullChk => {
                let res = od.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                self.code_mut().emitop0(ctx, DUP);
                let pos = ctx.trees[tree].pos;
                self.gen_null_check(ctx, pos);
                res
            }
            UnaryOp::Not => unreachable!(),
        }
    }

    fn visit_binary(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        op: BinaryOp,
        lhs: TreeId,
        rhs: TreeId,
        operator: Option<SymId>,
    ) -> Item {
        let opcode = resolve_operator_opcode(ctx, operator, Some(op), lhs, Some(rhs));
        if opcode == STRING_ADD {
            let res_ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.string_type);
            return string_concat::make_concat_binary(self, ctx, lhs, rhs, res_ty);
        }
        if op == BinaryOp::And {
            let mut operands = vec![rhs];
            let mut cur = lhs;
            while !tree_has_const_value(ctx, cur) {
                let inner = tree_info::skip_parens(&ctx.trees, cur);
                if tree_has_const_value(ctx, inner) {
                    break;
                }
                if let TreeKind::Binary {
                    op: BinaryOp::And,
                    lhs: next_lhs,
                    rhs: next_rhs,
                    ..
                } = ctx.trees[inner].kind
                {
                    operands.push(next_rhs);
                    cur = next_lhs;
                } else {
                    break;
                }
            }
            let mut acc = self.gen_cond(ctx, cur);
            for &operand in operands.iter().rev() {
                if acc.is_false() {
                    break;
                }
                let false_jumps = acc.jump_false(ctx, self.code.as_mut().unwrap());
                self.code_mut().resolve_here(acc.true_jumps.take());
                let rcond = self.gen_cond(ctx, operand);
                acc = CondItem::new(
                    rcond.opcode,
                    rcond.true_jumps,
                    Code::merge_chains(false_jumps, rcond.false_jumps),
                );
            }
            return Item::Cond(acc);
        }
        if op == BinaryOp::Or {
            let mut operands = vec![rhs];
            let mut cur = lhs;
            while !tree_has_const_value(ctx, cur) {
                let inner = tree_info::skip_parens(&ctx.trees, cur);
                if tree_has_const_value(ctx, inner) {
                    break;
                }
                if let TreeKind::Binary {
                    op: BinaryOp::Or,
                    lhs: next_lhs,
                    rhs: next_rhs,
                    ..
                } = ctx.trees[inner].kind
                {
                    operands.push(next_rhs);
                    cur = next_lhs;
                } else {
                    break;
                }
            }
            let mut acc = self.gen_cond(ctx, cur);
            for &operand in operands.iter().rev() {
                if acc.is_true() {
                    break;
                }
                let true_jumps = acc.jump_true(ctx, self.code.as_mut().unwrap());
                self.code_mut().resolve_here(acc.false_jumps.take());
                let rcond = self.gen_cond(ctx, operand);
                acc = CondItem::new(
                    rcond.opcode,
                    Code::merge_chains(true_jumps, rcond.true_jumps),
                    rcond.false_jumps,
                );
            }
            return Item::Cond(acc);
        }

        let mut steps: Vec<(BinaryOp, TreeId, TreeId, Option<SymId>, TypeId)> = Vec::new();
        let mut cur = lhs;
        let mut cur_expected = operator_param_type(ctx, operator, 0)
            .or(ctx.trees[lhs].ty)
            .unwrap_or(ctx.symtab.int_type);
        while !tree_has_const_value(ctx, cur) {
            if let TreeKind::Binary {
                op: sub_op,
                lhs: sub_lhs,
                rhs: sub_rhs,
                operator: sub_operator,
            } = ctx.trees[cur].kind
                && sub_op != BinaryOp::And
                && sub_op != BinaryOp::Or
                && resolve_operator_opcode(ctx, sub_operator, Some(sub_op), sub_lhs, Some(sub_rhs))
                    != STRING_ADD
            {
                steps.push((sub_op, sub_lhs, sub_rhs, sub_operator, cur_expected));
                cur = sub_lhs;
                cur_expected = operator_param_type(ctx, sub_operator, 0)
                    .or(ctx.trees[sub_lhs].ty)
                    .unwrap_or(ctx.symtab.int_type);
            } else {
                break;
            }
        }

        let _ = self.gen_expr(ctx, cur, cur_expected).load(
            ctx,
            self.code.as_mut().unwrap(),
            &mut self.pool,
        );
        for (step_op, step_lhs, step_rhs, step_operator, step_pt) in steps.into_iter().rev() {
            let prev_pt = self.pt;
            self.pt = step_pt;
            let item = self.complete_binop(ctx, step_lhs, step_rhs, step_operator, Some(step_op));
            self.pt = prev_pt;
            let coerced = item.coerce(ctx, self.code.as_mut().unwrap(), &mut self.pool, step_pt);
            let _ = coerced.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        }
        self.complete_binop(ctx, lhs, rhs, operator, Some(op))
    }

    fn complete_binop(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        lhs: TreeId,
        rhs: TreeId,
        operator: Option<SymId>,
        fallback_op: Option<BinaryOp>,
    ) -> Item {
        let mut opcode = resolve_operator_opcode(ctx, operator, fallback_op, lhs, Some(rhs));
        let rhs_ty = ctx.trees[rhs].ty;
        let rhs_is_zero = rhs_ty
            .and_then(|t| ctx.types[t].metadata.const_value.as_ref())
            .and_then(ConstValue::as_int)
            .is_some_and(|v| v == 0);
        let rhs_is_null = is_null_literal(ctx, rhs);

        if opcode >= i32::from(IF_ICMPEQ) && opcode <= i32::from(IF_ICMPLE) && rhs_is_zero {
            opcode += i32::from(IFEQ) - i32::from(IF_ICMPEQ);
        } else if opcode >= i32::from(IF_ACMPEQ) && opcode <= i32::from(IF_ACMPNE) && rhs_is_null {
            opcode += i32::from(IF_ACMP_NULL) - i32::from(IF_ACMPEQ);
        } else {
            let mut rtype = operator_param_type(ctx, operator, 1)
                .or(rhs_ty)
                .unwrap_or(ctx.symtab.int_type);
            if (ISHLL..=LUSHRL).contains(&opcode) {
                opcode += i32::from(ISHL) - ISHLL;
                rtype = ctx.symtab.int_type;
            }
            let _ = self.gen_expr(ctx, rhs, rtype).load(
                ctx,
                self.code.as_mut().unwrap(),
                &mut self.pool,
            );
            if opcode >= (1 << PRE_SHIFT) {
                self.code_mut().emitop0(ctx, (opcode >> PRE_SHIFT) as u8);
                opcode &= 0xFF;
            }
        }

        let op_u8 = opcode as u8;
        if (IFEQ..=IF_ACMPNE).contains(&op_u8) || op_u8 == IF_ACMP_NULL || op_u8 == IF_ACMP_NONNULL
        {
            Item::make_cond(op_u8, None, None)
        } else {
            self.code_mut().emitop0(ctx, op_u8);
            let restype = operator_return_type(ctx, operator)
                .or(ctx.trees[lhs].ty)
                .unwrap_or(ctx.symtab.int_type);
            Item::make_stack(ctx, restype)
        }
    }

    fn visit_conditional(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        cond: TreeId,
        truepart: TreeId,
        falsepart: TreeId,
    ) -> Item {
        let pt = self.pt;
        // Match `Lower.visitConditional` pruning for compile-time constant boolean conditions:
        // do not override the enclosing statement's `stat_begin` line number.
        if let Some(cond_ty) = ctx.trees[cond].ty
            && let Some(ConstValue::Int(cv)) = ctx.types[cond_ty].metadata.const_value
        {
            self.visit_class_references(ctx, cond);
            let taken = if cv != 0 { truepart } else { falsepart };
            return self.gen_expr(ctx, taken, pt).load(
                ctx,
                self.code.as_mut().unwrap(),
                &mut self.pool,
            );
        }
        let mut then_exit = None;
        let cond_pos = ctx.trees[cond].pos;
        self.code_mut().stat_begin(cond_pos);
        let mut c = self.gen_cond(ctx, cond);
        let is_false = c.is_false();
        let else_chain = c.jump_false(ctx, self.code.as_mut().unwrap());
        if !is_false {
            self.code_mut().resolve_here(c.true_jumps.take());
            let tp_pos = ctx.trees[truepart].pos;
            self.code_mut().stat_begin(tp_pos);
            let _ = self.gen_expr(ctx, truepart, pt).load(
                ctx,
                self.code.as_mut().unwrap(),
                &mut self.pool,
            );
            then_exit = self.code_mut().branch(ctx, GOTO);
        }
        if else_chain.is_some() {
            self.code_mut().resolve_here(else_chain);
            let fp_pos = ctx.trees[falsepart].pos;
            self.code_mut().stat_begin(fp_pos);
            let _ = self.gen_expr(ctx, falsepart, pt).load(
                ctx,
                self.code.as_mut().unwrap(),
                &mut self.pool,
            );
        }
        if let Some(tp_ty) = ctx.trees[truepart].ty {
            complete_type_hierarchy(ctx, tp_ty);
        }
        if let Some(fp_ty) = ctx.trees[falsepart].ty {
            complete_type_hierarchy(ctx, fp_ty);
        }
        self.code_mut().resolve_here(then_exit);
        Item::make_stack(ctx, pt)
    }

    fn visit_type_cast(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        clazz: TreeId,
        expr: TreeId,
    ) -> Item {
        let target_ty = ctx.trees[clazz]
            .ty
            .or(ctx.trees[tree].ty)
            .unwrap_or(ctx.symtab.object_type);
        let res = self.gen_expr(ctx, expr, target_ty).load(
            ctx,
            self.code.as_mut().unwrap(),
            &mut self.pool,
        );
        let pos = ctx.trees[tree].pos;
        self.set_type_annotation_positions(ctx, pos);
        if !ctx.types[target_ty].tag.is_primitive() {
            let expr_ty = ctx.trees[expr]
                .ty
                .map(|t| crate::code::types::erasure(ctx, t))
                .unwrap_or(ctx.symtab.object_type);
            let same = crate::code::types::is_same_type(ctx, expr_ty, target_ty);
            let is_object_target = ctx.types[target_ty].tag == TypeTag::Class
                && ctx.types[target_ty].tsym == ctx.types[ctx.symtab.object_type].tsym;
            let is_super = same
                || is_object_target
                || ctx.types[target_ty]
                    .tsym
                    .and_then(|tsym| crate::code::types::as_super(ctx, expr_ty, tsym))
                    .is_some();
            if !is_super {
                let ref_idx = self.make_ref(ctx, pos, target_ty);
                self.code_mut()
                    .emitop2_type(ctx, CHECKCAST, ref_idx, target_ty);
            }
        }
        res
    }

    fn visit_instance_of(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        expr: TreeId,
        pattern: TreeId,
    ) -> Item {
        let expr_ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
        let _ = self.gen_expr(ctx, expr, expr_ty).load(
            ctx,
            self.code.as_mut().unwrap(),
            &mut self.pool,
        );
        let pat_ty = ctx.trees[pattern].ty.unwrap_or(ctx.symtab.object_type);
        let pos = ctx.trees[tree].pos;
        self.set_type_annotation_positions(ctx, pos);
        let ref_idx = self.make_ref(ctx, pos, pat_ty);
        self.code_mut().emitop2(ctx, INSTANCEOF, ref_idx);
        Item::make_stack(ctx, ctx.symtab.boolean_type)
    }

    fn visit_ident(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        name: crate::util::NameId,
        sym: Option<SymId>,
    ) -> Item {
        let Some(mut sym) = sym else {
            return Item::make_void();
        };
        if name == ctx.names._this || name == ctx.names._super {
            let mut res = if name == ctx.names._this {
                Item::make_this()
            } else {
                Item::make_super()
            };
            if ctx.syms[sym].kind == Kind::Mth {
                let _ = res.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                res = Item::make_member(ctx, sym, true);
            }
            return res;
        }
        if Self::is_invoke_dynamic(ctx, sym) || Self::is_constant_dynamic(ctx, sym) {
            return Item::make_dynamic(ctx, sym);
        }
        let owner_kind = ctx.syms[sym].owner.map(|o| ctx.syms[o].kind);
        let has_local_adr = matches!(&ctx.syms[sym].detail, SymKind::Var(v) if v.adr >= 0);
        if ctx.syms[sym].kind == Kind::Var
            && (matches!(owner_kind, Some(Kind::Mth | Kind::Var)) || has_local_adr)
        {
            return Item::make_local(ctx, sym);
        }
        if ctx.syms[sym].is_static() {
            if !self.is_access_super(ctx)
                && (ctx.syms[sym].flags & flags::PRIVATE) == 0
                && ctx.syms[sym].owner.is_some_and(|o| {
                    is_member_of_class(ctx, o, self.encl_class_sym)
                        && !(ctx.syms[o].is_interface()
                            && o != self.encl_class_sym
                            && ctx.syms[sym].kind == Kind::Mth)
                })
            {
                let encl_ty = ctx.syms[self.encl_class_sym].ty;
                sym = self.binary_qualifier(ctx, sym, encl_ty);
            }
            return Item::make_static(ctx, sym);
        }
        let _ = Item::make_this().load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
        let encl_ty = ctx.syms[self.encl_class_sym].ty;
        sym = self.binary_qualifier(ctx, sym, encl_ty);
        // Java 11+ (nestmates) uses virtual invoke for private instance methods
        Item::make_member(ctx, sym, false)
    }

    fn visit_select(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        selected: TreeId,
        name: crate::util::NameId,
        sym: Option<SymId>,
    ) -> Item {
        if name == ctx.names._class {
            let sel_ty = ctx.trees[selected].ty.unwrap_or(ctx.symtab.object_type);
            let pos = ctx.trees[tree].pos;
            self.check_dimension(ctx, pos, sel_ty);
            self.code.as_mut().unwrap().emit_ldc(
                ctx,
                &mut self.pool,
                &LoadableConstant::Class(sel_ty),
            );
            return Item::make_stack(ctx, self.pt);
        }

        let Some(sym) = sym else {
            return Item::make_void();
        };
        let sel_inner = tree_info::skip_parens(&ctx.trees, selected);
        let is_this_or_class = matches!(
            ctx.trees[sel_inner].kind,
            TreeKind::Ident { name, .. } | TreeKind::Select { name, .. }
                if name == ctx.names._this || name == ctx.names._class
        );
        let ssym = tree_info::symbol(&ctx.trees, selected);
        let selected_is_type =
            !is_this_or_class && ssym.is_some_and(|s| ctx.syms[s].kind == Kind::Typ);
        let select_super = selected_is_type
            || (!is_this_or_class && ssym.is_some_and(|s| ctx.syms[s].name == ctx.names._super));
        let access_super = self.is_access_super(ctx);

        let base = if select_super {
            Item::make_super()
        } else {
            let sel_ty = ctx.trees[selected].ty.unwrap_or(ctx.symtab.object_type);
            self.gen_expr(ctx, selected, sel_ty)
        };

        self.finish_select(
            ctx,
            selected,
            sym,
            select_super,
            selected_is_type,
            access_super,
            base,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared tail of visit_select and visit_postfix_chain"
    )]
    fn finish_select(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        selected: TreeId,
        mut sym: SymId,
        select_super: bool,
        selected_is_type: bool,
        access_super: bool,
        base: Item,
    ) -> Item {
        if ctx.syms[sym].kind == Kind::Var
            && let SymKind::Var(ref v) = ctx.syms[sym].detail
            && let Some(cv) = v.const_value.clone()
        {
            if ctx.syms[sym].is_static() {
                let mut b = base;
                if !select_super && !selected_is_type {
                    b = b.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                }
                b.drop(ctx, self.code.as_mut().unwrap(), &mut self.pool);
            } else {
                let _ = base.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
                let sel_pos = ctx.trees[selected].pos;
                self.gen_null_check(ctx, sel_pos);
            }
            return Item::make_immediate(ctx, ctx.syms[sym].ty, cv);
        }

        if Self::is_invoke_dynamic(ctx, sym) {
            return Item::make_dynamic(ctx, sym);
        }

        let sel_ty = ctx.trees[selected].ty.unwrap_or(ctx.symtab.object_type);
        sym = self.binary_qualifier(ctx, sym, sel_ty);

        if ctx.syms[sym].is_static() {
            let mut b = base;
            if !select_super && !selected_is_type {
                b = b.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
            }
            b.drop(ctx, self.code.as_mut().unwrap(), &mut self.pool);
            Item::make_static(ctx, sym)
        } else {
            let _ = base.load(ctx, self.code.as_mut().unwrap(), &mut self.pool);
            if sym == ctx.symtab.length_var {
                self.code_mut().emitop0(ctx, ARRAYLENGTH);
                Item::make_stack(ctx, ctx.symtab.int_type)
            } else {
                Item::make_member(ctx, sym, select_super || access_super)
            }
        }
    }

    fn visit_literal(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        value: Option<ConstValue>,
    ) -> Item {
        let ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.bot_type);
        if ctx.types[ty].tag != TypeTag::Bot
            && let Some(val) = value
        {
            Item::make_immediate(ctx, ty, val)
        } else {
            self.code_mut().emitop0(ctx, ACONST_NULL);
            Item::make_stack(ctx, ctx.symtab.bot_type)
        }
    }
}

// ---------------------------------------------------------------------------
// AST & Type helper functions
// ---------------------------------------------------------------------------

fn make_field_assignment(
    ctx: &mut CompilerContext<'_>,
    pos: Pos,
    vsym: SymId,
    init_expr: TreeId,
) -> TreeId {
    let vty = ctx.syms[vsym].ty;
    let name = ctx.syms[vsym].name;
    let lhs = ctx.trees.alloc(TreeNode {
        pos,
        end_pos: pos,
        ty: Some(vty),
        kind: TreeKind::Ident {
            name,
            sym: Some(vsym),
        },
    });
    let assign = ctx.trees.alloc(TreeNode {
        pos,
        end_pos: ctx.trees[init_expr].end_pos,
        ty: Some(vty),
        kind: TreeKind::Assign {
            lhs,
            rhs: init_expr,
        },
    });
    ctx.trees.alloc(TreeNode {
        pos,
        end_pos: ctx.trees[init_expr].end_pos,
        ty: None,
        kind: TreeKind::Exec { expr: assign },
    })
}

fn normalize_method(
    ctx: &mut CompilerContext<'_>,
    mdef: TreeId,
    init_code: &[TreeId],
    make_pos: Pos,
) {
    if !tree_info::is_constructor(&ctx.trees, mdef, &ctx.names) {
        return;
    }
    let TreeKind::MethodDecl {
        body: Some(body), ..
    } = ctx.trees[mdef].kind
    else {
        return;
    };
    if insert_inits_after_super(ctx, body, init_code, make_pos) {
        let needs_endpos = matches!(
            ctx.trees[body].kind,
            TreeKind::Block { endpos, .. } if endpos == NOPOS
        );
        if needs_endpos
            && let TreeKind::Block { ref stats, .. } = ctx.trees[body].kind
            && let Some(&last) = stats.last()
        {
            let new_end = end_pos_of(ctx, last);
            if let TreeKind::Block { ref mut endpos, .. } = ctx.trees[body].kind {
                *endpos = new_end;
            }
        }
    }
}

fn insert_inits_after_super(
    ctx: &mut CompilerContext<'_>,
    block: TreeId,
    init_code: &[TreeId],
    make_pos: Pos,
) -> bool {
    let stats = match &ctx.trees[block].kind {
        TreeKind::Block { stats, .. } => stats.clone(),
        _ => return false,
    };
    for (idx, &stmt) in stats.iter().enumerate() {
        if tree_info::is_super_call(&ctx.trees, stmt, &ctx.names) {
            let mut combined = Vec::with_capacity(1 + init_code.len());
            combined.push(stmt);
            combined.extend_from_slice(init_code);
            let pos = if make_pos != NOPOS {
                make_pos
            } else {
                ctx.trees[stmt].pos
            };
            let wrapped = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: NOPOS,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: combined,
                    endpos: NOPOS,
                },
            });
            if let TreeKind::Block { ref mut stats, .. } = ctx.trees[block].kind {
                stats[idx] = wrapped;
            }
            return true;
        }
        if matches!(ctx.trees[stmt].kind, TreeKind::Block { .. })
            && insert_inits_after_super(ctx, stmt, init_code, make_pos)
        {
            return true;
        }
    }
    false
}

fn array_dimensions(ctx: &CompilerContext<'_>, mut ty: TypeId) -> usize {
    let mut dims = 0;
    while let TypeKind::Array { elemtype } = ctx.types[ty].kind {
        dims += 1;
        ty = elemtype;
    }
    dims
}

fn array_elemtype(ctx: &CompilerContext<'_>, ty: TypeId) -> TypeId {
    let e = erasure(ctx, ty);
    if let TypeKind::Array { elemtype } = ctx.types[e].kind {
        elemtype
    } else {
        ctx.symtab.object_type
    }
}

fn method_param_types(ctx: &CompilerContext<'_>, msym: SymId) -> Vec<TypeId> {
    let e = ctx.syms[msym]
        .erasure_field
        .unwrap_or_else(|| erasure(ctx, ctx.syms[msym].ty));
    let mut params = if let TypeKind::Method(ref mt) = ctx.types[e].kind {
        mt.argtypes.clone()
    } else {
        Vec::new()
    };
    if let Some(outer_ty) = crate::jvm::pool_writer::ctor_implicit_outer_this(ctx, msym) {
        params.insert(0, outer_ty);
    }
    params
}

fn operator_param_type(
    ctx: &CompilerContext<'_>,
    operator: Option<SymId>,
    idx: usize,
) -> Option<TypeId> {
    let op = operator?;
    let e = erasure(ctx, ctx.syms[op].ty);
    if let TypeKind::Method(ref mt) = ctx.types[e].kind {
        mt.argtypes.get(idx).copied()
    } else {
        None
    }
}

fn operator_return_type(ctx: &CompilerContext<'_>, operator: Option<SymId>) -> Option<TypeId> {
    let op = operator?;
    let e = erasure(ctx, ctx.syms[op].ty);
    if let TypeKind::Method(ref mt) = ctx.types[e].kind {
        Some(mt.restype)
    } else {
        None
    }
}

fn resolve_operator_opcode(
    ctx: &CompilerContext<'_>,
    operator: Option<SymId>,
    fallback_op: Option<BinaryOp>,
    lhs: TreeId,
    rhs: Option<TreeId>,
) -> i32 {
    if let Some(op_sym) = operator
        && let SymKind::Operator { opcode } = ctx.syms[op_sym].detail
    {
        return opcode;
    }
    let Some(bop) = fallback_op else {
        return i32::from(NOP);
    };
    let lty = ctx.trees[lhs].ty.unwrap_or(ctx.symtab.int_type);
    let rty = rhs.and_then(|r| ctx.trees[r].ty).unwrap_or(lty);
    let ltag = ctx.types[lty].tag;
    let rtag = ctx.types[rty].tag;
    if bop == BinaryOp::Plus
        && (ctx.types[lty].tsym == ctx.types[ctx.symtab.string_type].tsym
            || ctx.types[rty].tsym == ctx.types[ctx.symtab.string_type].tsym)
    {
        return STRING_ADD;
    }
    let is_long = ltag == TypeTag::Long || rtag == TypeTag::Long;
    let is_float = ltag == TypeTag::Float || rtag == TypeTag::Float;
    let is_double = ltag == TypeTag::Double || rtag == TypeTag::Double;
    let is_ref = matches!(ltag, TypeTag::Class | TypeTag::Array | TypeTag::Bot);
    match bop {
        BinaryOp::Plus => i32::from(if is_double {
            DADD
        } else if is_float {
            FADD
        } else if is_long {
            LADD
        } else {
            IADD
        }),
        BinaryOp::Minus => i32::from(if is_double {
            DSUB
        } else if is_float {
            FSUB
        } else if is_long {
            LSUB
        } else {
            ISUB
        }),
        BinaryOp::Mul => i32::from(if is_double {
            DMUL
        } else if is_float {
            FMUL
        } else if is_long {
            LMUL
        } else {
            IMUL
        }),
        BinaryOp::Div => i32::from(if is_double {
            DDIV
        } else if is_float {
            FDIV
        } else if is_long {
            LDIV
        } else {
            IDIV
        }),
        BinaryOp::Mod => i32::from(if is_double {
            DMOD
        } else if is_float {
            FMOD
        } else if is_long {
            LMOD
        } else {
            IMOD
        }),
        BinaryOp::BitAnd => i32::from(if is_long { LAND } else { IAND }),
        BinaryOp::BitOr => i32::from(if is_long { LOR } else { IOR }),
        BinaryOp::BitXor => i32::from(if is_long { LXOR } else { IXOR }),
        BinaryOp::Sl => i32::from(if is_long { LSHL } else { ISHL }),
        BinaryOp::Sr => i32::from(if is_long { LSHR } else { ISHR }),
        BinaryOp::Usr => i32::from(if is_long { LUSHR } else { IUSHR }),
        BinaryOp::Eq => {
            if is_ref {
                i32::from(IF_ACMPEQ)
            } else if is_long {
                (i32::from(LCMP) << PRE_SHIFT) | i32::from(IFEQ)
            } else if is_float {
                (i32::from(FCMPL) << PRE_SHIFT) | i32::from(IFEQ)
            } else if is_double {
                (i32::from(DCMPL) << PRE_SHIFT) | i32::from(IFEQ)
            } else {
                i32::from(IF_ICMPEQ)
            }
        }
        BinaryOp::Ne => {
            if is_ref {
                i32::from(IF_ACMPNE)
            } else if is_long {
                (i32::from(LCMP) << PRE_SHIFT) | i32::from(IFNE)
            } else if is_float {
                (i32::from(FCMPL) << PRE_SHIFT) | i32::from(IFNE)
            } else if is_double {
                (i32::from(DCMPL) << PRE_SHIFT) | i32::from(IFNE)
            } else {
                i32::from(IF_ICMPNE)
            }
        }
        BinaryOp::Lt => {
            if is_long {
                (i32::from(LCMP) << PRE_SHIFT) | i32::from(IFLT)
            } else if is_float {
                (i32::from(FCMPG) << PRE_SHIFT) | i32::from(IFLT)
            } else if is_double {
                (i32::from(DCMPG) << PRE_SHIFT) | i32::from(IFLT)
            } else {
                i32::from(IF_ICMPLT)
            }
        }
        BinaryOp::Le => {
            if is_long {
                (i32::from(LCMP) << PRE_SHIFT) | i32::from(IFLE)
            } else if is_float {
                (i32::from(FCMPG) << PRE_SHIFT) | i32::from(IFLE)
            } else if is_double {
                (i32::from(DCMPG) << PRE_SHIFT) | i32::from(IFLE)
            } else {
                i32::from(IF_ICMPLE)
            }
        }
        BinaryOp::Gt => {
            if is_long {
                (i32::from(LCMP) << PRE_SHIFT) | i32::from(IFGT)
            } else if is_float {
                (i32::from(FCMPL) << PRE_SHIFT) | i32::from(IFGT)
            } else if is_double {
                (i32::from(DCMPL) << PRE_SHIFT) | i32::from(IFGT)
            } else {
                i32::from(IF_ICMPGT)
            }
        }
        BinaryOp::Ge => {
            if is_long {
                (i32::from(LCMP) << PRE_SHIFT) | i32::from(IFGE)
            } else if is_float {
                (i32::from(FCMPL) << PRE_SHIFT) | i32::from(IFGE)
            } else if is_double {
                (i32::from(DCMPL) << PRE_SHIFT) | i32::from(IFGE)
            } else {
                i32::from(IF_ICMPGE)
            }
        }
        BinaryOp::And => BOOL_AND,
        BinaryOp::Or => BOOL_OR,
    }
}

fn resolve_unary_opcode(
    ctx: &CompilerContext<'_>,
    operator: Option<SymId>,
    op: UnaryOp,
    arg_ty: TypeId,
) -> i32 {
    if let Some(op_sym) = operator
        && let SymKind::Operator { opcode } = ctx.syms[op_sym].detail
    {
        return opcode;
    }
    let tag = ctx.types[arg_ty].tag;
    match op {
        UnaryOp::Neg => i32::from(match tag {
            TypeTag::Long => LNEG,
            TypeTag::Float => FNEG,
            TypeTag::Double => DNEG,
            _ => INEG,
        }),
        UnaryOp::Compl => i32::from(if tag == TypeTag::Long { LXOR } else { IXOR }),
        UnaryOp::PreInc | UnaryOp::PostInc => i32::from(match tag {
            TypeTag::Long => LADD,
            TypeTag::Float => FADD,
            TypeTag::Double => DADD,
            _ => IADD,
        }),
        UnaryOp::PreDec | UnaryOp::PostDec => i32::from(match tag {
            TypeTag::Long => LSUB,
            TypeTag::Float => FSUB,
            TypeTag::Double => DSUB,
            _ => ISUB,
        }),
        UnaryOp::Pos => i32::from(NOP),
        UnaryOp::Not => BOOL_NOT,
        UnaryOp::NullChk => NULLCHK,
    }
}

fn is_null_literal(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    matches!(
        ctx.trees[inner].kind,
        TreeKind::Literal {
            typetag: TypeTag::Bot,
            ..
        }
    )
}

fn collect_catch_types(ctx: &CompilerContext<'_>, param: TreeId) -> Vec<TypeId> {
    if let TreeKind::VarDecl {
        vartype: Some(vt),
        sym,
        ..
    } = ctx.trees[param].kind
    {
        if let TreeKind::TypeUnion { ref alternatives } = ctx.trees[vt].kind {
            return alternatives
                .iter()
                .filter_map(|&alt| ctx.trees[alt].ty)
                .collect();
        }
        if let Some(ty) = ctx.trees[vt].ty {
            return vec![ty];
        }
        if let Some(s) = sym {
            return vec![ctx.syms[s].ty];
        }
    }
    vec![ctx.symtab.throwable_type]
}

fn undefine_variables_in_chain(mut chain: &mut Option<Box<Chain>>, limit: usize) {
    while let Some(node) = chain.as_mut() {
        node.state.exclude_from(limit);
        chain = &mut node.next;
    }
}

fn tree_has_const_value(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    ctx.trees[tree]
        .ty
        .is_some_and(|t| ctx.types[t].metadata.const_value.is_some())
}

fn has_try_or_sync(trees: &crate::tree::TreeArena, tree: TreeId) -> bool {
    let mut stack = vec![tree];
    while let Some(cur) = stack.pop() {
        match &trees[cur].kind {
            TreeKind::Synchronized { .. } => return true,
            TreeKind::Try {
                body,
                catchers,
                finalizer,
                ..
            } => {
                let has_body = !is_empty_block(trees, *body);
                let has_catchers = !catchers.is_empty();
                let has_finally = finalizer.is_some_and(|f| !is_empty_block(trees, f));
                if has_body && (has_catchers || has_finally) {
                    return true;
                }
                if let Some(f) = *finalizer {
                    stack.push(f);
                }
                stack.push(*body);
            }
            TreeKind::ClassDecl { .. } | TreeKind::Lambda { .. } => {}
            TreeKind::Block { stats, .. } | TreeKind::Case { stats, .. } => {
                stack.extend(stats.iter().rev().copied());
            }
            TreeKind::SwitchExpression { cases, .. } | TreeKind::Switch { cases, .. } => {
                stack.extend(cases.iter().rev().copied());
            }
            TreeKind::If {
                thenpart, elsepart, ..
            } => {
                if let Some(e) = *elsepart {
                    stack.push(e);
                }
                stack.push(*thenpart);
            }
            TreeKind::WhileLoop { body, .. }
            | TreeKind::DoWhileLoop { body, .. }
            | TreeKind::ForLoop { body, .. }
            | TreeKind::LabeledStatement { body, .. } => stack.push(*body),
            _ => {}
        }
    }
    false
}

fn strip_lvalue_wrappers(trees: &crate::tree::TreeArena, mut tree: TreeId) -> TreeId {
    while let TreeKind::TypeCast { expr, .. } | TreeKind::Parens { expr } = trees[tree].kind {
        tree = expr;
    }
    tree
}

fn is_empty_block(trees: &crate::tree::TreeArena, tree: TreeId) -> bool {
    matches!(&trees[tree].kind, TreeKind::Block { stats, .. } if stats.is_empty())
}

/// First statement position of a block, or the tree's own position (`TreeInfo.firstStatPos`).
fn first_stat_pos(ctx: &CompilerContext<'_>, tree: TreeId) -> Pos {
    if let TreeKind::Block { ref stats, .. } = ctx.trees[tree].kind
        && let Some(&first) = stats.first()
    {
        return ctx.trees[first].pos;
    }
    ctx.trees[tree].pos
}

/// Closing position of a block/try/synchronized/switch tree (`TreeInfo.endPos`).
fn end_pos_of(ctx: &CompilerContext<'_>, tree: TreeId) -> Pos {
    match &ctx.trees[tree].kind {
        TreeKind::Block { endpos, .. } if *endpos != NOPOS => *endpos,
        TreeKind::Synchronized { body, .. } => end_pos_of(ctx, *body),
        TreeKind::Try {
            body,
            catchers,
            finalizer,
            ..
        } => {
            if let Some(fin) = *finalizer {
                end_pos_of(ctx, fin)
            } else if let Some(&last_catch) = catchers.last()
                && let TreeKind::Catch { body: cbody, .. } = ctx.trees[last_catch].kind
            {
                end_pos_of(ctx, cbody)
            } else {
                end_pos_of(ctx, *body)
            }
        }
        TreeKind::Switch { .. } | TreeKind::SwitchExpression { .. }
            if ctx.trees[tree].end_pos != NOPOS =>
        {
            ctx.trees[tree].end_pos
        }
        _ => ctx.trees[tree].pos,
    }
}

#[derive(Clone, Copy)]
enum FinalizerPosKind {
    FirstStat,
    End,
}

/// Position of a `try` or `synchronized` finalizer (`TreeInfo.finalizerPos`).
fn finalizer_pos(ctx: &CompilerContext<'_>, tree: TreeId, kind: FinalizerPosKind) -> Pos {
    match ctx.trees[tree].kind {
        TreeKind::Try {
            finalizer: Some(fin),
            ..
        } => match kind {
            FinalizerPosKind::FirstStat => first_stat_pos(ctx, fin),
            FinalizerPosKind::End => end_pos_of(ctx, fin),
        },
        TreeKind::Synchronized { body, .. } => end_pos_of(ctx, body),
        _ => ctx.trees[tree].pos,
    }
}

fn is_member_of_class(ctx: &mut CompilerContext<'_>, owner: SymId, csym: SymId) -> bool {
    if owner == csym {
        return true;
    }
    crate::code::types::is_subclass(ctx, csym, owner)
}

fn const_bool_value(ctx: &CompilerContext<'_>, tree: TreeId) -> Option<bool> {
    let ty = ctx.trees[tree].ty?;
    if ctx.types[ty].tag != TypeTag::Boolean {
        return None;
    }
    match ctx.types[ty].metadata.const_value {
        Some(ConstValue::Int(v)) => Some(v != 0),
        _ => None,
    }
}

fn no_class_def_in(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let mut stack = vec![tree];
    while let Some(cur) = stack.pop() {
        match &ctx.trees[cur].kind {
            TreeKind::ClassDecl { .. } | TreeKind::NewClass { def: Some(_), .. } => return false,
            TreeKind::Block { stats, .. } => {
                stack.extend(stats.iter().rev().copied());
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                if let Some(e) = *elsepart {
                    stack.push(e);
                }
                stack.push(*thenpart);
                stack.push(*cond);
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                stack.push(*falsepart);
                stack.push(*truepart);
                stack.push(*cond);
            }
            TreeKind::Return { expr: Some(e) } => stack.push(*e),
            TreeKind::Exec { expr }
            | TreeKind::Throw { expr }
            | TreeKind::Parens { expr }
            | TreeKind::TypeCast { expr, .. }
            | TreeKind::Unary { arg: expr, .. } => stack.push(*expr),
            TreeKind::Binary { lhs, rhs, .. }
            | TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. } => {
                stack.push(*rhs);
                stack.push(*lhs);
            }
            _ => {}
        }
    }
    true
}

fn collect_pruned_const_idents(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    csym: SymId,
    out: &mut Vec<TreeId>,
) {
    enum Work {
        Visit(TreeId),
        Push(TreeId),
    }
    let mut stack = vec![Work::Visit(tree)];
    while let Some(item) = stack.pop() {
        let cur = match item {
            Work::Push(t) => {
                out.push(t);
                continue;
            }
            Work::Visit(t) => t,
        };
        match &ctx.trees[cur].kind {
            TreeKind::ClassDecl { .. } => {}
            TreeKind::Ident { sym: Some(s), .. } => {
                let s = *s;
                let is_const_var = ctx.syms[s].kind == Kind::Var
                    && matches!(&ctx.syms[s].detail, SymKind::Var(vd) if vd.const_value.is_some());
                if is_const_var
                    && let Some(owner) = ctx.syms[s].owner
                    && ctx.syms[owner].kind == Kind::Typ
                    && owner != ctx.symtab.predef_class
                    && !(is_member_of_class(ctx, owner, csym)
                        && ((ctx.syms[s].flags & flags::PRIVATE) == 0 || owner == csym))
                {
                    out.push(cur);
                }
            }
            TreeKind::MethodDecl { body: Some(b), .. } => stack.push(Work::Visit(*b)),
            TreeKind::VarDecl { init: Some(e), .. } => stack.push(Work::Visit(*e)),
            TreeKind::Block { stats, .. } => {
                stack.extend(stats.iter().rev().copied().map(Work::Visit));
            }
            TreeKind::DoWhileLoop { body, cond } => {
                stack.push(Work::Visit(*cond));
                stack.push(Work::Visit(*body));
            }
            TreeKind::WhileLoop { cond, body } => {
                stack.push(Work::Visit(*body));
                stack.push(Work::Visit(*cond));
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                stack.push(Work::Visit(*body));
                stack.extend(step.iter().rev().copied().map(Work::Visit));
                if let Some(c) = *cond {
                    stack.push(Work::Visit(c));
                }
                stack.extend(init.iter().rev().copied().map(Work::Visit));
            }
            TreeKind::LabeledStatement { body, .. } | TreeKind::Catch { body, .. } => {
                stack.push(Work::Visit(*body));
            }
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                stack.extend(cases.iter().rev().copied().map(Work::Visit));
                stack.push(Work::Visit(*selector));
            }
            TreeKind::Case {
                labels,
                guard,
                stats,
                ..
            } => {
                stack.extend(stats.iter().rev().copied().map(Work::Visit));
                if let Some(g) = *guard {
                    stack.push(Work::Visit(g));
                }
                stack.extend(labels.iter().rev().copied().map(Work::Visit));
            }
            TreeKind::ConstantCaseLabel { expr } => stack.push(Work::Visit(*expr)),
            TreeKind::Synchronized { lock, body } => {
                stack.push(Work::Visit(*body));
                stack.push(Work::Visit(*lock));
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                if let Some(f) = *finalizer {
                    stack.push(Work::Visit(f));
                }
                stack.extend(catchers.iter().rev().copied().map(Work::Visit));
                stack.push(Work::Visit(*body));
                stack.extend(resources.iter().rev().copied().map(Work::Visit));
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                let (cond, thenpart, elsepart) = (*cond, *thenpart, *elsepart);
                if let Some(cv) = const_bool_value(ctx, cond) {
                    if cv && elsepart.is_none_or(|e| no_class_def_in(ctx, e)) {
                        stack.push(Work::Push(cond));
                        stack.push(Work::Visit(thenpart));
                    } else if !cv && no_class_def_in(ctx, thenpart) {
                        stack.push(Work::Push(cond));
                        if let Some(e) = elsepart {
                            stack.push(Work::Visit(e));
                        }
                    } else {
                        if let Some(e) = elsepart {
                            stack.push(Work::Visit(e));
                        }
                        stack.push(Work::Visit(thenpart));
                        stack.push(Work::Visit(cond));
                    }
                } else {
                    if let Some(e) = elsepart {
                        stack.push(Work::Visit(e));
                    }
                    stack.push(Work::Visit(thenpart));
                    stack.push(Work::Visit(cond));
                }
            }
            TreeKind::Exec { expr }
            | TreeKind::Throw { expr }
            | TreeKind::Parens { expr }
            | TreeKind::TypeCast { expr, .. }
            | TreeKind::InstanceOf { expr, .. } => stack.push(Work::Visit(*expr)),
            TreeKind::Return { expr: Some(e) } => stack.push(Work::Visit(*e)),
            TreeKind::Yield { value, .. } => stack.push(Work::Visit(*value)),
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let (cond, truepart, falsepart) = (*cond, *truepart, *falsepart);
                if let Some(cv) = const_bool_value(ctx, cond) {
                    if cv && no_class_def_in(ctx, falsepart) {
                        stack.push(Work::Push(cond));
                        stack.push(Work::Visit(truepart));
                    } else if !cv && no_class_def_in(ctx, truepart) {
                        stack.push(Work::Push(cond));
                        stack.push(Work::Visit(falsepart));
                    } else {
                        stack.push(Work::Visit(falsepart));
                        stack.push(Work::Visit(truepart));
                        stack.push(Work::Visit(cond));
                    }
                } else {
                    stack.push(Work::Visit(falsepart));
                    stack.push(Work::Visit(truepart));
                    stack.push(Work::Visit(cond));
                }
            }
            TreeKind::Apply { meth, args, .. } => {
                stack.extend(args.iter().rev().copied().map(Work::Visit));
                stack.push(Work::Visit(*meth));
            }
            TreeKind::NewClass { encl, args, .. } => {
                stack.extend(args.iter().rev().copied().map(Work::Visit));
                if let Some(e) = *encl {
                    stack.push(Work::Visit(e));
                }
            }
            TreeKind::NewArray { dims, elems, .. } => {
                if let Some(els) = elems {
                    stack.extend(els.iter().rev().copied().map(Work::Visit));
                }
                stack.extend(dims.iter().rev().copied().map(Work::Visit));
            }
            TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Binary { lhs, rhs, .. } => {
                stack.push(Work::Visit(*rhs));
                stack.push(Work::Visit(*lhs));
            }
            TreeKind::Unary { arg, .. } => stack.push(Work::Visit(*arg)),
            TreeKind::Indexed { indexed, index } => {
                stack.push(Work::Visit(*index));
                stack.push(Work::Visit(*indexed));
            }
            TreeKind::Select { selected, .. } => stack.push(Work::Visit(*selected)),
            TreeKind::LetExpr { defs, expr } => {
                stack.push(Work::Visit(*expr));
                stack.extend(defs.iter().rev().copied().map(Work::Visit));
            }
            _ => {}
        }
    }
}

fn tree_start_pos(ctx: &CompilerContext<'_>, mut tree: TreeId) -> Pos {
    loop {
        match &ctx.trees[tree].kind {
            TreeKind::VarDecl { mods, vartype, .. } => {
                if ctx.trees[*mods].pos != NOPOS {
                    return ctx.trees[*mods].pos;
                } else if let Some(vt) = *vartype
                    && ctx.trees[vt].pos != NOPOS
                {
                    tree = vt;
                } else {
                    return ctx.trees[tree].pos;
                }
            }
            TreeKind::TypeApply { clazz, .. } => tree = *clazz,
            TreeKind::TypeArray { elemtype } => tree = *elemtype,
            TreeKind::Select { selected, .. } => tree = *selected,
            TreeKind::AnnotatedType {
                annotations,
                underlying_type,
            } => {
                if let Some(&first_ann) = annotations.first() {
                    if matches!(
                        ctx.trees[*underlying_type].kind,
                        TreeKind::TypeArray { .. } | TreeKind::Select { .. }
                    ) {
                        tree = *underlying_type;
                    } else {
                        tree = first_ann;
                    }
                } else {
                    tree = *underlying_type;
                }
            }
            _ => return ctx.trees[tree].pos,
        }
    }
}

fn complete_type_hierarchy(ctx: &mut CompilerContext<'_>, ty: TypeId) {
    let mut visited = hashbrown::HashSet::new();
    let mut worklist = vec![ty];
    while let Some(cur) = worklist.pop() {
        let e = erasure(ctx, cur);
        match &ctx.types[e].kind {
            TypeKind::Array { elemtype } => {
                worklist.push(*elemtype);
            }
            TypeKind::Class(_) => {
                if let Some(sym) = ctx.types[e].tsym
                    && visited.insert(sym)
                {
                    ctx.complete(sym);
                    let cty = ctx.syms[sym].ty;
                    if let TypeKind::Class(ref ct) = ctx.types[cty].kind {
                        if let Some(sup) = ct.supertype_field {
                            worklist.push(sup);
                        }
                        if let Some(ref ifaces) = ct.interfaces_field {
                            worklist.extend(ifaces.iter().copied());
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn vtype_to_type(ctx: &mut CompilerContext<'_>, vt: VerificationType) -> TypeId {
    match vt {
        VerificationType::Int => ctx.symtab.int_type,
        VerificationType::Float => ctx.symtab.float_type,
        VerificationType::Long => ctx.symtab.long_type,
        VerificationType::Double => ctx.symtab.double_type,
        VerificationType::Null => ctx.symtab.bot_type,
        VerificationType::Object(t) => t,
        VerificationType::UninitializedThis(t) => ctx.types.alloc(crate::code::TypeData {
            tag: TypeTag::UninitializedThis,
            tsym: ctx.types[t].tsym,
            metadata: Default::default(),
            kind: TypeKind::Uninitialized {
                qtype: t,
                offset: -1,
                is_this: true,
            },
        }),
        VerificationType::Uninitialized(t, offset) => ctx.types.alloc(crate::code::TypeData {
            tag: TypeTag::UninitializedObject,
            tsym: ctx.types[t].tsym,
            metadata: Default::default(),
            kind: TypeKind::Uninitialized {
                qtype: t,
                offset: i32::from(offset),
                is_this: false,
            },
        }),
        VerificationType::Array(dims, base) => {
            let mut cur = base;
            for _ in 0..dims {
                cur = ctx.types.alloc_array(cur, ctx.symtab.array_class);
            }
            cur
        }
        VerificationType::Top => ctx.symtab.object_type,
    }
}
