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

use std::cell::RefCell;
use std::collections::VecDeque;

use hashbrown::HashMap;

use crate::code::{
    Attribute, Completer, Compound, ConstValue, Kind, LintCategory, RetentionPolicy, SymData,
    SymId, SymKind, SymbolMetadata, TargetType, TypeAnnotationPosition, TypeCompound, TypeId,
    TypePathEntry, TypeTag, VarSymData, flags, types,
};
use crate::comp::env::EnvId;
use crate::comp::{attr, check, const_fold, resolve};
use crate::context::CompilerContext;
use crate::tree::{RefMode, TreeId, TreeKind, tree_info};
use crate::util::Pos;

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

/// Queued annotation validation item run after attribution (`Annotate.validateQ`).
enum ValidateTask {
    DeclAnnotations {
        annotations: Vec<TreeId>,
        env: EnvId,
        sym: SymId,
    },
    DefaultValue {
        expr: TreeId,
        env: EnvId,
    },
    Repeatable {
        ann_sym: SymId,
        repeatable: Compound,
        pos: Pos,
        env: EnvId,
    },
}

struct AnnotateState {
    enter_count: u32,
    flushing: bool,
    /// Priority queue for `@Retention`/`@Target`/`@Repeatable`/`@Documented`/`@Inherited`
    /// on annotation type declarations so metadata is ready before uses are validated.
    meta_queue: VecDeque<AnnotateTask>,
    /// Queue for annotation element `default` values so defaults are ready before
    /// repeating-annotation container synthesis checks them.
    default_queue: VecDeque<AnnotateTask>,
    /// Normal declaration annotation queue.
    normal_queue: VecDeque<AnnotateTask>,
    /// Validation queue run after all annotations and defaults are attributed.
    validate_queue: VecDeque<ValidateTask>,
    /// Deduplication set for `(sym, annotations)` pairs so identical declaration
    /// annotation lists queued by both `enter` and `type_enter` (e.g. `package-info`
    /// and `module-info`) are only attributed once.
    queued_decls: hashbrown::HashSet<(SymId, Vec<TreeId>)>,
}

impl AnnotateState {
    fn new() -> Self {
        Self {
            enter_count: 0,
            flushing: false,
            meta_queue: VecDeque::new(),
            default_queue: VecDeque::new(),
            normal_queue: VecDeque::new(),
            validate_queue: VecDeque::new(),
            queued_decls: hashbrown::HashSet::new(),
        }
    }
}

thread_local! {
    static STATE: RefCell<AnnotateState> = RefCell::new(AnnotateState::new());
    static SIG_ORGANIZED_CLASSES: RefCell<hashbrown::HashSet<SymId>> =
        RefCell::new(hashbrown::HashSet::new());
}

/// Clear all per-thread annotation queues at the start of a new compilation.
pub(crate) fn reset() {
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.enter_count = 0;
        st.flushing = false;
        st.meta_queue.clear();
        st.default_queue.clear();
        st.normal_queue.clear();
        st.validate_queue.clear();
        st.queued_decls.clear();
    });
    SIG_ORGANIZED_CLASSES.with(|s| s.borrow_mut().clear());
    PREPROCESSED_TYPE_TREES.with(|s| s.borrow_mut().clear());
    check::reset_deferred_lint();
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
    let anns_vec = annotations.to_vec();
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        if !st.queued_decls.insert((sym, anns_vec.clone())) {
            return;
        }
        let task = AnnotateTask::DeclAnnotations {
            annotations: anns_vec,
            env,
            sym,
        };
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
            .default_queue
            .push_back(AnnotateTask::DefaultValue {
                expr: default_expr,
                env,
                msym,
            });
    });
}

fn queue_validate(task: ValidateTask) {
    STATE.with(|s| {
        s.borrow_mut().validate_queue.push_back(task);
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

    let mut need_sig_org = true;
    loop {
        let next = STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.meta_queue
                .pop_front()
                .or_else(|| st.default_queue.pop_front())
                .or_else(|| st.normal_queue.pop_front())
        });
        if let Some(task) = next {
            need_sig_org = true;
            match task {
                AnnotateTask::DeclAnnotations {
                    annotations,
                    env,
                    sym,
                } => {
                    let src_idx = env_source_index(ctx, env);
                    let prev = ctx.log.use_source(src_idx);
                    enter_annotations_inner(ctx, &annotations, env, sym, true);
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
                    queue_validate(ValidateTask::DefaultValue { expr, env });
                    ctx.log.use_source(prev);
                }
            }
            continue;
        }

        // Organize signature type annotations (matching javac `typesQ`/`afterTypesQ`)
        // before running `validate_queue` (`Annotate.flush`, lines 194-205), so
        // `separate_annotations_kinds` moves `TYPE_USE` annotations off declaration
        // metadata before `Check.validateAnnotation` trims generated record members.
        if need_sig_org {
            organize_pending_sig_classes(ctx);
            need_sig_org = false;
        }

        let next_val = STATE.with(|s| s.borrow_mut().validate_queue.pop_front());
        let Some(vtask) = next_val else {
            break;
        };
        match vtask {
            ValidateTask::DeclAnnotations {
                annotations,
                env,
                sym,
            } => {
                let src_idx = env_source_index(ctx, env);
                let prev = ctx.log.use_source(src_idx);
                check::validate_annotations(ctx, &annotations, env, sym);
                ctx.log.use_source(prev);
            }
            ValidateTask::DefaultValue { expr, env } => {
                let src_idx = env_source_index(ctx, env);
                let prev = ctx.log.use_source(src_idx);
                check::validate_annotation_tree(ctx, expr);
                ctx.log.use_source(prev);
            }
            ValidateTask::Repeatable {
                ann_sym,
                repeatable,
                pos,
                env,
            } => {
                let src_idx = env_source_index(ctx, env);
                let prev = ctx.log.use_source(src_idx);
                check::validate_repeatable(ctx, ann_sym, &repeatable, pos);
                ctx.log.use_source(prev);
            }
        }
    }

    // Flush deferred lint warnings (e.g. `strictfp`) now that all `@SuppressWarnings`
    // annotations on declarations have been attributed.
    check::flush_deferred_lint(ctx);

    STATE.with(|s| {
        s.borrow_mut().flushing = false;
    });
}

/// Organize and validate signature type annotations on all completed entered classes
/// (`TypeAnnotations.organizeTypeAnnotationsSignatures`).
fn organize_pending_sig_classes(ctx: &mut CompilerContext<'_>) {
    let mut sig_classes: Vec<(usize, Pos, TreeId, EnvId, SymId)> = Vec::new();
    for (&csym, &cenv) in &ctx.type_envs {
        if csym == ctx.symtab.predef_class
            || ctx.syms[csym].completer != Completer::None
            || SIG_ORGANIZED_CLASSES.with(|s| s.borrow().contains(&csym))
        {
            continue;
        }
        let cdef = ctx.envs[cenv].tree;
        if !matches!(ctx.trees[cdef].kind, TreeKind::ClassDecl { .. }) {
            continue;
        }
        let src_idx = env_source_index(ctx, cenv).unwrap_or(usize::MAX);
        sig_classes.push((src_idx, ctx.trees[cdef].pos, cdef, cenv, csym));
    }
    sig_classes.sort_by_key(|&(src_idx, pos, _, _, _)| (src_idx, pos));
    for (src_idx, _, cdef, cenv, csym) in sig_classes {
        if !SIG_ORGANIZED_CLASSES.with(|s| s.borrow_mut().insert(csym)) {
            continue;
        }
        let prev = ctx.log.use_source(if src_idx == usize::MAX {
            None
        } else {
            Some(src_idx)
        });
        let mut org = TypeAnnotationOrganizer {
            ctx,
            class_sym: csym,
            owner_sym: csym,
            env: cenv,
            sig_only: true,
            current_lambda: None,
            frames: Vec::new(),
            local_var_ctx: LocalVarContext::Local,
        };
        org.scan_class_root(cdef);
        ctx.log.use_source(prev);
    }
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
    enter_annotations_inner(ctx, annotations, env, sym, false);
}

fn enter_annotations_inner(
    ctx: &mut CompilerContext<'_>,
    annotations: &[TreeId],
    env: EnvId,
    sym: SymId,
    defer_validation: bool,
) {
    if annotations.is_empty() {
        return;
    }

    let annotation_super = ctx.symtab.annotation_type;
    let mut attributed: Vec<(TreeId, Compound)> = Vec::with_capacity(annotations.len());
    let repeatable_tsym = ctx.types[ctx.symtab.repeatable_type].tsym;
    let mut repeatable_to_validate: Option<(Compound, Pos)> = None;

    for &ann_tree in annotations {
        let compound = attribute_annotation(ctx, ann_tree, annotation_super, env);
        if (ctx.syms[sym].flags & flags::ANNOTATION) != 0
            && ctx.types[compound.ty].tsym == repeatable_tsym
            && repeatable_tsym.is_some()
            && !types::is_erroneous(ctx, compound.ty)
        {
            repeatable_to_validate = Some((compound.clone(), ctx.trees[ann_tree].pos));
        }
        attributed.push((ann_tree, compound));
    }

    let final_compounds =
        group_and_process_annotations(ctx, attributed, env, Some(sym), false, false);

    ctx.syms[sym].metadata.attributes.extend(final_compounds);

    // Keep synthetic `package-info` / `module-info` class symbols synchronized with their
    // owning `PackageSymbol` / `ModuleSymbol` (`Lower.visitPackageDef` / `visitModuleDef`,
    // `c.setAttributes(tree.packge)` / `c.setAttributes(msym)`), without copying `DEPRECATED`
    // flags onto the synthetic class symbol.
    match &ctx.syms[sym].detail {
        SymKind::Package(p) => {
            if let Some(pi_sym) = p.package_info {
                let attrs = ctx.syms[sym].metadata.attributes.clone();
                ctx.syms[pi_sym].metadata.attributes = attrs;
            }
        }
        SymKind::Module(m) => {
            if let Some(mi_sym) = m.module_info {
                let attrs = ctx.syms[sym].metadata.attributes.clone();
                ctx.syms[mi_sym].metadata.attributes = attrs;
            }
        }
        SymKind::Class(_) => {
            let sname = ctx.syms[sym].name;
            let sflags = ctx.syms[sym].flags;
            if let Some(owner) = ctx.syms[sym].owner
                && ((sname == ctx.names.package_info && ctx.syms[owner].kind == Kind::Pck)
                    || ((sname == ctx.names.module_info || (sflags & flags::MODULE) != 0)
                        && ctx.syms[owner].kind == Kind::Mdl))
            {
                let attrs = ctx.syms[sym].metadata.attributes.clone();
                ctx.syms[owner].metadata.attributes = attrs;
            }
        }
        _ => {}
    }

    // If `sym` is an annotation interface, ensure `annotation_type_metadata` is populated.
    if (ctx.syms[sym].flags & flags::ANNOTATION) != 0 {
        populate_annotation_type_metadata(ctx, sym);
        if let Some((rep_compound, rep_pos)) = repeatable_to_validate {
            if defer_validation {
                queue_validate(ValidateTask::Repeatable {
                    ann_sym: sym,
                    repeatable: rep_compound,
                    pos: rep_pos,
                    env,
                });
            } else {
                check::validate_repeatable(ctx, sym, &rep_compound, rep_pos);
            }
        }
    }

    if defer_validation {
        queue_validate(ValidateTask::DeclAnnotations {
            annotations: annotations.to_vec(),
            env,
            sym,
        });
    } else {
        check::validate_annotations(ctx, annotations, env, sym);
    }
}

/// Attribute and validate type-use / type-parameter annotations (`Annotate.enterTypeAnnotations`).
pub(crate) fn enter_type_annotations(
    ctx: &mut CompilerContext<'_>,
    annotations: &[TreeId],
    env: EnvId,
    sym: Option<SymId>,
    is_type_param: bool,
) {
    let _ = enter_type_annotations_compounds(ctx, annotations, env, sym, is_type_param);
}

/// Attribute, group (for `@Repeatable`), and validate type-use / type-parameter annotations,
/// returning the resulting `Compound` annotations.
fn enter_type_annotations_compounds(
    ctx: &mut CompilerContext<'_>,
    annotations: &[TreeId],
    env: EnvId,
    sym: Option<SymId>,
    is_type_param: bool,
) -> Vec<Compound> {
    if annotations.is_empty() {
        return Vec::new();
    }

    let annotation_super = ctx.symtab.annotation_type;
    let mut attributed: Vec<(TreeId, Compound)> = Vec::with_capacity(annotations.len());
    for &ann_tree in annotations {
        let compound = attribute_annotation(ctx, ann_tree, annotation_super, env);
        attributed.push((ann_tree, compound));
    }

    let final_compounds =
        group_and_process_annotations(ctx, attributed, env, sym, true, is_type_param);

    for &ann_tree in annotations {
        check::validate_type_annotation(ctx, ann_tree, sym, is_type_param);
    }

    final_compounds
}

/// Group attributed annotations by type symbol and synthesize container annotations
/// for repeated annotations (`Annotate.annotateNow` / `makeContainerAnnotation` /
/// `processRepeatedAnnotations`).
fn group_and_process_annotations(
    ctx: &mut CompilerContext<'_>,
    attributed: Vec<(TreeId, Compound)>,
    env: EnvId,
    sym: Option<SymId>,
    is_type_ann: bool,
    is_type_param: bool,
) -> Vec<Compound> {
    type AnnotationGroup = (Option<SymId>, Vec<(TreeId, Compound)>);
    let mut groups: Vec<AnnotationGroup> = Vec::new();
    let mut group_index: HashMap<SymId, usize> = HashMap::new();

    for (ann_tree, compound) in attributed {
        let tsym = ctx.types[compound.ty].tsym;
        if let Some(ts) = tsym {
            let is_ann_or_err = types::is_erroneous(ctx, compound.ty)
                || (ctx.syms[ts].flags & flags::ANNOTATION) != 0;
            if is_ann_or_err {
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
        } else {
            groups.push((None, vec![(ann_tree, compound)]));
        }
    }

    // Record first tree position for every explicitly present annotation type symbol
    // (needed to detect repeated annotation alongside its explicit container).
    let mut first_tree_by_sym: HashMap<SymId, TreeId> = HashMap::new();
    for (tsym_opt, items) in &groups {
        if let (Some(ts), Some(&(first_tree, _))) = (*tsym_opt, items.first()) {
            first_tree_by_sym.insert(ts, first_tree);
        }
    }

    let mut final_compounds: Vec<Compound> = Vec::with_capacity(groups.len());

    for (tsym_opt, items) in groups {
        if items.len() == 1 {
            let (_, compound) = items.into_iter().next().unwrap();
            if let Some(s) = sym {
                apply_special_annotation_effects(ctx, &compound, env, s);
            }
            final_compounds.push(compound);
        } else if let Some(tsym) = tsym_opt {
            if let Some(container_compound) = process_repeated_annotations(
                ctx,
                tsym,
                items,
                &first_tree_by_sym,
                env,
                sym,
                is_type_ann,
                is_type_param,
            ) {
                final_compounds.push(container_compound);
            }
        } else {
            for (_, c) in items {
                final_compounds.push(c);
            }
        }
    }

    final_compounds
}

#[expect(
    clippy::too_many_arguments,
    reason = "1:1 port of javac Annotate.processRepeatedAnnotations"
)]
fn process_repeated_annotations(
    ctx: &mut CompilerContext<'_>,
    orig_sym: SymId,
    items: Vec<(TreeId, Compound)>,
    first_tree_by_sym: &HashMap<SymId, TreeId>,
    env: EnvId,
    sym: Option<SymId>,
    is_type_ann: bool,
    is_type_param: bool,
) -> Option<Compound> {
    ctx.complete(orig_sym);
    let first_tree = items[0].0;
    let first_pos = ctx.trees[first_tree].pos;
    let orig_ty = items[0].1.ty;
    let arr_ty = types::make_array_type(ctx, orig_ty);

    let mut target_container_sym: Option<SymId> = None;
    let mut container_value_sym: Option<SymId> = None;
    let mut repeated: Vec<Attribute> = Vec::new();

    for (idx, (ann_tree, compound)) in items.into_iter().enumerate() {
        if let Some(s) = sym {
            apply_special_annotation_effects(ctx, &compound, env, s);
        }
        let report_error = idx > 0;
        let ann_pos = ctx.trees[ann_tree].pos;

        let Some(container_sym) =
            get_containing_type(ctx, orig_sym, orig_ty, ann_pos, report_error)
        else {
            continue;
        };
        target_container_sym = Some(container_sym);

        let Some(val_meth) = validate_container(ctx, container_sym, orig_ty, ann_pos) else {
            continue;
        };
        container_value_sym = Some(val_meth);
        repeated.push(Attribute::Compound(compound));
    }

    if !repeated.is_empty() && target_container_sym.is_none() {
        let orig_name = check::type_display_name(ctx, orig_ty);
        ctx.log.error(
            first_pos,
            "compiler.err.duplicate.annotation.invalid.repeated",
            vec![orig_name.clone()],
            format!("{orig_name} is not a repeatable annotation interface"),
        );
        return None;
    }

    let (Some(container_sym), Some(val_meth)) = (target_container_sym, container_value_sym) else {
        return None;
    };
    if repeated.is_empty() {
        return None;
    }

    // Check if synthesized container annotation has any non-default elements (`validateAnnotationDeferErrors`).
    if !check::validate_container_annotation_defer(ctx, container_sym) {
        let orig_name = check::type_display_name(ctx, orig_ty);
        ctx.log.error(
            first_pos,
            "compiler.err.duplicate.annotation.invalid.repeated",
            vec![orig_name.clone()],
            format!("{orig_name} is not a repeatable annotation interface"),
        );
    }

    // Check target applicability of the synthesized container annotation.
    let container_name = check::sym_display_name(ctx, container_sym);
    if is_type_ann {
        if !check::is_type_annotation_sym(ctx, container_sym, is_type_param) {
            if is_type_param {
                let on_name = sym
                    .map(|s| check::sym_display_name(ctx, s))
                    .unwrap_or_default();
                ctx.log.error(
                    first_pos,
                    "compiler.err.invalid.repeatable.annotation.not.applicable",
                    vec![container_name.clone(), on_name],
                    format!("container {container_name} is not applicable to target"),
                );
            } else {
                ctx.log.error(
                    first_pos,
                    "compiler.err.invalid.repeatable.annotation.not.applicable.in.context",
                    vec![container_name.clone()],
                    format!("container {container_name} is not applicable in this type context"),
                );
            }
        }
    } else if let Some(s) = sym {
        let is_record_generated = ((ctx.syms[s].flags & flags::RECORD) != 0
            || check::encl_class(ctx, s).is_some_and(|c| (ctx.syms[c].flags & flags::RECORD) != 0))
            && (ctx.syms[s].flags & flags::GENERATED_MEMBER) != 0;
        if !is_record_generated && !check::is_annotation_applicable_to_sym(ctx, container_sym, s) {
            let on_name = check::sym_display_name(ctx, s);
            ctx.log.error(
                first_pos,
                "compiler.err.invalid.repeatable.annotation.not.applicable",
                vec![container_name.clone(), on_name],
                format!("container {container_name} is not applicable to target"),
            );
        }
    }

    // Check that the container isn't manually present alongside repeated instances
    // (`Annotate.makeContainerAnnotation`).
    if let Some(&manual_tree) = first_tree_by_sym.get(&container_sym) {
        let manual_pos = ctx.trees[manual_tree].pos;
        ctx.log.error(
            manual_pos,
            "compiler.err.invalid.repeatable.annotation.repeated.and.container.present",
            vec![container_name.clone()],
            format!("container {container_name} must not be present at the same time as the element it contains"),
        );
    }

    let container_ty = ctx.syms[container_sym].ty;
    Some(Compound {
        ty: container_ty,
        values: vec![(
            val_meth,
            Attribute::Array {
                ty: arr_ty,
                values: repeated,
            },
        )],
        synthesized: true,
    })
}

/// Fetch the containing annotation symbol for a repeated annotation (`Annotate.getContainingType`).
fn get_containing_type(
    ctx: &mut CompilerContext<'_>,
    orig_sym: SymId,
    orig_ty: TypeId,
    pos: Pos,
    report_error: bool,
) -> Option<SymId> {
    ctx.complete(orig_sym);
    let repeatable_tsym = ctx.types[ctx.symtab.repeatable_type].tsym;
    let rep_attr = ctx.syms[orig_sym]
        .metadata
        .attributes
        .iter()
        .find(|c| ctx.types[c.ty].tsym == repeatable_tsym && repeatable_tsym.is_some())
        .cloned();

    let Some(ca) = rep_attr else {
        if report_error {
            let name = check::type_display_name(ctx, orig_ty);
            ctx.log.error(
                pos,
                "compiler.err.duplicate.annotation.missing.container",
                vec![name.clone()],
                format!("{name} is not a repeatable annotation interface"),
            );
        }
        return None;
    };

    // Extract container class from `@Repeatable(Container.class)`.
    let container_ty = match ca.values.first() {
        Some((msym, Attribute::Class { class_type, .. }))
            if ctx.syms[*msym].name == ctx.names.value =>
        {
            *class_type
        }
        _ => {
            let name = check::sym_display_name(ctx, orig_sym);
            ctx.log.error(
                pos,
                "compiler.err.invalid.repeatable.annotation",
                vec![name.clone()],
                format!("duplicate annotation: {name} is annotated with an invalid @Repeatable annotation"),
            );
            return None;
        }
    };

    // `filterSame`: if container is the same type as the repeated annotation, return None
    // (cycle is diagnosed by `check_non_cyclic_elements`).
    if types::is_same_type(ctx, container_ty, orig_ty) {
        return None;
    }

    ctx.types[container_ty].tsym
}

/// Validate that `container_sym` has a single `value()` method returning `orig_ty[]`
/// (`Annotate.validateContainer`).
fn validate_container(
    ctx: &mut CompilerContext<'_>,
    container_sym: SymId,
    orig_ty: TypeId,
    pos: Pos,
) -> Option<SymId> {
    ctx.complete(container_sym);
    let scope = match &ctx.syms[container_sym].detail {
        SymKind::Class(c) => c.members_field,
        _ => None,
    };
    let container_name = check::sym_display_name(ctx, container_sym);

    let mut nr_value_elems = 0usize;
    let mut container_value_sym: Option<SymId> = None;
    let mut multiple_or_non_method = false;

    if let Some(sc) = scope {
        for elm in ctx.scopes.get_symbols_by_name(sc, ctx.names.value) {
            nr_value_elems += 1;
            if nr_value_elems == 1 && ctx.syms[elm].kind == Kind::Mth {
                container_value_sym = Some(elm);
            } else {
                multiple_or_non_method = true;
            }
        }
    }

    if multiple_or_non_method {
        ctx.log.error(
            pos,
            "compiler.err.invalid.repeatable.annotation.multiple.values",
            vec![container_name.clone(), nr_value_elems.to_string()],
            format!("{container_name} is not a valid Repeatable, {nr_value_elems} element methods named 'value' declared"),
        );
        return None;
    }
    if nr_value_elems == 0 {
        ctx.log.error(
            pos,
            "compiler.err.invalid.repeatable.annotation.no.value",
            vec![container_name.clone()],
            format!("{container_name} is not a valid Repeatable: no value element declared"),
        );
        return None;
    }

    let val_meth = container_value_sym?;
    let val_ret = types::return_type(ctx, ctx.syms[val_meth].ty);
    let expected_ty = types::make_array_type(ctx, orig_ty);
    if !(ctx.types[val_ret].tag == TypeTag::Array && types::is_same_type(ctx, expected_ty, val_ret))
    {
        let ret_str = check::type_display_name(ctx, val_ret);
        let exp_str = check::type_display_name(ctx, expected_ty);
        ctx.log.error(
            pos,
            "compiler.err.invalid.repeatable.annotation.value.return",
            vec![container_name.clone(), ret_str.clone(), exp_str.clone()],
            format!("containing annotation interface ({container_name}) must declare an element named 'value' of type {exp_str}, found {ret_str}"),
        );
        return None;
    }

    Some(val_meth)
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

    // @Deprecated (has no effect on local variables and parameters; Annotate.java:360)
    if Some(ann_sym) == ctx.types[ctx.symtab.deprecated_type].tsym {
        let is_local_or_param = ctx.syms[sym].kind != Kind::Mdl
            && ctx.syms[sym]
                .owner
                .is_some_and(|o| ctx.syms[o].kind == Kind::Mth);
        if !is_local_or_param {
            let target_sym = if ctx.syms[sym].kind == Kind::Typ
                && (ctx.syms[sym].name == ctx.names.package_info
                    || ctx.syms[sym].name == ctx.names.module_info
                    || (ctx.syms[sym].flags & flags::MODULE) != 0)
            {
                ctx.syms[sym].owner.unwrap_or(sym)
            } else {
                sym
            };
            ctx.syms[target_sym].flags |= flags::DEPRECATED | flags::DEPRECATED_ANNOTATION;
            for &(msym, ref val) in &compound.values {
                if ctx.syms[msym].name == ctx.names.for_removal
                    && let Attribute::Constant {
                        value: ConstValue::Int(v),
                        ..
                    } = val
                    && *v != 0
                {
                    ctx.syms[target_sym].flags |= flags::DEPRECATED_REMOVAL;
                }
            }
        }
        return;
    }

    // @SuppressWarnings (only propagate to env when env belongs to this symbol, not shared class env)
    if Some(ann_sym) == ctx.types[ctx.symtab.suppress_warnings_type].tsym {
        let is_non_static_field_in_shared_env = ctx.syms[sym].kind == Kind::Var
            && ctx.syms[sym]
                .owner
                .is_some_and(|o| ctx.syms[o].kind == Kind::Typ)
            && !ctx.syms[sym].is_static();
        if !is_non_static_field_in_shared_env {
            for &(msym, ref val) in &compound.values {
                if ctx.syms[msym].name == ctx.names.value {
                    apply_suppress_warnings_value(ctx, val, env);
                }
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
    ctx.scopes
        .get_symbols_by_name(scope, name)
        .into_iter()
        .find(|&sym| {
            ctx.syms[sym].kind == Kind::Mth && types::param_types(ctx, ctx.syms[sym].ty).is_empty()
        })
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
        let checked = check::check_type(ctx, ctx.trees[tree].pos, res, expected);
        if types::is_erroneous(ctx, checked) {
            return Attribute::Error { ty: expected };
        }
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
    if !types::is_erroneous(ctx, res) {
        let _ = check::check_type(ctx, pos, res, expected);
    }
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

// =========================================================================
// Type Annotations Organization (`code/TypeAnnotations.java`)
// =========================================================================

const TYPE_PATH_ARRAY: TypePathEntry = TypePathEntry { kind: 0, arg: 0 };
const TYPE_PATH_INNER_TYPE: TypePathEntry = TypePathEntry { kind: 1, arg: 0 };
const TYPE_PATH_WILDCARD: TypePathEntry = TypePathEntry { kind: 2, arg: 0 };

fn type_path_type_arg(idx: usize) -> TypePathEntry {
    TypePathEntry {
        kind: 3,
        arg: idx as u8,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnnotationTargetKind {
    Declaration,
    Type,
    Both,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalVarContext {
    Local,
    Resource,
    Exception,
}

thread_local! {
    /// Track `AnnotatedType` / `ClassDecl` trees already processed so nested / anonymous
    /// class supertypes validated in Pass 1 are never validated or attached twice.
    static PREPROCESSED_TYPE_TREES: RefCell<hashbrown::HashSet<TreeId>> =
        RefCell::new(hashbrown::HashSet::new());
}

/// Pass 1: organize and validate signature type annotations in `cdef`
/// (`TypeAnnotations.organizeTypeAnnotationsSignatures`).
pub(crate) fn organize_type_annotations_signatures_class(
    ctx: &mut CompilerContext<'_>,
    cdef: TreeId,
    cenv: EnvId,
    csym: SymId,
) {
    // Pass 1: signatures (skipped if already organized during `Annotate.flush`).
    if SIG_ORGANIZED_CLASSES.with(|s| s.borrow_mut().insert(csym)) {
        let mut org = TypeAnnotationOrganizer {
            ctx,
            class_sym: csym,
            owner_sym: csym,
            env: cenv,
            sig_only: true,
            current_lambda: None,
            frames: Vec::new(),
            local_var_ctx: LocalVarContext::Local,
        };
        org.scan_class_root(cdef);
    }
}

/// Pass 2: organize body type annotations for every `ClassDecl` (top-level, nested,
/// local, and anonymous) in `env` AFTER `Attr` has attributed all expressions and types
/// (`TypeAnnotations.organizeTypeAnnotationsBodies`).
pub(crate) fn organize_type_annotations_bodies_env(ctx: &mut CompilerContext<'_>, env: EnvId) {
    let root = ctx.envs[env].tree;
    let mut classes = Vec::new();
    collect_class_decls(ctx, root, &mut classes);
    for (cdef, csym) in classes {
        let cenv = ctx.type_envs.get(&csym).copied().unwrap_or(env);
        let mut org = TypeAnnotationOrganizer {
            ctx,
            class_sym: csym,
            owner_sym: csym,
            env: cenv,
            sig_only: false,
            current_lambda: None,
            frames: Vec::new(),
            local_var_ctx: LocalVarContext::Local,
        };
        org.scan_class_root(cdef);
    }
}

fn collect_class_decls(ctx: &CompilerContext<'_>, tree: TreeId, out: &mut Vec<(TreeId, SymId)>) {
    let mut stack = vec![tree];
    while let Some(cur) = stack.pop() {
        match &ctx.trees[cur].kind {
            TreeKind::ClassDecl { sym, defs, .. } => {
                if let Some(csym) = *sym {
                    out.push((cur, csym));
                }
                for &d in defs.iter().rev() {
                    stack.push(d);
                }
            }
            TreeKind::CompilationUnit { defs, .. } => {
                for &d in defs.iter().rev() {
                    stack.push(d);
                }
            }
            TreeKind::MethodDecl { body: Some(b), .. } => stack.push(*b),
            TreeKind::Block { stats, .. } => {
                for &s in stats.iter().rev() {
                    stack.push(s);
                }
            }
            TreeKind::VarDecl { init: Some(e), .. } => stack.push(*e),
            TreeKind::NewClass {
                encl, args, def, ..
            } => {
                if let Some(d) = *def {
                    stack.push(d);
                }
                for &a in args.iter().rev() {
                    stack.push(a);
                }
                if let Some(e) = *encl {
                    stack.push(e);
                }
            }
            TreeKind::Apply { meth, args, .. } => {
                for &a in args.iter().rev() {
                    stack.push(a);
                }
                stack.push(*meth);
            }
            TreeKind::Select { selected, .. }
            | TreeKind::Exec { expr: selected }
            | TreeKind::Throw { expr: selected }
            | TreeKind::Parens { expr: selected }
            | TreeKind::Yield {
                value: selected, ..
            }
            | TreeKind::Unary { arg: selected, .. }
            | TreeKind::TypeCast { expr: selected, .. }
            | TreeKind::InstanceOf { expr: selected, .. }
            | TreeKind::MemberReference { expr: selected, .. }
            | TreeKind::LabeledStatement { body: selected, .. } => stack.push(*selected),
            TreeKind::Return { expr: Some(e) } => stack.push(*e),
            TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Binary { lhs, rhs, .. }
            | TreeKind::Indexed {
                indexed: lhs,
                index: rhs,
            } => {
                stack.push(*rhs);
                stack.push(*lhs);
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
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                if let Some(el) = *elsepart {
                    stack.push(el);
                }
                stack.push(*thenpart);
                stack.push(*cond);
            }
            TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
                stack.push(*body);
                stack.push(*cond);
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                stack.push(*body);
                for &s in step.iter().rev() {
                    stack.push(s);
                }
                if let Some(c) = *cond {
                    stack.push(c);
                }
                for &i in init.iter().rev() {
                    stack.push(i);
                }
            }
            TreeKind::EnhancedForLoop { expr, body, .. } => {
                stack.push(*body);
                stack.push(*expr);
            }
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                for &c in cases.iter().rev() {
                    if let TreeKind::Case { guard, stats, .. } = &ctx.trees[c].kind {
                        for &s in stats.iter().rev() {
                            stack.push(s);
                        }
                        if let Some(g) = *guard {
                            stack.push(g);
                        }
                    }
                }
                stack.push(*selector);
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                if let Some(f) = *finalizer {
                    stack.push(f);
                }
                for &c in catchers.iter().rev() {
                    if let TreeKind::Catch { body: cb, .. } = ctx.trees[c].kind {
                        stack.push(cb);
                    }
                }
                stack.push(*body);
                for &r in resources.iter().rev() {
                    stack.push(r);
                }
            }
            TreeKind::Synchronized { lock, body } => {
                stack.push(*body);
                stack.push(*lock);
            }
            TreeKind::Assert { cond, detail } => {
                if let Some(d) = *detail {
                    stack.push(d);
                }
                stack.push(*cond);
            }
            TreeKind::NewArray { dims, elems, .. } => {
                if let Some(el) = elems {
                    for &e in el.iter().rev() {
                        stack.push(e);
                    }
                }
                for &d in dims.iter().rev() {
                    stack.push(d);
                }
            }
            TreeKind::Lambda { body, .. } => stack.push(*body),
            _ => {}
        }
    }
}

/// Classify whether `compound` on `sym` is a declaration annotation, type annotation, both, or none
/// (`TypeAnnotations.annotationTargetType`, lines 186-264).
fn annotation_target_kind(
    ctx: &mut CompilerContext<'_>,
    compound: &Compound,
    sym: SymId,
) -> AnnotationTargetKind {
    let Some(ann_sym) = ctx.types[compound.ty].tsym else {
        return AnnotationTargetKind::None;
    };
    ctx.complete(ann_sym);
    if (ctx.syms[ann_sym].flags & flags::ANNOTATION) == 0 {
        return AnnotationTargetKind::None;
    }
    let Some(targets) = check::get_explicit_target_names(ctx, ann_sym) else {
        // No explicit `@Target`: applicable to all declaration targets (NOT `TYPE_USE`).
        return AnnotationTargetKind::Declaration;
    };

    let skind = ctx.syms[sym].kind;
    let sflags = ctx.syms[sym].flags;
    let sname = ctx.syms[sym].name;
    let sty = ctx.syms[sym].ty;
    let sowner_kind = ctx.syms[sym].owner.map_or(Kind::Nil, |o| ctx.syms[o].kind);
    let is_ctor = skind == Kind::Mth && sname == ctx.names.init;
    let is_pkg_info = skind == Kind::Pck || (skind == Kind::Typ && sname == ctx.names.package_info);
    let is_mod_info = skind == Kind::Mdl
        || (skind == Kind::Typ
            && (sname == ctx.names.module_info || (sflags & flags::MODULE) != 0));
    let is_normal_type = skind == Kind::Typ && !is_pkg_info && !is_mod_info;

    let mut acc = AnnotationTargetKind::None;
    for t in targets {
        let piece = if t == ctx.names.elem_type {
            if is_normal_type {
                AnnotationTargetKind::Declaration
            } else {
                AnnotationTargetKind::None
            }
        } else if t == ctx.names.elem_field || t == ctx.names.elem_record_component {
            if skind == Kind::Var && sowner_kind != Kind::Mth {
                AnnotationTargetKind::Declaration
            } else {
                AnnotationTargetKind::None
            }
        } else if t == ctx.names.elem_method {
            if skind == Kind::Mth && !is_ctor {
                AnnotationTargetKind::Declaration
            } else {
                AnnotationTargetKind::None
            }
        } else if t == ctx.names.elem_parameter {
            if skind == Kind::Var && sowner_kind == Kind::Mth && (sflags & flags::PARAMETER) != 0 {
                AnnotationTargetKind::Declaration
            } else {
                AnnotationTargetKind::None
            }
        } else if t == ctx.names.elem_constructor {
            if is_ctor {
                AnnotationTargetKind::Declaration
            } else {
                AnnotationTargetKind::None
            }
        } else if t == ctx.names.elem_local_variable {
            if skind == Kind::Var && sowner_kind == Kind::Mth && (sflags & flags::PARAMETER) == 0 {
                AnnotationTargetKind::Declaration
            } else {
                AnnotationTargetKind::None
            }
        } else if t == ctx.names.elem_annotation_type {
            if is_normal_type && (sflags & flags::ANNOTATION) != 0 {
                AnnotationTargetKind::Declaration
            } else {
                AnnotationTargetKind::None
            }
        } else if t == ctx.names.elem_package {
            if is_pkg_info {
                AnnotationTargetKind::Declaration
            } else {
                AnnotationTargetKind::None
            }
        } else if t == ctx.names.elem_type_use {
            let ret_non_void = skind == Kind::Mth
                && !is_ctor
                && ctx.types[types::return_type(ctx, sty)].tag != TypeTag::Void;
            if is_normal_type || skind == Kind::Var || ret_non_void || is_ctor {
                AnnotationTargetKind::Type
            } else {
                AnnotationTargetKind::None
            }
        } else if t == ctx.names.elem_type_parameter {
            AnnotationTargetKind::None
        } else if t == ctx.names.elem_module {
            if is_mod_info {
                AnnotationTargetKind::Declaration
            } else {
                AnnotationTargetKind::None
            }
        } else {
            AnnotationTargetKind::Declaration
        };

        acc = match (acc, piece) {
            (AnnotationTargetKind::None, x) | (x, AnnotationTargetKind::None) => x,
            (a, b) if a == b => a,
            _ => AnnotationTargetKind::Both,
        };
    }
    acc
}

fn append_unique_type_attribute(ctx: &mut CompilerContext<'_>, sym: SymId, tc: TypeCompound) {
    let dup = ctx.syms[sym]
        .metadata
        .type_attributes
        .iter()
        .any(|existing| {
            existing.compound.ty == tc.compound.ty
                && existing.position.target_type == tc.position.target_type
                && existing.position.pos == tc.position.pos
                && existing.position.location == tc.position.location
                && existing.position.type_index == tc.position.type_index
                && existing.position.parameter_index == tc.position.parameter_index
                && existing.position.bound_index == tc.position.bound_index
        });
    if !dup {
        ctx.syms[sym].metadata.type_attributes.push(tc);
    }
}

/// Check whether a type tree begins with a scoping construct (a package name or a `static`
/// enclosing class, JLS §9.7.4) that cannot carry a modifier-position type-use annotation.
fn type_tree_has_scoping_construct(ctx: &CompilerContext<'_>, mut tree: TreeId) -> bool {
    loop {
        match ctx.trees[tree].kind {
            TreeKind::TypeArray { elemtype } => tree = elemtype,
            TreeKind::TypeApply { clazz, .. } => tree = clazz,
            TreeKind::AnnotatedType {
                underlying_type, ..
            } => tree = underlying_type,
            TreeKind::Select { selected, sym, .. } => {
                if let Some(s) = sym
                    && ctx.syms[s].kind == Kind::Typ
                    && (ctx.syms[s].flags & flags::STATIC) != 0
                {
                    return true;
                }
                if let Some(sel_sym) = tree_info::symbol(&ctx.trees, selected)
                    && ctx.syms[sel_sym].kind == Kind::Pck
                {
                    return true;
                }
                tree = selected;
            }
            _ => return false,
        }
    }
}

/// Compute `location` path entries for a type annotation written in a declaration modifier
/// position (e.g. `@A String[]` -> `[ARRAY]`, `@A Outer.Inner` -> `[INNER_TYPE]` if `Outer` is nested).
fn location_for_decl_type_annotation(
    ctx: &CompilerContext<'_>,
    typetree: Option<TreeId>,
    sym_ty: Option<TypeId>,
) -> Vec<TypePathEntry> {
    let mut loc = Vec::new();
    let Some(mut cur_tree) = typetree else {
        if let Some(ty) = sym_ty {
            locate_nested_types(ctx, ty, &mut loc);
        }
        return loc;
    };

    // 1. Peel array dimensions from the type AST (`TypeAnnotations.rewriteArrayType`).
    loop {
        match ctx.trees[cur_tree].kind {
            TreeKind::AnnotatedType {
                underlying_type, ..
            } => {
                cur_tree = underlying_type;
            }
            TreeKind::TypeArray { elemtype } => {
                loc.push(TYPE_PATH_ARRAY);
                cur_tree = elemtype;
            }
            _ => break,
        }
    }

    // 2. For nested class types (`TypeAnnotations.java:467-543`), count enclosing types
    //    above the leftmost written type segment.
    let mut cur_ty = ctx.trees[cur_tree].ty.or_else(|| {
        let mut t = sym_ty?;
        while ctx.types[t].tag == TypeTag::Array {
            t = types::elemtype(ctx, t)?;
        }
        Some(t)
    });
    if let Some(mut encl_ty) = cur_ty {
        let mut encl_tr = cur_tree;
        while !types::is_erroneous(ctx, encl_ty) && ctx.types[encl_ty].tag == TypeTag::Class {
            match ctx.trees[encl_tr].kind {
                TreeKind::Select { selected, .. } => {
                    let next = types::enclosing_type(ctx, encl_ty);
                    if next == ctx.symtab.no_type {
                        break;
                    }
                    encl_ty = next;
                    encl_tr = selected;
                }
                TreeKind::TypeApply { clazz, .. } => {
                    encl_tr = clazz;
                }
                TreeKind::AnnotatedType {
                    underlying_type, ..
                } => {
                    encl_tr = underlying_type;
                }
                _ => break,
            }
        }
        let mut top_ty = encl_ty;
        while ctx.types[top_ty].tag == TypeTag::Class {
            let next = types::enclosing_type(ctx, top_ty);
            if next == ctx.symtab.no_type || types::is_erroneous(ctx, next) {
                break;
            }
            loc.push(TYPE_PATH_INNER_TYPE);
            top_ty = next;
        }
    }
    let _ = cur_ty.take();
    loc
}

/// Prepend `INNER_TYPE` entries for each enclosing class type of `ty`
/// (`TypeAnnotations.locateNestedTypes`, lines 1071-1082).
fn locate_nested_types(ctx: &CompilerContext<'_>, ty: TypeId, location: &mut Vec<TypePathEntry>) {
    if ctx.types[ty].tag != TypeTag::Class {
        return;
    }
    let mut depth = 0usize;
    let mut cur = types::enclosing_type(ctx, ty);
    while cur != ctx.symtab.no_type && !types::is_erroneous(ctx, cur) {
        depth += 1;
        cur = types::enclosing_type(ctx, cur);
    }
    if depth == 0
        && let Some(mut sym) = ctx.types[ty].tsym
    {
        while (ctx.syms[sym].flags & flags::STATIC) == 0
            && let Some(owner) = ctx.syms[sym].owner
            && ctx.syms[owner].kind == Kind::Typ
        {
            depth += 1;
            sym = owner;
        }
    }
    if depth > 0 {
        let mut prefix = vec![TYPE_PATH_INNER_TYPE; depth];
        prefix.append(location);
        *location = prefix;
    }
}

/// Check if a type tree contains any `AnnotatedType` node (used to decide whether to
/// pre-allocate a local `VarSymbol` before `Attr` runs).
fn type_tree_has_annotations(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    match &ctx.trees[tree].kind {
        TreeKind::AnnotatedType {
            annotations,
            underlying_type,
        } => !annotations.is_empty() || type_tree_has_annotations(ctx, *underlying_type),
        TreeKind::TypeArray { elemtype } => type_tree_has_annotations(ctx, *elemtype),
        TreeKind::TypeApply { clazz, arguments } => {
            type_tree_has_annotations(ctx, *clazz)
                || arguments.iter().any(|&a| type_tree_has_annotations(ctx, a))
        }
        TreeKind::Wildcard { inner: Some(i), .. } => type_tree_has_annotations(ctx, *i),
        TreeKind::TypeIntersection { bounds } => {
            bounds.iter().any(|&b| type_tree_has_annotations(ctx, b))
        }
        TreeKind::TypeUnion { alternatives } => alternatives
            .iter()
            .any(|&a| type_tree_has_annotations(ctx, a)),
        TreeKind::Select { selected, .. } => type_tree_has_annotations(ctx, *selected),
        _ => false,
    }
}

struct TypeAnnotationOrganizer<'a, 'cp> {
    ctx: &'a mut CompilerContext<'cp>,
    class_sym: SymId,
    owner_sym: SymId,
    env: EnvId,
    sig_only: bool,
    current_lambda: Option<TreeId>,
    frames: Vec<TreeId>,
    local_var_ctx: LocalVarContext,
}

impl TypeAnnotationOrganizer<'_, '_> {
    fn scan_class_root(&mut self, cdef: TreeId) {
        let (typarams, extending, implementing, defs) = match &self.ctx.trees[cdef].kind {
            TreeKind::ClassDecl {
                typarams,
                extending,
                implementing,
                defs,
                ..
            } => (
                typarams.clone(),
                *extending,
                implementing.clone(),
                defs.clone(),
            ),
            _ => return,
        };

        self.frames.push(cdef);
        if self.sig_only {
            // Match javac ordering: `TypeEnter.HierarchyPhase` attaches `extends`/`implements`
            // type annotations to the class before `HeaderPhase` attaches `typarams` annotations.
            if let Some(ext) = extending {
                self.scan(ext);
            }
            for itf in implementing {
                self.scan(itf);
            }
            for tp in typarams {
                self.scan(tp);
            }
            for &def in &defs {
                if !matches!(self.ctx.trees[def].kind, TreeKind::ClassDecl { .. }) {
                    self.scan(def);
                }
            }
            self.propagate_record_component_type_annotations();
        } else {
            // Pre-validate anonymous class supertype annotations inside field initializers
            // at the start of body organization (during `BY_TODO` attribution of this class,
            // before body expressions like `new @A int[1]`).
            for &def in &defs {
                if let TreeKind::VarDecl {
                    init: Some(init_e), ..
                } = self.ctx.trees[def].kind
                {
                    self.prevalidate_anon_extends(init_e);
                }
            }
            for def in defs {
                if !matches!(self.ctx.trees[def].kind, TreeKind::ClassDecl { .. }) {
                    self.scan(def);
                }
            }
        }
        self.frames.pop();
    }

    /// Propagate record component type annotations to compiler-generated record accessors
    /// (`METHOD_RETURN`) and canonical constructor parameters (`METHOD_FORMAL_PARAMETER`).
    fn propagate_record_component_type_annotations(&mut self) {
        if (self.ctx.syms[self.class_sym].flags & flags::RECORD) == 0 {
            return;
        }
        let (record_components, members_scope) = match &self.ctx.syms[self.class_sym].detail {
            SymKind::Class(cd) => (cd.record_components.clone(), cd.members_field),
            _ => return,
        };
        if record_components.is_empty() {
            return;
        }
        let gen_ctor = members_scope.and_then(|scope| {
            let init_name = self.ctx.names.init;
            self.ctx
                .scopes
                .get_symbols_by_name(scope, init_name)
                .into_iter()
                .find(|&s| {
                    (self.ctx.syms[s].flags & (flags::GENERATEDCONSTR | flags::RECORD))
                        == (flags::GENERATEDCONSTR | flags::RECORD)
                })
        });
        for (rc_idx, rc_sym) in record_components.into_iter().enumerate() {
            let tas = self.ctx.syms[rc_sym].metadata.type_attributes.clone();
            if tas.is_empty() {
                continue;
            }
            if let SymKind::Var(ref vd) = self.ctx.syms[rc_sym].detail
                && let Some(acc_sym) = vd.accessor
                && (self.ctx.syms[acc_sym].flags & flags::GENERATED_MEMBER) != 0
            {
                for tc in &tas {
                    let mut acc_tc = tc.clone();
                    acc_tc.position.target_type = TargetType::MethodReturn;
                    append_unique_type_attribute(self.ctx, acc_sym, acc_tc);
                }
            }
            if let Some(ctor_sym) = gen_ctor {
                for tc in &tas {
                    let mut p_tc = tc.clone();
                    p_tc.position.target_type = TargetType::MethodFormalParameter;
                    p_tc.position.parameter_index = rc_idx as i32;
                    let dup =
                        self.ctx.syms[ctor_sym]
                            .metadata
                            .type_attributes
                            .iter()
                            .any(|existing| {
                                existing.compound.ty == p_tc.compound.ty
                                    && existing.position.target_type == p_tc.position.target_type
                                    && existing.position.location == p_tc.position.location
                                    && existing.position.type_index == p_tc.position.type_index
                                    && existing.position.parameter_index
                                        == p_tc.position.parameter_index
                                    && existing.position.bound_index == p_tc.position.bound_index
                            });
                    if !dup {
                        self.ctx.syms[ctor_sym].metadata.type_attributes.push(p_tc);
                    }
                }
            }
        }
    }

    fn prevalidate_anon_extends(&mut self, expr: TreeId) {
        match &self.ctx.trees[expr].kind {
            TreeKind::NewClass {
                def: Some(_),
                clazz,
                args,
                ..
            } => {
                let clazz = *clazz;
                let args = args.clone();
                self.prevalidate_type_tree(clazz);
                for a in args {
                    self.prevalidate_anon_extends(a);
                }
            }
            TreeKind::Parens { expr: inner } | TreeKind::TypeCast { expr: inner, .. } => {
                let inner = *inner;
                self.prevalidate_anon_extends(inner);
            }
            _ => {}
        }
    }

    fn prevalidate_type_tree(&mut self, tree: TreeId) {
        match &self.ctx.trees[tree].kind {
            TreeKind::AnnotatedType {
                annotations,
                underlying_type,
            } => {
                let underlying_type = *underlying_type;
                let first = PREPROCESSED_TYPE_TREES.with(|s| s.borrow_mut().insert(tree));
                if first {
                    let annotations = annotations.clone();
                    let _ = enter_type_annotations_compounds(
                        self.ctx,
                        &annotations,
                        self.env,
                        None,
                        false,
                    );
                }
                self.prevalidate_type_tree(underlying_type);
            }
            TreeKind::TypeApply { clazz, arguments } => {
                let clazz = *clazz;
                let arguments = arguments.clone();
                self.prevalidate_type_tree(clazz);
                for a in arguments {
                    self.prevalidate_type_tree(a);
                }
            }
            TreeKind::TypeArray { elemtype } => {
                let elemtype = *elemtype;
                self.prevalidate_type_tree(elemtype);
            }
            TreeKind::Wildcard { inner: Some(i), .. } => {
                let i = *i;
                self.prevalidate_type_tree(i);
            }
            _ => {}
        }
    }

    /// Separate `DECLARATION` vs `TYPE` annotations on `sym` (`TypeAnnotations.separateAnnotationsKinds`).
    fn separate_annotations_kinds(
        &mut self,
        sym: SymId,
        vartype: Option<TreeId>,
        mut base_pos: TypeAnnotationPosition,
        propagate_to_owner: Option<SymId>,
    ) {
        let all_attrs = self.ctx.syms[sym].metadata.attributes.clone();
        if all_attrs.is_empty() {
            return;
        }
        let mut decl_attrs = Vec::with_capacity(all_attrs.len());
        let mut type_compounds = Vec::new();
        let sflags = self.ctx.syms[sym].flags;
        let is_synth_record_member = (sflags & flags::MANDATED) != 0
            || ((sflags & flags::GENERATED_MEMBER) != 0
                && (self.ctx.syms[sym].kind == Kind::Mth || (sflags & flags::PARAMETER) != 0));
        let has_scoping = !is_synth_record_member
            && vartype.is_some_and(|vt| type_tree_has_scoping_construct(self.ctx, vt));

        for compound in all_attrs {
            match annotation_target_kind(self.ctx, &compound, sym) {
                AnnotationTargetKind::Declaration => {
                    decl_attrs.push(compound);
                }
                AnnotationTargetKind::Both => {
                    decl_attrs.push(compound.clone());
                    type_compounds.push(compound);
                }
                AnnotationTargetKind::Type => {
                    if has_scoping {
                        let aname = self.ctx.types[compound.ty]
                            .tsym
                            .map_or_else(String::new, |s| check::sym_display_name(self.ctx, s));
                        self.ctx.log.error(
                            base_pos.pos,
                            "compiler.err.type.annotation.inadmissible",
                            vec![aname.clone()],
                            format!("scoping construct cannot be annotated with type-use annotation: @{aname}"),
                        );
                    } else {
                        type_compounds.push(compound);
                    }
                }
                AnnotationTargetKind::None => {}
            }
        }

        if type_compounds.is_empty() {
            return;
        }

        self.ctx.syms[sym].metadata.attributes = decl_attrs;

        let effective_sym_ty = if base_pos.target_type == TargetType::MethodReturn
            && self.ctx.syms[sym].name == self.ctx.names.init
        {
            Some(self.ctx.syms[self.class_sym].ty)
        } else {
            Some(self.ctx.syms[sym].ty)
        };
        let loc = location_for_decl_type_annotation(self.ctx, vartype, effective_sym_ty);
        base_pos.location = loc;

        for compound in type_compounds {
            let tc = TypeCompound {
                compound,
                position: base_pos.clone(),
            };
            append_unique_type_attribute(self.ctx, sym, tc.clone());
            if let Some(owner) = propagate_to_owner {
                append_unique_type_attribute(self.ctx, owner, tc);
            }
        }
    }

    fn scan(&mut self, tree: TreeId) {
        self.frames.push(tree);
        self.visit(tree);
        self.frames.pop();
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exhaustive AST traversal for TypeAnnotations"
    )]
    fn visit(&mut self, tree: TreeId) {
        match &self.ctx.trees[tree].kind {
            TreeKind::ClassDecl { .. } => {
                // Nested classes get their own `organize_type_annotations_class` call.
            }
            TreeKind::MethodDecl {
                mods,
                typarams,
                restype,
                recvparam,
                params,
                thrown,
                body,
                default_value,
                sym,
                ..
            } => {
                let Some(msym) = *sym else {
                    return;
                };
                let (mods, restype, recvparam, body, default_value) =
                    (*mods, *restype, *recvparam, *body, *default_value);
                let prev_owner = self.owner_sym;
                self.owner_sym = msym;

                if self.sig_only {
                    let typarams = typarams.clone();
                    let params = params.clone();
                    let thrown = thrown.clone();
                    // Match javac ordering: `MemberEnter.signature` attaches non-modifier
                    // `JCAnnotatedType` annotations on `restype`, `typarams`, and `thrown`
                    // directly to `msym` before `TypeAnnotations.visitMethodDef` separates
                    // modifier annotations (`mods`, `recvparam.mods`, `params.mods`) and
                    // propagates parameter `vartype` annotations to `msym`.
                    if let Some(rt) = restype {
                        self.scan(rt);
                    }
                    for tp in typarams {
                        self.scan(tp);
                    }
                    for th in thrown {
                        self.scan(th);
                    }

                    let is_ctor = self.ctx.syms[msym].name == self.ctx.names.init;
                    let has_mod_anns = matches!(
                        &self.ctx.trees[mods].kind,
                        TreeKind::Modifiers { annotations, .. } if !annotations.is_empty()
                    );
                    if has_mod_anns {
                        let pos = TypeAnnotationPosition {
                            target_type: TargetType::MethodReturn,
                            pos: restype
                                .map_or(self.ctx.trees[tree].pos, |rt| self.ctx.trees[rt].pos),
                            ..TypeAnnotationPosition::default()
                        };
                        self.separate_annotations_kinds(
                            msym,
                            if is_ctor { None } else { restype },
                            pos,
                            None,
                        );
                    }
                    if let Some(rp) = recvparam
                        && let TreeKind::VarDecl {
                            mods: rp_mods,
                            vartype: rp_vt,
                            sym: Some(rp_sym),
                            ..
                        } = self.ctx.trees[rp].kind
                        && matches!(
                            &self.ctx.trees[rp_mods].kind,
                            TreeKind::Modifiers { annotations, .. } if !annotations.is_empty()
                        )
                    {
                        let pos = TypeAnnotationPosition {
                            target_type: TargetType::MethodReceiver,
                            pos: rp_vt.map_or(self.ctx.trees[rp].pos, |t| self.ctx.trees[t].pos),
                            ..TypeAnnotationPosition::default()
                        };
                        self.separate_annotations_kinds(rp_sym, rp_vt, pos, Some(msym));
                    }
                    for (idx, &p) in params.iter().enumerate() {
                        if let TreeKind::VarDecl {
                            mods: p_mods,
                            vartype: p_vt,
                            sym: Some(p_sym),
                            ..
                        } = self.ctx.trees[p].kind
                            && matches!(
                                &self.ctx.trees[p_mods].kind,
                                TreeKind::Modifiers { annotations, .. } if !annotations.is_empty()
                            )
                        {
                            let pos = TypeAnnotationPosition {
                                target_type: TargetType::MethodFormalParameter,
                                parameter_index: idx as i32,
                                pos: p_vt.map_or(self.ctx.trees[p].pos, |t| self.ctx.trees[t].pos),
                                ..TypeAnnotationPosition::default()
                            };
                            self.separate_annotations_kinds(p_sym, p_vt, pos, Some(msym));
                        }
                    }

                    if let Some(rp) = recvparam {
                        self.scan(rp);
                    }
                    for p in params {
                        self.scan(p);
                    }
                } else {
                    if let Some(dv) = default_value {
                        self.scan(dv);
                    }
                    if let Some(b) = body {
                        self.scan(b);
                    }
                }

                self.owner_sym = prev_owner;
            }
            TreeKind::VarDecl {
                mods,
                name,
                vartype,
                init,
                sym,
                ..
            } => {
                let (mods, name, vartype, init, sym) = (*mods, *name, *vartype, *init, *sym);
                if self.sig_only {
                    if let Some(vsym) = sym {
                        let is_field = self.ctx.syms[vsym].kind == Kind::Var
                            && self.ctx.syms[vsym]
                                .owner
                                .is_some_and(|o| self.ctx.syms[o].kind == Kind::Typ)
                            && (self.ctx.syms[vsym].flags & flags::ENUM) == 0;
                        // Match javac ordering: `MemberEnter.visitVarDef` attaches non-modifier
                        // `vartype` annotations to `vsym` before `separateAnnotationsKinds`
                        // appends modifier type annotations.
                        if let Some(vt) = vartype {
                            self.scan(vt);
                        }
                        if is_field {
                            let has_mod_anns = matches!(
                                &self.ctx.trees[mods].kind,
                                TreeKind::Modifiers { annotations, .. } if !annotations.is_empty()
                            );
                            if has_mod_anns {
                                let pos = TypeAnnotationPosition {
                                    target_type: TargetType::Field,
                                    pos: self.ctx.trees[tree].pos,
                                    ..TypeAnnotationPosition::default()
                                };
                                self.separate_annotations_kinds(vsym, vartype, pos, None);
                            }
                        }
                        // Copy field type annotations to matching RecordComponent if this is a record.
                        if is_field && (self.ctx.syms[vsym].flags & flags::RECORD) != 0 {
                            let tas = self.ctx.syms[vsym].metadata.type_attributes.clone();
                            if !tas.is_empty()
                                && let SymKind::Class(ref cdata) =
                                    self.ctx.syms[self.class_sym].detail
                            {
                                let rc_opt =
                                    cdata.record_components.iter().copied().find(|&rc| {
                                        self.ctx.syms[rc].name == self.ctx.syms[vsym].name
                                    });
                                if let Some(rc_sym) = rc_opt {
                                    for tc in tas {
                                        append_unique_type_attribute(self.ctx, rc_sym, tc);
                                    }
                                }
                            }
                        }
                    } else if let Some(vt) = vartype {
                        self.scan(vt);
                    }
                } else {
                    // Body phase: distinguish field initializer vs local/resource/catch variable.
                    let is_field = self.current_lambda.is_none()
                        && sym.is_some_and(|s| {
                            self.ctx.syms[s].kind == Kind::Var
                                && (self.ctx.syms[s].flags & flags::PARAMETER) == 0
                                && self.ctx.syms[s]
                                    .owner
                                    .is_some_and(|o| self.ctx.syms[o].kind == Kind::Typ)
                        });
                    if is_field {
                        if let Some(init_e) = init {
                            let prev_owner = self.owner_sym;
                            self.owner_sym = self.class_sym;
                            self.scan(init_e);
                            self.owner_sym = prev_owner;
                        }
                    } else {
                        // Local variable, resource variable, catch parameter, or binding variable.
                        let (mod_flags, mod_anns) = match &self.ctx.trees[mods].kind {
                            TreeKind::Modifiers { flags, annotations } => {
                                (*flags, annotations.clone())
                            }
                            _ => (0, Vec::new()),
                        };
                        let has_type_anns =
                            vartype.is_some_and(|vt| type_tree_has_annotations(self.ctx, vt));
                        let vsym_opt = if let Some(existing) = sym {
                            Some(existing)
                        } else if !mod_anns.is_empty() || has_type_anns {
                            // Pre-allocate local VarSymbol so `Attr.enter_local_var_sym` reuses it
                            // and `Code.fill_local_var_position` sees its `type_attributes`.
                            let placeholder_ty = if let Some(vt) = vartype {
                                self.ctx.trees[vt].ty.unwrap_or(self.ctx.symtab.object_type)
                            } else {
                                self.ctx.symtab.no_type
                            };
                            let is_lambda_param = self.current_lambda.is_some_and(|lam| {
                                matches!(
                                    &self.ctx.trees[lam].kind,
                                    TreeKind::Lambda { params, .. } if params.contains(&tree)
                                )
                            });
                            let alloc_flags = if is_lambda_param {
                                mod_flags | flags::PARAMETER
                            } else {
                                mod_flags
                            };
                            let alloc = self.ctx.syms.alloc(SymData {
                                kind: Kind::Var,
                                flags: alloc_flags,
                                name,
                                owner: Some(self.owner_sym),
                                ty: placeholder_ty,
                                erasure_field: None,
                                completer: Completer::None,
                                metadata: SymbolMetadata::default(),
                                detail: SymKind::Var(VarSymData {
                                    pos: self.ctx.trees[tree].pos,
                                    ..Default::default()
                                }),
                            });
                            if let TreeKind::VarDecl {
                                sym: ref mut slot, ..
                            } = self.ctx.trees[tree].kind
                            {
                                *slot = Some(alloc);
                            }
                            Some(alloc)
                        } else {
                            None
                        };

                        if let Some(vsym) = vsym_opt
                            && !mod_anns.is_empty()
                        {
                            let lambda_param_idx = self.current_lambda.and_then(|lam| {
                                if let TreeKind::Lambda { ref params, .. } =
                                    self.ctx.trees[lam].kind
                                {
                                    params.iter().position(|&p| p == tree)
                                } else {
                                    None
                                }
                            });
                            if lambda_param_idx.is_some() {
                                self.ctx.syms[vsym].flags |= flags::PARAMETER;
                            }
                            enter_annotations(self.ctx, &mod_anns, self.env, vsym);
                            check::validate_annotations(self.ctx, &mod_anns, self.env, vsym);
                            // `var`-inferred locals/lambda params do not take type annotations.
                            if vartype.is_some() {
                                if let Some(pidx) = lambda_param_idx {
                                    let pos = TypeAnnotationPosition {
                                        target_type: TargetType::MethodFormalParameter,
                                        parameter_index: pidx as i32,
                                        pos: self.ctx.trees[tree].pos,
                                        on_lambda: self.current_lambda,
                                        ..TypeAnnotationPosition::default()
                                    };
                                    self.separate_annotations_kinds(
                                        vsym,
                                        vartype,
                                        pos,
                                        Some(self.owner_sym),
                                    );
                                } else {
                                    let target_type = match self.local_var_ctx {
                                        LocalVarContext::Local => TargetType::LocalVariable,
                                        LocalVarContext::Resource => TargetType::ResourceVariable,
                                        LocalVarContext::Exception => {
                                            TargetType::ExceptionParameter
                                        }
                                    };
                                    let pos = TypeAnnotationPosition {
                                        target_type,
                                        pos: self.ctx.trees[tree].pos,
                                        type_index: if self.local_var_ctx
                                            == LocalVarContext::Exception
                                        {
                                            0
                                        } else {
                                            -1
                                        },
                                        on_lambda: self.current_lambda,
                                        ..TypeAnnotationPosition::default()
                                    };
                                    self.separate_annotations_kinds(vsym, vartype, pos, None);
                                }
                            }
                        }
                        if let Some(vt) = vartype {
                            self.scan(vt);
                        }
                        if let Some(init_e) = init {
                            self.scan(init_e);
                        }
                    }
                }
            }
            TreeKind::AnnotatedType {
                annotations,
                underlying_type,
            } => {
                let underlying_type = *underlying_type;
                let already = PREPROCESSED_TYPE_TREES.with(|s| s.borrow().contains(&tree));
                if !already {
                    let annotations = annotations.clone();
                    let compounds = enter_type_annotations_compounds(
                        self.ctx,
                        &annotations,
                        self.env,
                        None,
                        false,
                    );
                    if let Some((target_sym, position)) = self.resolve_current_position(tree) {
                        for compound in compounds {
                            let tc = TypeCompound {
                                compound,
                                position: position.clone(),
                            };
                            append_unique_type_attribute(self.ctx, target_sym, tc);
                        }
                    }
                }
                self.scan(underlying_type);
            }
            TreeKind::TypeParameter {
                annotations,
                bounds,
                ..
            } => {
                let bounds = bounds.clone();
                if !annotations.is_empty() {
                    let annotations = annotations.clone();
                    let compounds = enter_type_annotations_compounds(
                        self.ctx,
                        &annotations,
                        self.env,
                        None,
                        true,
                    );
                    if let Some((target_sym, position)) = self.resolve_type_param_position(tree) {
                        for compound in compounds {
                            let tc = TypeCompound {
                                compound,
                                position: position.clone(),
                            };
                            append_unique_type_attribute(self.ctx, target_sym, tc);
                        }
                    }
                }
                for b in bounds {
                    self.scan(b);
                }
            }
            TreeKind::TypeArray { elemtype } => {
                let elemtype = *elemtype;
                self.scan(elemtype);
            }
            TreeKind::TypeApply { clazz, arguments } => {
                let clazz = *clazz;
                let arguments = arguments.clone();
                self.scan(clazz);
                for a in arguments {
                    self.scan(a);
                }
            }
            TreeKind::Wildcard { inner: Some(i), .. } => {
                let i = *i;
                self.scan(i);
            }
            TreeKind::TypeIntersection { bounds } => {
                let bounds = bounds.clone();
                for b in bounds {
                    self.scan(b);
                }
            }
            TreeKind::TypeUnion { alternatives } => {
                let alternatives = alternatives.clone();
                for a in alternatives {
                    self.scan(a);
                }
            }
            TreeKind::Block { stats, .. } => {
                if !self.sig_only {
                    let stats = stats.clone();
                    for st in stats {
                        self.scan(st);
                    }
                }
            }
            TreeKind::NewArray {
                elemtype,
                dims,
                annotations,
                dim_annotations,
                elems,
            } => {
                let elemtype = *elemtype;
                let dims = dims.clone();
                let annotations = annotations.clone();
                let dim_annotations = dim_annotations.clone();
                let elems = elems.clone();
                let tree_pos = self.ctx.trees[tree].pos;
                if !annotations.is_empty() {
                    let compounds = enter_type_annotations_compounds(
                        self.ctx,
                        &annotations,
                        self.env,
                        None,
                        false,
                    );
                    let position = TypeAnnotationPosition {
                        target_type: TargetType::New,
                        pos: tree_pos,
                        on_lambda: self.current_lambda,
                        ..TypeAnnotationPosition::default()
                    };
                    for compound in compounds {
                        append_unique_type_attribute(
                            self.ctx,
                            self.owner_sym,
                            TypeCompound {
                                compound,
                                position: position.clone(),
                            },
                        );
                    }
                }

                let mut depth = Vec::new();
                for (i, da) in dim_annotations.iter().enumerate() {
                    if i > 0 {
                        depth.push(TYPE_PATH_ARRAY);
                    }
                    if !da.is_empty() {
                        let compounds =
                            enter_type_annotations_compounds(self.ctx, da, self.env, None, false);
                        let position = TypeAnnotationPosition {
                            target_type: TargetType::New,
                            location: depth.clone(),
                            pos: tree_pos,
                            on_lambda: self.current_lambda,
                            ..TypeAnnotationPosition::default()
                        };
                        for compound in compounds {
                            append_unique_type_attribute(
                                self.ctx,
                                self.owner_sym,
                                TypeCompound {
                                    compound,
                                    position: position.clone(),
                                },
                            );
                        }
                    }
                }

                // Element type annotations (`new @A int[1]` -> location `[ARRAY, ...]`).
                depth.push(TYPE_PATH_ARRAY);
                let mut cur_elem = elemtype;
                while let Some(et) = cur_elem {
                    match &self.ctx.trees[et].kind {
                        TreeKind::AnnotatedType {
                            annotations: et_anns,
                            underlying_type,
                        } => {
                            let et_anns = et_anns.clone();
                            let underlying_type = *underlying_type;
                            let compounds = enter_type_annotations_compounds(
                                self.ctx, &et_anns, self.env, None, false,
                            );
                            let mut loc = depth.clone();
                            if let Some(uty) = self.ctx.trees[underlying_type].ty {
                                let mut nested = Vec::new();
                                locate_nested_types(self.ctx, uty, &mut nested);
                                loc.extend(nested);
                            }
                            let position = TypeAnnotationPosition {
                                target_type: TargetType::New,
                                location: loc,
                                pos: tree_pos,
                                on_lambda: self.current_lambda,
                                ..TypeAnnotationPosition::default()
                            };
                            for compound in compounds {
                                append_unique_type_attribute(
                                    self.ctx,
                                    self.owner_sym,
                                    TypeCompound {
                                        compound,
                                        position: position.clone(),
                                    },
                                );
                            }
                            cur_elem = Some(underlying_type);
                        }
                        TreeKind::TypeArray { elemtype: inner } => {
                            let inner = *inner;
                            depth.push(TYPE_PATH_ARRAY);
                            cur_elem = Some(inner);
                        }
                        TreeKind::Select { selected, .. } => {
                            cur_elem = Some(*selected);
                        }
                        _ => break,
                    }
                }

                for d in dims {
                    self.scan(d);
                }
                if let Some(el) = elems {
                    for e in el {
                        self.scan(e);
                    }
                }
            }
            TreeKind::NewClass {
                encl,
                typeargs,
                clazz,
                args,
                def,
                ..
            } => {
                let (encl, clazz, _def) = (*encl, *clazz, *def);
                let typeargs = typeargs.clone();
                let args = args.clone();
                if let Some(e) = encl {
                    self.scan(e);
                }
                for ta in typeargs {
                    self.scan(ta);
                }
                self.scan(clazz);
                for a in args {
                    self.scan(a);
                }
            }
            TreeKind::TypeCast { clazz, expr } => {
                let (clazz, expr) = (*clazz, *expr);
                self.scan(clazz);
                self.scan(expr);
            }
            TreeKind::InstanceOf { expr, pattern } => {
                let (expr, pattern) = (*expr, *pattern);
                self.scan(expr);
                self.scan(pattern);
            }
            TreeKind::BindingPattern { var } => {
                let var = *var;
                self.scan(var);
            }
            TreeKind::RecordPattern { nested, .. } => {
                let nested = nested.clone();
                for n in nested {
                    self.scan(n);
                }
            }
            TreeKind::Exec { expr }
            | TreeKind::Throw { expr }
            | TreeKind::Parens { expr }
            | TreeKind::Yield { value: expr, .. } => {
                let expr = *expr;
                self.scan(expr);
            }
            TreeKind::Return { expr: Some(e) } => {
                let e = *e;
                self.scan(e);
            }
            TreeKind::Assert { cond, detail } => {
                let (cond, detail) = (*cond, *detail);
                self.scan(cond);
                if let Some(d) = detail {
                    self.scan(d);
                }
            }
            TreeKind::Synchronized { lock, body } => {
                let (lock, body) = (*lock, *body);
                self.scan(lock);
                self.scan(body);
            }
            TreeKind::LabeledStatement { body, .. } => {
                let body = *body;
                self.scan(body);
            }
            TreeKind::If { .. } => {
                let mut cur = tree;
                let mut pushed = 0usize;
                loop {
                    let TreeKind::If {
                        cond,
                        thenpart,
                        elsepart,
                    } = self.ctx.trees[cur].kind
                    else {
                        unreachable!();
                    };
                    self.scan(cond);
                    self.scan(thenpart);
                    match elsepart {
                        Some(el) if matches!(self.ctx.trees[el].kind, TreeKind::If { .. }) => {
                            self.frames.push(el);
                            pushed += 1;
                            cur = el;
                        }
                        Some(el) => {
                            self.scan(el);
                            break;
                        }
                        None => break,
                    }
                }
                for _ in 0..pushed {
                    self.frames.pop();
                }
            }
            TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
                let (cond, body) = (*cond, *body);
                self.scan(cond);
                self.scan(body);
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
                for s in init {
                    self.scan(s);
                }
                if let Some(c) = cond {
                    self.scan(c);
                }
                for s in step {
                    self.scan(s);
                }
                self.scan(body);
            }
            TreeKind::EnhancedForLoop { var, expr, body } => {
                let (var, expr, body) = (*var, *expr, *body);
                self.scan(var);
                self.scan(expr);
                self.scan(body);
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
                let prev_ctx = self.local_var_ctx;
                self.local_var_ctx = LocalVarContext::Resource;
                for r in resources {
                    self.scan(r);
                }
                self.local_var_ctx = prev_ctx;
                self.scan(body);
                for c in catchers {
                    self.scan(c);
                }
                if let Some(f) = finalizer {
                    self.scan(f);
                }
            }
            TreeKind::Catch { param, body } => {
                let (param, body) = (*param, *body);
                let prev_ctx = self.local_var_ctx;
                self.local_var_ctx = LocalVarContext::Exception;
                self.scan(param);
                self.local_var_ctx = prev_ctx;
                self.scan(body);
            }
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                let selector = *selector;
                let cases = cases.clone();
                self.scan(selector);
                for c in cases {
                    self.scan(c);
                }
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
                for l in labels {
                    self.scan(l);
                }
                if let Some(g) = guard {
                    self.scan(g);
                }
                for s in stats {
                    self.scan(s);
                }
            }
            TreeKind::ConstantCaseLabel { expr } => {
                let expr = *expr;
                self.scan(expr);
            }
            TreeKind::PatternCaseLabel { pat } => {
                let pat = *pat;
                self.scan(pat);
            }
            TreeKind::Apply { .. }
            | TreeKind::Binary { .. }
            | TreeKind::Select { .. }
            | TreeKind::Indexed { .. } => {
                let mut steps = Vec::new();
                let mut cur = tree;
                let base = loop {
                    match self.ctx.trees[cur].kind {
                        TreeKind::Apply { meth, .. } => {
                            steps.push(cur);
                            cur = meth;
                        }
                        TreeKind::Binary { lhs, .. } => {
                            steps.push(cur);
                            cur = lhs;
                        }
                        TreeKind::Select { selected, .. } => {
                            steps.push(cur);
                            cur = selected;
                        }
                        TreeKind::Indexed { indexed, .. } => {
                            steps.push(cur);
                            cur = indexed;
                        }
                        _ => break cur,
                    }
                };
                // Push intermediate chain nodes onto `frames` so nested type annotations see their exact parent chain
                for &s in &steps[1..] {
                    self.frames.push(s);
                }
                self.scan(base);
                for (i, &step) in steps.iter().enumerate().rev() {
                    match &self.ctx.trees[step].kind {
                        TreeKind::Apply { typeargs, args, .. } => {
                            let typeargs = typeargs.clone();
                            let args = args.clone();
                            for ta in typeargs {
                                self.scan(ta);
                            }
                            for a in args {
                                self.scan(a);
                            }
                        }
                        TreeKind::Binary { rhs, .. } => {
                            let rhs = *rhs;
                            self.scan(rhs);
                        }
                        TreeKind::Indexed { index, .. } => {
                            let index = *index;
                            self.scan(index);
                        }
                        TreeKind::Select { .. } => {}
                        _ => {}
                    }
                    if i > 0 {
                        self.frames.pop();
                    }
                }
            }
            TreeKind::Assign { lhs, rhs } | TreeKind::AssignOp { lhs, rhs, .. } => {
                let (lhs, rhs) = (*lhs, *rhs);
                self.scan(lhs);
                self.scan(rhs);
            }
            TreeKind::Unary { arg, .. } => {
                let arg = *arg;
                self.scan(arg);
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                let (cond, truepart, falsepart) = (*cond, *truepart, *falsepart);
                self.scan(cond);
                self.scan(truepart);
                self.scan(falsepart);
            }
            TreeKind::Lambda { params, body, .. } => {
                let params = params.clone();
                let body = *body;
                let prev_lambda = self.current_lambda;
                self.current_lambda = Some(tree);
                for p in params {
                    self.scan(p);
                }
                self.scan(body);
                self.current_lambda = prev_lambda;
            }
            TreeKind::MemberReference { expr, typeargs, .. } => {
                let expr = *expr;
                let typeargs = typeargs.clone();
                self.scan(expr);
                if let Some(tas) = typeargs {
                    for ta in tas {
                        self.scan(ta);
                    }
                }
            }
            _ => {}
        }
    }

    fn resolve_current_position(
        &self,
        ann_type_tree: TreeId,
    ) -> Option<(SymId, TypeAnnotationPosition)> {
        let idx = self.frames.len().checked_sub(1)?;
        self.resolve_frame(ann_type_tree, idx, 0, Vec::new())
    }

    fn resolve_type_param_position(
        &self,
        tp_tree: TreeId,
    ) -> Option<(SymId, TypeAnnotationPosition)> {
        let parent_idx = self.frames.len().checked_sub(2)?;
        self.resolve_frame(tp_tree, parent_idx, 0, Vec::new())
    }

    /// Port of `TypeAnnotations.TypeAnnotationPositions.resolveFrame` (lines 690-1069).
    /// Walks up `self.frames[..=frame_idx]` to build the exact `TypeAnnotationPosition`
    /// and determine the owning `SymId` where the `TypeCompound` should be attached.
    fn resolve_frame(
        &self,
        tree: TreeId,
        frame_idx: usize,
        outer_type_index: i32,
        mut location: Vec<TypePathEntry>,
    ) -> Option<(SymId, TypeAnnotationPosition)> {
        let frame = self.frames[frame_idx];
        let frame_pos = self.ctx.trees[frame].pos;

        match &self.ctx.trees[frame].kind {
            TreeKind::TypeCast { .. } => Some((
                self.owner_sym,
                TypeAnnotationPosition {
                    target_type: TargetType::Cast,
                    location,
                    pos: frame_pos,
                    type_index: outer_type_index,
                    on_lambda: self.current_lambda,
                    ..TypeAnnotationPosition::default()
                },
            )),
            TreeKind::InstanceOf { .. } => Some((
                self.owner_sym,
                TypeAnnotationPosition {
                    target_type: TargetType::Instanceof,
                    location,
                    pos: frame_pos,
                    on_lambda: self.current_lambda,
                    ..TypeAnnotationPosition::default()
                },
            )),
            TreeKind::NewClass { def, typeargs, .. } => {
                if let Some(anon_cdef) = *def {
                    if typeargs.contains(&tree) {
                        // Matches javac `TypeAnnotations.resolveFrame`: for anonymous `new <@A T> C() {}`,
                        // `if (nc.def != null)` runs before the `typeargs` branch and emits `CLASS_EXTENDS`.
                        let type_index = if let TreeKind::ClassDecl {
                            ref implementing, ..
                        } = self.ctx.trees[anon_cdef].kind
                            && let Some(i) = implementing.iter().position(|&t| t == tree)
                        {
                            i as i32
                        } else {
                            -1
                        };
                        Some((
                            self.owner_sym,
                            TypeAnnotationPosition {
                                target_type: TargetType::ClassExtends,
                                location,
                                pos: frame_pos,
                                type_index,
                                on_lambda: self.current_lambda,
                                ..TypeAnnotationPosition::default()
                            },
                        ))
                    } else if location.iter().all(|e| e.kind == TYPE_PATH_INNER_TYPE.kind) {
                        // For anonymous classes (`new @A Inner<@B String>() {}`), the anonymous
                        // class itself already emits `CLASS_EXTENDS` for all annotations on `clazz`;
                        // the enclosing `new` bytecode gets `TargetType::New` only for top-level
                        // annotations on the created class (not inside type arguments/arrays/wildcards).
                        Some((
                            self.owner_sym,
                            TypeAnnotationPosition {
                                target_type: TargetType::New,
                                location,
                                pos: frame_pos,
                                on_lambda: self.current_lambda,
                                ..TypeAnnotationPosition::default()
                            },
                        ))
                    } else {
                        None
                    }
                } else if let Some(i) = typeargs.iter().position(|&t| t == tree) {
                    Some((
                        self.owner_sym,
                        TypeAnnotationPosition {
                            target_type: TargetType::ConstructorInvocationTypeArgument,
                            location,
                            pos: frame_pos,
                            type_index: i as i32,
                            on_lambda: self.current_lambda,
                            ..TypeAnnotationPosition::default()
                        },
                    ))
                } else {
                    Some((
                        self.owner_sym,
                        TypeAnnotationPosition {
                            target_type: TargetType::New,
                            location,
                            pos: frame_pos,
                            on_lambda: self.current_lambda,
                            ..TypeAnnotationPosition::default()
                        },
                    ))
                }
            }
            TreeKind::NewArray { .. } => Some((
                self.owner_sym,
                TypeAnnotationPosition {
                    target_type: TargetType::New,
                    location,
                    pos: frame_pos,
                    on_lambda: self.current_lambda,
                    ..TypeAnnotationPosition::default()
                },
            )),
            TreeKind::ClassDecl {
                extending,
                implementing,
                typarams,
                ..
            } => {
                if *extending == Some(tree) {
                    Some((
                        self.class_sym,
                        TypeAnnotationPosition {
                            target_type: TargetType::ClassExtends,
                            location,
                            pos: frame_pos,
                            type_index: -1,
                            on_lambda: self.current_lambda,
                            ..TypeAnnotationPosition::default()
                        },
                    ))
                } else if let Some(i) = implementing.iter().position(|&t| t == tree) {
                    Some((
                        self.class_sym,
                        TypeAnnotationPosition {
                            target_type: TargetType::ClassExtends,
                            location,
                            pos: frame_pos,
                            type_index: i as i32,
                            on_lambda: self.current_lambda,
                            ..TypeAnnotationPosition::default()
                        },
                    ))
                } else {
                    typarams.iter().position(|&t| t == tree).map(|i| {
                        (
                            self.class_sym,
                            TypeAnnotationPosition {
                                target_type: TargetType::ClassTypeParameter,
                                location,
                                pos: frame_pos,
                                parameter_index: i as i32,
                                on_lambda: self.current_lambda,
                                ..TypeAnnotationPosition::default()
                            },
                        )
                    })
                }
            }
            TreeKind::MethodDecl {
                thrown,
                restype,
                typarams,
                sym,
                ..
            } => {
                let msym = (*sym).unwrap_or(self.owner_sym);
                if let Some(i) = thrown.iter().position(|&t| t == tree) {
                    Some((
                        msym,
                        TypeAnnotationPosition {
                            target_type: TargetType::Throws,
                            location,
                            pos: frame_pos,
                            type_index: i as i32,
                            on_lambda: self.current_lambda,
                            ..TypeAnnotationPosition::default()
                        },
                    ))
                } else if *restype == Some(tree) {
                    Some((
                        msym,
                        TypeAnnotationPosition {
                            target_type: TargetType::MethodReturn,
                            location,
                            pos: frame_pos,
                            on_lambda: self.current_lambda,
                            ..TypeAnnotationPosition::default()
                        },
                    ))
                } else {
                    typarams.iter().position(|&t| t == tree).map(|i| {
                        (
                            msym,
                            TypeAnnotationPosition {
                                target_type: TargetType::MethodTypeParameter,
                                location,
                                pos: frame_pos,
                                parameter_index: i as i32,
                                on_lambda: self.current_lambda,
                                ..TypeAnnotationPosition::default()
                            },
                        )
                    })
                }
            }
            TreeKind::TypeParameter { bounds, .. } => {
                let parent_idx = frame_idx.checked_sub(1)?;
                let parent = self.frames[parent_idx];
                let first_is_iface = bounds
                    .first()
                    .and_then(|&b| self.ctx.trees[b].ty)
                    .and_then(|ty| self.ctx.types[ty].tsym)
                    .is_some_and(|s| (self.ctx.syms[s].flags & flags::INTERFACE) != 0);
                let raw_idx = bounds.iter().position(|&b| b == tree)?;
                let bound_index = if first_is_iface { raw_idx + 1 } else { raw_idx } as i32;
                match &self.ctx.trees[parent].kind {
                    TreeKind::ClassDecl { typarams, .. } => {
                        let param_idx = typarams.iter().position(|&tp| tp == frame)? as i32;
                        Some((
                            self.class_sym,
                            TypeAnnotationPosition {
                                target_type: TargetType::ClassTypeParameterBound,
                                location,
                                pos: frame_pos,
                                parameter_index: param_idx,
                                bound_index,
                                on_lambda: self.current_lambda,
                                ..TypeAnnotationPosition::default()
                            },
                        ))
                    }
                    TreeKind::MethodDecl { typarams, sym, .. } => {
                        let msym = (*sym).unwrap_or(self.owner_sym);
                        let param_idx = typarams.iter().position(|&tp| tp == frame)? as i32;
                        Some((
                            msym,
                            TypeAnnotationPosition {
                                target_type: TargetType::MethodTypeParameterBound,
                                location,
                                pos: frame_pos,
                                parameter_index: param_idx,
                                bound_index,
                                on_lambda: self.current_lambda,
                                ..TypeAnnotationPosition::default()
                            },
                        ))
                    }
                    _ => None,
                }
            }
            TreeKind::VarDecl { sym, name, .. } => {
                let vsym = (*sym)?;
                let is_field = self.ctx.syms[vsym]
                    .owner
                    .is_some_and(|o| self.ctx.syms[o].kind == Kind::Typ);
                let is_param = (self.ctx.syms[vsym].flags & flags::PARAMETER) != 0
                    && self.local_var_ctx != LocalVarContext::Exception;
                if is_field {
                    Some((
                        vsym,
                        TypeAnnotationPosition {
                            target_type: TargetType::Field,
                            location,
                            pos: frame_pos,
                            on_lambda: self.current_lambda,
                            ..TypeAnnotationPosition::default()
                        },
                    ))
                } else if is_param {
                    let msym = self.ctx.syms[vsym].owner.unwrap_or(self.owner_sym);
                    if *name == self.ctx.names._this {
                        Some((
                            msym,
                            TypeAnnotationPosition {
                                target_type: TargetType::MethodReceiver,
                                location,
                                pos: frame_pos,
                                on_lambda: self.current_lambda,
                                ..TypeAnnotationPosition::default()
                            },
                        ))
                    } else {
                        let param_index = self.find_method_param_index(frame_idx, frame)?;
                        Some((
                            msym,
                            TypeAnnotationPosition {
                                target_type: TargetType::MethodFormalParameter,
                                location,
                                pos: frame_pos,
                                parameter_index: param_index as i32,
                                on_lambda: self.current_lambda,
                                ..TypeAnnotationPosition::default()
                            },
                        ))
                    }
                } else {
                    let target_type = match self.local_var_ctx {
                        LocalVarContext::Local => TargetType::LocalVariable,
                        LocalVarContext::Resource => TargetType::ResourceVariable,
                        LocalVarContext::Exception => TargetType::ExceptionParameter,
                    };
                    Some((
                        vsym,
                        TypeAnnotationPosition {
                            target_type,
                            location,
                            pos: frame_pos,
                            type_index: if self.local_var_ctx == LocalVarContext::Exception {
                                outer_type_index
                            } else {
                                -1
                            },
                            on_lambda: self.current_lambda,
                            ..TypeAnnotationPosition::default()
                        },
                    ))
                }
            }
            TreeKind::Apply { typeargs, meth, .. } => {
                let type_index = typeargs.iter().position(|&t| t == tree)? as i32;
                let is_ctor_call = match self.ctx.trees[*meth].kind {
                    TreeKind::Ident { name, .. } => {
                        name == self.ctx.names._this || name == self.ctx.names._super
                    }
                    TreeKind::Select { name, .. } => name == self.ctx.names._super,
                    _ => false,
                };
                let target_type = if is_ctor_call {
                    TargetType::ConstructorInvocationTypeArgument
                } else {
                    TargetType::MethodInvocationTypeArgument
                };
                Some((
                    self.owner_sym,
                    TypeAnnotationPosition {
                        target_type,
                        location,
                        pos: frame_pos,
                        type_index,
                        on_lambda: self.current_lambda,
                        ..TypeAnnotationPosition::default()
                    },
                ))
            }
            TreeKind::MemberReference {
                mode,
                expr,
                typeargs,
                ..
            } => {
                if *expr == tree {
                    if location.is_empty()
                        && let Some(expr_ty) = self.ctx.trees[*expr].ty
                    {
                        locate_nested_types(self.ctx, expr_ty, &mut location);
                    }
                    let target_type = match mode {
                        RefMode::New => TargetType::ConstructorReference,
                        RefMode::Invoke => TargetType::MethodReference,
                    };
                    Some((
                        self.owner_sym,
                        TypeAnnotationPosition {
                            target_type,
                            location,
                            pos: frame_pos,
                            on_lambda: self.current_lambda,
                            ..TypeAnnotationPosition::default()
                        },
                    ))
                } else if let Some(tas) = typeargs
                    && let Some(i) = tas.iter().position(|&t| t == tree)
                {
                    let target_type = match mode {
                        RefMode::New => TargetType::ConstructorReferenceTypeArgument,
                        RefMode::Invoke => TargetType::MethodReferenceTypeArgument,
                    };
                    Some((
                        self.owner_sym,
                        TypeAnnotationPosition {
                            target_type,
                            location,
                            pos: frame_pos,
                            type_index: i as i32,
                            on_lambda: self.current_lambda,
                            ..TypeAnnotationPosition::default()
                        },
                    ))
                } else {
                    None
                }
            }
            TreeKind::AnnotatedType {
                underlying_type, ..
            } => {
                if frame == tree
                    && let Some(utype) = self.ctx.trees[*underlying_type].ty
                {
                    let tag = self.ctx.types[utype].tag;
                    if tag == TypeTag::Class {
                        locate_nested_types(self.ctx, utype, &mut location);
                    }
                }
                let parent_idx = frame_idx.checked_sub(1)?;
                self.resolve_frame(frame, parent_idx, outer_type_index, location)
            }
            TreeKind::TypeArray { .. } => {
                location.insert(0, TYPE_PATH_ARRAY);
                let mut cur_idx = frame_idx;
                while let Some(next_idx) = cur_idx.checked_sub(1) {
                    let next_tree = self.frames[next_idx];
                    match self.ctx.trees[next_tree].kind {
                        TreeKind::TypeArray { .. } => {
                            location.insert(0, TYPE_PATH_ARRAY);
                            cur_idx = next_idx;
                        }
                        TreeKind::AnnotatedType { .. } => {
                            cur_idx = next_idx;
                        }
                        _ => break,
                    }
                }
                let parent_idx = cur_idx.checked_sub(1)?;
                self.resolve_frame(self.frames[cur_idx], parent_idx, outer_type_index, location)
            }
            TreeKind::TypeApply {
                clazz, arguments, ..
            } => {
                if *clazz != tree
                    && let Some(arg_idx) = arguments.iter().position(|&a| a == tree)
                {
                    location.insert(0, type_path_type_arg(arg_idx));
                    if let Some(ty) = self.ctx.trees[frame].ty {
                        locate_nested_types(self.ctx, ty, &mut location);
                    }
                }
                let parent_idx = frame_idx.checked_sub(1)?;
                self.resolve_frame(frame, parent_idx, outer_type_index, location)
            }
            TreeKind::Wildcard { .. } => {
                location.insert(0, TYPE_PATH_WILDCARD);
                let parent_idx = frame_idx.checked_sub(1)?;
                self.resolve_frame(frame, parent_idx, outer_type_index, location)
            }
            TreeKind::TypeIntersection { bounds } => {
                let bidx = bounds.iter().position(|&b| b == tree).unwrap_or(0) as i32;
                let parent_idx = frame_idx.checked_sub(1)?;
                self.resolve_frame(frame, parent_idx, bidx, location)
            }
            TreeKind::TypeUnion { alternatives } => {
                let alt_idx = alternatives.iter().position(|&a| a == tree).unwrap_or(0) as i32;
                let parent_idx = frame_idx.checked_sub(1)?;
                self.resolve_frame(frame, parent_idx, alt_idx, location)
            }
            TreeKind::Select { .. } => {
                let parent_idx = frame_idx.checked_sub(1)?;
                self.resolve_frame(frame, parent_idx, outer_type_index, location)
            }
            _ => None,
        }
    }

    fn find_method_param_index(&self, start_idx: usize, param: TreeId) -> Option<usize> {
        let mut idx = start_idx;
        while let Some(prev) = idx.checked_sub(1) {
            idx = prev;
            match &self.ctx.trees[self.frames[idx]].kind {
                TreeKind::MethodDecl { params, .. } | TreeKind::Lambda { params, .. } => {
                    return params.iter().position(|&p| p == param);
                }
                _ => {}
            }
        }
        None
    }
}
