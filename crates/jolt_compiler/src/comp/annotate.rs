/*
 * Copyright (c) 2003, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
//! Rust port of OpenJDK javac 25.0.3 `comp/Annotate.java`.

#![expect(dead_code, reason = "cross-module contract signatures")]

use std::cell::RefCell;
use std::collections::VecDeque;

use hashbrown::HashMap;

use crate::code::{
    Attribute, Compound, ConstValue, Kind, LintCategory, RetentionPolicy, SymId, SymKind, TypeId,
    TypeTag, flags, types,
};
use crate::comp::env::EnvId;
use crate::comp::{attr, check, const_fold, resolve};
use crate::context::CompilerContext;
use crate::tree::{TreeId, TreeKind, tree_info};

/// Queued annotation work item flushed once declaration entry completes.
enum AnnotateTask {
    DeclAnnotations {
        annotations: Vec<TreeId>,
        env: EnvId,
        sym: SymId,
    },
    DefaultValue {
        expr: TreeId,
        env: EnvId,
        msym: SymId,
    },
}

struct AnnotateState {
    enter_count: u32,
    flushing: bool,
    /// Priority queue for `@Retention`/`@Target`/`@Repeatable`/`@Documented`/`@Inherited`
    /// on annotation type declarations so metadata is ready before uses are validated.
    meta_queue: VecDeque<AnnotateTask>,
    /// Normal declaration annotation & default-value queue.
    normal_queue: VecDeque<AnnotateTask>,
}

impl AnnotateState {
    const fn new() -> Self {
        Self {
            enter_count: 0,
            flushing: false,
            meta_queue: VecDeque::new(),
            normal_queue: VecDeque::new(),
        }
    }
}

thread_local! {
    static STATE: RefCell<AnnotateState> = const { RefCell::new(AnnotateState::new()) };
}

/// Clear all per-thread annotation queues at the start of a new compilation.
pub(crate) fn reset() {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.enter_count = 0;
        st.flushing = false;
        st.meta_queue.clear();
        st.normal_queue.clear();
    });
}

/// Defer annotation flushing while entering declarations (`Annotate.blockAnnotations`).
pub(crate) fn block_annotations() {
    STATE.with(|s| {
        s.borrow_mut().enter_count += 1;
    });
}

/// Unblock annotation flushing and flush if count reaches zero (`Annotate.unblockAnnotations`).
pub(crate) fn unblock_annotations(ctx: &mut CompilerContext<'_>) {
    let should_flush = STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.enter_count = st.enter_count.saturating_sub(1);
        st.enter_count == 0
    });
    if should_flush {
        flush(ctx);
    }
}

/// Queue declaration annotations for deferred attribution (`Annotate.annotateLater`).
pub(crate) fn annotate_later(
    ctx: &mut CompilerContext<'_>,
    annotations: &[TreeId],
    env: EnvId,
    sym: SymId,
) {
    if annotations.is_empty() {
        return;
    }
    let is_ann_type = (ctx.syms[sym].flags & flags::ANNOTATION) != 0;
    let task = AnnotateTask::DeclAnnotations {
        annotations: annotations.to_vec(),
        env,
        sym,
    };
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        if is_ann_type {
            st.meta_queue.push_back(task);
        } else {
            st.normal_queue.push_back(task);
        }
    });
}

/// Queue an annotation interface element's `default` value for evaluation
/// (`Annotate.annotateDefaultValueLater`).
pub(crate) fn annotate_default_value_later(
    _ctx: &mut CompilerContext<'_>,
    default_expr: TreeId,
    env: EnvId,
    msym: SymId,
) {
    STATE.with(|s| {
        s.borrow_mut()
            .normal_queue
            .push_back(AnnotateTask::DefaultValue {
                expr: default_expr,
                env,
                msym,
            });
    });
}

/// Drain all queued annotation tasks (`Annotate.flush`).
pub(crate) fn flush(ctx: &mut CompilerContext<'_>) {
    let already_flushing = STATE.with(|s| {
        let mut st = s.borrow_mut();
        if st.flushing {
            true
        } else {
            st.flushing = true;
            false
        }
    });
    if already_flushing {
        return;
    }

    loop {
        let next = STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.meta_queue
                .pop_front()
                .or_else(|| st.normal_queue.pop_front())
        });
        let Some(task) = next else {
            break;
        };

        match task {
            AnnotateTask::DeclAnnotations {
                annotations,
                env,
                sym,
            } => {
                let src_idx = env_source_index(ctx, env);
                let prev = ctx.log.use_source(src_idx);
                enter_annotations(ctx, &annotations, env, sym);
                ctx.log.use_source(prev);
            }
            AnnotateTask::DefaultValue { expr, env, msym } => {
                let src_idx = env_source_index(ctx, env);
                let prev = ctx.log.use_source(src_idx);
                let expected = types::return_type(ctx, ctx.syms[msym].ty);
                let val = attribute_annotation_value(ctx, expected, expr, env);
                if let SymKind::Method(ref mut mdata) = ctx.syms[msym].detail {
                    mdata.default_value = Some(val);
                }
                ctx.log.use_source(prev);
            }
        }
    }

    STATE.with(|s| {
        s.borrow_mut().flushing = false;
    });
}

fn env_source_index(ctx: &CompilerContext<'_>, env: EnvId) -> Option<usize> {
    let toplevel = ctx.envs[env].toplevel;
    match ctx.trees[toplevel].kind {
        TreeKind::CompilationUnit { source_index, .. } => Some(source_index),
        _ => None,
    }
}

/// Immediately attribute `annotations` and attach the resulting `Compound`s to `sym.metadata`
/// (`Annotate.annotateNow` / `enterAnnotations`).
///
/// Handles:
/// - `@Retention`, `@Target`, `@Repeatable`, `@Documented`, `@Inherited` -> `AnnotationTypeMeta`
/// - `@Deprecated` (and `forRemoval = true`) -> `DEPRECATED_ANNOTATION` / `DEPRECATED_REMOVAL`
/// - `@SuppressWarnings` -> updates `ctx.envs[env].info.lint`
/// - `@Repeatable` container synthesis for repeated annotations
pub(crate) fn enter_annotations(
    ctx: &mut CompilerContext<'_>,
    annotations: &[TreeId],
    env: EnvId,
    sym: SymId,
) {
    if annotations.is_empty() {
        return;
    }

    let annotation_super = ctx.symtab.annotation_type;
    let mut attributed: Vec<(TreeId, Compound)> = Vec::with_capacity(annotations.len());

    for &ann_tree in annotations {
        let compound = attribute_annotation(ctx, ann_tree, annotation_super, env);
        attributed.push((ann_tree, compound));
    }

    // Group annotations by their annotation type symbol to detect duplicates / repeating annotations.
    let mut groups: Vec<(Option<SymId>, Vec<(TreeId, Compound)>)> = Vec::new();
    let mut group_index: HashMap<SymId, usize> = HashMap::new();

    for (ann_tree, compound) in attributed {
        let tsym = ctx.types[compound.ty].tsym;
        if let Some(ts) = tsym {
            if let Some(&idx) = group_index.get(&ts) {
                groups[idx].1.push((ann_tree, compound));
            } else {
                let idx = groups.len();
                group_index.insert(ts, idx);
                groups.push((Some(ts), vec![(ann_tree, compound)]));
            }
        } else {
            groups.push((None, vec![(ann_tree, compound)]));
        }
    }

    let mut final_compounds: Vec<Compound> = Vec::with_capacity(groups.len());

    for (tsym_opt, items) in groups {
        if items.len() == 1 {
            let (_, compound) = items.into_iter().next().unwrap();
            apply_special_annotation_effects(ctx, &compound, env, sym);
            final_compounds.push(compound);
        } else if let Some(tsym) = tsym_opt {
            ctx.complete(tsym);
            let container = match &ctx.syms[tsym].detail {
                SymKind::Class(c) => c
                    .annotation_type_metadata
                    .as_ref()
                    .and_then(|m| m.repeatable_container),
                _ => None,
            };
            if let Some(container_sym) = container {
                // Synthesize container annotation wrapping the repeated annotations.
                ctx.complete(container_sym);
                let container_ty = ctx.syms[container_sym].ty;
                let value_name = ctx.names.value;
                let value_meth = find_annotation_element(ctx, container_sym, value_name);
                let ann_elem_ty = ctx.syms[tsym].ty;
                let arr_ty = types::make_array_type(ctx, ann_elem_ty);
                let arr_values: Vec<Attribute> = items
                    .into_iter()
                    .map(|(_, c)| {
                        apply_special_annotation_effects(ctx, &c, env, sym);
                        Attribute::Compound(c)
                    })
                    .collect();
                let mut container_vals = Vec::new();
                if let Some(vm) = value_meth {
                    container_vals.push((
                        vm,
                        Attribute::Array {
                            ty: arr_ty,
                            values: arr_values,
                        },
                    ));
                }
                final_compounds.push(Compound {
                    ty: container_ty,
                    values: container_vals,
                    synthesized: true,
                });
            } else {
                // Not repeatable: keep the first and report duplicate error on subsequent ones.
                let mut iter = items.into_iter();
                if let Some((_, first)) = iter.next() {
                    apply_special_annotation_effects(ctx, &first, env, sym);
                    final_compounds.push(first);
                }
                for (dup_tree, _) in iter {
                    let pos = ctx.trees[dup_tree].pos;
                    let name = ctx.names.as_str(ctx.syms[tsym].name).to_owned();
                    ctx.log.error(
                        pos,
                        "compiler.err.duplicate.annotation.invalid.repeated",
                        vec![name.clone()],
                        format!("{name} is not a repeatable annotation interface"),
                    );
                }
            }
        } else {
            for (_, c) in items {
                final_compounds.push(c);
            }
        }
    }

    ctx.syms[sym].metadata.attributes.extend(final_compounds);

    // If `sym` is an annotation interface, ensure `annotation_type_metadata` is populated.
    if (ctx.syms[sym].flags & flags::ANNOTATION) != 0 {
        populate_annotation_type_metadata(ctx, sym);
    }
}

/// Early scan of annotations for `@Deprecated` during `TypeEnter` (`TypeEnter.markDeprecated`).
pub(crate) fn mark_deprecated(
    ctx: &mut CompilerContext<'_>,
    sym: SymId,
    annotations: &[TreeId],
    env: EnvId,
) {
    let dep_tsym = ctx.types[ctx.symtab.deprecated_type].tsym;
    for &ann_tree in annotations {
        let (ann_type_tree, args) = match &ctx.trees[ann_tree].kind {
            TreeKind::Annotation {
                annotation_type,
                args,
                ..
            } => (*annotation_type, args.clone()),
            _ => continue,
        };
        let ty = ctx.trees[ann_type_tree]
            .ty
            .unwrap_or_else(|| attr::attrib_type(ctx, ann_type_tree, env));
        if ctx.types[ty].tsym == dep_tsym && dep_tsym.is_some() {
            ctx.syms[sym].flags |= flags::DEPRECATED | flags::DEPRECATED_ANNOTATION;
            for arg in args {
                if let TreeKind::Assign { lhs, rhs } = ctx.trees[arg].kind
                    && let TreeKind::Ident { name, .. } = ctx.trees[lhs].kind
                    && name == ctx.names.for_removal
                    && is_true_literal(ctx, rhs)
                {
                    ctx.syms[sym].flags |= flags::DEPRECATED_REMOVAL;
                }
            }
        }
    }
}

fn is_true_literal(ctx: &CompilerContext<'_>, expr: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, expr);
    matches!(
        ctx.trees[inner].kind,
        TreeKind::Literal {
            typetag: TypeTag::Boolean,
            value: Some(ConstValue::Int(v)),
        } if v != 0
    )
}

/// Apply semantic side-effects of well-known annotations (`@Deprecated`, `@SuppressWarnings`,
/// meta-annotations).
fn apply_special_annotation_effects(
    ctx: &mut CompilerContext<'_>,
    compound: &Compound,
    env: EnvId,
    sym: SymId,
) {
    let Some(ann_sym) = ctx.types[compound.ty].tsym else {
        return;
    };

    // @Deprecated
    if Some(ann_sym) == ctx.types[ctx.symtab.deprecated_type].tsym {
        ctx.syms[sym].flags |= flags::DEPRECATED | flags::DEPRECATED_ANNOTATION;
        for &(msym, ref val) in &compound.values {
            if ctx.syms[msym].name == ctx.names.for_removal
                && let Attribute::Constant {
                    value: ConstValue::Int(v),
                    ..
                } = val
                && *v != 0
            {
                ctx.syms[sym].flags |= flags::DEPRECATED_REMOVAL;
            }
        }
        return;
    }

    // @SuppressWarnings
    if Some(ann_sym) == ctx.types[ctx.symtab.suppress_warnings_type].tsym {
        for &(msym, ref val) in &compound.values {
            if ctx.syms[msym].name == ctx.names.value {
                apply_suppress_warnings_value(ctx, val, env);
            }
        }
    }
}

fn apply_suppress_warnings_value(ctx: &mut CompilerContext<'_>, val: &Attribute, env: EnvId) {
    match val {
        Attribute::Constant {
            value: ConstValue::String(s),
            ..
        } => {
            if s == "all" {
                ctx.envs[env].info.lint.suppress_all();
            } else if let Some(cat) = LintCategory::from_option(s) {
                ctx.envs[env].info.lint.suppress(cat);
            }
        }
        Attribute::Array { values, .. } => {
            for item in values {
                apply_suppress_warnings_value(ctx, item, env);
            }
        }
        _ => {}
    }
}

/// Extract `@Retention`, `@Target`, `@Repeatable`, `@Documented`, `@Inherited` from `sym`'s
/// attributed `metadata.attributes` into `ClassSymData.annotation_type_metadata`.
fn populate_annotation_type_metadata(ctx: &mut CompilerContext<'_>, sym: SymId) {
    let attrs = ctx.syms[sym].metadata.attributes.clone();
    let retention_tsym = ctx.types[ctx.symtab.retention_type].tsym;
    let target_tsym = ctx.types[ctx.symtab.target_type].tsym;
    let repeatable_tsym = ctx.types[ctx.symtab.repeatable_type].tsym;
    let documented_tsym = ctx.types[ctx.symtab.documented_type].tsym;
    let inherited_tsym = ctx.types[ctx.symtab.inherited_type].tsym;

    let mut meta = match &ctx.syms[sym].detail {
        SymKind::Class(c) => c.annotation_type_metadata.clone().unwrap_or_default(),
        _ => return,
    };

    for compound in &attrs {
        let ann_sym = ctx.types[compound.ty].tsym;
        if ann_sym.is_none() {
            continue;
        }
        if ann_sym == retention_tsym {
            for &(msym, ref val) in &compound.values {
                if ctx.syms[msym].name == ctx.names.value
                    && let Attribute::Enum { value: ev, .. } = val
                {
                    let ename = ctx.syms[*ev].name;
                    if ename == ctx.names.ret_source {
                        meta.retention = Some(RetentionPolicy::Source);
                    } else if ename == ctx.names.ret_class {
                        meta.retention = Some(RetentionPolicy::Class);
                    } else if ename == ctx.names.ret_runtime {
                        meta.retention = Some(RetentionPolicy::Runtime);
                    }
                }
            }
        } else if ann_sym == target_tsym {
            meta.targets.clear();
            for &(msym, ref val) in &compound.values {
                if ctx.syms[msym].name == ctx.names.value {
                    collect_target_names(ctx, val, &mut meta.targets);
                }
            }
        } else if ann_sym == repeatable_tsym {
            for &(msym, ref val) in &compound.values {
                if ctx.syms[msym].name == ctx.names.value
                    && let Attribute::Class { class_type, .. } = val
                    && let Some(csym) = ctx.types[*class_type].tsym
                {
                    meta.repeatable_container = Some(csym);
                }
            }
        } else if ann_sym == documented_tsym {
            meta.documented = true;
        } else if ann_sym == inherited_tsym {
            meta.inherited = true;
        }
    }

    if let SymKind::Class(c) = &mut ctx.syms[sym].detail {
        c.annotation_type_metadata = Some(meta);
    }
}

fn collect_target_names(
    ctx: &CompilerContext<'_>,
    val: &Attribute,
    out: &mut Vec<crate::util::NameId>,
) {
    match val {
        Attribute::Enum { value, .. } => {
            out.push(ctx.syms[*value].name);
        }
        Attribute::Array { values, .. } => {
            for item in values {
                collect_target_names(ctx, item, out);
            }
        }
        _ => {}
    }
}

// =========================================================================
// Annotation attribution (`Annotate.attributeAnnotation` & element values)
// =========================================================================

/// Attribute a single `TreeKind::Annotation` node into an `Attribute::Compound`
/// (`Annotate.attributeAnnotation`).
pub(crate) fn attribute_annotation(
    ctx: &mut CompilerContext<'_>,
    ann_tree: TreeId,
    expected_annotation_type: TypeId,
    env: EnvId,
) -> Compound {
    let (ann_type_tree, mut args) = match &ctx.trees[ann_tree].kind {
        TreeKind::Annotation {
            annotation_type,
            args,
            ..
        } => (*annotation_type, args.clone()),
        _ => {
            return Compound {
                ty: ctx.symtab.err_type,
                values: Vec::new(),
                synthesized: false,
            };
        }
    };

    let ann_type_pos = ctx.trees[ann_type_tree].pos;
    let at = ctx.trees[ann_type_tree]
        .ty
        .unwrap_or_else(|| attr::attrib_type(ctx, ann_type_tree, env));
    let checked_ty = if expected_annotation_type == ctx.symtab.err_type {
        at
    } else {
        check::check_type(ctx, ann_type_pos, at, expected_annotation_type)
    };
    ctx.trees[ann_tree].ty = Some(checked_ty);

    let mut is_error = types::is_erroneous(ctx, checked_ty);
    if !is_error {
        if let Some(tsym) = ctx.types[checked_ty].tsym {
            ctx.complete(tsym);
            if (ctx.syms[tsym].flags & flags::ANNOTATION) == 0 {
                let name = ctx.names.as_str(ctx.syms[tsym].name).to_owned();
                ctx.log.error(
                    ann_type_pos,
                    "compiler.err.not.annotation.type",
                    vec![name.clone()],
                    format!("incompatible types: {name} cannot be converted to java.lang.annotation.Annotation"),
                );
                is_error = true;
            }
        } else {
            is_error = true;
        }
    }

    // Handle single-element shorthand: `@Foo(expr)` -> `@Foo(value = expr)`.
    let mut elided_value = false;
    if args.len() == 1 && !matches!(ctx.trees[args[0]].kind, TreeKind::Assign { .. }) {
        let rhs = args[0];
        let pos = ctx.trees[rhs].pos;
        let value_name = ctx.names.value;
        ctx.make.at(pos);
        let lhs = ctx.make.ident(&mut ctx.trees, value_name);
        let assign = ctx.make.assign(&mut ctx.trees, lhs, rhs);
        args[0] = assign;
        if let TreeKind::Annotation {
            args: ref mut a, ..
        } = ctx.trees[ann_tree].kind
        {
            a[0] = assign;
        }
        elided_value = true;
    }

    let mut values: Vec<(SymId, Attribute)> = Vec::with_capacity(args.len());
    for arg in args {
        if let Some(pair) =
            attribute_name_value_pair(ctx, arg, checked_ty, is_error, env, elided_value)
        {
            values.push(pair);
        }
    }

    Compound {
        ty: checked_ty,
        values,
        synthesized: false,
    }
}

fn attribute_name_value_pair(
    ctx: &mut CompilerContext<'_>,
    pair_tree: TreeId,
    ann_type: TypeId,
    bad_annotation: bool,
    env: EnvId,
    elided_value: bool,
) -> Option<(SymId, Attribute)> {
    let pair_pos = ctx.trees[pair_tree].pos;
    let TreeKind::Assign { lhs, rhs } = ctx.trees[pair_tree].kind else {
        ctx.log.error(
            pair_pos,
            "compiler.err.annotation.value.must.be.name.value",
            Vec::new(),
            "annotation values must be of the form 'name=value'".to_owned(),
        );
        let err = ctx.symtab.err_type;
        ctx.trees[pair_tree].ty = Some(err);
        let _ = attribute_annotation_value(ctx, err, pair_tree, env);
        return None;
    };

    let TreeKind::Ident { name, .. } = ctx.trees[lhs].kind else {
        ctx.log.error(
            pair_pos,
            "compiler.err.annotation.value.must.be.name.value",
            Vec::new(),
            "annotation values must be of the form 'name=value'".to_owned(),
        );
        let err = ctx.symtab.err_type;
        let _ = attribute_annotation_value(ctx, err, rhs, env);
        return None;
    };

    let lookup_pos = if elided_value {
        ctx.trees[rhs].pos
    } else {
        ctx.trees[lhs].pos
    };

    let ann_tsym = ctx.types[ann_type].tsym;
    let method_sym = ann_tsym.and_then(|ts| find_annotation_element(ctx, ts, name));

    let Some(msym) = method_sym else {
        if !bad_annotation {
            let mname = ctx.names.as_str(name).to_owned();
            let aname = ann_tsym
                .map(|s| ctx.names.as_str(ctx.syms[s].name).to_owned())
                .unwrap_or_default();
            ctx.log.error(
                lookup_pos,
                "compiler.err.cant.resolve.location",
                vec![mname.clone(), aname.clone()],
                format!("cannot find symbol: method {mname}() in annotation interface {aname}"),
            );
        }
        let err = ctx.symtab.err_type;
        let _ = attribute_annotation_value(ctx, err, rhs, env);
        return None;
    };

    let mtype = ctx.syms[msym].ty;
    if let TreeKind::Ident { ref mut sym, .. } = ctx.trees[lhs].kind {
        *sym = Some(msym);
    }
    ctx.trees[lhs].ty = Some(mtype);

    let result_type = types::return_type(ctx, mtype);
    ctx.trees[pair_tree].ty = Some(result_type);
    let value = attribute_annotation_value(ctx, result_type, rhs, env);
    Some((msym, value))
}

fn find_annotation_element(
    ctx: &mut CompilerContext<'_>,
    ann_sym: SymId,
    name: crate::util::NameId,
) -> Option<SymId> {
    ctx.complete(ann_sym);
    let scope = match &ctx.syms[ann_sym].detail {
        SymKind::Class(c) => c.members_field?,
        _ => return None,
    };
    for sym in ctx.scopes.get_symbols_by_name(scope, name) {
        if ctx.syms[sym].kind == Kind::Mth && types::param_types(ctx, ctx.syms[sym].ty).is_empty() {
            return Some(sym);
        }
    }
    None
}

/// Attribute an annotation element value against `expected` (`Annotate.attributeAnnotationValue`).
pub(crate) fn attribute_annotation_value(
    ctx: &mut CompilerContext<'_>,
    expected: TypeId,
    tree: TreeId,
    env: EnvId,
) -> Attribute {
    if let Some(tsym) = ctx.types[expected].tsym {
        ctx.complete(tsym);
    }

    let pos = ctx.trees[tree].pos;

    // 1. Array element type (supports both `{a, b}` and implicit single-element array `a`).
    if ctx.types[expected].tag == TypeTag::Array {
        return get_annotation_array_value(ctx, expected, tree, env);
    }

    // Error recovery for array initializer when non-array is expected.
    if let TreeKind::NewArray {
        elemtype,
        ref elems,
        ..
    } = ctx.trees[tree].kind
    {
        let elems_clone = elems.clone();
        if !types::is_erroneous(ctx, expected) {
            ctx.log.error(
                pos,
                "compiler.err.annotation.value.not.allowable.type",
                Vec::new(),
                "incompatible types: array initializer not allowed here".to_owned(),
            );
        }
        if let Some(et) = elemtype {
            ctx.log.error(
                ctx.trees[et].pos,
                "compiler.err.new.not.allowed.in.annotation",
                Vec::new(),
                "'new' not allowed in an annotation".to_owned(),
            );
        }
        let err = ctx.symtab.err_type;
        if let Some(list) = elems_clone {
            for elem in list {
                let _ = attribute_annotation_value(ctx, err, elem, env);
            }
        }
        return Attribute::Error { ty: err };
    }

    // 2. Nested annotation element type.
    let expected_is_ann = ctx.types[expected]
        .tsym
        .is_some_and(|s| (ctx.syms[s].flags & flags::ANNOTATION) != 0);
    if expected_is_ann {
        if matches!(ctx.trees[tree].kind, TreeKind::Annotation { .. }) {
            return Attribute::Compound(attribute_annotation(ctx, tree, expected, env));
        }
        ctx.log.error(
            pos,
            "compiler.err.annotation.value.must.be.annotation",
            Vec::new(),
            "annotation value must be an annotation".to_owned(),
        );
        return Attribute::Error {
            ty: ctx.symtab.err_type,
        };
    }

    // Error recovery: annotation provided where non-annotation expected.
    if matches!(ctx.trees[tree].kind, TreeKind::Annotation { .. }) {
        if !types::is_erroneous(ctx, expected) {
            ctx.log.error(
                pos,
                "compiler.err.annotation.not.valid.for.type",
                Vec::new(),
                "annotation not valid for element type".to_owned(),
            );
        }
        let err = ctx.symtab.err_type;
        let c = attribute_annotation(ctx, tree, err, env);
        return Attribute::Error { ty: c.ty };
    }

    // 3. Primitive or java.lang.String constant expression.
    if types::is_primitive(ctx, expected)
        || (types::is_same_type(ctx, expected, ctx.symtab.string_type)
            && ctx.types[expected].tag != TypeTag::Error)
    {
        return get_annotation_primitive_value(ctx, expected, tree, env);
    }

    // 4. java.lang.Class<?> literal (`Foo.class`, `int.class`, `void.class`, `Foo[].class`).
    if ctx.types[expected].tsym == ctx.types[ctx.symtab.class_type].tsym
        && ctx.types[ctx.symtab.class_type].tsym.is_some()
    {
        return get_annotation_class_value(ctx, expected, tree, env);
    }

    // 5. Enum constant.
    if ctx.types[expected].tag == TypeTag::Class
        && ctx.types[expected]
            .tsym
            .is_some_and(|s| (ctx.syms[s].flags & flags::ENUM) != 0)
    {
        return get_annotation_enum_value(ctx, expected, tree, env);
    }

    if !types::is_erroneous(ctx, expected) {
        ctx.log.error(
            pos,
            "compiler.err.annotation.value.not.allowable.type",
            Vec::new(),
            "invalid type for annotation element".to_owned(),
        );
    }
    let res = attr::attrib_expr_with_pt(ctx, tree, env, expected);
    Attribute::Error { ty: res }
}

fn get_annotation_array_value(
    ctx: &mut CompilerContext<'_>,
    expected: TypeId,
    tree: TreeId,
    env: EnvId,
) -> Attribute {
    let elem_expected = types::elemtype(ctx, expected).unwrap_or(ctx.symtab.err_type);
    let elems: Vec<TreeId> = match &ctx.trees[tree].kind {
        TreeKind::NewArray {
            elemtype, elems, ..
        } => {
            if let Some(et) = *elemtype {
                ctx.log.error(
                    ctx.trees[et].pos,
                    "compiler.err.new.not.allowed.in.annotation",
                    Vec::new(),
                    "'new' not allowed in an annotation".to_owned(),
                );
            }
            elems.clone().unwrap_or_default()
        }
        _ => vec![tree],
    };

    let mut values = Vec::with_capacity(elems.len());
    for elem in elems {
        values.push(attribute_annotation_value(ctx, elem_expected, elem, env));
    }
    ctx.trees[tree].ty = Some(expected);
    Attribute::Array {
        ty: expected,
        values,
    }
}

fn get_annotation_primitive_value(
    ctx: &mut CompilerContext<'_>,
    expected: TypeId,
    tree: TreeId,
    env: EnvId,
) -> Attribute {
    let res = attr::attrib_expr_with_pt(ctx, tree, env, expected);
    if !types::is_erroneous(ctx, res) {
        let coerced = const_fold::coerce(ctx, res, expected);
        if let Some(cv) = ctx.types[coerced].metadata.const_value.clone() {
            return Attribute::Constant {
                ty: expected,
                value: cv,
            };
        }
    }

    // Direct literal fallback (for early annotation passes or simple literals).
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    if let TreeKind::Literal {
        typetag,
        value: Some(ref cv),
    } = ctx.trees[inner].kind
    {
        let lit_ty = if typetag == TypeTag::Class {
            ctx.symtab.string_type
        } else {
            ctx.symtab.primitive_type(typetag).unwrap_or(expected)
        };
        let with_const = ctx.types.alloc_const(lit_ty, cv.clone());
        let coerced = const_fold::coerce(ctx, with_const, expected);
        if let Some(final_cv) = ctx.types[coerced].metadata.const_value.clone() {
            return Attribute::Constant {
                ty: expected,
                value: final_cv,
            };
        }
    }

    if !types::is_erroneous(ctx, res) {
        ctx.log.error(
            ctx.trees[tree].pos,
            "compiler.err.attribute.value.must.be.constant",
            Vec::new(),
            "element value must be a constant expression".to_owned(),
        );
    }
    Attribute::Error { ty: expected }
}

fn get_annotation_class_value(
    ctx: &mut CompilerContext<'_>,
    expected: TypeId,
    tree: TreeId,
    env: EnvId,
) -> Attribute {
    let pos = ctx.trees[tree].pos;
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    let TreeKind::Select { selected, name, .. } = ctx.trees[inner].kind else {
        ctx.log.error(
            pos,
            "compiler.err.annotation.value.must.be.class.literal",
            Vec::new(),
            "class literal expected".to_owned(),
        );
        return Attribute::Error {
            ty: ctx.symtab.err_type,
        };
    };

    if name != ctx.names._class {
        ctx.log.error(
            pos,
            "compiler.err.annotation.value.must.be.class.literal",
            Vec::new(),
            "class literal expected".to_owned(),
        );
        return Attribute::Error {
            ty: ctx.symtab.err_type,
        };
    }

    let res = attr::attrib_expr_with_pt(ctx, inner, env, expected);
    let class_ty = ctx.trees[selected]
        .ty
        .unwrap_or_else(|| attr::attrib_type(ctx, selected, env));

    if types::is_erroneous(ctx, class_ty) {
        if types::is_erroneous(ctx, res) {
            return Attribute::UnresolvedClass {
                ty: expected,
                class_type: class_ty,
            };
        }
        return Attribute::Error { ty: expected };
    }

    let erased = types::erasure(ctx, class_ty);
    Attribute::Class {
        ty: expected,
        class_type: erased,
    }
}

fn get_annotation_enum_value(
    ctx: &mut CompilerContext<'_>,
    expected: TypeId,
    tree: TreeId,
    env: EnvId,
) -> Attribute {
    let pos = ctx.trees[tree].pos;
    let res = attr::attrib_expr_with_pt(ctx, tree, env, expected);
    let mut sym = tree_info::symbol(&ctx.trees, tree);

    // Fallback: resolve `EnumType.CONST` directly if Attr hasn't populated the symbol.
    if sym.is_none()
        && let TreeKind::Select { name, .. } =
            ctx.trees[tree_info::skip_parens(&ctx.trees, tree)].kind
        && let Some(enum_tsym) = ctx.types[expected].tsym
    {
        let field = resolve::find_field(ctx, env, expected, name, enum_tsym);
        if field != ctx.symtab.no_symbol {
            sym = Some(field);
        } else if let SymKind::Class(c) = &ctx.syms[enum_tsym].detail
            && let Some(sc) = c.members_field
        {
            for cand in ctx.scopes.get_symbols_by_name(sc, name) {
                if ctx.syms[cand].kind == Kind::Var && (ctx.syms[cand].flags & flags::ENUM) != 0 {
                    sym = Some(cand);
                    break;
                }
            }
        }
    }

    if let Some(s) = sym
        && ctx.syms[s].kind == Kind::Var
        && (ctx.syms[s].flags & flags::ENUM) != 0
    {
        return Attribute::Enum {
            ty: expected,
            value: s,
        };
    }

    if !types::is_erroneous(ctx, res) {
        ctx.log.error(
            pos,
            "compiler.err.enum.annotation.must.be.enum.constant",
            Vec::new(),
            "an enum annotation value must be an enum constant".to_owned(),
        );
    }
    Attribute::Error { ty: expected }
}
