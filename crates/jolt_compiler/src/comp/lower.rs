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
//! Rust port of OpenJDK javac 25.0.3 `comp/Lower.java`.
//!
//! Performs final AST lowering before bytecode generation (`Gen`) and
//! serialization (`ClassWriter`):
//! - Flattens nested/local/anonymous `ClassDecl`s into `Vec<TreeId>` in javac's
//!   exact `translated` order and populates `NestHost`/`NestMembers`.
//! - Synthesizes `this$0`, `val$x` capture fields, synthetic constructor params
//!   and pre-`super()` field initializations, outer-`this`/captured-var rewrites,
//!   and `access$NNN` bridges for `Outer.super.m()` / cross-package protected access.
//! - Lowers `enum` classes (`$VALUES`, `$values()`, `values()`, `valueOf(String)`,
//!   `(String, int)` constructor params, enum switches with direct ordinal or
//!   `$SwitchMap$` synthetic helper class).
//! - Lowers `String` switches into two-stage `hashCode()` + `equals()` + index switch.
//! - Synthesizes `record` `ObjectMethods.bootstrap` `invokedynamic` bodies for
//!   `equals`/`hashCode`/`toString`, canonical/compact constructor field assignments,
//!   and accessor returns.
//! - Lowers enhanced `for` loops (array & `Iterable`), `try`-with-resources,
//!   `assert` (`$assertionsDisabled`), primitive `.class` (`Integer.TYPE`),
//!   varargs array packing, boxing/unboxing conversions, boxed compound assignments
//!   and `++`/`--` (saving unstable operands in temporaries), and multi-label switches.

use hashbrown::{HashMap, HashSet};

use crate::code::{
    BootstrapStaticArg, ClassSymData, Completer, ConstValue, DynamicMeta, Kind, MethodSymData,
    SymData, SymId, SymKind, TypeId, TypeKind, TypeTag, VarSymData, flags, types,
};
use crate::comp::env::EnvId;
use crate::comp::operators;
use crate::context::CompilerContext;
use crate::jvm::class_file::{REF_GETFIELD, REF_INVOKESTATIC};
use crate::tree::{
    AssignOp, BinaryOp, CaseKind, PolyKind, TreeId, TreeKind, TreeNode, UnaryOp, tree_info,
};
use crate::util::{NameId, Pos};

/// Entry point called by `JavaCompiler.desugar` (`Lower.translateTopLevelClass`).
pub(crate) fn translate_toplevel_class(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    _env: EnvId,
) -> Vec<TreeId> {
    let mut lower = Lower::new();
    lower.translate_top_level(ctx, tree)
}

/// Synthetic capture & outer-this metadata for an inner/local/anonymous class.
#[derive(Debug, Clone, Default)]
struct ClassCaptureInfo {
    /// `final Outer this$0` field (if non-static inner/local/anonymous class with enclosing instance).
    this_field: Option<SymId>,
    /// Enclosing class symbol that `this$0` points to.
    encl_class: Option<SymId>,
    /// Captured outer local variables `(orig_local_sym, val$x_field_sym)` in declaration order.
    captured_fields: Vec<(SymId, SymId)>,
    /// Lookup from `orig_local_sym` -> `val$x_field_sym`.
    captured_map: HashMap<SymId, SymId>,
}

/// Per-class state maintained while lowering a class body.
struct ClassLowerState {
    class_sym: SymId,
    capture: ClassCaptureInfo,
    assertions_disabled: Option<SymId>,
    access_counter: u32,
    access_methods: HashMap<(SymId, bool), SymId>,
    added_defs: Vec<TreeId>,
    /// Active constructor's synthetic `this$0` parameter (used directly inside constructors
    /// without marking the class's `this$0` field as used, matching `Lower.outerThisStack`).
    ctor_this_param: Option<SymId>,
    /// Constructors calling `super(...)` that need `this$0` initialization or null-check
    /// once we know whether the `this$0` field is actually stored:
    /// `(body_block, insert_idx, pos, this_param_sym)`.
    ctors_needing_outer_this: Vec<(TreeId, usize, Pos, SymId)>,
}

struct Lower {
    /// Final flattened list of lowered `ClassDecl`s in javac's `translated` order.
    translated: Vec<TreeId>,
    /// Outermost toplevel class symbol (the `NestHost` for Java 11+ nestmates).
    outermost_class: Option<SymId>,
    /// Enum constants in declaration order for enums defined within `outermost_class`
    /// (`Lower.enumNamesFor` / `CompileTimeEnumMapping`).
    enum_constants_map: HashMap<SymId, Vec<NameId>>,
    /// Synthetic `this$0` fields actually referenced outside constructors (`!NOOUTERTHIS`).
    used_this_fields: HashSet<SymId>,
    /// Source positions of local/anonymous classes entered into `trans_local` so
    /// `NestMembers` order matches javac's `Lower`-before-`LambdaToMethod` traversal.
    trans_local_pos: HashMap<SymId, Pos>,
    /// Stack of enclosing classes being lowered.
    class_stack: Vec<ClassLowerState>,
    /// Current method symbol (for owning synthetic locals).
    current_method: Option<SymId>,
    /// Synthetic `$SwitchMap$` helper class (lazy-created once per outermost class if needed).
    switch_map_class: Option<SwitchMapClass>,
    /// Counter for synthetic local variables.
    temp_counter: u32,
    /// Map from `EnhancedForLoop` `TreeId` -> lowered `ForLoop` `TreeId` for rewriting `break`/`continue` targets.
    target_remap: HashMap<TreeId, TreeId>,
    /// Pre-analyzed capture metadata indexed by inner/local/anon class symbol so `NewClass` sites
    /// know exact synthetic constructor arguments before/after visiting the class body.
    class_captures: HashMap<SymId, ClassCaptureInfo>,
    /// Current expected return type (for boxing/unboxing `return` expressions).
    current_return_type: Option<TypeId>,
    /// Stack of expected switch expression result types (for boxing/unboxing `yield` expressions).
    switch_expr_types: Vec<TypeId>,
}

struct SwitchMapEntry {
    enum_sym: SymId,
    map_field: SymId,
    pos: Pos,
    next_idx: i32,
    values: Vec<(SymId, i32)>,
}

struct SwitchMapClass {
    class_sym: SymId,
    class_tree: TreeId,
    /// Per-enum switch mapping entries in insertion order (`Lower.enumSwitchMap`).
    entries: Vec<SwitchMapEntry>,
}

impl Lower {
    fn new() -> Self {
        Self {
            translated: Vec::new(),
            outermost_class: None,
            enum_constants_map: HashMap::new(),
            used_this_fields: HashSet::new(),
            trans_local_pos: HashMap::new(),
            class_stack: Vec::new(),
            current_method: None,
            switch_map_class: None,
            temp_counter: 0,
            target_remap: HashMap::new(),
            class_captures: HashMap::new(),
            current_return_type: None,
            switch_expr_types: Vec::new(),
        }
    }

    fn collect_enum_constants(&mut self, ctx: &CompilerContext<'_>, tree: TreeId) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl {
                defs,
                sym: Some(csym),
                ..
            } => {
                if ctx.syms[csym].is_enum() && ctx.syms[csym].name != ctx.names.empty {
                    let mut names = Vec::new();
                    for &def in &defs {
                        if let TreeKind::VarDecl {
                            name,
                            sym: Some(vsym),
                            ..
                        } = ctx.trees[def].kind
                            && (ctx.syms[vsym].flags & flags::ENUM) != 0
                        {
                            names.push(name);
                        }
                    }
                    self.enum_constants_map.insert(csym, names);
                }
                for d in defs {
                    self.collect_enum_constants(ctx, d);
                }
            }
            TreeKind::ClassDecl { defs, .. } => {
                for d in defs {
                    self.collect_enum_constants(ctx, d);
                }
            }
            TreeKind::MethodDecl { body: Some(b), .. } => self.collect_enum_constants(ctx, b),
            TreeKind::Block { stats, .. } => {
                for s in stats {
                    self.collect_enum_constants(ctx, s);
                }
            }
            TreeKind::VarDecl { init: Some(e), .. } => self.collect_enum_constants(ctx, e),
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                self.collect_enum_constants(ctx, cond);
                self.collect_enum_constants(ctx, thenpart);
                if let Some(el) = elsepart {
                    self.collect_enum_constants(ctx, el);
                }
            }
            TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { cond, body } => {
                self.collect_enum_constants(ctx, cond);
                self.collect_enum_constants(ctx, body);
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                for i in init {
                    self.collect_enum_constants(ctx, i);
                }
                if let Some(c) = cond {
                    self.collect_enum_constants(ctx, c);
                }
                for s in step {
                    self.collect_enum_constants(ctx, s);
                }
                self.collect_enum_constants(ctx, body);
            }
            TreeKind::EnhancedForLoop { expr, body, .. } => {
                self.collect_enum_constants(ctx, expr);
                self.collect_enum_constants(ctx, body);
            }
            TreeKind::LabeledStatement { body, .. }
            | TreeKind::Synchronized { body, .. } => self.collect_enum_constants(ctx, body),
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                self.collect_enum_constants(ctx, selector);
                for c in cases {
                    self.collect_enum_constants(ctx, c);
                }
            }
            TreeKind::Case { stats, .. } => {
                for s in stats {
                    self.collect_enum_constants(ctx, s);
                }
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                for r in resources {
                    self.collect_enum_constants(ctx, r);
                }
                self.collect_enum_constants(ctx, body);
                for c in catchers {
                    self.collect_enum_constants(ctx, c);
                }
                if let Some(f) = finalizer {
                    self.collect_enum_constants(ctx, f);
                }
            }
            TreeKind::Catch { body, .. } => self.collect_enum_constants(ctx, body),
            TreeKind::Exec { expr }
            | TreeKind::Yield { value: expr, .. }
            | TreeKind::Throw { expr }
            | TreeKind::Parens { expr } => self.collect_enum_constants(ctx, expr),
            TreeKind::Return { expr: Some(e) } => self.collect_enum_constants(ctx, e),
            TreeKind::NewClass {
                encl,
                args,
                def,
                ..
            } => {
                if let Some(e) = encl {
                    self.collect_enum_constants(ctx, e);
                }
                for a in args {
                    self.collect_enum_constants(ctx, a);
                }
                if let Some(d) = def {
                    self.collect_enum_constants(ctx, d);
                }
            }
            TreeKind::Lambda { body, .. } => self.collect_enum_constants(ctx, body),
            TreeKind::Apply { meth, args, .. } => {
                self.collect_enum_constants(ctx, meth);
                for a in args {
                    self.collect_enum_constants(ctx, a);
                }
            }
            TreeKind::Assign { lhs, rhs } | TreeKind::AssignOp { lhs, rhs, .. } => {
                self.collect_enum_constants(ctx, lhs);
                self.collect_enum_constants(ctx, rhs);
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                self.collect_enum_constants(ctx, cond);
                self.collect_enum_constants(ctx, truepart);
                self.collect_enum_constants(ctx, falsepart);
            }
            _ => {}
        }
    }

    fn translate_top_level(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> Vec<TreeId> {
        if let TreeKind::ClassDecl { sym: Some(csym), .. } = ctx.trees[tree].kind {
            self.outermost_class = Some(csym);
        }
        self.collect_enum_constants(ctx, tree);
        let _ = self.lower_class_decl(ctx, tree);

        // Finalize synthetic `$SwitchMap$` helper class if any external enum switches needed it.
        // Matches `Lower.RuntimeEnumMapping.translate()`: each enum's `(VarDef, static Block)` is
        // prepended to `owner.defs` in insertion order, so the final order is reverse insertion
        // order with each field immediately followed by its static initializer block, all at `entry.pos`.
        if let Some(smc) = self.switch_map_class.take() {
            let sm_cls_sym = smc.class_sym;
            let int_ty = ctx.symtab.int_type;
            let int_arr = types::make_array_type(ctx, int_ty);
            let mut defs: Vec<TreeId> = Vec::new();
            for entry in smc.entries.into_iter().rev() {
                let pos = entry.pos;
                let enum_ty = types::erasure(ctx, ctx.syms[entry.enum_sym].ty);
                let enum_arr = types::make_array_type(ctx, enum_ty);
                let values_sym =
                    Self::lookup_method(ctx, enum_ty, ctx.names.values, &[], enum_arr, true);
                let enum_t = Self::make_type_tree(ctx, pos, enum_ty);
                let values_call = Self::make_call(ctx, pos, enum_t, values_sym, Vec::new());
                let len_sel = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(int_ty),
                    kind: TreeKind::Select {
                        selected: values_call,
                        name: ctx.names.length,
                        sym: Some(ctx.symtab.length_var),
                    },
                });
                let int_t = Self::make_type_tree(ctx, pos, int_ty);
                let new_int_arr = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(int_arr),
                    kind: TreeKind::NewArray {
                        elemtype: Some(int_t),
                        dims: vec![len_sel],
                        annotations: Vec::new(),
                        dim_annotations: Vec::new(),
                        elems: None,
                    },
                });
                let fdecl = Self::make_var_decl(ctx, pos, entry.map_field, Some(new_int_arr));
                defs.push(fdecl);

                if !entry.values.is_empty() {
                    let ord_sym =
                        Self::lookup_method(ctx, enum_ty, ctx.names.ordinal, &[], int_ty, false);
                    let mut stmts: Vec<TreeId> = Vec::with_capacity(entry.values.len());
                    for (const_sym, val) in entry.values {
                        let enum_t = Self::make_type_tree(ctx, pos, enum_ty);
                        let const_sel = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(enum_ty),
                            kind: TreeKind::Select {
                                selected: enum_t,
                                name: ctx.syms[const_sym].name,
                                sym: Some(const_sym),
                            },
                        });
                        let c_ord = Self::make_call(ctx, pos, const_sel, ord_sym, Vec::new());
                        let arr_ref = Self::make_ident(ctx, pos, entry.map_field);
                        let lhs = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(int_ty),
                            kind: TreeKind::Indexed {
                                indexed: arr_ref,
                                index: c_ord,
                            },
                        });
                        let val_lit = Self::make_int_lit(ctx, pos, val);
                        let asg = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(int_ty),
                            kind: TreeKind::Assign { lhs, rhs: val_lit },
                        });
                        let exec_asg =
                            ctx.trees.alloc(TreeNode::new(pos, TreeKind::Exec { expr: asg }));
                        let try_body = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: None,
                            kind: TreeKind::Block {
                                flags: 0,
                                stats: vec![exec_asg],
                                endpos: pos,
                            },
                        });
                        let ex_sym = ctx.syms.alloc(SymData {
                            kind: Kind::Var,
                            flags: flags::PARAMETER,
                            name: ctx.names.ex,
                            owner: Some(sm_cls_sym),
                            ty: ctx.symtab.no_such_field_error_type,
                            erasure_field: Some(ctx.symtab.no_such_field_error_type),
                            completer: Completer::None,
                            metadata: Default::default(),
                            detail: SymKind::Var(VarSymData {
                                pos,
                                ..Default::default()
                            }),
                        });
                        let ex_param = Self::make_var_decl(ctx, pos, ex_sym, None);
                        let catch_body = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: None,
                            kind: TreeKind::Block {
                                flags: 0,
                                stats: Vec::new(),
                                endpos: pos,
                            },
                        });
                        let catcher = ctx.trees.alloc(TreeNode::new(
                            pos,
                            TreeKind::Catch {
                                param: ex_param,
                                body: catch_body,
                            },
                        ));
                        let try_stmt = ctx.trees.alloc(TreeNode::new(
                            pos,
                            TreeKind::Try {
                                resources: Vec::new(),
                                body: try_body,
                                catchers: vec![catcher],
                                finalizer: None,
                                finally_can_complete_normally: false,
                            },
                        ));
                        stmts.push(try_stmt);
                    }
                    let sblock = ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: None,
                        kind: TreeKind::Block {
                            flags: flags::STATIC,
                            stats: stmts,
                            endpos: pos,
                        },
                    });
                    defs.push(sblock);
                }
            }
            if let TreeKind::ClassDecl {
                defs: ref mut ds, ..
            } = ctx.trees[smc.class_tree].kind
            {
                *ds = defs;
            }
            self.register_nest_member(ctx, smc.class_sym, ctx.trees[smc.class_tree].pos);
            self.translated.push(smc.class_tree);
        }

        std::mem::take(&mut self.translated)
    }

    fn current_class_sym(&self, ctx: &CompilerContext<'_>) -> SymId {
        self.class_stack
            .last()
            .map_or(ctx.symtab.no_symbol, |s| s.class_sym)
    }

    fn fresh_name(&mut self, ctx: &mut CompilerContext<'_>, prefix: &str) -> NameId {
        let id = self.temp_counter;
        self.temp_counter += 1;
        ctx.names.from_str(&format!("{prefix}${id}"))
    }

    fn register_nest_member(&mut self, ctx: &mut CompilerContext<'_>, member: SymId, pos: Pos) {
        let Some(host) = self.outermost_class else {
            return;
        };
        if member == host {
            return;
        }
        if let SymKind::Class(ref mut c) = ctx.syms[member].detail {
            c.nest_host = Some(host);
        }
        // Match `Lower.visitClassDef`: prepend directly/indirectly local classes (and synthetic
        // helper classes not entered in a class's `members_field`) onto their immediately
        // enclosing class's `trans_local` list so `ClassWriter.listNested` emits `NestMembers`
        // in exact javac order (descending source pos, matching `Lower` before `LambdaToMethod`).
        let owner = ctx.syms[member].owner;
        let in_owner_members = owner.is_some_and(|o| {
            ctx.syms[o].kind == Kind::Typ
                && match &ctx.syms[o].detail {
                    SymKind::Class(c) => c.members_field.is_some_and(|sc| {
                        ctx.scopes
                            .get_symbols_by_name(sc, ctx.syms[member].name)
                            .contains(&member)
                    }),
                    _ => false,
                }
        });
        if !in_owner_members {
            let mut cur = owner;
            let mut encl_cls = None;
            for _ in 0..64 {
                let Some(s) = cur else { break };
                if ctx.syms[s].kind == Kind::Typ {
                    encl_cls = Some(s);
                    break;
                }
                cur = ctx.syms[s].owner;
            }
            let target_encl = encl_cls.unwrap_or(host);
            self.trans_local_pos.insert(member, pos);
            if let SymKind::Class(ref mut ec) = ctx.syms[target_encl].detail {
                let tl = ec.trans_local.get_or_insert_with(Vec::new);
                if !tl.contains(&member) {
                    let insert_idx = tl
                        .iter()
                        .position(|s| self.trans_local_pos.get(s).copied().unwrap_or(0) <= pos)
                        .unwrap_or(tl.len());
                    tl.insert(insert_idx, member);
                }
            }
        }
    }

    // ========================================================================
    // AST & Symbol builders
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
        let ty = types::erasure(ctx, ctx.syms[sym].ty);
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
        let ty = types::erasure(ctx, ctx.syms[class_sym].ty);
        let this_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::FINAL | flags::HASINIT,
            name: ctx.names._this,
            owner: Some(class_sym),
            ty,
            erasure_field: Some(ty),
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
            ty: Some(ty),
            kind: TreeKind::Ident {
                name: ctx.names._this,
                sym: Some(this_sym),
            },
        })
    }

    fn make_int_lit(ctx: &mut CompilerContext<'_>, pos: Pos, val: i32) -> TreeId {
        let ty = ctx
            .types
            .alloc_const(ctx.symtab.int_type, ConstValue::Int(val));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::Literal {
                typetag: TypeTag::Int,
                value: Some(ConstValue::Int(val)),
            },
        })
    }

    fn make_byte_lit(ctx: &mut CompilerContext<'_>, pos: Pos, val: i32) -> TreeId {
        let ty = ctx
            .types
            .alloc_const(ctx.symtab.byte_type, ConstValue::Int(val));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::Literal {
                typetag: TypeTag::Byte,
                value: Some(ConstValue::Int(val)),
            },
        })
    }

    fn make_string_lit(ctx: &mut CompilerContext<'_>, pos: Pos, s: String) -> TreeId {
        let ty = ctx
            .types
            .alloc_const(ctx.symtab.string_type, ConstValue::String(s.clone()));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ty),
            kind: TreeKind::Literal {
                typetag: TypeTag::Class,
                value: Some(ConstValue::String(s)),
            },
        })
    }

    fn make_null_lit(ctx: &mut CompilerContext<'_>, pos: Pos) -> TreeId {
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ctx.symtab.bot_type),
            kind: TreeKind::Literal {
                typetag: TypeTag::Bot,
                value: None,
            },
        })
    }

    fn make_local_var(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        name: NameId,
        ty: TypeId,
        extra_flags: u64,
    ) -> SymId {
        let owner = self
            .current_method
            .unwrap_or_else(|| self.current_class_sym(ctx));
        ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::SYNTHETIC | extra_flags,
            name,
            owner: Some(owner),
            ty,
            erasure_field: Some(ty),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                pos,
                ..Default::default()
            }),
        })
    }

    fn make_var_decl(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        vsym: SymId,
        init: Option<TreeId>,
    ) -> TreeId {
        let vflags = ctx.syms[vsym].flags;
        let vty = types::erasure(ctx, ctx.syms[vsym].ty);
        let vname = ctx.syms[vsym].name;
        let mods = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Modifiers {
                flags: vflags,
                annotations: Vec::new(),
            },
        ));
        let vtype = Self::make_type_tree(ctx, pos, vty);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(vty),
            kind: TreeKind::VarDecl {
                mods,
                name: vname,
                nameexpr: None,
                vartype: Some(vtype),
                init,
                sym: Some(vsym),
            },
        })
    }

    fn make_binary(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        op: BinaryOp,
        lhs: TreeId,
        rhs: TreeId,
    ) -> TreeId {
        let lty = ctx.trees[lhs].ty.unwrap_or(ctx.symtab.int_type);
        let rty = ctx.trees[rhs].ty.unwrap_or(ctx.symtab.int_type);
        let op_sym = operators::resolve_binary(ctx, pos, op, lty, rty);
        let r_ty = types::return_type(ctx, ctx.syms[op_sym].ty);
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(r_ty),
            kind: TreeKind::Binary {
                op,
                lhs,
                rhs,
                operator: Some(op_sym),
            },
        })
    }

    fn make_unary(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        op: UnaryOp,
        arg: TreeId,
    ) -> TreeId {
        let aty = ctx.trees[arg].ty.unwrap_or(ctx.symtab.int_type);
        let op_sym = operators::resolve_unary(ctx, pos, op, aty);
        let r_ty = if op == UnaryOp::NullChk {
            aty
        } else {
            types::return_type(ctx, ctx.syms[op_sym].ty)
        };
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(r_ty),
            kind: TreeKind::Unary {
                op,
                arg,
                operator: Some(op_sym),
            },
        })
    }

    fn make_cast(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        expr: TreeId,
        target: TypeId,
    ) -> TreeId {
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
                    if p.len() == param_tys.len()
                        && p.iter()
                            .zip(param_tys.iter())
                            .all(|(&a, &b)| {
                                let ea = types::erasure(ctx, a);
                                let eb = types::erasure(ctx, b);
                                types::is_same_type(ctx, ea, eb)
                            })
                    {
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

    fn make_call(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        receiver: TreeId,
        msym: SymId,
        args: Vec<TreeId>,
    ) -> TreeId {
        let mty = types::erasure(ctx, ctx.syms[msym].ty);
        let rty = types::return_type(ctx, mty);
        let sel = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(mty),
            kind: TreeKind::Select {
                selected: receiver,
                name: ctx.syms[msym].name,
                sym: Some(msym),
            },
        });
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(rty),
            kind: TreeKind::Apply {
                typeargs: Vec::new(),
                meth: sel,
                args,
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        })
    }

    // ========================================================================
    // Boxing / Unboxing (`Lower.boxIfNeeded` / `unbox`)
    // ========================================================================

    fn unbox_method_name(ctx: &mut CompilerContext<'_>, tag: TypeTag) -> Option<NameId> {
        let s = match tag {
            TypeTag::Boolean => "booleanValue",
            TypeTag::Byte => "byteValue",
            TypeTag::Char => "charValue",
            TypeTag::Short => "shortValue",
            TypeTag::Int => "intValue",
            TypeTag::Long => "longValue",
            TypeTag::Float => "floatValue",
            TypeTag::Double => "doubleValue",
            _ => return None,
        };
        Some(ctx.names.from_str(s))
    }

    fn box_expr(&self, ctx: &mut CompilerContext<'_>, expr: TreeId, target_ref_ty: TypeId) -> TreeId {
        let Some(expr_ty) = ctx.trees[expr].ty else {
            return expr;
        };
        let tag = ctx.types[expr_ty].tag;
        if !tag.is_primitive() {
            return expr;
        }
        let Some(boxed_ty) = ctx.symtab.boxed_type(tag) else {
            return expr;
        };
        let pos = ctx.trees[expr].pos;
        let prim_ty = ctx.symtab.primitive_type(tag).unwrap_or(expr_ty);
        let value_of = Self::lookup_method(
            ctx,
            boxed_ty,
            ctx.names.value_of,
            &[prim_ty],
            boxed_ty,
            true,
        );
        let boxed_cls_tree = Self::make_type_tree(ctx, pos, boxed_ty);
        let boxed_call = Self::make_call(ctx, pos, boxed_cls_tree, value_of, vec![expr]);
        let _ = target_ref_ty;
        boxed_call
    }

    fn unbox_expr(&self, ctx: &mut CompilerContext<'_>, expr: TreeId, target_prim_ty: TypeId) -> TreeId {
        let Some(expr_ty) = ctx.trees[expr].ty else {
            return expr;
        };
        if types::is_primitive(ctx, expr_ty) {
            return expr;
        }
        let unboxed = types::unboxed_type(ctx, expr_ty);
        let prim_tag = if types::is_primitive(ctx, unboxed) {
            ctx.types[unboxed].tag
        } else {
            ctx.types[target_prim_ty].tag
        };
        let Some(boxed_ty) = ctx.symtab.boxed_type(prim_tag) else {
            return expr;
        };
        let Some(mname) = Self::unbox_method_name(ctx, prim_tag) else {
            return expr;
        };
        let pos = ctx.trees[expr].pos;
        let recv = if types::is_same_type(ctx, expr_ty, boxed_ty) {
            expr
        } else {
            Self::make_cast(ctx, pos, expr, boxed_ty)
        };
        let prim_ret = ctx.symtab.primitive_type(prim_tag).unwrap_or(target_prim_ty);
        let unbox_sym = Self::lookup_method(ctx, boxed_ty, mname, &[], prim_ret, false);
        Self::make_call(ctx, pos, recv, unbox_sym, Vec::new())
    }

    fn box_or_unbox(
        &self,
        ctx: &mut CompilerContext<'_>,
        expr: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let Some(target_ty) = target else {
            return expr;
        };
        let Some(expr_ty) = ctx.trees[expr].ty else {
            return expr;
        };
        if matches!(
            ctx.types[expr_ty].tag,
            TypeTag::None | TypeTag::Void | TypeTag::Error | TypeTag::Bot
        ) || matches!(
            ctx.types[target_ty].tag,
            TypeTag::None | TypeTag::Void | TypeTag::Error
        ) {
            return expr;
        }
        let expr_prim = types::is_primitive(ctx, expr_ty);
        let target_prim = types::is_primitive(ctx, target_ty);
        if expr_prim && !target_prim {
            self.box_expr(ctx, expr, target_ty)
        } else if !expr_prim && target_prim {
            self.unbox_expr(ctx, expr, target_ty)
        } else {
            expr
        }
    }

    // ========================================================================
    // Inner / Local / Anonymous Class Capture Analysis & `this$0` / `val$x`
    // ========================================================================

    fn needs_outer_this(ctx: &CompilerContext<'_>, csym: SymId) -> Option<SymId> {
        if (ctx.syms[csym].flags & (flags::STATIC | flags::INTERFACE | flags::ENUM | flags::RECORD | flags::NOOUTERTHIS)) != 0 {
            return None;
        }
        let owner = ctx.syms[csym].owner?;
        match ctx.syms[owner].kind {
            Kind::Typ => {
                if ctx.syms[owner].is_interface() {
                    None
                } else {
                    Some(owner)
                }
            }
            Kind::Mth | Kind::Var => {
                if ctx.syms[owner].is_static() {
                    return None;
                }
                // Walk up to enclosing class.
                let mut cur = ctx.syms[owner].owner;
                while let Some(s) = cur {
                    if matches!(ctx.syms[s].detail, SymKind::Class(_)) {
                        return Some(s);
                    }
                    cur = ctx.syms[s].owner;
                }
                None
            }
            _ => None,
        }
    }

    fn collect_free_vars(
        ctx: &CompilerContext<'_>,
        class_tree: TreeId,
        class_sym: SymId,
    ) -> Vec<SymId> {
        let mut declared: HashSet<SymId> = HashSet::new();
        let mut free_vars: Vec<SymId> = Vec::new();
        let mut seen: HashSet<SymId> = HashSet::new();
        Self::scan_free_vars(ctx, class_tree, class_sym, &mut declared, &mut free_vars, &mut seen);
        free_vars
    }

    fn scan_free_vars(
        ctx: &CompilerContext<'_>,
        tree: TreeId,
        class_sym: SymId,
        declared: &mut HashSet<SymId>,
        free_vars: &mut Vec<SymId>,
        seen: &mut HashSet<SymId>,
    ) {
        match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl { defs, .. } => {
                for d in defs {
                    Self::scan_free_vars(ctx, d, class_sym, declared, free_vars, seen);
                }
            }
            TreeKind::MethodDecl { params, body, .. } => {
                for p in params {
                    if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[p].kind {
                        declared.insert(s);
                    }
                }
                if let Some(b) = body {
                    Self::scan_free_vars(ctx, b, class_sym, declared, free_vars, seen);
                }
            }
            TreeKind::VarDecl { init, sym, .. } => {
                if let Some(s) = sym {
                    declared.insert(s);
                }
                if let Some(e) = init {
                    Self::scan_free_vars(ctx, e, class_sym, declared, free_vars, seen);
                }
            }
            TreeKind::Ident { sym: Some(s), .. } => {
                if ctx.syms[s].kind != Kind::Var {
                    return;
                }
                if let SymKind::Var(ref v) = ctx.syms[s].detail
                    && v.const_value.is_some()
                {
                    return;
                }
                let Some(owner) = ctx.syms[s].owner else {
                    return;
                };
                if matches!(ctx.syms[owner].kind, Kind::Mth | Kind::Var) {
                    // Check if `owner` is inside `class_sym`; if not, `s` is an outer captured local!
                    let mut inside = false;
                    let mut cur = Some(owner);
                    for _ in 0..32 {
                        let Some(c) = cur else { break };
                        if c == class_sym {
                            inside = true;
                            break;
                        }
                        cur = ctx.syms[c].owner;
                    }
                    if !inside && !declared.contains(&s) && seen.insert(s) {
                        free_vars.push(s);
                    }
                }
            }
            TreeKind::Block { stats, .. } => {
                for s in stats {
                    Self::scan_free_vars(ctx, s, class_sym, declared, free_vars, seen);
                }
            }
            TreeKind::DoWhileLoop { body, cond } | TreeKind::WhileLoop { cond, body } => {
                Self::scan_free_vars(ctx, cond, class_sym, declared, free_vars, seen);
                Self::scan_free_vars(ctx, body, class_sym, declared, free_vars, seen);
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                for i in init {
                    Self::scan_free_vars(ctx, i, class_sym, declared, free_vars, seen);
                }
                if let Some(c) = cond {
                    Self::scan_free_vars(ctx, c, class_sym, declared, free_vars, seen);
                }
                for s in step {
                    Self::scan_free_vars(ctx, s, class_sym, declared, free_vars, seen);
                }
                Self::scan_free_vars(ctx, body, class_sym, declared, free_vars, seen);
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[var].kind {
                    declared.insert(s);
                }
                Self::scan_free_vars(ctx, expr, class_sym, declared, free_vars, seen);
                Self::scan_free_vars(ctx, body, class_sym, declared, free_vars, seen);
            }
            TreeKind::LabeledStatement { body, .. }
            | TreeKind::Exec { expr: body }
            | TreeKind::Throw { expr: body }
            | TreeKind::Yield { value: body, .. }
            | TreeKind::Parens { expr: body }
            | TreeKind::Unary { arg: body, .. }
            | TreeKind::TypeCast { expr: body, .. }
            | TreeKind::InstanceOf { expr: body, .. }
            | TreeKind::Select { selected: body, .. } => {
                Self::scan_free_vars(ctx, body, class_sym, declared, free_vars, seen);
            }
            TreeKind::Return { expr } => {
                if let Some(e) = expr {
                    Self::scan_free_vars(ctx, e, class_sym, declared, free_vars, seen);
                }
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                Self::scan_free_vars(ctx, cond, class_sym, declared, free_vars, seen);
                Self::scan_free_vars(ctx, thenpart, class_sym, declared, free_vars, seen);
                if let Some(el) = elsepart {
                    Self::scan_free_vars(ctx, el, class_sym, declared, free_vars, seen);
                }
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                Self::scan_free_vars(ctx, cond, class_sym, declared, free_vars, seen);
                Self::scan_free_vars(ctx, truepart, class_sym, declared, free_vars, seen);
                Self::scan_free_vars(ctx, falsepart, class_sym, declared, free_vars, seen);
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
                Self::scan_free_vars(ctx, lhs, class_sym, declared, free_vars, seen);
                Self::scan_free_vars(ctx, rhs, class_sym, declared, free_vars, seen);
            }
            TreeKind::Assert { cond, detail } => {
                Self::scan_free_vars(ctx, cond, class_sym, declared, free_vars, seen);
                if let Some(d) = detail {
                    Self::scan_free_vars(ctx, d, class_sym, declared, free_vars, seen);
                }
            }
            TreeKind::Apply { meth, args, .. } => {
                Self::scan_free_vars(ctx, meth, class_sym, declared, free_vars, seen);
                for a in args {
                    Self::scan_free_vars(ctx, a, class_sym, declared, free_vars, seen);
                }
            }
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                if let Some(e) = encl {
                    Self::scan_free_vars(ctx, e, class_sym, declared, free_vars, seen);
                }
                for a in args {
                    Self::scan_free_vars(ctx, a, class_sym, declared, free_vars, seen);
                }
                if let Some(d) = def {
                    Self::scan_free_vars(ctx, d, class_sym, declared, free_vars, seen);
                }
            }
            TreeKind::NewArray { dims, elems, .. } => {
                for d in dims {
                    Self::scan_free_vars(ctx, d, class_sym, declared, free_vars, seen);
                }
                if let Some(el) = elems {
                    for e in el {
                        Self::scan_free_vars(ctx, e, class_sym, declared, free_vars, seen);
                    }
                }
            }
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                Self::scan_free_vars(ctx, selector, class_sym, declared, free_vars, seen);
                for c in cases {
                    if let TreeKind::Case {
                        labels,
                        guard,
                        stats,
                        ..
                    } = ctx.trees[c].kind.clone()
                    {
                        for l in labels {
                            if let TreeKind::ConstantCaseLabel { expr } = ctx.trees[l].kind {
                                Self::scan_free_vars(ctx, expr, class_sym, declared, free_vars, seen);
                            }
                        }
                        if let Some(g) = guard {
                            Self::scan_free_vars(ctx, g, class_sym, declared, free_vars, seen);
                        }
                        for s in stats {
                            Self::scan_free_vars(ctx, s, class_sym, declared, free_vars, seen);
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
                for r in resources {
                    Self::scan_free_vars(ctx, r, class_sym, declared, free_vars, seen);
                }
                Self::scan_free_vars(ctx, body, class_sym, declared, free_vars, seen);
                for c in catchers {
                    if let TreeKind::Catch { param, body: cb } = ctx.trees[c].kind {
                        if let TreeKind::VarDecl { sym: Some(s), .. } = ctx.trees[param].kind {
                            declared.insert(s);
                        }
                        Self::scan_free_vars(ctx, cb, class_sym, declared, free_vars, seen);
                    }
                }
                if let Some(f) = finalizer {
                    Self::scan_free_vars(ctx, f, class_sym, declared, free_vars, seen);
                }
            }
            TreeKind::LetExpr { defs, expr } => {
                for d in defs {
                    Self::scan_free_vars(ctx, d, class_sym, declared, free_vars, seen);
                }
                Self::scan_free_vars(ctx, expr, class_sym, declared, free_vars, seen);
            }
            _ => {}
        }
    }

    fn prepare_class_capture(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        class_tree: TreeId,
        class_sym: SymId,
    ) -> ClassCaptureInfo {
        if let Some(existing) = self.class_captures.get(&class_sym) {
            return existing.clone();
        }
        let pos = ctx.trees[class_tree].pos;
        let mut info = ClassCaptureInfo::default();

        if let Some(encl_cls) = Self::needs_outer_this(ctx, class_sym) {
            let encl_ty = types::erasure(ctx, ctx.syms[encl_cls].ty);
            let fname = ctx.names.from_str("this$0");
            let fsym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::FINAL | flags::SYNTHETIC,
                name: fname,
                owner: Some(class_sym),
                ty: encl_ty,
                erasure_field: Some(encl_ty),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos,
                    ..Default::default()
                }),
            });
            // Defer entering `this$0` into `members_field` until `lower_class_decl` confirms
            // whether `shouldEmitOuterThis` is true (JDK-8271623 unused `this$0` elimination).
            info.this_field = Some(fsym);
            info.encl_class = Some(encl_cls);
        }

        let is_local_or_anon = ctx.syms[class_sym]
            .owner
            .is_some_and(|o| matches!(ctx.syms[o].kind, Kind::Mth | Kind::Var));
        if is_local_or_anon {
            let free_vars = Self::collect_free_vars(ctx, class_tree, class_sym);
            for orig in free_vars {
                let vty = types::erasure(ctx, ctx.syms[orig].ty);
                let orig_name = ctx.names.as_str(ctx.syms[orig].name).to_owned();
                let fname = ctx.names.from_str(&format!("val${orig_name}"));
                let fsym = ctx.syms.alloc(SymData {
                    kind: Kind::Var,
                    flags: flags::FINAL | flags::SYNTHETIC | flags::LOCAL_CAPTURE_FIELD,
                    name: fname,
                    owner: Some(class_sym),
                    ty: vty,
                    erasure_field: Some(vty),
                    completer: Completer::None,
                    metadata: Default::default(),
                    detail: SymKind::Var(VarSymData {
                        pos,
                        ..Default::default()
                    }),
                });
                if let SymKind::Class(ref cdata) = ctx.syms[class_sym].detail
                    && let Some(sc) = cdata.members_field
                {
                    ctx.scopes.enter(sc, fname, fsym);
                }
                info.captured_fields.push((orig, fsym));
                info.captured_map.insert(orig, fsym);
            }
        }

        self.class_captures.insert(class_sym, info.clone());
        info
    }

    /// Build expression walking `this` -> `this.this$0` -> `this.this$0.this$0`... to reach `target_class`.
    fn make_outer_this(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        target_class: SymId,
    ) -> TreeId {
        let Some(cur_state) = self.class_stack.last() else {
            return Self::make_this(ctx, pos, target_class);
        };
        let mut cur_cls = cur_state.class_sym;
        let ctor_param = cur_state.ctor_this_param;
        let mut expr = Self::make_this(ctx, pos, cur_cls);
        let mut first_hop = true;
        for _ in 0..32 {
            if cur_cls == target_class || types::is_subclass(ctx, cur_cls, target_class) {
                return expr;
            }
            let cap = self
                .class_stack
                .iter()
                .rev()
                .find(|s| s.class_sym == cur_cls)
                .map(|s| s.capture.clone())
                .or_else(|| self.class_captures.get(&cur_cls).cloned());
            let Some(c) = cap else { break };
            let Some(this_field) = c.this_field else {
                break;
            };
            let Some(next_cls) = c.encl_class else { break };
            if first_hop && let Some(psym) = ctor_param {
                // Inside a constructor, access the `this$0` parameter directly without
                // forcing the class to emit a `this$0` field (`Lower.outerThisStack`).
                expr = Self::make_ident(ctx, pos, psym);
            } else {
                self.used_this_fields.insert(this_field);
                let fty = types::erasure(ctx, ctx.syms[this_field].ty);
                expr = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(fty),
                    kind: TreeKind::Select {
                        selected: expr,
                        name: ctx.syms[this_field].name,
                        sym: Some(this_field),
                    },
                });
            }
            first_hop = false;
            cur_cls = next_cls;
        }
        expr
    }

    // ========================================================================
    // `access$NNN` bridge synthesis (for `Outer.super.m()` / cross-pkg protected)
    // ========================================================================

    fn get_or_make_access_method(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        owner_cls: SymId,
        target_sym: SymId,
        is_super_call: bool,
    ) -> Option<SymId> {
        let state = self
            .class_stack
            .iter_mut()
            .rev()
            .find(|s| s.class_sym == owner_cls)?;
        if let Some(&existing) = state.access_methods.get(&(target_sym, is_super_call)) {
            return Some(existing);
        }
        let idx = state.access_counter;
        state.access_counter += 1;
        let aname = ctx.names.from_str(&format!("access${idx:03}"));

        let target_erased = types::erasure(ctx, ctx.syms[target_sym].ty);
        let is_static = ctx.syms[target_sym].is_static();
        let owner_ty = types::erasure(ctx, ctx.syms[owner_cls].ty);

        let mut arg_types = Vec::new();
        if !is_static {
            arg_types.push(owner_ty);
        }
        let orig_params = types::param_types(ctx, target_erased);
        arg_types.extend_from_slice(&orig_params);
        let ret_ty = types::return_type(ctx, target_erased);

        let mtype = ctx.types.alloc_method(
            arg_types.clone(),
            ret_ty,
            Vec::new(),
            ctx.symtab.method_class,
        );
        let mflags = flags::STATIC | flags::SYNTHETIC;
        let msym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: mflags,
            name: aname,
            owner: Some(owner_cls),
            ty: mtype,
            erasure_field: Some(mtype),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });

        let mut param_syms = Vec::new();
        let mut param_trees = Vec::new();
        for (i, &aty) in arg_types.iter().enumerate() {
            let pname = ctx.names.from_str(&format!("x${i}"));
            let psym = ctx.syms.alloc(SymData {
                kind: Kind::Var,
                flags: flags::PARAMETER | flags::SYNTHETIC,
                name: pname,
                owner: Some(msym),
                ty: aty,
                erasure_field: Some(aty),
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Var(VarSymData {
                    pos,
                    is_param: true,
                    ..Default::default()
                }),
            });
            param_syms.push(psym);
            param_trees.push(Self::make_var_decl(ctx, pos, psym, None));
        }
        if let SymKind::Method(ref mut m) = ctx.syms[msym].detail {
            m.params = param_syms.clone();
        }

        let (receiver, call_args): (TreeId, Vec<TreeId>) = if is_static {
            (
                Self::make_type_tree(ctx, pos, owner_ty),
                param_syms
                    .iter()
                    .map(|&p| Self::make_ident(ctx, pos, p))
                    .collect(),
            )
        } else {
            let recv = Self::make_ident(ctx, pos, param_syms[0]);
            let rest = param_syms[1..]
                .iter()
                .map(|&p| Self::make_ident(ctx, pos, p))
                .collect();
            (recv, rest)
        };

        let call = Self::make_call(ctx, pos, receiver, target_sym, call_args);
        let stat = if ctx.types[ret_ty].tag == TypeTag::Void {
            ctx.trees.alloc(TreeNode::new(pos, TreeKind::Exec { expr: call }))
        } else {
            ctx.trees
                .alloc(TreeNode::new(pos, TreeKind::Return { expr: Some(call) }))
        };
        let body = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![stat],
                endpos: pos,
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
                name: aname,
                restype: Some(restype),
                typarams: Vec::new(),
                recvparam: None,
                params: param_trees,
                thrown: Vec::new(),
                body: Some(body),
                default_value: None,
                sym: Some(msym),
            },
        });
        if let SymKind::Class(ref cdata) = ctx.syms[owner_cls].detail
            && let Some(sc) = cdata.members_field
        {
            ctx.scopes.enter(sc, aname, msym);
        }
        let state = self
            .class_stack
            .iter_mut()
            .rev()
            .find(|s| s.class_sym == owner_cls)?;
        state.access_methods.insert((target_sym, is_super_call), msym);
        state.added_defs.push(mdecl);
        Some(msym)
    }

    // ========================================================================
    // Enum synthesis (`$VALUES`, `$values()`, `values()`, `valueOf`, ctors)
    // ========================================================================

    fn synthetic_enum_name(ctx: &mut CompilerContext<'_>, csym: SymId, base: &str) -> NameId {
        let mut s = format!("${base}");
        loop {
            let candidate = ctx.names.from_str(&s);
            let clash = if let SymKind::Class(ref cdata) = ctx.syms[csym].detail
                && let Some(sc) = cdata.members_field
            {
                !ctx.scopes.get_symbols_by_name(sc, candidate).is_empty()
            } else {
                false
            };
            if !clash {
                return candidate;
            }
            s.push('$');
        }
    }

    fn synthesize_enum_members(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        csym: SymId,
        defs: &mut Vec<TreeId>,
    ) {
        let enum_ty = types::erasure(ctx, ctx.syms[csym].ty);
        let arr_ty = types::make_array_type(ctx, enum_ty);

        // Partition `defs` into enum constant declarations and other declarations (`Lower.visitEnumDef`),
        // injecting `(name, ordinal)` into each constant's `NewClass` initializer.
        let mut const_syms: Vec<SymId> = Vec::new();
        let mut enum_defs: Vec<TreeId> = Vec::new();
        let mut other_defs: Vec<TreeId> = Vec::new();
        for &def in defs.iter() {
            if let TreeKind::VarDecl {
                init,
                sym: Some(vsym),
                ..
            } = ctx.trees[def].kind
                && (ctx.syms[vsym].flags & flags::ENUM) != 0
            {
                let ordinal = const_syms.len() as i32;
                const_syms.push(vsym);
                if let Some(init_expr) = init
                    && let TreeKind::NewClass { args: ref nc_args, .. } = ctx.trees[init_expr].kind
                {
                    let already_injected = nc_args.len() >= 2
                        && matches!(
                            ctx.trees[nc_args[0]].kind,
                            TreeKind::Literal {
                                value: Some(ConstValue::String(_)),
                                ..
                            }
                        )
                        && matches!(
                            ctx.trees[nc_args[1]].kind,
                            TreeKind::Literal {
                                typetag: TypeTag::Int,
                                ..
                            }
                        );
                    if !already_injected {
                        let dpos = ctx.trees[def].pos;
                        let cname = ctx.names.as_str(ctx.syms[vsym].name).to_owned();
                        let name_lit = Self::make_string_lit(ctx, dpos, cname);
                        let ord_lit = Self::make_int_lit(ctx, dpos, ordinal);
                        if let TreeKind::NewClass {
                            args: ref mut nc_args,
                            ..
                        } = ctx.trees[init_expr].kind
                        {
                            nc_args.insert(0, ord_lit);
                            nc_args.insert(0, name_lit);
                        }
                    }
                }
                enum_defs.push(def);
            } else {
                other_defs.push(def);
            }
        }

        // 1. Synthesize `private static final E[] $VALUES` and `private static E[] $values()`
        //    with clash-free names matching `Lower.visitEnumDef`.
        let values_field_name = Self::synthetic_enum_name(ctx, csym, "VALUES");
        let values_field_flags = flags::PRIVATE | flags::STATIC | flags::FINAL | flags::SYNTHETIC;
        let values_field_sym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: values_field_flags,
            name: values_field_name,
            owner: Some(csym),
            ty: arr_ty,
            erasure_field: Some(arr_ty),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                pos,
                ..Default::default()
            }),
        });

        let values_helper_name = Self::synthetic_enum_name(ctx, csym, "values");
        let values_helper_mtype = ctx.types.alloc_method(
            Vec::new(),
            arr_ty,
            Vec::new(),
            ctx.symtab.method_class,
        );
        let values_helper_flags = flags::PRIVATE | flags::STATIC | flags::SYNTHETIC;
        let values_helper_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: values_helper_flags,
            name: values_helper_name,
            owner: Some(csym),
            ty: values_helper_mtype,
            erasure_field: Some(values_helper_mtype),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData::default()),
        });
        if let SymKind::Class(ref cdata) = ctx.syms[csym].detail
            && let Some(sc) = cdata.members_field
        {
            ctx.scopes.enter(sc, values_helper_name, values_helper_sym);
            ctx.scopes.enter(sc, values_field_name, values_field_sym);
        }
        let elem_trees: Vec<TreeId> = const_syms
            .iter()
            .map(|&s| Self::make_ident(ctx, pos, s))
            .collect();
        let elem_type_tree = Self::make_type_tree(ctx, pos, enum_ty);
        let new_arr = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(arr_ty),
            kind: TreeKind::NewArray {
                elemtype: Some(elem_type_tree),
                dims: Vec::new(),
                annotations: Vec::new(),
                dim_annotations: Vec::new(),
                elems: Some(elem_trees),
            },
        });
        let ret_arr = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Return {
                expr: Some(new_arr),
            },
        ));
        let vh_body = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![ret_arr],
                endpos: pos,
            },
        });
        let vh_mods = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Modifiers {
                flags: values_helper_flags,
                annotations: Vec::new(),
            },
        ));
        let vh_ret = Self::make_type_tree(ctx, pos, arr_ty);
        let vh_decl = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(values_helper_mtype),
            kind: TreeKind::MethodDecl {
                mods: vh_mods,
                name: values_helper_name,
                restype: Some(vh_ret),
                typarams: Vec::new(),
                recvparam: None,
                params: Vec::new(),
                thrown: Vec::new(),
                body: Some(vh_body),
                default_value: None,
                sym: Some(values_helper_sym),
            },
        });

        let enum_type_tree = Self::make_type_tree(ctx, pos, enum_ty);
        let vh_call = Self::make_call(ctx, pos, enum_type_tree, values_helper_sym, Vec::new());
        let values_field_decl = Self::make_var_decl(ctx, pos, values_field_sym, Some(vh_call));

        // Append `$values()` and `$VALUES` right after enum constants (before static initializers).
        enum_defs.push(vh_decl);
        enum_defs.push(values_field_decl);

        // 2. Ensure `values()` and `valueOf(String)` have bodies (and appear right after `$VALUES`).
        let mut has_values_body = false;
        let mut has_value_of_body = false;
        let mut values_decl: Option<TreeId> = None;
        let mut value_of_decl: Option<TreeId> = None;
        let mut filtered_other: Vec<TreeId> = Vec::with_capacity(other_defs.len());
        for def in other_defs {
            if let TreeKind::MethodDecl {
                name,
                params,
                body,
                sym: Some(_msym),
                ..
            } = ctx.trees[def].kind.clone()
            {
                if name == ctx.names.values && params.is_empty() {
                    has_values_body = true;
                    if body.is_none() {
                        let f_id = Self::make_ident(ctx, pos, values_field_sym);
                        let clone_call =
                            Self::make_call(ctx, pos, f_id, ctx.symtab.array_clone_method, Vec::new());
                        let cast_call = Self::make_cast(ctx, pos, clone_call, arr_ty);
                        let ret = ctx.trees.alloc(TreeNode::new(
                            pos,
                            TreeKind::Return {
                                expr: Some(cast_call),
                            },
                        ));
                        let blk = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: None,
                            kind: TreeKind::Block {
                                flags: 0,
                                stats: vec![ret],
                                endpos: pos,
                            },
                        });
                        if let TreeKind::MethodDecl {
                            body: ref mut bd, ..
                        } = ctx.trees[def].kind
                        {
                            *bd = Some(blk);
                        }
                    }
                    values_decl = Some(def);
                    continue;
                } else if name == ctx.names.value_of && params.len() == 1 {
                    has_value_of_body = true;
                    if body.is_none()
                        && let TreeKind::VarDecl {
                            sym: Some(psym), ..
                        } = ctx.trees[params[0]].kind
                    {
                        let blk = Self::make_enum_value_of_body(ctx, pos, enum_ty, psym);
                        if let TreeKind::MethodDecl {
                            body: ref mut bd, ..
                        } = ctx.trees[def].kind
                        {
                            *bd = Some(blk);
                        }
                    }
                    value_of_decl = Some(def);
                    continue;
                }
            }
            filtered_other.push(def);
        }

        // If `MemberEnter` added `values()` / `valueOf(String)` only to scope (not AST), synthesize their `MethodDecl`s.
        if !has_values_body
            && let SymKind::Class(ref cdata) = ctx.syms[csym].detail
            && let Some(sc) = cdata.members_field
            && let Some(vsym) = ctx
                .scopes
                .get_symbols_by_name(sc, ctx.names.values)
                .into_iter()
                .find(|&s| {
                    ctx.syms[s].kind == Kind::Mth
                        && types::param_types(ctx, ctx.syms[s].ty).is_empty()
                })
        {
            let f_id = Self::make_ident(ctx, pos, values_field_sym);
            let clone_call =
                Self::make_call(ctx, pos, f_id, ctx.symtab.array_clone_method, Vec::new());
            let cast_call = Self::make_cast(ctx, pos, clone_call, arr_ty);
            let ret = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Return {
                    expr: Some(cast_call),
                },
            ));
            let blk = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: vec![ret],
                    endpos: pos,
                },
            });
            let mods = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Modifiers {
                    flags: ctx.syms[vsym].flags,
                    annotations: Vec::new(),
                },
            ));
            let restype = Self::make_type_tree(ctx, pos, arr_ty);
            let md = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ctx.syms[vsym].ty),
                kind: TreeKind::MethodDecl {
                    mods,
                    name: ctx.names.values,
                    restype: Some(restype),
                    typarams: Vec::new(),
                    recvparam: None,
                    params: Vec::new(),
                    thrown: Vec::new(),
                    body: Some(blk),
                    default_value: None,
                    sym: Some(vsym),
                },
            });
            values_decl = Some(md);
        }

        if !has_value_of_body
            && let SymKind::Class(ref cdata) = ctx.syms[csym].detail
            && let Some(sc) = cdata.members_field
            && let Some(vosym) = ctx
                .scopes
                .get_symbols_by_name(sc, ctx.names.value_of)
                .into_iter()
                .find(|&s| {
                    ctx.syms[s].kind == Kind::Mth
                        && types::param_types(ctx, ctx.syms[s].ty).len() == 1
                })
        {
            let pname = ctx.names._name;
            let psym = match &ctx.syms[vosym].detail {
                SymKind::Method(m) if !m.params.is_empty() => m.params[0],
                _ => {
                    let p = ctx.syms.alloc(SymData {
                        kind: Kind::Var,
                        flags: flags::PARAMETER | flags::MANDATED,
                        name: pname,
                        owner: Some(vosym),
                        ty: ctx.symtab.string_type,
                        erasure_field: Some(ctx.symtab.string_type),
                        completer: Completer::None,
                        metadata: Default::default(),
                        detail: SymKind::Var(VarSymData {
                            pos,
                            is_param: true,
                            ..Default::default()
                        }),
                    });
                    if let SymKind::Method(ref mut m) = ctx.syms[vosym].detail {
                        m.params = vec![p];
                    }
                    p
                }
            };
            let blk = Self::make_enum_value_of_body(ctx, pos, enum_ty, psym);
            let pdecl = Self::make_var_decl(ctx, pos, psym, None);
            let mods = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Modifiers {
                    flags: ctx.syms[vosym].flags,
                    annotations: Vec::new(),
                },
            ));
            let restype = Self::make_type_tree(ctx, pos, enum_ty);
            let md = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ctx.syms[vosym].ty),
                kind: TreeKind::MethodDecl {
                    mods,
                    name: ctx.names.value_of,
                    restype: Some(restype),
                    typarams: Vec::new(),
                    recvparam: None,
                    params: vec![pdecl],
                    thrown: Vec::new(),
                    body: Some(blk),
                    default_value: None,
                    sym: Some(vosym),
                },
            });
            value_of_decl = Some(md);
        }

        if let Some(vd) = values_decl {
            enum_defs.push(vd);
        }
        if let Some(vod) = value_of_decl {
            enum_defs.push(vod);
        }
        enum_defs.extend(filtered_other);
        *defs = enum_defs;
    }

    fn make_enum_value_of_body(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        enum_ty: TypeId,
        name_param: SymId,
    ) -> TreeId {
        let enum_t = Self::make_type_tree(ctx, pos, enum_ty);
        let enum_cls_lit = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ctx.symtab.class_type),
            kind: TreeKind::Select {
                selected: enum_t,
                name: ctx.names._class,
                sym: None,
            },
        });
        let name_ident = Self::make_ident(ctx, pos, name_param);
        let enum_value_of = Self::lookup_method(
            ctx,
            ctx.symtab.enum_type,
            ctx.names.value_of,
            &[ctx.symtab.class_type, ctx.symtab.string_type],
            ctx.symtab.enum_type,
            true,
        );
        let enum_base_t = Self::make_type_tree(ctx, pos, ctx.symtab.enum_type);
        let call = Self::make_call(
            ctx,
            pos,
            enum_base_t,
            enum_value_of,
            vec![enum_cls_lit, name_ident],
        );
        let cast_call = Self::make_cast(ctx, pos, call, enum_ty);
        let ret = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Return {
                expr: Some(cast_call),
            },
        ));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![ret],
                endpos: pos,
            },
        })
    }

    // ========================================================================
    // Record synthesis (`ObjectMethods.bootstrap`, accessors, canonical ctor)
    // ========================================================================

    fn synthesize_record_members(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        csym: SymId,
        defs: &mut Vec<TreeId>,
    ) {
        let rec_ty = types::erasure(ctx, ctx.syms[csym].ty);
        let components = match &ctx.syms[csym].detail {
            SymKind::Class(c) => c.record_components.clone(),
            _ => Vec::new(),
        };
        let member_scope = match &ctx.syms[csym].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        };

        // Find backing fields corresponding to record components.
        let mut comp_fields: Vec<(SymId, SymId)> = Vec::new();
        for &rc in &components {
            let rc_name = ctx.syms[rc].name;
            let field_sym = member_scope
                .and_then(|sc| {
                    ctx.scopes
                        .get_symbols_by_name(sc, rc_name)
                        .into_iter()
                        .find(|&s| ctx.syms[s].kind == Kind::Var && !ctx.syms[s].is_static())
                })
                .unwrap_or(rc);
            comp_fields.push((rc, field_sym));
        }

        // Synthesize `MethodDecl` trees for `GENERATED_MEMBER` record methods (`toString`,
        // `hashCode`, `equals`, component accessors) that `TypeEnter` entered into `members_field`
        // without adding a `MethodDecl` to `ClassDecl.defs`.
        let mut existing_msyms: HashSet<SymId> = HashSet::new();
        for &def in defs.iter() {
            if let TreeKind::MethodDecl { sym: Some(msym), .. } = ctx.trees[def].kind {
                existing_msyms.insert(msym);
            }
        }
        if let Some(sc) = member_scope {
            let scope_syms = ctx.scopes.local_symbols(sc);
            for msym in scope_syms {
                if ctx.syms[msym].kind != Kind::Mth
                    || (ctx.syms[msym].flags & flags::GENERATED_MEMBER) == 0
                    || existing_msyms.contains(&msym)
                {
                    continue;
                }
                let mname = ctx.syms[msym].name;
                let mty = ctx.syms[msym].ty;
                let erased_mty = types::erasure(ctx, mty);
                let ret_ty = types::return_type(ctx, erased_mty);
                let mparams = match &ctx.syms[msym].detail {
                    SymKind::Method(m) => m.params.clone(),
                    _ => Vec::new(),
                };
                let param_decls: Vec<TreeId> = mparams
                    .iter()
                    .map(|&psym| Self::make_var_decl(ctx, pos, psym, None))
                    .collect();
                let mods = ctx.trees.alloc(TreeNode::new(
                    pos,
                    TreeKind::Modifiers {
                        flags: ctx.syms[msym].flags,
                        annotations: Vec::new(),
                    },
                ));
                let restype = Self::make_type_tree(ctx, pos, ret_ty);
                let mdecl = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(mty),
                    kind: TreeKind::MethodDecl {
                        mods,
                        name: mname,
                        restype: Some(restype),
                        typarams: Vec::new(),
                        recvparam: None,
                        params: param_decls,
                        thrown: Vec::new(),
                        body: None,
                        default_value: None,
                        sym: Some(msym),
                    },
                });
                defs.push(mdecl);
                existing_msyms.insert(msym);
            }
        }

        // Complete implicit accessor bodies, compact constructor assignments, and ObjectMethods bodies.
        for &def in defs.iter() {
            let TreeKind::MethodDecl {
                name,
                params,
                body,
                sym: Some(msym),
                ..
            } = ctx.trees[def].kind.clone()
            else {
                continue;
            };

            let is_generated = (ctx.syms[msym].flags & flags::GENERATED_MEMBER) != 0;

            // Compact record constructor: append `this.c = c;` for every component.
            if name == ctx.names.init
                && (ctx.syms[msym].flags & flags::COMPACT_RECORD_CONSTRUCTOR) != 0
                && let Some(b) = body
            {
                let mut assigns = Vec::new();
                for ((_, fsym), &ptree) in comp_fields.iter().zip(params.iter()) {
                    if let TreeKind::VarDecl { sym: Some(psym), .. } = ctx.trees[ptree].kind {
                        let fty = types::erasure(ctx, ctx.syms[*fsym].ty);
                        let this_expr = Self::make_this(ctx, pos, csym);
                        let lhs = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(fty),
                            kind: TreeKind::Select {
                                selected: this_expr,
                                name: ctx.syms[*fsym].name,
                                sym: Some(*fsym),
                            },
                        });
                        let rhs = Self::make_ident(ctx, pos, psym);
                        let asg = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(fty),
                            kind: TreeKind::Assign { lhs, rhs },
                        });
                        assigns.push(ctx.trees.alloc(TreeNode::new(pos, TreeKind::Exec { expr: asg })));
                    }
                }
                if let TreeKind::Block {
                    stats: ref mut ss, ..
                } = ctx.trees[b].kind
                {
                    ss.extend(assigns);
                }
                continue;
            }

            // Generated canonical constructor with empty/missing body.
            if name == ctx.names.init && is_generated && body.is_none() {
                let mut stats = Vec::new();
                // `super();`
                let rec_ctor = Self::lookup_method(
                    ctx,
                    ctx.symtab.record_type,
                    ctx.names.init,
                    &[],
                    ctx.symtab.void_type,
                    false,
                );
                let super_id = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ctx.syms[rec_ctor].ty),
                    kind: TreeKind::Ident {
                        name: ctx.names._super,
                        sym: Some(rec_ctor),
                    },
                });
                let super_call = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ctx.symtab.void_type),
                    kind: TreeKind::Apply {
                        typeargs: Vec::new(),
                        meth: super_id,
                        args: Vec::new(),
                        varargs_element: None,
                        poly_kind: PolyKind::Standalone,
                    },
                });
                stats.push(ctx.trees.alloc(TreeNode::new(pos, TreeKind::Exec { expr: super_call })));
                for ((_, fsym), &ptree) in comp_fields.iter().zip(params.iter()) {
                    if let TreeKind::VarDecl { sym: Some(psym), .. } = ctx.trees[ptree].kind {
                        let fty = types::erasure(ctx, ctx.syms[*fsym].ty);
                        let this_expr = Self::make_this(ctx, pos, csym);
                        let lhs = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(fty),
                            kind: TreeKind::Select {
                                selected: this_expr,
                                name: ctx.syms[*fsym].name,
                                sym: Some(*fsym),
                            },
                        });
                        let rhs = Self::make_ident(ctx, pos, psym);
                        let asg = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(fty),
                            kind: TreeKind::Assign { lhs, rhs },
                        });
                        stats.push(ctx.trees.alloc(TreeNode::new(pos, TreeKind::Exec { expr: asg })));
                    }
                }
                let blk = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: None,
                    kind: TreeKind::Block {
                        flags: 0,
                        stats,
                        endpos: pos,
                    },
                });
                if let TreeKind::MethodDecl {
                    body: ref mut bd, ..
                } = ctx.trees[def].kind
                {
                    *bd = Some(blk);
                }
                continue;
            }

            // Generated `equals` / `hashCode` / `toString` -> `ObjectMethods.bootstrap` invokedynamic!
            if is_generated
                && body.is_none()
                && ((name == ctx.names.equals && params.len() == 1)
                    || (name == ctx.names.hash_code && params.is_empty())
                    || (name == ctx.names.to_string && params.is_empty()))
            {
                let blk = self.make_record_object_method_body(
                    ctx,
                    pos,
                    csym,
                    rec_ty,
                    msym,
                    &params,
                    &comp_fields,
                );
                if let TreeKind::MethodDecl {
                    body: ref mut bd, ..
                } = ctx.trees[def].kind
                {
                    *bd = Some(blk);
                }
                continue;
            }

            // Generated component accessor -> `return this.comp;`
            if is_generated && body.is_none() && params.is_empty() {
                if let Some(&(_, fsym)) = comp_fields
                    .iter()
                    .find(|&&(rc, _)| ctx.syms[rc].name == name)
                {
                    let fty = types::erasure(ctx, ctx.syms[fsym].ty);
                    let this_expr = Self::make_this(ctx, pos, csym);
                    let sel = ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: Some(fty),
                        kind: TreeKind::Select {
                            selected: this_expr,
                            name: ctx.syms[fsym].name,
                            sym: Some(fsym),
                        },
                    });
                    let ret = ctx.trees.alloc(TreeNode::new(
                        pos,
                        TreeKind::Return { expr: Some(sel) },
                    ));
                    let blk = ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: None,
                        kind: TreeKind::Block {
                            flags: 0,
                            stats: vec![ret],
                            endpos: pos,
                        },
                    });
                    if let TreeKind::MethodDecl {
                        body: ref mut bd, ..
                    } = ctx.trees[def].kind
                    {
                        *bd = Some(blk);
                    }
                }
            }
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn make_record_object_method_body(
        &self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        csym: SymId,
        rec_ty: TypeId,
        msym: SymId,
        params: &[TreeId],
        comp_fields: &[(SymId, SymId)],
    ) -> TreeId {
        let mname = ctx.syms[msym].name;
        let is_equals = mname == ctx.names.equals;

        let td_name = ctx.names.from_str("java.lang.invoke.TypeDescriptor");
        let td_sym = ctx.symtab.enter_class(
            ctx.symtab.java_base,
            td_name,
            &mut ctx.names,
            &mut ctx.types,
            &mut ctx.syms,
            &mut ctx.scopes,
        );
        let td_ty = ctx.syms[td_sym].ty;
        let mh_arr = types::make_array_type(ctx, ctx.symtab.method_handle_type);
        let bsm = Self::lookup_method(
            ctx,
            ctx.symtab.object_methods_type,
            ctx.names.bootstrap,
            &[
                ctx.symtab.method_handles_lookup_type,
                ctx.symtab.string_type,
                td_ty,
                ctx.symtab.class_type,
                ctx.symtab.string_type,
                mh_arr,
            ],
            ctx.symtab.object_type,
            true,
        );

        let names_str: String = comp_fields
            .iter()
            .map(|&(rc, _)| ctx.names.as_str(ctx.syms[rc].name))
            .collect::<Vec<_>>()
            .join(";");
        let mut static_args = vec![
            BootstrapStaticArg::Class(rec_ty),
            BootstrapStaticArg::Const(ConstValue::String(names_str)),
        ];
        for &(_, fsym) in comp_fields {
            static_args.push(BootstrapStaticArg::MethodHandle {
                kind: REF_GETFIELD,
                sym: fsym,
            });
        }

        let erased_mty = types::erasure(ctx, ctx.syms[msym].ty);
        let ret_ty = types::return_type(ctx, erased_mty);
        let (indy_arg_types, call_args) = if is_equals {
            let other_sym = params.first().and_then(|&p| match ctx.trees[p].kind {
                TreeKind::VarDecl { sym, .. } => sym,
                _ => None,
            });
            let other_expr = other_sym
                .map(|s| Self::make_ident(ctx, pos, s))
                .unwrap_or_else(|| Self::make_null_lit(ctx, pos));
            (
                vec![rec_ty, ctx.symtab.object_type],
                vec![Self::make_this(ctx, pos, csym), other_expr],
            )
        } else {
            (vec![rec_ty], vec![Self::make_this(ctx, pos, csym)])
        };

        let indy_type = ctx.types.alloc_method(
            indy_arg_types,
            ret_ty,
            Vec::new(),
            ctx.symtab.method_class,
        );
        let dyn_sym = ctx.syms.alloc(SymData {
            kind: Kind::Mth,
            flags: flags::PUBLIC | flags::STATIC | flags::SYNTHETIC,
            name: mname,
            owner: Some(ctx.symtab.no_symbol),
            ty: indy_type,
            erasure_field: Some(indy_type),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Method(MethodSymData {
                dynamic: Some(DynamicMeta {
                    bsm,
                    bsm_kind: REF_INVOKESTATIC,
                    static_args,
                }),
                ..Default::default()
            }),
        });

        let om_tree = Self::make_type_tree(ctx, pos, ctx.symtab.object_methods_type);
        let sel = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(indy_type),
            kind: TreeKind::Select {
                selected: om_tree,
                name: mname,
                sym: Some(dyn_sym),
            },
        });
        let call = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ret_ty),
            kind: TreeKind::Apply {
                typeargs: Vec::new(),
                meth: sel,
                args: call_args,
                varargs_element: None,
                poly_kind: PolyKind::Standalone,
            },
        });
        let ret = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Return { expr: Some(call) },
        ));
        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![ret],
                endpos: pos,
            },
        })
    }

    // ========================================================================
    // `$assertionsDisabled` synthesis (`Lower.assertFlagTest`)
    // ========================================================================

    fn get_or_make_assertions_disabled(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
    ) -> SymId {
        if let Some(existing) = self.class_stack.last().and_then(|s| s.assertions_disabled) {
            return existing;
        }
        let csym = self.current_class_sym(ctx);
        let toplevel_cls = self.outermost_class.unwrap_or(csym);
        let toplevel_ty = types::erasure(ctx, ctx.syms[toplevel_cls].ty);

        let fname = ctx.names.from_str("$assertionsDisabled");
        let fflags = flags::STATIC | flags::FINAL | flags::SYNTHETIC;
        let fsym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: fflags,
            name: fname,
            owner: Some(csym),
            ty: ctx.symtab.boolean_type,
            erasure_field: Some(ctx.symtab.boolean_type),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                pos,
                ..Default::default()
            }),
        });
        if let SymKind::Class(ref cdata) = ctx.syms[csym].detail
            && let Some(sc) = cdata.members_field
        {
            ctx.scopes.enter(sc, fname, fsym);
        }

        // `!TopLevel.class.desiredAssertionStatus()`
        let top_tree = Self::make_type_tree(ctx, pos, toplevel_ty);
        let cls_lit = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(ctx.symtab.class_type),
            kind: TreeKind::Select {
                selected: top_tree,
                name: ctx.names._class,
                sym: None,
            },
        });
        let das_sym = Self::lookup_method(
            ctx,
            ctx.symtab.class_type,
            ctx.names.desired_assertion_status,
            &[],
            ctx.symtab.boolean_type,
            false,
        );
        let das_call = Self::make_call(ctx, pos, cls_lit, das_sym, Vec::new());
        let not_das = Self::make_unary(ctx, pos, UnaryOp::Not, das_call);
        let fdecl = Self::make_var_decl(ctx, pos, fsym, Some(not_das));

        if let Some(state) = self.class_stack.last_mut() {
            state.assertions_disabled = Some(fsym);
            state.added_defs.push(fdecl);
        }
        fsym
    }

    // ========================================================================
    // String `switch` lowering (`Lower.visitStringSwitch`)
    // ========================================================================

    fn java_string_hash_code(s: &str) -> i32 {
        let mut h: i32 = 0;
        for u in s.encode_utf16() {
            h = h.wrapping_mul(31).wrapping_add(i32::from(u));
        }
        h
    }

    fn lower_string_switch(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        selector: TreeId,
        cases: Vec<TreeId>,
        is_expr: bool,
    ) -> TreeId {
        let pos = ctx.trees[tree].pos;
        let str_ty = ctx.symtab.string_type;
        let int_ty = ctx.symtab.int_type;
        let byte_ty = ctx.symtab.byte_type;
        let bool_ty = ctx.symtab.boolean_type;

        let s_name = self.fresh_name(ctx, "s");
        let s_sym = self.make_local_var(ctx, pos, s_name, str_ty, 0);
        let s_decl = Self::make_var_decl(ctx, pos, s_sym, Some(selector));

        let idx_name = self.fresh_name(ctx, "tmp");
        let idx_sym = self.make_local_var(ctx, pos, idx_name, byte_ty, 0);
        let neg_one = Self::make_byte_lit(ctx, pos, -1);
        let idx_decl = Self::make_var_decl(ctx, pos, idx_sym, Some(neg_one));

        // Group all string case literals by their Java `hashCode()`.
        let mut hash_buckets: Vec<(i32, Vec<(String, i32)>)> = Vec::new();
        let mut bucket_pos: HashMap<i32, usize> = HashMap::new();
        let mut next_case_idx: i32 = 0;
        let mut second_cases: Vec<TreeId> = Vec::new();

        for case_tree in cases {
            let cpos = ctx.trees[case_tree].pos;
            let (case_kind, labels, stats, completes_normally) =
                match ctx.trees[case_tree].kind.clone() {
                    TreeKind::Case {
                        case_kind,
                        labels,
                        stats,
                        completes_normally,
                        ..
                    } => (case_kind, labels, stats, completes_normally),
                    _ => continue,
                };
            let mut body_stats = stats;
            if !is_expr && case_kind == CaseKind::Rule {
                let brk = ctx.trees.alloc(TreeNode::new(
                    cpos,
                    TreeKind::Break {
                        label: None,
                        target: Some(tree),
                    },
                ));
                body_stats.push(brk);
            }

            let mut new_labels: Vec<TreeId> = Vec::new();
            for lbl in labels {
                match ctx.trees[lbl].kind {
                    TreeKind::DefaultCaseLabel => {
                        new_labels.push(lbl);
                    }
                    TreeKind::ConstantCaseLabel { expr } => {
                        let s_val = ctx.trees[expr]
                            .ty
                            .and_then(|t| ctx.types[t].metadata.const_value.clone())
                            .or_else(|| match &ctx.trees[expr].kind {
                                TreeKind::Literal { value, .. } => value.clone(),
                                _ => None,
                            })
                            .and_then(|cv| match cv {
                                ConstValue::String(s) => Some(s),
                                _ => None,
                            })
                            .unwrap_or_default();
                        let h = Self::java_string_hash_code(&s_val);
                        let cidx = next_case_idx;
                        next_case_idx += 1;
                        let bi = *bucket_pos.entry(h).or_insert_with(|| {
                            let i = hash_buckets.len();
                            hash_buckets.push((h, Vec::new()));
                            i
                        });
                        hash_buckets[bi].1.push((s_val, cidx));
                        let lit = Self::make_int_lit(ctx, cpos, cidx);
                        let clbl = ctx.trees.alloc(TreeNode::new(
                            cpos,
                            TreeKind::ConstantCaseLabel { expr: lit },
                        ));
                        new_labels.push(clbl);
                    }
                    _ => {}
                }
            }

            // Flatten multi-label cases so `Gen.handle_switch` gets 1 label per `Case`.
            let last_li = new_labels.len().saturating_sub(1);
            for (li, lbl) in new_labels.into_iter().enumerate() {
                let cstats = if li == last_li {
                    std::mem::take(&mut body_stats)
                } else {
                    Vec::new()
                };
                second_cases.push(ctx.trees.alloc(TreeNode::new(
                    cpos,
                    TreeKind::Case {
                        case_kind: CaseKind::Statement,
                        labels: vec![lbl],
                        guard: None,
                        stats: cstats,
                        completes_normally: li != last_li || completes_normally,
                    },
                )));
            }
        }

        // First switch: `switch (s$.hashCode()) { case H: if (s$.equals("...")) { tmp$ = idx; } ... break; }`
        let hash_sym = Self::lookup_method(ctx, str_ty, ctx.names.hash_code, &[], int_ty, false);
        let eq_sym = Self::lookup_method(
            ctx,
            str_ty,
            ctx.names.equals,
            &[ctx.symtab.object_type],
            bool_ty,
            false,
        );
        let s_id = Self::make_ident(ctx, pos, s_sym);
        let hash_call = Self::make_call(ctx, pos, s_id, hash_sym, Vec::new());

        let first_switch = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Switch {
                selector: hash_call,
                cases: Vec::new(),
                has_total_pattern: false,
                pattern_switch: false,
            },
        ));

        let mut first_cases: Vec<TreeId> = Vec::with_capacity(hash_buckets.len());
        for (h, entries) in hash_buckets {
            let mut else_chain: Option<TreeId> = None;
            for (lit_str, cidx) in entries.into_iter().rev() {
                let s_id2 = Self::make_ident(ctx, pos, s_sym);
                let lit_arg = Self::make_string_lit(ctx, pos, lit_str);
                let eq_call = Self::make_call(ctx, pos, s_id2, eq_sym, vec![lit_arg]);
                let idx_lhs = Self::make_ident(ctx, pos, idx_sym);
                let idx_rhs = Self::make_byte_lit(ctx, pos, cidx);
                let asg = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(byte_ty),
                    kind: TreeKind::Assign {
                        lhs: idx_lhs,
                        rhs: idx_rhs,
                    },
                });
                let asg_stmt = ctx.trees.alloc(TreeNode::new(pos, TreeKind::Exec { expr: asg }));
                let then_blk = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: None,
                    kind: TreeKind::Block {
                        flags: 0,
                        stats: vec![asg_stmt],
                        endpos: pos,
                    },
                });
                else_chain = Some(ctx.trees.alloc(TreeNode::new(
                    pos,
                    TreeKind::If {
                        cond: eq_call,
                        thenpart: then_blk,
                        elsepart: else_chain,
                    },
                )));
            }
            let brk = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Break {
                    label: None,
                    target: Some(first_switch),
                },
            ));
            let mut cstats = Vec::new();
            if let Some(if_tree) = else_chain {
                cstats.push(if_tree);
            }
            cstats.push(brk);
            let hlit = Self::make_int_lit(ctx, pos, h);
            let hlbl = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::ConstantCaseLabel { expr: hlit },
            ));
            first_cases.push(ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Case {
                    case_kind: CaseKind::Statement,
                    labels: vec![hlbl],
                    guard: None,
                    stats: cstats,
                    completes_normally: false,
                },
            )));
        }
        if let TreeKind::Switch {
            cases: ref mut cs, ..
        } = ctx.trees[first_switch].kind
        {
            *cs = first_cases;
        }

        // Second switch on `idx_sym`:
        let idx_ident = Self::make_ident(ctx, pos, idx_sym);
        match &mut ctx.trees[tree].kind {
            TreeKind::Switch {
                selector: s,
                cases: cs,
                ..
            }
            | TreeKind::SwitchExpression {
                selector: s,
                cases: cs,
                ..
            } => {
                *s = idx_ident;
                *cs = second_cases;
            }
            _ => {}
        }

        if is_expr {
            let ty = ctx.trees[tree].ty;
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty,
                kind: TreeKind::LetExpr {
                    defs: vec![s_decl, idx_decl, first_switch],
                    expr: tree,
                },
            })
        } else {
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: vec![s_decl, idx_decl, first_switch, tree],
                    endpos: pos,
                },
            })
        }
    }

    // ========================================================================
    // Enum `switch` lowering (direct ordinal vs `$SwitchMap$` synthetic class)
    // ========================================================================

    fn get_or_make_switch_map_field(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        enum_sym: SymId,
    ) -> (SymId, usize) {
        let host = self
            .outermost_class
            .unwrap_or_else(|| self.current_class_sym(ctx));
        if self.switch_map_class.is_none() {
            let host_flat = ctx.names.as_str(types::flat_name(ctx, host)).to_owned();
            let sm_flat = ctx.names.from_str(&format!("{host_flat}$1"));
            let sm_sym = ctx.syms.alloc(SymData {
                kind: Kind::Typ,
                // Matches `Lower.makeEmptyClass(STATIC | SYNTHETIC, owner)`.
                flags: flags::STATIC | flags::SYNTHETIC,
                name: ctx.names.empty,
                owner: Some(host),
                ty: ctx.symtab.no_type,
                erasure_field: None,
                completer: Completer::None,
                metadata: Default::default(),
                detail: SymKind::Class(ClassSymData {
                    members_field: None,
                    fullname: sm_flat,
                    flatname: sm_flat,
                    sourcefile: match &ctx.syms[host].detail {
                        SymKind::Class(c) => c.sourcefile.clone(),
                        _ => None,
                    },
                    is_binary: false,
                    trans_local: None,
                    record_components: Vec::new(),
                    permitted: Vec::new(),
                    nest_host: Some(host),
                    nest_members: Vec::new(),
                    enclosing_method: None,
                    annotation_type_metadata: None,
                }),
            });
            let sm_ty = ctx.types.alloc_class(ctx.symtab.no_type, Vec::new(), sm_sym);
            if let TypeKind::Class(ref mut ct) = ctx.types[sm_ty].kind {
                ct.supertype_field = Some(ctx.symtab.object_type);
            }
            ctx.syms[sm_sym].ty = sm_ty;
            ctx.syms[sm_sym].erasure_field = Some(sm_ty);
            let sc = ctx.scopes.create_writeable(sm_sym, None);
            if let SymKind::Class(ref mut c) = ctx.syms[sm_sym].detail {
                c.members_field = Some(sc);
            }
            let mods = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::Modifiers {
                    flags: flags::STATIC | flags::SYNTHETIC,
                    annotations: Vec::new(),
                },
            ));
            let cdecl = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(sm_ty),
                kind: TreeKind::ClassDecl {
                    mods,
                    name: ctx.names.empty,
                    typarams: Vec::new(),
                    extending: None,
                    implementing: Vec::new(),
                    permitting: Vec::new(),
                    defs: Vec::new(),
                    sym: Some(sm_sym),
                },
            });
            self.switch_map_class = Some(SwitchMapClass {
                class_sym: sm_sym,
                class_tree: cdecl,
                entries: Vec::new(),
            });
        }

        let smc = self.switch_map_class.as_mut().unwrap();
        if let Some((idx, entry)) = smc
            .entries
            .iter()
            .enumerate()
            .find(|(_, e)| e.enum_sym == enum_sym)
        {
            return (entry.map_field, idx);
        }
        let enum_flat = ctx
            .names
            .as_str(types::flat_name(ctx, enum_sym))
            .replace('.', "$");
        let fname = ctx.names.from_str(&format!("$SwitchMap${enum_flat}"));
        let int_arr = types::make_array_type(ctx, ctx.symtab.int_type);
        let fsym = ctx.syms.alloc(SymData {
            kind: Kind::Var,
            flags: flags::STATIC | flags::FINAL | flags::SYNTHETIC,
            name: fname,
            owner: Some(smc.class_sym),
            ty: int_arr,
            erasure_field: Some(int_arr),
            completer: Completer::None,
            metadata: Default::default(),
            detail: SymKind::Var(VarSymData {
                pos,
                ..Default::default()
            }),
        });
        if let SymKind::Class(ref cdata) = ctx.syms[smc.class_sym].detail
            && let Some(sc) = cdata.members_field
        {
            ctx.scopes.enter(sc, fname, fsym);
        }

        let idx = smc.entries.len();
        smc.entries.push(SwitchMapEntry {
            enum_sym,
            map_field: fsym,
            pos,
            next_idx: 1,
            values: Vec::new(),
        });
        (fsym, idx)
    }

    fn lower_enum_switch(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        selector: TreeId,
        enum_sym: SymId,
        cases: Vec<TreeId>,
        is_expr: bool,
    ) -> TreeId {
        let pos = ctx.trees[tree].pos;
        let enum_ty = types::erasure(ctx, ctx.syms[enum_sym].ty);
        let int_ty = ctx.symtab.int_type;
        let ord_sym = Self::lookup_method(ctx, enum_ty, ctx.names.ordinal, &[], int_ty, false);
        let ord_call = Self::make_call(ctx, pos, selector, ord_sym, Vec::new());

        // `Lower.mapForEnum` / `Lower.enumNamesFor`: if the enum is defined within the
        // same top-level class and we are not inside an anonymous enum constant subclass,
        // switch directly on `selector.ordinal()` using compile-time ordinal constants.
        let cur_cls = self.current_class_sym(ctx);
        let cur_super_ty = types::supertype(ctx, ctx.syms[cur_cls].ty);
        let cur_super_is_enum = ctx.types[cur_super_ty]
            .tsym
            .is_some_and(|s| ctx.syms[s].is_enum());
        let direct_enum_names = if !cur_super_is_enum {
            self.enum_constants_map.get(&enum_sym).cloned()
        } else {
            None
        };

        let (mapped_selector, entry_idx_opt) = if direct_enum_names.is_some() {
            (ord_call, None)
        } else {
            let (map_field, entry_idx) = self.get_or_make_switch_map_field(ctx, pos, enum_sym);
            let sm_cls_sym = self.switch_map_class.as_ref().unwrap().class_sym;
            let sm_cls_tree = Self::make_type_tree(ctx, pos, ctx.syms[sm_cls_sym].ty);
            let map_sel = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(ctx.syms[map_field].ty),
                kind: TreeKind::Select {
                    selected: sm_cls_tree,
                    name: ctx.syms[map_field].name,
                    sym: Some(map_field),
                },
            });
            let indexed = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(int_ty),
                kind: TreeKind::Indexed {
                    indexed: map_sel,
                    index: ord_call,
                },
            });
            (indexed, Some(entry_idx))
        };

        let mut new_cases: Vec<TreeId> = Vec::new();

        for case_tree in cases {
            let cpos = ctx.trees[case_tree].pos;
            let (case_kind, labels, mut stats, completes_normally) =
                match ctx.trees[case_tree].kind.clone() {
                    TreeKind::Case {
                        case_kind,
                        labels,
                        stats,
                        completes_normally,
                        ..
                    } => (case_kind, labels, stats, completes_normally),
                    _ => continue,
                };
            if !is_expr && case_kind == CaseKind::Rule {
                let brk = ctx.trees.alloc(TreeNode::new(
                    cpos,
                    TreeKind::Break {
                        label: None,
                        target: Some(tree),
                    },
                ));
                stats.push(brk);
            }

            let mut mapped_labels: Vec<TreeId> = Vec::new();
            for lbl in labels {
                match ctx.trees[lbl].kind {
                    TreeKind::DefaultCaseLabel => mapped_labels.push(lbl),
                    TreeKind::ConstantCaseLabel { expr } => {
                        if let Some(const_sym) = tree_info::symbol(&ctx.trees, expr) {
                            let val = if let Some(ref names) = direct_enum_names {
                                let cname = ctx.syms[const_sym].name;
                                names.iter().position(|&n| n == cname).unwrap_or(0) as i32
                            } else {
                                let entry_idx = entry_idx_opt.unwrap();
                                // Share mapped index per enum constant (`Lower.RuntimeEnumMapping.caseValue`).
                                let entry =
                                    &mut self.switch_map_class.as_mut().unwrap().entries[entry_idx];
                                if let Some(&(_, existing_val)) =
                                    entry.values.iter().find(|&&(s, _)| s == const_sym)
                                {
                                    existing_val
                                } else {
                                    let v = entry.next_idx;
                                    entry.next_idx += 1;
                                    entry.values.push((const_sym, v));
                                    v
                                }
                            };

                            let lit = Self::make_int_lit(ctx, cpos, val);
                            mapped_labels.push(ctx.trees.alloc(TreeNode::new(
                                cpos,
                                TreeKind::ConstantCaseLabel { expr: lit },
                            )));
                        }
                    }
                    _ => {}
                }
            }

            let last_li = mapped_labels.len().saturating_sub(1);
            for (li, lbl) in mapped_labels.into_iter().enumerate() {
                let cstats = if li == last_li {
                    std::mem::take(&mut stats)
                } else {
                    Vec::new()
                };
                new_cases.push(ctx.trees.alloc(TreeNode::new(
                    cpos,
                    TreeKind::Case {
                        case_kind: CaseKind::Statement,
                        labels: vec![lbl],
                        guard: None,
                        stats: cstats,
                        completes_normally: li != last_li || completes_normally,
                    },
                )));
            }
        }

        match &mut ctx.trees[tree].kind {
            TreeKind::Switch {
                selector: s,
                cases: cs,
                ..
            }
            | TreeKind::SwitchExpression {
                selector: s,
                cases: cs,
                ..
            } => {
                *s = mapped_selector;
                *cs = new_cases;
            }
            _ => {}
        }
        tree
    }

    // ========================================================================
    // Enhanced `for` loop lowering (`Lower.visitForeachLoop`)
    // ========================================================================

    fn lower_enhanced_for(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        var: TreeId,
        expr: TreeId,
        body: TreeId,
    ) -> TreeId {
        let pos = ctx.trees[tree].pos;
        let orig_expr_ty = ctx.trees[expr].ty.unwrap_or(ctx.symtab.object_type);
        let lowered_expr = self.translate(ctx, expr, None);
        let var_ty = match ctx.trees[var].kind {
            TreeKind::VarDecl { sym: Some(s), .. } => types::erasure(ctx, ctx.syms[s].ty),
            _ => ctx.trees[var].ty.unwrap_or(ctx.symtab.object_type),
        };

        // Pre-allocate the `ForLoop` node so `break`/`continue` targets inside `body` remap to it!
        let for_tree = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::ForLoop {
                init: Vec::new(),
                cond: None,
                step: Vec::new(),
                body: tree,
            },
        ));
        self.target_remap.insert(tree, for_tree);
        let lowered_body = self.translate(ctx, body, None);
        self.target_remap.remove(&tree);

        if let Some(arr_elem_ty) = types::elemtype(ctx, orig_expr_ty) {
            // Array enhanced-for:
            // `Elem[] arr$ = expr; int len$ = arr$.length; for (int i$ = 0; i$ < len$; ++i$) { T v = arr$[i$]; body }`
            let erased_arr_ty = types::erasure(ctx, orig_expr_ty);
            let erased_elem_ty = types::erasure(ctx, arr_elem_ty);
            let int_ty = ctx.symtab.int_type;

            let arr_name = self.fresh_name(ctx, "arr");
            let arr_sym = self.make_local_var(ctx, pos, arr_name, erased_arr_ty, 0);
            let arr_decl = Self::make_var_decl(ctx, pos, arr_sym, Some(lowered_expr));

            let len_name = self.fresh_name(ctx, "len");
            let len_sym = self.make_local_var(ctx, pos, len_name, int_ty, 0);
            let arr_id_1 = Self::make_ident(ctx, pos, arr_sym);
            let len_init = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(int_ty),
                kind: TreeKind::Select {
                    selected: arr_id_1,
                    name: ctx.names.length,
                    sym: Some(ctx.symtab.length_var),
                },
            });
            let len_decl = Self::make_var_decl(ctx, pos, len_sym, Some(len_init));

            let idx_name = self.fresh_name(ctx, "i");
            let idx_sym = self.make_local_var(ctx, pos, idx_name, int_ty, 0);
            let zero_lit = Self::make_int_lit(ctx, pos, 0);
            let idx_decl = Self::make_var_decl(ctx, pos, idx_sym, Some(zero_lit));

            let idx_id_1 = Self::make_ident(ctx, pos, idx_sym);
            let len_id_1 = Self::make_ident(ctx, pos, len_sym);
            let cond = Self::make_binary(ctx, pos, BinaryOp::Lt, idx_id_1, len_id_1);
            let idx_id_2 = Self::make_ident(ctx, pos, idx_sym);
            let step_expr = Self::make_unary(ctx, pos, UnaryOp::PreInc, idx_id_2);
            let step_stmt = ctx.trees.alloc(TreeNode::new(pos, TreeKind::Exec { expr: step_expr }));

            let arr_id_2 = Self::make_ident(ctx, pos, arr_sym);
            let idx_id_3 = Self::make_ident(ctx, pos, idx_sym);
            let elem_read = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(erased_elem_ty),
                kind: TreeKind::Indexed {
                    indexed: arr_id_2,
                    index: idx_id_3,
                },
            });
            let elem_val = self.box_or_unbox(ctx, elem_read, Some(var_ty));
            if let TreeKind::VarDecl {
                init: ref mut ini, ..
            } = ctx.trees[var].kind
            {
                *ini = Some(elem_val);
            }
            let body_end = match ctx.trees[lowered_body].kind {
                TreeKind::Block { endpos, .. } if endpos != crate::util::NOPOS => endpos,
                _ if ctx.trees[lowered_body].end_pos != crate::util::NOPOS => {
                    ctx.trees[lowered_body].end_pos
                }
                _ => ctx.trees[lowered_body].pos,
            };
            let loop_body = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: body_end,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: vec![var, lowered_body],
                    endpos: body_end,
                },
            });
            if let TreeKind::ForLoop {
                init: ref mut init_slot,
                cond: ref mut c,
                step: ref mut step_slot,
                body: ref mut b,
            } = ctx.trees[for_tree].kind
            {
                *init_slot = vec![arr_decl, len_decl, idx_decl];
                *c = Some(cond);
                *step_slot = vec![step_stmt];
                *b = loop_body;
            }
            for_tree
        } else {
            // Iterable enhanced-for:
            // `for (Iterator i$ = expr.iterator(); i$.hasNext(); ) { T v = (T) i$.next(); body }`
            let iter_ty = ctx.symtab.iterator_type;
            let iterable_ty = ctx.symtab.iterable_type;
            let iterator_sym =
                Self::lookup_method(ctx, iterable_ty, ctx.names.iterator, &[], iter_ty, false);
            let has_next_sym = Self::lookup_method(
                ctx,
                iter_ty,
                ctx.names.has_next,
                &[],
                ctx.symtab.boolean_type,
                false,
            );
            let next_sym = Self::lookup_method(
                ctx,
                iter_ty,
                ctx.names.next,
                &[],
                ctx.symtab.object_type,
                false,
            );

            let it_call = Self::make_call(ctx, pos, lowered_expr, iterator_sym, Vec::new());
            let it_name = self.fresh_name(ctx, "i");
            let it_sym = self.make_local_var(ctx, pos, it_name, iter_ty, 0);
            let it_decl = Self::make_var_decl(ctx, pos, it_sym, Some(it_call));

            let it_id_1 = Self::make_ident(ctx, pos, it_sym);
            let cond = Self::make_call(ctx, pos, it_id_1, has_next_sym, Vec::new());
            let it_id_2 = Self::make_ident(ctx, pos, it_sym);
            let next_call = Self::make_call(ctx, pos, it_id_2, next_sym, Vec::new());

            let elem_target = types::boxed_type_or_type(ctx, var_ty);
            let cast_next = Self::make_cast(ctx, pos, next_call, elem_target);
            let elem_val = self.box_or_unbox(ctx, cast_next, Some(var_ty));
            if let TreeKind::VarDecl {
                init: ref mut ini, ..
            } = ctx.trees[var].kind
            {
                *ini = Some(elem_val);
            }
            let body_end = match ctx.trees[lowered_body].kind {
                TreeKind::Block { endpos, .. } if endpos != crate::util::NOPOS => endpos,
                _ if ctx.trees[lowered_body].end_pos != crate::util::NOPOS => {
                    ctx.trees[lowered_body].end_pos
                }
                _ => ctx.trees[lowered_body].pos,
            };
            let loop_body = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: body_end,
                ty: None,
                kind: TreeKind::Block {
                    flags: 0,
                    stats: vec![var, lowered_body],
                    endpos: body_end,
                },
            });
            if let TreeKind::ForLoop {
                init: ref mut init_slot,
                cond: ref mut c,
                step: ref mut step_slot,
                body: ref mut b,
            } = ctx.trees[for_tree].kind
            {
                *init_slot = vec![it_decl];
                *c = Some(cond);
                *step_slot = Vec::new();
                *b = loop_body;
            }
            for_tree
        }
    }

    // ========================================================================
    // `try`-with-resources lowering (`Lower.makeTwrTry` / `Lower.makeTwrBlock`)
    // ========================================================================

    fn block_end_pos(ctx: &CompilerContext<'_>, tree: TreeId) -> Pos {
        match ctx.trees[tree].kind {
            TreeKind::Block { endpos, .. } if endpos != crate::util::NOPOS => endpos,
            _ if ctx.trees[tree].end_pos != crate::util::NOPOS => ctx.trees[tree].end_pos,
            _ => ctx.trees[tree].pos,
        }
    }

    fn make_resource_close_invocation(
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        res_sym: SymId,
    ) -> TreeId {
        let ac_ty = ctx.symtab.auto_closeable_type;
        let raw_ty = types::erasure(ctx, ctx.syms[res_sym].ty);
        let res_ident = Self::make_ident(ctx, pos, res_sym);
        let (recv, close_owner_ty) = if types::is_subtype(ctx, raw_ty, ac_ty)
            && ctx.types[raw_ty].tag != TypeTag::Bot
        {
            (res_ident, raw_ty)
        } else {
            (Self::make_cast(ctx, pos, res_ident, ac_ty), ac_ty)
        };
        let close_sym = Self::lookup_method(
            ctx,
            close_owner_ty,
            ctx.names.close,
            &[],
            ctx.symtab.void_type,
            false,
        );
        let close_call = Self::make_call(ctx, pos, recv, close_sym, Vec::new());
        ctx.trees
            .alloc(TreeNode::new(pos, TreeKind::Exec { expr: close_call }))
    }

    fn make_twr_block(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        resources: &[TreeId],
        block: TreeId,
        depth: u32,
    ) -> TreeId {
        if resources.is_empty() {
            return block;
        }

        let thr_ty = ctx.symtab.throwable_type;
        let ac_ty = ctx.symtab.auto_closeable_type;
        let add_sup_sym = Self::lookup_method(
            ctx,
            thr_ty,
            ctx.names.add_suppressed,
            &[thr_ty],
            ctx.symtab.void_type,
            false,
        );

        let res = resources[0];
        let rpos = ctx.trees[res].pos;
        let (res_decl, res_sym, resource_non_null) = match ctx.trees[res].kind {
            TreeKind::VarDecl {
                init,
                sym: Some(s),
                ..
            } => {
                let non_null = init.is_some_and(|e| {
                    matches!(
                        ctx.trees[tree_info::skip_parens(&ctx.trees, e)].kind,
                        TreeKind::NewClass { .. }
                    )
                });
                (res, s, non_null)
            }
            _ => {
                let rty = ctx.trees[res]
                    .ty
                    .filter(|&t| ctx.types[t].tag != TypeTag::Bot)
                    .unwrap_or(ac_ty);
                let rname = self.fresh_name(ctx, &format!("twrVar{depth}"));
                let rsym = self.make_local_var(ctx, rpos, rname, rty, flags::FINAL);
                let rdecl = Self::make_var_decl(ctx, rpos, rsym, Some(res));
                (rdecl, rsym, false)
            }
        };

        let body_end = Self::block_end_pos(ctx, block);

        // Semi-finally (`BODY_ONLY_FINALIZE`) copied onto normal exits of the try body:
        // `[if (#resource != null)] #resource.close();`
        let mut body_close = Self::make_resource_close_invocation(ctx, body_end, res_sym);
        if !resource_non_null {
            let res_id = Self::make_ident(ctx, body_end, res_sym);
            let null_lit = Self::make_null_lit(ctx, body_end);
            let cond = Self::make_binary(ctx, body_end, BinaryOp::Ne, res_id, null_lit);
            body_close = ctx.trees.alloc(TreeNode::new(
                body_end,
                TreeKind::If {
                    cond,
                    thenpart: body_close,
                    elsepart: None,
                },
            ));
        }
        let finally_clause = ctx.trees.alloc(TreeNode {
            pos: body_end,
            end_pos: body_end,
            ty: None,
            kind: TreeKind::Block {
                flags: flags::BODY_ONLY_FINALIZE,
                stats: vec![body_close],
                endpos: body_end,
            },
        });

        // Exceptional catch clause (`Lower.makeTwrBlock`):
        // `catch (Throwable t$) { [if (r != null)] try { r.close(); } catch (Throwable x2) { t$.addSuppressed(x2); } throw t$; }`
        let primary_name = self.fresh_name(ctx, "t");
        let primary_sym = self.make_local_var(ctx, pos, primary_name, thr_ty, flags::FINAL);
        let primary_decl = Self::make_var_decl(ctx, pos, primary_sym, None);

        let sup_name = self.fresh_name(ctx, "x2");
        let sup_sym = self.make_local_var(ctx, pos, sup_name, thr_ty, 0);
        let sup_decl = Self::make_var_decl(ctx, pos, sup_sym, None);

        let prim_id = Self::make_ident(ctx, pos, primary_sym);
        let sup_id = Self::make_ident(ctx, pos, sup_sym);
        let add_sup_call = Self::make_call(ctx, pos, prim_id, add_sup_sym, vec![sup_id]);
        let add_sup_stmt = ctx
            .trees
            .alloc(TreeNode::new(pos, TreeKind::Exec { expr: add_sup_call }));
        let sup_block = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![add_sup_stmt],
                endpos: pos,
            },
        });
        let sup_catch = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Catch {
                param: sup_decl,
                body: sup_block,
            },
        ));

        let close_in_catch = Self::make_resource_close_invocation(ctx, pos, res_sym);
        let close_try_body = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![close_in_catch],
                endpos: pos,
            },
        });
        let close_try = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Try {
                resources: Vec::new(),
                body: close_try_body,
                catchers: vec![sup_catch],
                finalizer: None,
                finally_can_complete_normally: true,
            },
        ));

        let mut exc_close_stmt = close_try;
        if !resource_non_null {
            let res_id = Self::make_ident(ctx, pos, res_sym);
            let null_lit = Self::make_null_lit(ctx, pos);
            let cond = Self::make_binary(ctx, pos, BinaryOp::Ne, res_id, null_lit);
            exc_close_stmt = ctx.trees.alloc(TreeNode::new(
                pos,
                TreeKind::If {
                    cond,
                    thenpart: exc_close_stmt,
                    elsepart: None,
                },
            ));
        }

        let rethrow_id = Self::make_ident(ctx, pos, primary_sym);
        let rethrow = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Throw { expr: rethrow_id },
        ));
        let exc_catch_body = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![exc_close_stmt, rethrow],
                endpos: pos,
            },
        });
        let exc_catch = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Catch {
                param: primary_decl,
                body: exc_catch_body,
            },
        ));

        let inner_body = self.make_twr_block(ctx, pos, &resources[1..], block, depth + 1);
        let outer_try = ctx.trees.alloc(TreeNode::new(
            pos,
            TreeKind::Try {
                resources: Vec::new(),
                body: inner_body,
                catchers: vec![exc_catch],
                finalizer: Some(finally_clause),
                finally_can_complete_normally: true,
            },
        ));

        ctx.trees.alloc(TreeNode {
            pos,
            end_pos: body_end,
            ty: None,
            kind: TreeKind::Block {
                flags: 0,
                stats: vec![res_decl, outer_try],
                endpos: body_end,
            },
        })
    }

    // ========================================================================
    // Boxed compound assignments (`a[i++] += n`) & `++`/`--` with temp saving
    // ========================================================================

    /// Capture unstable subexpressions of an lvalue (receiver of `Select` or array+index of `Indexed`)
    /// into synthetic locals so the lvalue can be read and written without repeating side effects.
    fn stabilize_lvalue(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        lhs: TreeId,
        temps: &mut Vec<TreeId>,
    ) -> (TreeId, TreeId) {
        let pos = ctx.trees[lhs].pos;
        match ctx.trees[lhs].kind.clone() {
            TreeKind::Ident { sym: Some(s), .. } => {
                (Self::make_ident(ctx, pos, s), Self::make_ident(ctx, pos, s))
            }
            TreeKind::Select {
                selected,
                name,
                sym,
            } => {
                let sel_is_type = tree_info::symbol(&ctx.trees, selected)
                    .is_some_and(|s| ctx.syms[s].kind == Kind::Typ);
                let (sel_read, sel_write) = if sel_is_type {
                    (selected, selected)
                } else {
                    let sty = ctx.trees[selected].ty.unwrap_or(ctx.symtab.object_type);
                    let tname = self.fresh_name(ctx, "recv");
                    let tsym = self.make_local_var(ctx, pos, tname, sty, 0);
                    temps.push(Self::make_var_decl(ctx, pos, tsym, Some(selected)));
                    (Self::make_ident(ctx, pos, tsym), Self::make_ident(ctx, pos, tsym))
                };
                let l_ty = ctx.trees[lhs].ty;
                let r = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: l_ty,
                    kind: TreeKind::Select {
                        selected: sel_read,
                        name,
                        sym,
                    },
                });
                let w = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: l_ty,
                    kind: TreeKind::Select {
                        selected: sel_write,
                        name,
                        sym,
                    },
                });
                (r, w)
            }
            TreeKind::Indexed { indexed, index } => {
                let arr_ty = ctx.trees[indexed].ty.unwrap_or(ctx.symtab.object_type);
                let aname = self.fresh_name(ctx, "arr");
                let asym = self.make_local_var(ctx, pos, aname, arr_ty, 0);
                temps.push(Self::make_var_decl(ctx, pos, asym, Some(indexed)));

                let idx_ty = ctx.trees[index].ty.unwrap_or(ctx.symtab.int_type);
                let iname = self.fresh_name(ctx, "idx");
                let isym = self.make_local_var(ctx, pos, iname, idx_ty, 0);
                temps.push(Self::make_var_decl(ctx, pos, isym, Some(index)));

                let l_ty = ctx.trees[lhs].ty;
                let a_id_1 = Self::make_ident(ctx, pos, asym);
                let i_id_1 = Self::make_ident(ctx, pos, isym);
                let r = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: l_ty,
                    kind: TreeKind::Indexed {
                        indexed: a_id_1,
                        index: i_id_1,
                    },
                });
                let a_id_2 = Self::make_ident(ctx, pos, asym);
                let i_id_2 = Self::make_ident(ctx, pos, isym);
                let w = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: l_ty,
                    kind: TreeKind::Indexed {
                        indexed: a_id_2,
                        index: i_id_2,
                    },
                });
                (r, w)
            }
            _ => (lhs, lhs),
        }
    }

    fn lower_boxed_assign_op(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        op: AssignOp,
        lhs: TreeId,
        rhs: TreeId,
        lhs_ty: TypeId,
    ) -> TreeId {
        let mut temps = Vec::new();
        let (lhs_read, lhs_write) = self.stabilize_lvalue(ctx, lhs, &mut temps);
        let unboxed_ty = types::unboxed_type(ctx, lhs_ty);
        let unboxed_lhs = self.unbox_expr(ctx, lhs_read, unboxed_ty);
        let rhs_ty = ctx.trees[rhs].ty.unwrap_or(unboxed_ty);
        let unboxed_rhs = if !types::is_primitive(ctx, rhs_ty) && op != AssignOp::PlusAsg {
            let ur = types::unboxed_type(ctx, rhs_ty);
            self.unbox_expr(ctx, rhs, ur)
        } else if !types::is_primitive(ctx, rhs_ty)
            && !types::is_same_type(ctx, lhs_ty, ctx.symtab.string_type)
        {
            let ur = types::unboxed_type(ctx, rhs_ty);
            self.unbox_expr(ctx, rhs, ur)
        } else {
            rhs
        };

        let bin_op = op.no_assign_op();
        let computed = Self::make_binary(ctx, pos, bin_op, unboxed_lhs, unboxed_rhs);
        let narrowed = if types::is_primitive(ctx, unboxed_ty) {
            Self::make_cast(ctx, pos, computed, unboxed_ty)
        } else {
            computed
        };
        let boxed = self.box_or_unbox(ctx, narrowed, Some(lhs_ty));
        let assign = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(lhs_ty),
            kind: TreeKind::Assign {
                lhs: lhs_write,
                rhs: boxed,
            },
        });
        if temps.is_empty() {
            assign
        } else {
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(lhs_ty),
                kind: TreeKind::LetExpr {
                    defs: temps,
                    expr: assign,
                },
            })
        }
    }

    fn lower_boxed_inc_dec(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        op: UnaryOp,
        arg: TreeId,
        arg_ty: TypeId,
    ) -> TreeId {
        let mut temps = Vec::new();
        let (lhs_read, lhs_write) = self.stabilize_lvalue(ctx, arg, &mut temps);
        let is_post = matches!(op, UnaryOp::PostInc | UnaryOp::PostDec);
        let bin_op = if matches!(op, UnaryOp::PreInc | UnaryOp::PostInc) {
            BinaryOp::Plus
        } else {
            BinaryOp::Minus
        };
        let unboxed_ty = types::unboxed_type(ctx, arg_ty);

        if is_post {
            let old_name = self.fresh_name(ctx, "old");
            let old_sym = self.make_local_var(ctx, pos, old_name, arg_ty, 0);
            temps.push(Self::make_var_decl(ctx, pos, old_sym, Some(lhs_read)));
            let old_id_1 = Self::make_ident(ctx, pos, old_sym);
            let unboxed_old = self.unbox_expr(ctx, old_id_1, unboxed_ty);
            let one = Self::make_int_lit(ctx, pos, 1);
            let next_val = Self::make_binary(ctx, pos, bin_op, unboxed_old, one);
            let narrowed = Self::make_cast(ctx, pos, next_val, unboxed_ty);
            let boxed = self.box_expr(ctx, narrowed, arg_ty);
            let assign = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(arg_ty),
                kind: TreeKind::Assign {
                    lhs: lhs_write,
                    rhs: boxed,
                },
            });
            temps.push(ctx.trees.alloc(TreeNode::new(pos, TreeKind::Exec { expr: assign })));
            let old_id_2 = Self::make_ident(ctx, pos, old_sym);
            ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(arg_ty),
                kind: TreeKind::LetExpr {
                    defs: temps,
                    expr: old_id_2,
                },
            })
        } else {
            let unboxed = self.unbox_expr(ctx, lhs_read, unboxed_ty);
            let one = Self::make_int_lit(ctx, pos, 1);
            let next_val = Self::make_binary(ctx, pos, bin_op, unboxed, one);
            let narrowed = Self::make_cast(ctx, pos, next_val, unboxed_ty);
            let boxed = self.box_expr(ctx, narrowed, arg_ty);
            let assign = ctx.trees.alloc(TreeNode {
                pos,
                end_pos: pos,
                ty: Some(arg_ty),
                kind: TreeKind::Assign {
                    lhs: lhs_write,
                    rhs: boxed,
                },
            });
            if temps.is_empty() {
                assign
            } else {
                ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(arg_ty),
                    kind: TreeKind::LetExpr {
                        defs: temps,
                        expr: assign,
                    },
                })
            }
        }
    }

    // ========================================================================
    // Varargs array packing (`Lower.translateArgs`)
    // ========================================================================

    fn pack_varargs(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        pos: Pos,
        args: Vec<TreeId>,
        param_types: &[TypeId],
        varargs_element: Option<TypeId>,
    ) -> Vec<TreeId> {
        let Some(ve) = varargs_element else {
            return args
                .into_iter()
                .enumerate()
                .map(|(i, a)| {
                    let pt = param_types.get(i).copied();
                    self.translate(ctx, a, pt)
                })
                .collect();
        };
        let fixed_len = param_types.len().saturating_sub(1);
        let mut out = Vec::with_capacity(fixed_len + 1);
        let mut varargs_elems = Vec::new();
        for (i, a) in args.into_iter().enumerate() {
            if i < fixed_len {
                out.push(self.translate(ctx, a, param_types.get(i).copied()));
            } else {
                varargs_elems.push(self.translate(ctx, a, Some(ve)));
            }
        }
        let arr_ty = types::make_array_type(ctx, ve);
        let elem_tree = Self::make_type_tree(ctx, pos, ve);
        let new_arr = ctx.trees.alloc(TreeNode {
            pos,
            end_pos: pos,
            ty: Some(arr_ty),
            kind: TreeKind::NewArray {
                elemtype: Some(elem_tree),
                dims: Vec::new(),
                annotations: Vec::new(),
                dim_annotations: Vec::new(),
                elems: Some(varargs_elems),
            },
        });
        out.push(new_arr);
        out
    }

    // ========================================================================
    // Class & Constructor lowering
    // ========================================================================

    fn lower_class_decl(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        let TreeKind::ClassDecl {
            mut defs,
            sym: Some(csym),
            ..
        } = ctx.trees[tree].kind.clone()
        else {
            return tree;
        };
        let pos = ctx.trees[tree].pos;

        self.register_nest_member(ctx, csym, pos);
        let capture = self.prepare_class_capture(ctx, tree, csym);

        // Pre-synthesize enum / record members before translating method bodies.
        if ctx.syms[csym].is_enum() && ctx.syms[csym].name != ctx.names.empty {
            self.synthesize_enum_members(ctx, pos, csym, &mut defs);
        }
        if ctx.syms[csym].is_record() {
            self.synthesize_record_members(ctx, pos, csym, &mut defs);
        }

        // Prepend `val$x` field decls for inner/local/anonymous classes; `this$0` is deferred until
        // after lowering all members and nested classes (`Lower.shouldEmitOuterThis`).
        let mut synth_fields: Vec<TreeId> = Vec::new();
        for &(_, vf) in &capture.captured_fields {
            synth_fields.push(Self::make_var_decl(ctx, pos, vf, None));
        }
        let val_field_count = synth_fields.len();

        self.class_stack.push(ClassLowerState {
            class_sym: csym,
            capture: capture.clone(),
            assertions_disabled: None,
            access_counter: 0,
            access_methods: HashMap::new(),
            added_defs: Vec::new(),
            ctor_this_param: None,
            ctors_needing_outer_this: Vec::new(),
        });

        let mut kept_defs: Vec<TreeId> = Vec::with_capacity(synth_fields.len() + defs.len());
        kept_defs.extend(synth_fields);
        let mut nested_classes: Vec<TreeId> = Vec::new();

        for def in defs {
            if matches!(ctx.trees[def].kind, TreeKind::ClassDecl { .. }) {
                nested_classes.push(def);
                continue;
            }
            let lowered = self.translate(ctx, def, None);
            kept_defs.push(lowered);
        }

        // javac `translated` order: push this class first, then lower nested classes while
        // `csym` is still on `class_stack` so nested classes accessing `Outer.this` mark `this$0` used.
        self.translated.push(tree);
        for nested in nested_classes {
            let _ = self.lower_class_decl(ctx, nested);
        }

        let state = self.class_stack.pop().unwrap();
        kept_defs.extend(state.added_defs);

        // Finalize `this$0` field and constructor null-check / assignment (`Lower.shouldEmitOuterThis`).
        if let Some(tf) = capture.this_field {
            let stores_this = self.used_this_fields.contains(&tf)
                || types::is_subtype(ctx, ctx.syms[csym].ty, ctx.symtab.serializable_type);
            if stores_this {
                if let SymKind::Class(ref cdata) = ctx.syms[csym].detail
                    && let Some(sc) = cdata.members_field
                {
                    ctx.scopes.enter(sc, ctx.syms[tf].name, tf);
                }
                kept_defs.insert(val_field_count, Self::make_var_decl(ctx, pos, tf, None));
            }
            for (body_block, insert_idx, cpos, psym) in state.ctors_needing_outer_this {
                let id = Self::make_ident(ctx, cpos, psym);
                let fty = types::erasure(ctx, ctx.syms[tf].ty);
                let nullchk_op = operators::resolve_unary(ctx, cpos, UnaryOp::NullChk, fty);
                let rhs = ctx.trees.alloc(TreeNode {
                    pos: cpos,
                    end_pos: cpos,
                    ty: Some(fty),
                    kind: TreeKind::Unary {
                        op: UnaryOp::NullChk,
                        arg: id,
                        operator: Some(nullchk_op),
                    },
                });
                let init_expr = if stores_this {
                    let this_expr = Self::make_this(ctx, cpos, csym);
                    let lhs = ctx.trees.alloc(TreeNode {
                        pos: cpos,
                        end_pos: cpos,
                        ty: Some(fty),
                        kind: TreeKind::Select {
                            selected: this_expr,
                            name: ctx.syms[tf].name,
                            sym: Some(tf),
                        },
                    });
                    ctx.trees.alloc(TreeNode {
                        pos: cpos,
                        end_pos: cpos,
                        ty: Some(fty),
                        kind: TreeKind::Assign { lhs, rhs },
                    })
                } else {
                    rhs
                };
                let stmt = ctx
                    .trees
                    .alloc(TreeNode::new(cpos, TreeKind::Exec { expr: init_expr }));
                if let TreeKind::Block {
                    stats: ref mut bstats,
                    ..
                } = ctx.trees[body_block].kind
                {
                    let idx = insert_idx.min(bstats.len());
                    bstats.insert(idx, stmt);
                }
            }
        }

        if let TreeKind::ClassDecl {
            defs: ref mut ds, ..
        } = ctx.trees[tree].kind
        {
            *ds = kept_defs;
        }
        tree
    }

    fn lower_method_decl(&mut self, ctx: &mut CompilerContext<'_>, tree: TreeId) -> TreeId {
        let TreeKind::MethodDecl {
            name,
            mut params,
            body,
            sym,
            ..
        } = ctx.trees[tree].kind.clone()
        else {
            return tree;
        };
        let pos = ctx.trees[tree].pos;
        let prev_method = self.current_method;
        let prev_ret = self.current_return_type;
        self.current_method = sym;

        let ret_ty = sym.map(|s| {
            let e = types::erasure(ctx, ctx.syms[s].ty);
            types::return_type(ctx, e)
        });
        self.current_return_type = ret_ty;

        let csym = self.current_class_sym(ctx);
        let is_ctor = name == ctx.names.init;
        let is_enum = ctx.syms[csym].is_enum();
        let capture = self
            .class_stack
            .last()
            .map(|s| s.capture.clone())
            .unwrap_or_default();

        // Inject synthetic constructor parameters:
        // 1. Enum `(String $enum$name, int $enum$ordinal)`
        // 2. Inner class `Outer this$0`
        // 3. Local/anon captured `T val$x`
        let mut enum_params: Option<(SymId, SymId)> = None;
        let mut this_param: Option<(SymId, SymId)> = None;
        let mut cap_params: Vec<(SymId, SymId)> = Vec::new();

        if is_ctor && let Some(msym) = sym {
            let mut prefix_params: Vec<(SymId, TreeId)> = Vec::new();
            let mut suffix_params: Vec<(SymId, TreeId)> = Vec::new();

            if is_enum {
                let n_name = ctx.names.from_str("$enum$name");
                let o_name = ctx.names.from_str("$enum$ordinal");
                let n_sym = ctx.syms.alloc(SymData {
                    kind: Kind::Var,
                    flags: flags::PARAMETER | flags::SYNTHETIC,
                    name: n_name,
                    owner: Some(msym),
                    ty: ctx.symtab.string_type,
                    erasure_field: Some(ctx.symtab.string_type),
                    completer: Completer::None,
                    metadata: Default::default(),
                    detail: SymKind::Var(VarSymData {
                        pos,
                        is_param: true,
                        ..Default::default()
                    }),
                });
                let o_sym = ctx.syms.alloc(SymData {
                    kind: Kind::Var,
                    flags: flags::PARAMETER | flags::SYNTHETIC,
                    name: o_name,
                    owner: Some(msym),
                    ty: ctx.symtab.int_type,
                    erasure_field: Some(ctx.symtab.int_type),
                    completer: Completer::None,
                    metadata: Default::default(),
                    detail: SymKind::Var(VarSymData {
                        pos,
                        is_param: true,
                        ..Default::default()
                    }),
                });
                prefix_params.push((n_sym, Self::make_var_decl(ctx, pos, n_sym, None)));
                prefix_params.push((o_sym, Self::make_var_decl(ctx, pos, o_sym, None)));
                enum_params = Some((n_sym, o_sym));
            }

            if let Some(tf) = capture.this_field {
                let fty = types::erasure(ctx, ctx.syms[tf].ty);
                let pname = ctx.names.from_str("this$0");
                let is_mandated = (ctx.syms[csym].flags & (flags::PRIVATE | flags::STATIC)) == 0;
                let outer_flag = if is_mandated {
                    flags::MANDATED
                } else {
                    flags::SYNTHETIC
                };
                let psym = ctx.syms.alloc(SymData {
                    kind: Kind::Var,
                    flags: flags::FINAL | flags::PARAMETER | outer_flag,
                    name: pname,
                    owner: Some(msym),
                    ty: fty,
                    erasure_field: Some(fty),
                    completer: Completer::None,
                    metadata: Default::default(),
                    detail: SymKind::Var(VarSymData {
                        pos,
                        is_param: true,
                        ..Default::default()
                    }),
                });
                prefix_params.push((psym, Self::make_var_decl(ctx, pos, psym, None)));
                this_param = Some((tf, psym));
            }

            for &(_, vf) in &capture.captured_fields {
                let fty = types::erasure(ctx, ctx.syms[vf].ty);
                let pname = ctx.syms[vf].name;
                let psym = ctx.syms.alloc(SymData {
                    kind: Kind::Var,
                    flags: flags::FINAL | flags::PARAMETER | flags::SYNTHETIC,
                    name: pname,
                    owner: Some(msym),
                    ty: fty,
                    erasure_field: Some(fty),
                    completer: Completer::None,
                    metadata: Default::default(),
                    detail: SymKind::Var(VarSymData {
                        pos,
                        is_param: true,
                        ..Default::default()
                    }),
                });
                suffix_params.push((psym, Self::make_var_decl(ctx, pos, psym, None)));
                cap_params.push((vf, psym));
            }

            if !prefix_params.is_empty() || !suffix_params.is_empty() {
                let mut new_param_trees = Vec::with_capacity(
                    prefix_params.len() + params.len() + suffix_params.len(),
                );
                let mut extra_param_syms = Vec::with_capacity(prefix_params.len());
                let mut user_param_syms = Vec::with_capacity(params.len());
                let mut captured_param_syms = Vec::with_capacity(suffix_params.len());
                let mut new_arg_types = Vec::new();

                for (ps, pt) in prefix_params {
                    extra_param_syms.push(ps);
                    new_arg_types.push(ctx.syms[ps].ty);
                    new_param_trees.push(pt);
                }
                for pt in params {
                    if let TreeKind::VarDecl { sym: Some(ps), .. } = ctx.trees[pt].kind {
                        user_param_syms.push(ps);
                        new_arg_types.push(types::erasure(ctx, ctx.syms[ps].ty));
                    }
                    new_param_trees.push(pt);
                }
                for (ps, pt) in suffix_params {
                    captured_param_syms.push(ps);
                    new_arg_types.push(ctx.syms[ps].ty);
                    new_param_trees.push(pt);
                }

                params = new_param_trees;
                let thrown = types::thrown_types(ctx, ctx.syms[msym].ty);
                let new_mtype = ctx.types.alloc_method(
                    new_arg_types,
                    ctx.symtab.void_type,
                    thrown,
                    ctx.symtab.method_class,
                );
                ctx.syms[msym].erasure_field = Some(new_mtype);
                ctx.trees[tree].ty = Some(new_mtype);
                if let SymKind::Method(ref mut m) = ctx.syms[msym].detail {
                    m.extra_params = extra_param_syms;
                    m.params = user_param_syms;
                    m.captured_locals = captured_param_syms;
                }
            }
        }

        let prev_ctor_this = self.class_stack.last_mut().and_then(|s| {
            let prev = s.ctor_this_param;
            s.ctor_this_param = this_param.map(|(_, psym)| psym);
            prev
        });
        let lowered_body = body.map(|b| self.translate(ctx, b, None));
        if let Some(s) = self.class_stack.last_mut() {
            s.ctor_this_param = prev_ctor_this;
        }

        // Patch constructor body: pre-`super()` field init (`this$0`, `val$x`) and forwarding
        // synthetic params to `super(...)` / `this(...)`.
        if is_ctor && let Some(b) = lowered_body {
            if let TreeKind::Block {
                stats: ref mut bstats,
                ..
            } = ctx.trees[b].kind.clone()
            {
                let mut new_stats = bstats.clone();
                let is_self_call = new_stats
                    .first()
                    .is_some_and(|&s| tree_info::is_self_call(&ctx.trees, s, &ctx.names));
                let is_super_call = new_stats
                    .first()
                    .is_some_and(|&s| tree_info::is_super_call(&ctx.trees, s, &ctx.names));

                // Forward synthetic params to `this(...)` or `super(...)` call, or synthesize
                // `super($enum$name, $enum$ordinal)` for enum constructors lacking an explicit call.
                if let Some(&first_stmt) = new_stats.first()
                    && (is_self_call || is_super_call)
                    && let TreeKind::Exec { expr: call_id } = ctx.trees[first_stmt].kind
                    && matches!(ctx.trees[call_id].kind, TreeKind::Apply { .. })
                {
                    let mut prefix_fwd = Vec::new();
                    let mut suffix_fwd = Vec::new();
                    if let Some((nsym, osym)) = enum_params {
                        prefix_fwd.push(Self::make_ident(ctx, pos, nsym));
                        prefix_fwd.push(Self::make_ident(ctx, pos, osym));
                    }
                    if is_self_call {
                        if let Some((_, tpsym)) = this_param {
                            prefix_fwd.push(Self::make_ident(ctx, pos, tpsym));
                        }
                        for &(_, cpsym) in &cap_params {
                            suffix_fwd.push(Self::make_ident(ctx, pos, cpsym));
                        }
                    }
                    if let TreeKind::Apply {
                        args: ref mut cargs,
                        ..
                    } = ctx.trees[call_id].kind
                    {
                        if !prefix_fwd.is_empty() {
                            let mut combined = prefix_fwd;
                            combined.append(cargs);
                            *cargs = combined;
                        }
                        cargs.extend(suffix_fwd);
                    }
                } else if let Some((nsym, osym)) = enum_params {
                    let enum_ctor = Self::lookup_method(
                        ctx,
                        ctx.symtab.enum_type,
                        ctx.names.init,
                        &[ctx.symtab.string_type, ctx.symtab.int_type],
                        ctx.symtab.void_type,
                        false,
                    );
                    let super_ident = ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: Some(ctx.syms[enum_ctor].ty),
                        kind: TreeKind::Ident {
                            name: ctx.names._super,
                            sym: Some(enum_ctor),
                        },
                    });
                    let name_arg = Self::make_ident(ctx, pos, nsym);
                    let ord_arg = Self::make_ident(ctx, pos, osym);
                    let super_call = ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: Some(ctx.symtab.void_type),
                        kind: TreeKind::Apply {
                            typeargs: Vec::new(),
                            meth: super_ident,
                            args: vec![name_arg, ord_arg],
                            varargs_element: None,
                            poly_kind: PolyKind::Standalone,
                        },
                    });
                    let super_stmt = ctx
                        .trees
                        .alloc(TreeNode::new(pos, TreeKind::Exec { expr: super_call }));
                    new_stats.insert(0, super_stmt);
                }

                // Initialize `this.val$x = val$x;` BEFORE `super(...)` (when not `this(...)`),
                // and schedule `this$0` null-check / assignment for `lower_class_decl` finalization.
                if !is_self_call && (this_param.is_some() || !cap_params.is_empty()) {
                    let mut pre_init = Vec::new();
                    for (vf, psym) in cap_params {
                        let fty = types::erasure(ctx, ctx.syms[vf].ty);
                        let this_expr = Self::make_this(ctx, pos, csym);
                        let lhs = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(fty),
                            kind: TreeKind::Select {
                                selected: this_expr,
                                name: ctx.syms[vf].name,
                                sym: Some(vf),
                            },
                        });
                        let rhs = Self::make_ident(ctx, pos, psym);
                        let asg = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(fty),
                            kind: TreeKind::Assign { lhs, rhs },
                        });
                        pre_init.push(ctx.trees.alloc(TreeNode::new(pos, TreeKind::Exec { expr: asg })));
                    }
                    let outer_this_insert_idx = pre_init.len();
                    if let Some((_, psym)) = this_param
                        && let Some(st) = self.class_stack.last_mut()
                    {
                        let body_pos = ctx.trees[b].pos;
                        st.ctors_needing_outer_this
                            .push((b, outer_this_insert_idx, body_pos, psym));
                    }
                    pre_init.append(&mut new_stats);
                    new_stats = pre_init;
                }

                if let TreeKind::Block {
                    stats: ref mut ss, ..
                } = ctx.trees[b].kind
                {
                    *ss = new_stats;
                }
            }
        }

        if let TreeKind::MethodDecl {
            params: ref mut ps,
            body: ref mut bd,
            ..
        } = ctx.trees[tree].kind
        {
            *ps = params;
            *bd = lowered_body;
        }

        self.current_method = prev_method;
        self.current_return_type = prev_ret;
        tree
    }

    // ========================================================================
    // Main recursive AST visitor
    // ========================================================================

    fn translate_list(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        list: Vec<TreeId>,
    ) -> Vec<TreeId> {
        list.into_iter()
            .map(|t| self.translate(ctx, t, None))
            .collect()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "1:1 javac Lower.java visitor across all JCTree variants"
    )]
    fn translate(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        target: Option<TypeId>,
    ) -> TreeId {
        let res = match ctx.trees[tree].kind.clone() {
            TreeKind::ClassDecl { .. } => {
                // Local class inside a method body: flatten into `self.translated` and replace with `Skip`.
                let pos = ctx.trees[tree].pos;
                let _ = self.lower_class_decl(ctx, tree);
                ctx.trees.alloc(TreeNode::new(pos, TreeKind::Skip))
            }
            TreeKind::MethodDecl { .. } => self.lower_method_decl(ctx, tree),
            TreeKind::VarDecl { init, sym, .. } => {
                let var_ty = sym
                    .map(|s| types::erasure(ctx, ctx.syms[s].ty))
                    .or(ctx.trees[tree].ty);
                let new_init = init.map(|e| self.translate(ctx, e, var_ty));
                if let TreeKind::VarDecl {
                    init: ref mut ini, ..
                } = ctx.trees[tree].kind
                {
                    *ini = new_init;
                }
                tree
            }
            TreeKind::Block { stats, .. } => {
                let new_stats = self.translate_list(ctx, stats);
                if let TreeKind::Block {
                    stats: ref mut ss, ..
                } = ctx.trees[tree].kind
                {
                    *ss = new_stats;
                }
                tree
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                self.lower_enhanced_for(ctx, tree, var, expr, body)
            }
            TreeKind::WhileLoop { cond, body } => {
                let nc = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
                let nb = self.translate(ctx, body, None);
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
            TreeKind::DoWhileLoop { body, cond } => {
                let nb = self.translate(ctx, body, None);
                let nc = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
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
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                let ni = self.translate_list(ctx, init);
                let nc = cond.map(|c| self.translate(ctx, c, Some(ctx.symtab.boolean_type)));
                let ns = self.translate_list(ctx, step);
                let nb = self.translate(ctx, body, None);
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
            TreeKind::LabeledStatement { body, .. } => {
                let nb = self.translate(ctx, body, None);
                if let TreeKind::LabeledStatement {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = nb;
                }
                tree
            }
            TreeKind::Switch {
                selector,
                cases,
                pattern_switch,
                ..
            } => self.lower_switch(ctx, tree, selector, cases, pattern_switch, false),
            TreeKind::SwitchExpression {
                selector,
                cases,
                pattern_switch,
                ..
            } => {
                let sw_ty = ctx.trees[tree].ty.unwrap_or(ctx.symtab.object_type);
                self.switch_expr_types.push(sw_ty);
                let res = self.lower_switch(ctx, tree, selector, cases, pattern_switch, true);
                self.switch_expr_types.pop();
                res
            }
            TreeKind::Case {
                labels,
                guard,
                stats,
                ..
            } => {
                let nl = self.translate_list(ctx, labels);
                let ng = guard.map(|g| self.translate(ctx, g, Some(ctx.symtab.boolean_type)));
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
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                finally_can_complete_normally,
            } => {
                let pos = ctx.trees[tree].pos;
                if !resources.is_empty() {
                    let twr_block = self.make_twr_block(ctx, pos, &resources, body, 0);
                    if catchers.is_empty() && finalizer.is_none() {
                        return self.translate(ctx, twr_block, None);
                    }
                    let outer = ctx.trees.alloc(TreeNode::new(
                        pos,
                        TreeKind::Try {
                            resources: Vec::new(),
                            body: twr_block,
                            catchers,
                            finalizer,
                            finally_can_complete_normally,
                        },
                    ));
                    return self.translate(ctx, outer, None);
                }

                // `Lower.visitTry`: elide empty-finally and empty-body try blocks.
                let has_body = match ctx.trees[body].kind {
                    TreeKind::Block { ref stats, .. } => !stats.is_empty(),
                    _ => true,
                };
                let has_catchers = !catchers.is_empty();
                let has_finally = finalizer.is_some_and(|f| match ctx.trees[f].kind {
                    TreeKind::Block { ref stats, .. } => !stats.is_empty(),
                    _ => true,
                });
                if !has_catchers && !has_finally {
                    return self.translate(ctx, body, None);
                }
                if !has_body {
                    return if let Some(fin) = finalizer
                        && has_finally
                    {
                        self.translate(ctx, fin, None)
                    } else {
                        self.translate(ctx, body, None)
                    };
                }

                let lowered_body = self.translate(ctx, body, None);
                let lc = self.translate_list(ctx, catchers);
                let lf = finalizer.map(|f| self.translate(ctx, f, None));
                if let TreeKind::Try {
                    body: ref mut bd,
                    catchers: ref mut cs,
                    finalizer: ref mut fnz,
                    ..
                } = ctx.trees[tree].kind
                {
                    *bd = lowered_body;
                    *cs = lc;
                    *fnz = lf;
                }
                tree
            }
            TreeKind::Catch { param, body } => {
                let nb = self.translate(ctx, body, None);
                if let TreeKind::Catch {
                    body: ref mut b, ..
                } = ctx.trees[tree].kind
                {
                    *b = nb;
                }
                let _ = param;
                tree
            }
            TreeKind::Synchronized { lock, body } => {
                let nl = self.translate(ctx, lock, None);
                let nb = self.translate(ctx, body, None);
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
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                let nc = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
                let nt = self.translate(ctx, thenpart, None);
                let ne = elsepart.map(|e| self.translate(ctx, e, None));
                if let TreeKind::If {
                    cond: ref mut c,
                    thenpart: ref mut t,
                    elsepart: ref mut e,
                } = ctx.trees[tree].kind
                {
                    *c = nc;
                    *t = nt;
                    *e = ne;
                }
                tree
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let cty = ctx.trees[tree].ty;
                let nc = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
                let nt = self.translate(ctx, truepart, cty);
                let nf = self.translate(ctx, falsepart, cty);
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
            TreeKind::Assert { cond, detail } => {
                let pos = ctx.trees[tree].pos;
                let ad_sym = self.get_or_make_assertions_disabled(ctx, pos);
                let nc = self.translate(ctx, cond, Some(ctx.symtab.boolean_type));
                let nd = detail.map(|d| self.translate(ctx, d, None));

                // `if (!$assertionsDisabled && !cond) throw new AssertionError(detail);`
                let ad_ident = Self::make_ident(ctx, pos, ad_sym);
                let not_ad = Self::make_unary(ctx, pos, UnaryOp::Not, ad_ident);
                let not_cond = Self::make_unary(ctx, pos, UnaryOp::Not, nc);
                let full_cond = Self::make_binary(ctx, pos, BinaryOp::And, not_ad, not_cond);

                let ae_ty = ctx.symtab.assertion_error_type;
                let (ctor_params, ctor_args): (Vec<TypeId>, Vec<TreeId>) = if let Some(d) = nd {
                    let dty = ctx.trees[d].ty.unwrap_or(ctx.symtab.object_type);
                    let pty = match ctx.types[dty].tag {
                        TypeTag::Boolean
                        | TypeTag::Char
                        | TypeTag::Int
                        | TypeTag::Long
                        | TypeTag::Float
                        | TypeTag::Double => dty,
                        TypeTag::Byte | TypeTag::Short => ctx.symtab.int_type,
                        _ => ctx.symtab.object_type,
                    };
                    (vec![pty], vec![d])
                } else {
                    (Vec::new(), Vec::new())
                };
                let ae_ctor = Self::lookup_method(
                    ctx,
                    ae_ty,
                    ctx.names.init,
                    &ctor_params,
                    ctx.symtab.void_type,
                    false,
                );
                let ae_clazz = Self::make_type_tree(ctx, pos, ae_ty);
                let new_ae = ctx.trees.alloc(TreeNode {
                    pos,
                    end_pos: pos,
                    ty: Some(ae_ty),
                    kind: TreeKind::NewClass {
                        encl: None,
                        typeargs: Vec::new(),
                        clazz: ae_clazz,
                        args: ctor_args,
                        def: None,
                        constructor: Some(ae_ctor),
                        varargs_element: None,
                        constructor_type: Some(ctx.syms[ae_ctor].ty),
                        poly_kind: PolyKind::Standalone,
                    },
                });
                let throw_ae = ctx.trees.alloc(TreeNode::new(pos, TreeKind::Throw { expr: new_ae }));
                ctx.trees.alloc(TreeNode::new(
                    pos,
                    TreeKind::If {
                        cond: full_cond,
                        thenpart: throw_ae,
                        elsepart: None,
                    },
                ))
            }
            TreeKind::Exec { expr } => {
                let ne = self.translate(ctx, expr, None);
                if let TreeKind::Exec { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                tree
            }
            TreeKind::Return { expr } => {
                let rpt = self.current_return_type;
                let ne = expr.map(|e| self.translate(ctx, e, rpt));
                if let TreeKind::Return { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                tree
            }
            TreeKind::Yield { value, target: ytarget } => {
                let ypt = self.switch_expr_types.last().copied();
                let nv = self.translate(ctx, value, ypt);
                let new_target = ytarget.map(|t| *self.target_remap.get(&t).unwrap_or(&t));
                if let TreeKind::Yield {
                    value: ref mut v,
                    target: ref mut t,
                } = ctx.trees[tree].kind
                {
                    *v = nv;
                    *t = new_target;
                }
                tree
            }
            TreeKind::Break { target: btarget, .. } => {
                if let Some(t) = btarget
                    && let Some(&remapped) = self.target_remap.get(&t)
                    && let TreeKind::Break {
                        target: ref mut bt, ..
                    } = ctx.trees[tree].kind
                {
                    *bt = Some(remapped);
                }
                tree
            }
            TreeKind::Continue { target: ctarget, .. } => {
                if let Some(t) = ctarget
                    && let Some(&remapped) = self.target_remap.get(&t)
                    && let TreeKind::Continue {
                        target: ref mut ct, ..
                    } = ctx.trees[tree].kind
                {
                    *ct = Some(remapped);
                }
                tree
            }
            TreeKind::Throw { expr } => {
                let ne = self.translate(ctx, expr, None);
                if let TreeKind::Throw { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                tree
            }
            TreeKind::Apply {
                meth,
                args,
                varargs_element,
                ..
            } => {
                let pos = ctx.trees[tree].pos;
                // Check for qualified `Outer.super.m(...)` -> `Outer.access$NNN(outerThis, args...)`.
                if let TreeKind::Select {
                    selected,
                    sym: Some(msym),
                    ..
                } = ctx.trees[meth].kind
                    && let TreeKind::Select {
                        selected: qual_cls,
                        name: sup_name,
                        ..
                    } = ctx.trees[selected].kind
                    && sup_name == ctx.names._super
                    && let Some(outer_cls) = tree_info::symbol(&ctx.trees, qual_cls)
                    && let Some(access_sym) =
                        self.get_or_make_access_method(ctx, pos, outer_cls, msym, true)
                {
                    let em = types::erasure(ctx, ctx.syms[msym].ty);
                    let ptypes = types::param_types(ctx, em);
                    let mut packed = self.pack_varargs(ctx, pos, args, &ptypes, varargs_element);
                    if !ctx.syms[msym].is_static() {
                        packed.insert(0, self.make_outer_this(ctx, pos, outer_cls));
                    }
                    let outer_tree = Self::make_type_tree(ctx, pos, ctx.syms[outer_cls].ty);
                    let access_call =
                        Self::make_call(ctx, pos, outer_tree, access_sym, packed);
                    return self.box_or_unbox(ctx, access_call, target);
                }

                let nm = self.translate(ctx, meth, None);
                let ptypes = tree_info::symbol(&ctx.trees, nm)
                    .map(|s| {
                        let e = types::erasure(ctx, ctx.syms[s].ty);
                        types::param_types(ctx, e)
                    })
                    .unwrap_or_default();
                let na = self.pack_varargs(ctx, pos, args, &ptypes, varargs_element);
                if let TreeKind::Apply {
                    meth: ref mut m,
                    args: ref mut a,
                    varargs_element: ref mut ve,
                    ..
                } = ctx.trees[tree].kind
                {
                    *m = nm;
                    *a = na;
                    *ve = None;
                }
                tree
            }
            TreeKind::NewClass {
                encl,
                args,
                def,
                constructor,
                varargs_element,
                ..
            } => {
                let pos = ctx.trees[tree].pos;
                let mut target_cls: Option<SymId> = constructor.and_then(|c| ctx.syms[c].owner);
                let mut resolved_ctor = constructor;
                if let Some(d) = def {
                    if let TreeKind::ClassDecl {
                        ref defs,
                        sym: Some(dsym),
                        ..
                    } = ctx.trees[d].kind
                    {
                        target_cls = Some(dsym);
                        // Ensure anonymous `NewClass.constructor` points to the anonymous
                        // subclass's own `<init>` constructor rather than the super constructor.
                        if resolved_ctor.and_then(|c| ctx.syms[c].owner) != Some(dsym) {
                            for &mem in defs {
                                if let TreeKind::MethodDecl {
                                    name,
                                    sym: Some(msym),
                                    ..
                                } = ctx.trees[mem].kind
                                    && name == ctx.names.init
                                {
                                    resolved_ctor = Some(msym);
                                    break;
                                }
                            }
                        }
                    }
                    let _ = self.lower_class_decl(ctx, d);
                }
                let mut ptypes = resolved_ctor
                    .map(|s| {
                        let e = ctx.syms[s]
                            .erasure_field
                            .unwrap_or_else(|| types::erasure(ctx, ctx.syms[s].ty));
                        types::param_types(ctx, e)
                    })
                    .unwrap_or_default();
                // Enum constant `NewClass` already has `($enum$name, $enum$ordinal)` prepended by
                // `synthesize_enum_members`, while the enum constructor symbol may not yet have been
                // lowered when enum constant fields are visited first.
                if let Some(ctor_sym) = resolved_ctor
                    && let Some(owner) = ctx.syms[ctor_sym].owner
                    && ctx.syms[owner].is_enum()
                    && let SymKind::Method(ref m) = ctx.syms[ctor_sym].detail
                    && m.extra_params.is_empty()
                {
                    ptypes.insert(0, ctx.symtab.int_type);
                    ptypes.insert(0, ctx.symtab.string_type);
                }
                let mut lowered_args = self.pack_varargs(ctx, pos, args, &ptypes, varargs_element);

                // Inject enclosing instance (`this$0`) and captured locals (`val$x`) into `NewClass` args!
                if let Some(tcls) = target_cls {
                    let cap = self.class_captures.get(&tcls).cloned();
                    if let Some(c) = cap {
                        if c.this_field.is_some() {
                            let outer_arg = if let Some(e) = encl {
                                self.translate(ctx, e, None)
                            } else if let Some(encl_cls) = c.encl_class {
                                self.make_outer_this(ctx, pos, encl_cls)
                            } else {
                                Self::make_this(ctx, pos, self.current_class_sym(ctx))
                            };
                            lowered_args.insert(0, outer_arg);
                        }
                        for (orig_local, _) in c.captured_fields {
                            let ident = Self::make_ident(ctx, pos, orig_local);
                            let lowered_cap = self.translate(ctx, ident, None);
                            lowered_args.push(lowered_cap);
                        }
                    } else if let Some(e) = encl {
                        let le = self.translate(ctx, e, None);
                        lowered_args.insert(0, le);
                    }
                }

                if let TreeKind::NewClass {
                    encl: ref mut en,
                    args: ref mut a,
                    def: ref mut df,
                    constructor: ref mut ctor_slot,
                    varargs_element: ref mut ve,
                    ..
                } = ctx.trees[tree].kind
                {
                    *en = None;
                    *a = lowered_args;
                    *df = None;
                    *ctor_slot = resolved_ctor;
                    *ve = None;
                }
                tree
            }
            TreeKind::NewArray { dims, elems, .. } => {
                let nd: Vec<TreeId> = dims
                    .into_iter()
                    .map(|d| self.translate(ctx, d, Some(ctx.symtab.int_type)))
                    .collect();
                let elem_ty = ctx.trees[tree].ty.and_then(|t| types::elemtype(ctx, t));
                let ne = elems.map(|es| {
                    es.into_iter()
                        .map(|e| self.translate(ctx, e, elem_ty))
                        .collect()
                });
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
            TreeKind::Assign { lhs, rhs } => {
                let nl = self.translate(ctx, lhs, None);
                let l_ty = ctx.trees[nl].ty;
                let nr = self.translate(ctx, rhs, l_ty);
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
            TreeKind::AssignOp {
                op,
                lhs,
                rhs,
                operator,
            } => {
                let pos = ctx.trees[tree].pos;
                let nl = self.translate(ctx, lhs, None);
                let l_ty = ctx.trees[nl].ty.unwrap_or(ctx.symtab.int_type);
                let r_pt = operator
                    .and_then(|s| types::param_types(ctx, ctx.syms[s].ty).get(1).copied());
                let nr = self.translate(ctx, rhs, r_pt);

                // Boxed compound assignment (`Integer x; x += 1;` or `a[i++] += 1;`)!
                let l_unboxed = types::unboxed_type(ctx, l_ty);
                if !types::is_primitive(ctx, l_ty)
                    && !types::is_same_type(ctx, l_ty, ctx.symtab.string_type)
                    && types::is_primitive(ctx, l_unboxed)
                {
                    self.lower_boxed_assign_op(ctx, pos, op, nl, nr, l_ty)
                } else {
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
            }
            TreeKind::Unary { op, arg, operator } => {
                let pos = ctx.trees[tree].pos;
                if matches!(
                    op,
                    UnaryOp::PreInc | UnaryOp::PostInc | UnaryOp::PreDec | UnaryOp::PostDec
                ) {
                    let na = self.translate(ctx, arg, None);
                    let a_ty = ctx.trees[na].ty.unwrap_or(ctx.symtab.int_type);
                    let a_unboxed = types::unboxed_type(ctx, a_ty);
                    if !types::is_primitive(ctx, a_ty) && types::is_primitive(ctx, a_unboxed) {
                        self.lower_boxed_inc_dec(ctx, pos, op, na, a_ty)
                    } else {
                        if let TreeKind::Unary {
                            arg: ref mut a, ..
                        } = ctx.trees[tree].kind
                        {
                            *a = na;
                        }
                        tree
                    }
                } else {
                    let arg_pt = if op == UnaryOp::NullChk {
                        None
                    } else {
                        operator.and_then(|s| types::param_types(ctx, ctx.syms[s].ty).first().copied())
                    };
                    let na = self.translate(ctx, arg, arg_pt);
                    if let TreeKind::Unary {
                        arg: ref mut a, ..
                    } = ctx.trees[tree].kind
                    {
                        *a = na;
                    }
                    tree
                }
            }
            TreeKind::Binary {
                lhs, rhs, operator, ..
            } => {
                let op_params = operator
                    .map(|s| types::param_types(ctx, ctx.syms[s].ty))
                    .unwrap_or_default();
                let nl = self.translate(ctx, lhs, op_params.first().copied());
                let nr = self.translate(ctx, rhs, op_params.get(1).copied());
                if let TreeKind::Binary {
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
            TreeKind::TypeCast { clazz, expr } => {
                let cast_ty = ctx.trees[tree].ty;
                let ne = self.translate(ctx, expr, cast_ty);
                if let TreeKind::TypeCast {
                    clazz: _,
                    expr: ref mut e,
                } = ctx.trees[tree].kind
                {
                    *e = ne;
                }
                let _ = clazz;
                tree
            }
            TreeKind::InstanceOf { expr, .. } => {
                let ne = self.translate(ctx, expr, None);
                if let TreeKind::InstanceOf {
                    expr: ref mut e, ..
                } = ctx.trees[tree].kind
                {
                    *e = ne;
                }
                tree
            }
            TreeKind::Indexed { indexed, index } => {
                let na = self.translate(ctx, indexed, None);
                let ni = self.translate(ctx, index, Some(ctx.symtab.int_type));
                if let TreeKind::Indexed {
                    indexed: ref mut a,
                    index: ref mut i,
                } = ctx.trees[tree].kind
                {
                    *a = na;
                    *i = ni;
                }
                tree
            }
            TreeKind::Select {
                selected,
                name,
                sym,
            } => {
                let pos = ctx.trees[tree].pos;
                // Primitive `.class` (`int.class`, `void.class`) -> `Integer.TYPE`, `Void.TYPE`!
                if name == ctx.names._class
                    && let Some(sel_ty) = ctx.trees[selected].ty
                    && types::is_primitive_or_void(ctx, sel_ty)
                {
                    let tag = ctx.types[sel_ty].tag;
                    if let Some(boxed_ty) = ctx.symtab.boxed_type(tag)
                        && let Some(boxed_sym) = ctx.types[boxed_ty].tsym
                    {
                        let type_name = ctx.names.from_str("TYPE");
                        let type_field = ctx
                            .complete_and_lookup_field(boxed_sym, type_name)
                            .unwrap_or_else(|| {
                                ctx.syms.alloc(SymData {
                                    kind: Kind::Var,
                                    flags: flags::PUBLIC | flags::STATIC | flags::FINAL,
                                    name: type_name,
                                    owner: Some(boxed_sym),
                                    ty: ctx.symtab.class_type,
                                    erasure_field: Some(ctx.symtab.class_type),
                                    completer: Completer::None,
                                    metadata: Default::default(),
                                    detail: SymKind::Var(VarSymData::default()),
                                })
                            });
                        let boxed_tree = Self::make_type_tree(ctx, pos, boxed_ty);
                        let res_sel = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(ctx.symtab.class_type),
                            kind: TreeKind::Select {
                                selected: boxed_tree,
                                name: type_name,
                                sym: Some(type_field),
                            },
                        });
                        return self.box_or_unbox(ctx, res_sel, target);
                    }
                }

                // Qualified `Outer.this` -> `this.this$0` chain!
                if name == ctx.names._this
                    && let Some(outer_cls) = tree_info::symbol(&ctx.trees, selected)
                {
                    let outer_this = self.make_outer_this(ctx, pos, outer_cls);
                    return self.box_or_unbox(ctx, outer_this, target);
                }

                let ns = self.translate(ctx, selected, None);
                if let TreeKind::Select {
                    selected: ref mut s,
                    ..
                } = ctx.trees[tree].kind
                {
                    *s = ns;
                }
                let _ = sym;
                tree
            }
            TreeKind::Ident { sym: Some(s), .. } => {
                let pos = ctx.trees[tree].pos;
                // Rewrite captured outer local variable to `this.val$x` (or outer `this$0.val$x`).
                if let Some(state) = self.class_stack.last()
                    && let Some(&vf) = state.capture.captured_map.get(&s)
                {
                    let csym = state.class_sym;
                    let fty = types::erasure(ctx, ctx.syms[vf].ty);
                    let this_expr = Self::make_this(ctx, pos, csym);
                    let read = ctx.trees.alloc(TreeNode {
                        pos,
                        end_pos: pos,
                        ty: Some(fty),
                        kind: TreeKind::Select {
                            selected: this_expr,
                            name: ctx.syms[vf].name,
                            sym: Some(vf),
                        },
                    });
                    return self.box_or_unbox(ctx, read, target);
                }

                // Implicit reference to instance member of an enclosing outer class -> `this$0.member`!
                if matches!(ctx.syms[s].kind, Kind::Var | Kind::Mth)
                    && !ctx.syms[s].is_static()
                    && let Some(owner) = ctx.syms[s].owner
                    && matches!(ctx.syms[owner].detail, SymKind::Class(_))
                {
                    let cur_cls = self.current_class_sym(ctx);
                    if owner != cur_cls && !types::is_subclass(ctx, cur_cls, owner) {
                        let outer_recv = self.make_outer_this(ctx, pos, owner);
                        let sty = types::erasure(ctx, ctx.syms[s].ty);
                        let sel = ctx.trees.alloc(TreeNode {
                            pos,
                            end_pos: pos,
                            ty: Some(sty),
                            kind: TreeKind::Select {
                                selected: outer_recv,
                                name: ctx.syms[s].name,
                                sym: Some(s),
                            },
                        });
                        return self.box_or_unbox(ctx, sel, target);
                    }
                }

                tree
            }
            TreeKind::Parens { expr } => {
                let ne = self.translate(ctx, expr, target);
                if let TreeKind::Parens { expr: ref mut e } = ctx.trees[tree].kind {
                    *e = ne;
                }
                ctx.trees[tree].ty = ctx.trees[ne].ty;
                return tree;
            }
            TreeKind::LetExpr { defs, expr } => {
                let nd = self.translate_list(ctx, defs);
                let ne = self.translate(ctx, expr, target);
                if let TreeKind::LetExpr {
                    defs: ref mut d,
                    expr: ref mut e,
                } = ctx.trees[tree].kind
                {
                    *d = nd;
                    *e = ne;
                }
                ctx.trees[tree].ty = ctx.trees[ne].ty;
                return tree;
            }
            _ => tree,
        };

        self.box_or_unbox(ctx, res, target)
    }

    fn lower_switch(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        tree: TreeId,
        selector: TreeId,
        cases: Vec<TreeId>,
        pattern_switch: bool,
        is_expr: bool,
    ) -> TreeId {
        let sel_ty = ctx.trees[selector].ty.unwrap_or(ctx.symtab.int_type);

        // Pattern switches were already lowered by `TransPatterns` to `int` switches with `typeSwitch`/`enumSwitch`.
        if pattern_switch {
            let ns = self.translate(ctx, selector, Some(ctx.symtab.int_type));
            let ncs = self.translate_list(ctx, cases);
            match &mut ctx.trees[tree].kind {
                TreeKind::Switch {
                    selector: s,
                    cases: cs,
                    ..
                }
                | TreeKind::SwitchExpression {
                    selector: s,
                    cases: cs,
                    ..
                } => {
                    *s = ns;
                    *cs = ncs;
                }
                _ => {}
            }
            return tree;
        }

        // String switch -> two-stage `hashCode()` + `equals()` + index switch.
        if types::is_same_type(ctx, sel_ty, ctx.symtab.string_type) {
            let ns = self.translate(ctx, selector, Some(ctx.symtab.string_type));
            let ncs = self.translate_list(ctx, cases);
            return self.lower_string_switch(ctx, tree, ns, ncs, is_expr);
        }

        // Enum switch -> `$SwitchMap$` synthetic helper class + `ordinal()`.
        if let Some(esym) = ctx.types[sel_ty].tsym
            && ctx.syms[esym].is_enum()
        {
            let ns = self.translate(ctx, selector, None);
            let ncs = self.translate_list(ctx, cases);
            return self.lower_enum_switch(ctx, tree, ns, esym, ncs, is_expr);
        }

        // Primitive / boxed integer switch: unbox selector if boxed, flatten multi-label cases,
        // and append `break` to `CaseKind::Rule` cases in statement switches.
        let ns = self.translate(ctx, selector, Some(ctx.symtab.int_type));
        let mut flat_cases: Vec<TreeId> = Vec::new();
        for case_tree in cases {
            let cpos = ctx.trees[case_tree].pos;
            let (case_kind, labels, stats, completes_normally) =
                match ctx.trees[case_tree].kind.clone() {
                    TreeKind::Case {
                        case_kind,
                        labels,
                        stats,
                        completes_normally,
                        ..
                    } => (case_kind, labels, stats, completes_normally),
                    _ => {
                        flat_cases.push(case_tree);
                        continue;
                    }
                };
            let mut lowered_stats = self.translate_list(ctx, stats);
            if !is_expr && case_kind == CaseKind::Rule {
                let brk = ctx.trees.alloc(TreeNode::new(
                    cpos,
                    TreeKind::Break {
                        label: None,
                        target: Some(tree),
                    },
                ));
                lowered_stats.push(brk);
            }
            if labels.len() <= 1 {
                if let TreeKind::Case {
                    stats: ref mut ss, ..
                } = ctx.trees[case_tree].kind
                {
                    *ss = lowered_stats;
                }
                flat_cases.push(case_tree);
            } else {
                let last_li = labels.len() - 1;
                for (li, lbl) in labels.into_iter().enumerate() {
                    let cstats = if li == last_li {
                        std::mem::take(&mut lowered_stats)
                    } else {
                        Vec::new()
                    };
                    flat_cases.push(ctx.trees.alloc(TreeNode::new(
                        cpos,
                        TreeKind::Case {
                            case_kind: CaseKind::Statement,
                            labels: vec![lbl],
                            guard: None,
                            stats: cstats,
                            completes_normally: li != last_li || completes_normally,
                        },
                    )));
                }
            }
        }

        match &mut ctx.trees[tree].kind {
            TreeKind::Switch {
                selector: s,
                cases: cs,
                ..
            }
            | TreeKind::SwitchExpression {
                selector: s,
                cases: cs,
                ..
            } => {
                *s = ns;
                *cs = flat_cases;
            }
            _ => {}
        }
        tree
    }
}

trait FieldLookupExt {
    fn complete_and_lookup_field(&mut self, csym: SymId, name: NameId) -> Option<SymId>;
}

impl FieldLookupExt for CompilerContext<'_> {
    fn complete_and_lookup_field(&mut self, csym: SymId, name: NameId) -> Option<SymId> {
        self.complete(csym);
        let sc = match &self.syms[csym].detail {
            SymKind::Class(c) => c.members_field?,
            _ => return None,
        };
        self.scopes
            .get_symbols_by_name(sc, name)
            .into_iter()
            .find(|&s| self.syms[s].kind == Kind::Var)
    }
}
