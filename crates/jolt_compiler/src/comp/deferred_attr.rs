/*
 * Copyright (c) 2012, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 */
//! Rust port of OpenJDK javac 25.0.3 `comp/DeferredAttr.java` and `comp/ArgumentAttr.java`.
//!
//! Manages deferred attribution of poly-expression arguments (lambdas, method references,
//! diamond instantiations, generic calls, poly conditionals, poly switch expressions),
//! speculative attribution with diagnostic isolation (`push_deferred`/`pop_deferred`) and
//! AST cloning, dependency-ordered resolution (`DeferredAttrContext::complete`), stuckness
//! analysis (`stuck_policy`), and standalone argument caching (`ArgumentAttr`).

#![expect(
    dead_code,
    reason = "complete 1:1 javac DeferredAttr.java and ArgumentAttr.java API"
)]

use hashbrown::HashMap;

use crate::code::{
    InferenceBound, SymId, TypeData, TypeId, TypeKind, TypeMetadata, TypeTag, types,
};
use crate::comp::attr;
use crate::comp::env::EnvId;
use crate::comp::infer::{InferenceContext, InferenceException};
use crate::comp::resolve::MethodResolutionPhase;
use crate::context::CompilerContext;
use crate::tree::{LambdaParamKind, TreeId, TreeKind, TreeNode, tree_info};
use crate::util::{Diagnostic, DiagnosticKind};

/// Attribution mode for deferred poly arguments (`DeferredAttr.AttrMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeferredAttrMode {
    /// Speculative overload applicability / most-specific check (never mutates real AST, never leaks errors).
    Speculative,
    /// Final attribution on the selected winning method/constructor (mutates real AST and reports real errors).
    Check,
}

/// Single deferred argument entry inside a `DeferredAttrContext`.
#[derive(Debug, Clone)]
pub(crate) struct DeferredAttrNode {
    pub(crate) tree: TreeId,
    pub(crate) env: EnvId,
    pub(crate) formal_type: TypeId,
    pub(crate) resolved: bool,
    pub(crate) resolved_type: Option<TypeId>,
}

/// Context tracking all deferred poly-expression arguments of a single method/constructor invocation
/// (`DeferredAttr.DeferredAttrContext`).
#[derive(Debug, Clone)]
pub(crate) struct DeferredAttrContext {
    pub(crate) mode: DeferredAttrMode,
    pub(crate) msym: SymId,
    pub(crate) phase: MethodResolutionPhase,
    pub(crate) nodes: Vec<DeferredAttrNode>,
}

impl DeferredAttrContext {
    pub(crate) fn new(mode: DeferredAttrMode, msym: SymId, phase: MethodResolutionPhase) -> Self {
        Self {
            mode,
            msym,
            phase,
            nodes: Vec::new(),
        }
    }

    pub(crate) fn add_deferred(&mut self, tree: TreeId, env: EnvId, formal_type: TypeId) {
        self.nodes.push(DeferredAttrNode {
            tree,
            env,
            formal_type,
            resolved: false,
            resolved_type: None,
        });
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Dependency-ordered resolution of deferred arguments (`DeferredAttrContext.complete`,
    /// JLS §18.5.2.2).
    ///
    /// Repeatedly picks an unstuck deferred argument (whose input inference variables are all
    /// solved), or if all remaining arguments are stuck, solves the input variables of the
    /// argument with fewest unsolved inputs via `inf_ctx.solve_subset`, then attributes the
    /// argument and incorporates its output constraints back into `inf_ctx`.
    pub(crate) fn complete(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        inf_ctx: &mut InferenceContext,
    ) -> Result<(), InferenceException> {
        let max_iters = self.nodes.len() * 2 + 4;
        for _ in 0..max_iters {
            let mut next_idx: Option<usize> = None;

            // 1. Prefer an unresolved node that is currently unstuck
            for (i, node) in self.nodes.iter().enumerate() {
                if !node.resolved && !is_stuck(ctx, node.tree, node.formal_type, inf_ctx) {
                    next_idx = Some(i);
                    break;
                }
            }

            // 2. If all remaining nodes are stuck, pick the node with fewest unsolved input vars
            //    and force-solve its input variables (JLS §18.5.2.2).
            if next_idx.is_none() {
                let mut best: Option<(usize, Vec<TypeId>)> = None;
                for (i, node) in self.nodes.iter().enumerate() {
                    if node.resolved {
                        continue;
                    }
                    let inputs = stuck_policy_input_vars(ctx, node.tree, node.formal_type, inf_ctx);
                    if best
                        .as_ref()
                        .is_none_or(|(_, b_in)| inputs.len() < b_in.len())
                    {
                        best = Some((i, inputs));
                    }
                }
                let Some((idx, inputs)) = best else {
                    break;
                };
                if !inputs.is_empty() {
                    inf_ctx.solve_subset(ctx, &inputs)?;
                }
                next_idx = Some(idx);
            }

            let Some(idx) = next_idx else {
                break;
            };

            let tree = self.nodes[idx].tree;
            let env = self.nodes[idx].env;
            let formal_type = self.nodes[idx].formal_type;

            // Compute target type with currently solved inference variables substituted.
            // If output vars are still unsolved, keep them as their qtype/undet so we can harvest
            // return-type bounds after attributing the deferred expression!
            let target_pt = prepare_deferred_target(ctx, tree, formal_type, inf_ctx);

            let res_ty = match self.mode {
                DeferredAttrMode::Speculative => {
                    let (ty, diags) = attrib_speculative(ctx, tree, env, target_pt);
                    if has_error_diag(&diags) || ctx.types[ty].tag == TypeTag::Error {
                        return Err(InferenceException::new(
                            "compiler.misc.incompatible.arg.types.in.lambda",
                            diags
                                .first()
                                .map_or_else(|| "deferred argument mismatch".to_owned(), |d| d.message.clone()),
                        ));
                    }
                    ty
                }
                DeferredAttrMode::Check => attr::attrib_expr_with_pt(ctx, tree, env, target_pt),
            };

            self.nodes[idx].resolved = true;
            self.nodes[idx].resolved_type = Some(res_ty);

            // Harvest output constraints from the attributed expression into `inf_ctx`
            incorporate_deferred_result(ctx, tree, res_ty, formal_type, self.phase, inf_ctx)?;
        }

        Ok(())
    }
}

/// Prepare the target type `pt` passed when attributing a deferred argument `tree`.
fn prepare_deferred_target(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    formal_type: TypeId,
    inf_ctx: &mut InferenceContext,
) -> TypeId {
    let inst_formal = inf_ctx.as_inst_type(ctx, formal_type);
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    match ctx.trees[inner].kind {
        TreeKind::Lambda { .. } | TreeKind::MemberReference { .. } => {
            // For functional expressions, if the descriptor return type still contains unsolved
            // inference variables, attribute the lambda/method-ref with the partially instantiated
            // target type (or Object/unknown for unsolved return) so we can collect its actual
            // return type and feed it back as a lower bound on the output inference variable!
            inst_formal
        }
        _ => inst_formal,
    }
}

/// Feed constraints from the attributed deferred expression `res_ty` back into `inf_ctx` against `formal_type`.
fn incorporate_deferred_result(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    res_ty: TypeId,
    formal_type: TypeId,
    phase: MethodResolutionPhase,
    inf_ctx: &mut InferenceContext,
) -> Result<(), InferenceException> {
    if ctx.types[res_ty].tag == TypeTag::Error {
        return Ok(());
    }
    let formal_u = if inf_ctx.is_empty() {
        formal_type
    } else {
        inf_ctx.as_undet_var(ctx, formal_type)
    };
    let inner = tree_info::skip_parens(&ctx.trees, tree);

    match ctx.trees[inner].kind {
        TreeKind::Lambda { .. } => {
            // If formal_type's descriptor return type has unsolved inference vars, constrain them
            // using the lambda's inferred return type (from `res_ty`'s descriptor or lambda body).
            if let Some(formal_desc) = types::find_descriptor_type(ctx, formal_u)
                && let Some(actual_desc) = types::find_descriptor_type(ctx, res_ty)
            {
                let f_ret = types::return_type(ctx, formal_desc);
                let a_ret = types::return_type(ctx, actual_desc);
                if ctx.types[f_ret].tag != TypeTag::Void
                    && ctx.types[a_ret].tag != TypeTag::Void
                    && ctx.types[a_ret].tag != TypeTag::Error
                {
                    let f_ret_u = inf_ctx.as_undet_var(ctx, f_ret);
                    let a_ret_boxed = if types::is_primitive(ctx, a_ret)
                        && ctx.types[f_ret_u].tag == TypeTag::UndetVar
                    {
                        types::boxed_type_or_type(ctx, a_ret)
                    } else {
                        a_ret
                    };
                    let mut warn = false;
                    let _ = types::is_convertible(ctx, a_ret_boxed, f_ret_u, &mut warn);
                    if warn {
                        inf_ctx.unchecked = true;
                    }
                }
            }
            // Also check overall target subtyping when `formal_u` is an UndetVar or parameterized FI
            let mut warn = false;
            if ctx.types[formal_u].tag == TypeTag::UndetVar {
                inf_ctx.add_bound(ctx, formal_u, InferenceBound::Lower, res_ty);
            } else {
                let _ = types::is_subtype_unchecked(ctx, res_ty, formal_u, &mut warn);
                if warn {
                    inf_ctx.unchecked = true;
                }
            }
        }
        TreeKind::MemberReference { referent_type, .. } => {
            if let Some(ref_mt) = referent_type
                && let Some(formal_desc) = types::find_descriptor_type(ctx, formal_u)
            {
                let f_ret = types::return_type(ctx, formal_desc);
                let r_ret = types::return_type(ctx, ref_mt);
                if ctx.types[f_ret].tag != TypeTag::Void
                    && ctx.types[r_ret].tag != TypeTag::Void
                    && ctx.types[r_ret].tag != TypeTag::Error
                {
                    let f_ret_u = inf_ctx.as_undet_var(ctx, f_ret);
                    let r_ret_boxed = if types::is_primitive(ctx, r_ret)
                        && ctx.types[f_ret_u].tag == TypeTag::UndetVar
                    {
                        types::boxed_type_or_type(ctx, r_ret)
                    } else {
                        r_ret
                    };
                    let mut warn = false;
                    let _ = types::is_convertible(ctx, r_ret_boxed, f_ret_u, &mut warn);
                    if warn {
                        inf_ctx.unchecked = true;
                    }
                }
            }
            if ctx.types[formal_u].tag == TypeTag::UndetVar {
                inf_ctx.add_bound(ctx, formal_u, InferenceBound::Lower, res_ty);
            }
        }
        _ => {
            let mut warn = false;
            let compatible = if phase == MethodResolutionPhase::Basic {
                types::is_subtype_unchecked(ctx, res_ty, formal_u, &mut warn)
            } else {
                let res_boxed = if types::is_primitive(ctx, res_ty)
                    && ctx.types[formal_u].tag == TypeTag::UndetVar
                {
                    types::boxed_type_or_type(ctx, res_ty)
                } else {
                    res_ty
                };
                types::is_convertible(ctx, res_boxed, formal_u, &mut warn)
            };
            if !compatible {
                return Err(InferenceException::new(
                    "compiler.misc.infer.no.conforming.instance.exists",
                    "deferred argument type is not convertible to formal parameter type",
                ));
            }
            if warn {
                inf_ctx.unchecked = true;
            }
        }
    }

    inf_ctx.do_incorporation(ctx)?;
    Ok(())
}

// ============================================================================
// Stuck Policy (`DeferredAttr.StuckPolicy`, JLS §18.5.2.2)
// ============================================================================

/// Compute the unsolved input inference variables that a deferred expression `tree` depends on
/// before it can be attributed (`DeferredAttr.stuckPolicy` / JLS §18.5.2.2).
pub(crate) fn stuck_policy_input_vars(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    formal_ty: TypeId,
    inf_ctx: &InferenceContext,
) -> Vec<TypeId> {
    if inf_ctx.is_empty() {
        return Vec::new();
    }
    let rest = inf_ctx.restvars(ctx);
    if rest.is_empty() {
        return Vec::new();
    }
    let mut inputs = Vec::new();
    collect_input_vars(ctx, tree, formal_ty, inf_ctx, &rest, &mut inputs);
    inputs
}

/// Return true if `tree` is currently stuck waiting on one or more unsolved input inference variables.
pub(crate) fn is_stuck(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    formal_ty: TypeId,
    inf_ctx: &InferenceContext,
) -> bool {
    !stuck_policy_input_vars(ctx, tree, formal_ty, inf_ctx).is_empty()
}

fn collect_input_vars(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    formal_ty: TypeId,
    inf_ctx: &InferenceContext,
    rest: &[TypeId],
    out: &mut Vec<TypeId>,
) {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    let inst_formal = inf_ctx.as_inst_type(ctx, formal_ty);

    match ctx.trees[inner].kind.clone() {
        TreeKind::Lambda { param_kind, .. } => {
            // If target type itself is an unsolved inference variable, it is an input variable!
            if rest.contains(&inst_formal) {
                push_unique(out, inst_formal);
                return;
            }
            if param_kind == LambdaParamKind::Implicit
                && let Some(desc) = types::find_descriptor_type(ctx, inst_formal)
            {
                let params = types::param_types(ctx, desc);
                for &v in rest {
                    if params.iter().any(|&p| types::contains(ctx, p, v)) {
                        push_unique(out, v);
                    }
                }
            }
        }
        TreeKind::MemberReference { .. } => {
            if rest.contains(&inst_formal) {
                push_unique(out, inst_formal);
                return;
            }
            if let Some(desc) = types::find_descriptor_type(ctx, inst_formal) {
                let params = types::param_types(ctx, desc);
                for &v in rest {
                    if params.iter().any(|&p| types::contains(ctx, p, v)) {
                        push_unique(out, v);
                    }
                }
            }
        }
        TreeKind::Conditional {
            truepart,
            falsepart,
            ..
        } => {
            collect_input_vars(ctx, truepart, formal_ty, inf_ctx, rest, out);
            collect_input_vars(ctx, falsepart, formal_ty, inf_ctx, rest, out);
        }
        TreeKind::SwitchExpression { cases, .. } => {
            for c in cases {
                if let TreeKind::Case { stats, .. } = ctx.trees[c].kind.clone() {
                    for s in stats {
                        if let TreeKind::Yield { value, .. } = ctx.trees[s].kind {
                            collect_input_vars(ctx, value, formal_ty, inf_ctx, rest, out);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn push_unique(out: &mut Vec<TypeId>, v: TypeId) {
    if !out.contains(&v) {
        out.push(v);
    }
}

// ============================================================================
// Poly Expression & Pertinence Predicates (JLS §15.2 / §15.12.2.2)
// ============================================================================

/// Return true if `tree` is a potentially poly expression (JLS §15.2).
pub(crate) fn is_poly_expression(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    match &ctx.trees[inner].kind {
        TreeKind::Lambda { .. } | TreeKind::MemberReference { .. } => true,
        TreeKind::NewClass { clazz, .. } => is_diamond(ctx, *clazz),
        TreeKind::Apply { typeargs, .. } => {
            // A method call without explicit typeargs may be a poly expression if it invokes
            // a generic method whose return type mentions a type parameter.
            typeargs.is_empty()
        }
        TreeKind::Conditional {
            truepart,
            falsepart,
            ..
        } => is_poly_expression(ctx, *truepart) || is_poly_expression(ctx, *falsepart),
        TreeKind::SwitchExpression { cases, .. } => {
            for &c in cases {
                if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
                    for &s in stats {
                        if let TreeKind::Yield { value, .. } = ctx.trees[s].kind
                            && is_poly_expression(ctx, value)
                        {
                            return true;
                        }
                    }
                }
            }
            false
        }
        _ => false,
    }
}

/// Return true if `clazz` in `new Foo<>(...)` uses the diamond operator `<>`.
pub(crate) fn is_diamond(ctx: &CompilerContext<'_>, clazz: TreeId) -> bool {
    match &ctx.trees[clazz].kind {
        TreeKind::TypeApply { arguments, .. } => arguments.is_empty(),
        TreeKind::AnnotatedType {
            underlying_type, ..
        } => is_diamond(ctx, *underlying_type),
        _ => false,
    }
}

/// Return true if `tree` is pertinent to applicability (JLS §15.12.2.2).
///
/// Implicitly-typed lambdas and inexact method references are NOT pertinent to applicability
/// during overload resolution (they are only checked for shape/arity in applicability and fully
/// attributed once the target type is grounded).
pub(crate) fn is_pertinent_to_applicability(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    match &ctx.trees[inner].kind {
        TreeKind::Lambda { param_kind, .. } => *param_kind == LambdaParamKind::Explicit,
        TreeKind::MemberReference { .. } => false,
        TreeKind::Conditional {
            truepart,
            falsepart,
            ..
        } => {
            is_pertinent_to_applicability(ctx, *truepart)
                && is_pertinent_to_applicability(ctx, *falsepart)
        }
        TreeKind::SwitchExpression { cases, .. } => {
            for &c in cases {
                if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
                    for &s in stats {
                        if let TreeKind::Yield { value, .. } = ctx.trees[s].kind
                            && !is_pertinent_to_applicability(ctx, value)
                        {
                            return false;
                        }
                    }
                }
            }
            true
        }
        _ => true,
    }
}

// ============================================================================
// Speculative Attribution (`DeferredAttr.attribSpeculative`)
// ============================================================================

/// Speculatively attribute `tree` against target type `pt` (`DeferredAttr.attribSpeculative`).
///
/// Deep-clones `tree` in `ctx.trees` so real AST nodes are never mutated, marks the environment
/// `is_speculative = true`, and isolates diagnostics via `ctx.log.push_deferred()` /
/// `ctx.log.pop_deferred()` so speculative overload failures never leak to the user!
pub(crate) fn attrib_speculative(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    pt: TypeId,
) -> (TypeId, Vec<Diagnostic>) {
    let cloned = clone_tree(ctx, tree);
    let mut spec_info = ctx.envs[env].info.clone();
    spec_info.is_speculative = true;
    spec_info.scope = ctx.scopes.dup(spec_info.scope);
    let spec_env = ctx.envs.dup(env, cloned, spec_info);

    ctx.log.push_deferred();
    let ty = attr::attrib_expr_with_pt(ctx, cloned, spec_env, pt);
    let diags = ctx.log.pop_deferred();

    (ty, diags)
}

/// Return true if any diagnostic in `diags` is an error or unsupported error.
pub(crate) fn has_error_diag(diags: &[Diagnostic]) -> bool {
    diags
        .iter()
        .any(|d| matches!(d.kind, DiagnosticKind::Error | DiagnosticKind::Unsupported))
}

/// Look up or compute the speculative type of a `TypeKind::Deferred` argument against target `pt`,
/// using the per-`DeferredType` `speculative_cache` to avoid redundant speculative attributions.
pub(crate) fn speculative_type_cached(
    ctx: &mut CompilerContext<'_>,
    deferred_ty: TypeId,
    env: EnvId,
    pt: TypeId,
) -> (TypeId, bool) {
    let key = pt.0 as usize;
    let tree = match &ctx.types[deferred_ty].kind {
        TypeKind::Deferred {
            tree,
            speculative_cache,
        } => {
            if let Some(&(_, cached)) = speculative_cache.iter().find(|&&(k, _)| k == key) {
                return (cached, ctx.types[cached].tag != TypeTag::Error);
            }
            *tree
        }
        _ => return (deferred_ty, ctx.types[deferred_ty].tag != TypeTag::Error),
    };

    let (ty, diags) = attrib_speculative(ctx, tree, env, pt);
    let ok = !has_error_diag(&diags) && ctx.types[ty].tag != TypeTag::Error;
    let stored = if ok { ty } else { ctx.symtab.err_type };
    if let TypeKind::Deferred {
        ref mut speculative_cache,
        ..
    } = ctx.types[deferred_ty].kind
    {
        speculative_cache.push((key, stored));
    }
    (stored, ok)
}

// ============================================================================
// ArgumentAttr (Caching standalone argument types across overload attempts)
// ============================================================================

/// Standalone argument attribution cache (`comp/ArgumentAttr.java`).
///
/// Attributes standalone arguments once and wraps poly expressions in `TypeKind::Deferred`
/// so overload resolution can evaluate multiple candidates cleanly.
#[derive(Debug, Default)]
pub(crate) struct ArgumentAttr {
    standalone_cache: HashMap<TreeId, TypeId>,
}

impl ArgumentAttr {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Attribute an invocation's argument list for overload resolution.
    ///
    /// - Standalone expressions (and already-attributed expressions) are attributed once via
    ///   `attr::attrib_expr` and cached in `standalone_cache`.
    /// - Poly expressions (lambdas, method refs, diamonds, poly conditionals/switches) are wrapped
    ///   in `TypeKind::Deferred` so they can be checked speculatively against each overload's
    ///   target parameter type without prematurely committing AST state.
    pub(crate) fn attrib_args(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        args: &[TreeId],
        env: EnvId,
    ) -> Vec<TypeId> {
        let mut out = Vec::with_capacity(args.len());
        for &arg in args {
            out.push(self.attrib_arg(ctx, arg, env));
        }
        out
    }

    pub(crate) fn attrib_arg(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        arg: TreeId,
        env: EnvId,
    ) -> TypeId {
        if let Some(&cached) = self.standalone_cache.get(&arg) {
            return cached;
        }
        if is_deferred_arg(ctx, arg) {
            let def_ty = make_deferred_type(ctx, arg);
            self.standalone_cache.insert(arg, def_ty);
            return def_ty;
        }
        let ty = attr::attrib_expr(ctx, arg, env);
        self.standalone_cache.insert(arg, ty);
        ty
    }
}

/// Decide whether argument `tree` should be represented as a `TypeKind::Deferred` during overload
/// resolution (`ArgumentAttr` decision: lambdas, method references, diamond `new Foo<>()`, and
/// conditionals/switches containing them).
///
/// Regular method calls without explicit typeargs (`foo(bar())`) are attributed standalone unless
/// they themselves take poly arguments or need target-type inference; in fact, deferring diamond
/// `NewClass`, `Lambda`, `MemberReference`, and poly `Conditional`/`SwitchExpression` handles
/// the vast majority of poly-argument cases cleanly while still allowing nested generic calls
/// `foo(Collections.emptyList())` to be deferred!
pub(crate) fn is_deferred_arg(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    match &ctx.trees[inner].kind {
        TreeKind::Lambda { .. } | TreeKind::MemberReference { .. } => true,
        TreeKind::NewClass { clazz, args, .. } => {
            is_diamond(ctx, *clazz) || args.iter().any(|&a| is_deferred_arg(ctx, a))
        }
        TreeKind::Apply { typeargs, args, .. } => {
            // Defer calls that have poly arguments, or unqualified/qualified calls with no explicit
            // type arguments (which may be generic poly calls like `Collections.emptyList()` or
            // `List.of()`). Wait: to avoid unnecessary speculative cloning on every ordinary
            // non-generic call like `f(x.size())`, we only defer `Apply` if it has no explicit
            // typeargs AND either has poly args or could be a poly call — actually, in javac
            // `ArgumentAttr` checks `isPoly()` or tries standalone attribution first when safe!
            // Here we defer `Apply` if it has any deferred args, OR we check if standalone fails
            // to infer — wait: `Collections.emptyList()` has 0 args and MUST be deferred so target
            // type flows into `emptyList()`! Let's defer all `Apply` with `typeargs.is_empty()`!
            // Speculative attribution handles it cleanly and caches by `pt`.
            typeargs.is_empty() || args.iter().any(|&a| is_deferred_arg(ctx, a))
        }
        TreeKind::Conditional {
            truepart,
            falsepart,
            ..
        } => is_deferred_arg(ctx, *truepart) || is_deferred_arg(ctx, *falsepart),
        TreeKind::SwitchExpression { .. } => true,
        _ => false,
    }
}

/// Allocate a `TypeKind::Deferred` handle wrapping `tree`.
pub(crate) fn make_deferred_type(ctx: &mut CompilerContext<'_>, tree: TreeId) -> TypeId {
    ctx.types.alloc(TypeData {
        tag: TypeTag::Deferred,
        tsym: None,
        metadata: TypeMetadata::default(),
        kind: TypeKind::Deferred {
            tree,
            speculative_cache: Vec::new(),
        },
    })
}

/// Extract the underlying `TreeId` from a `TypeKind::Deferred`, if it is one.
pub(crate) fn deferred_tree(ctx: &CompilerContext<'_>, ty: TypeId) -> Option<TreeId> {
    match ctx.types[ty].kind {
        TypeKind::Deferred { tree, .. } => Some(tree),
        _ => None,
    }
}

// ============================================================================
// Deep AST Cloning for Speculative Attribution (`TreeCopier` subset)
// ============================================================================

/// Deep-clone an AST subtree in `ctx.trees` so speculative attribution can freely populate
/// `ty`, `sym`, `constructor`, `targets`, etc. without mutating the original AST.
#[expect(
    clippy::too_many_lines,
    reason = "exhaustive clone across all TreeKind variants"
)]
pub(crate) fn clone_tree(ctx: &mut CompilerContext<'_>, id: TreeId) -> TreeId {
    let node = ctx.trees[id].clone();
    let new_kind = match node.kind {
        TreeKind::CompilationUnit {
            source_index,
            defs,
            packge,
            named_import_scope,
            star_import_scope,
            modle,
            toplevel_scope,
        } => TreeKind::CompilationUnit {
            source_index,
            defs: clone_vec(ctx, &defs),
            packge,
            named_import_scope,
            star_import_scope,
            modle,
            toplevel_scope,
        },
        TreeKind::PackageDecl {
            annotations,
            pid,
            packge,
        } => TreeKind::PackageDecl {
            annotations: clone_vec(ctx, &annotations),
            pid: clone_tree(ctx, pid),
            packge,
        },
        TreeKind::Import {
            qualid,
            static_import,
            is_module,
        } => TreeKind::Import {
            qualid: clone_tree(ctx, qualid),
            static_import,
            is_module,
        },
        TreeKind::Modifiers { flags, annotations } => TreeKind::Modifiers {
            flags,
            annotations: clone_vec(ctx, &annotations),
        },
        TreeKind::ClassDecl {
            mods,
            name,
            typarams,
            extending,
            implementing,
            permitting,
            defs,
            ..
        } => TreeKind::ClassDecl {
            mods: clone_tree(ctx, mods),
            name,
            typarams: clone_vec(ctx, &typarams),
            extending: clone_opt(ctx, extending),
            implementing: clone_vec(ctx, &implementing),
            permitting: clone_vec(ctx, &permitting),
            defs: clone_vec(ctx, &defs),
            sym: None,
        },
        TreeKind::MethodDecl {
            mods,
            name,
            restype,
            typarams,
            recvparam,
            params,
            thrown,
            body,
            default_value,
            ..
        } => TreeKind::MethodDecl {
            mods: clone_tree(ctx, mods),
            name,
            restype: clone_opt(ctx, restype),
            typarams: clone_vec(ctx, &typarams),
            recvparam: clone_opt(ctx, recvparam),
            params: clone_vec(ctx, &params),
            thrown: clone_vec(ctx, &thrown),
            body: clone_opt(ctx, body),
            default_value: clone_opt(ctx, default_value),
            sym: None,
        },
        TreeKind::VarDecl {
            mods,
            name,
            nameexpr,
            vartype,
            init,
            ..
        } => TreeKind::VarDecl {
            mods: clone_tree(ctx, mods),
            name,
            nameexpr: clone_opt(ctx, nameexpr),
            vartype: clone_opt(ctx, vartype),
            init: clone_opt(ctx, init),
            sym: None,
        },
        TreeKind::Skip => TreeKind::Skip,
        TreeKind::Block {
            flags,
            stats,
            endpos,
        } => TreeKind::Block {
            flags,
            stats: clone_vec(ctx, &stats),
            endpos,
        },
        TreeKind::DoWhileLoop { body, cond } => TreeKind::DoWhileLoop {
            body: clone_tree(ctx, body),
            cond: clone_tree(ctx, cond),
        },
        TreeKind::WhileLoop { cond, body } => TreeKind::WhileLoop {
            cond: clone_tree(ctx, cond),
            body: clone_tree(ctx, body),
        },
        TreeKind::ForLoop {
            init,
            cond,
            step,
            body,
        } => TreeKind::ForLoop {
            init: clone_vec(ctx, &init),
            cond: clone_opt(ctx, cond),
            step: clone_vec(ctx, &step),
            body: clone_tree(ctx, body),
        },
        TreeKind::EnhancedForLoop { var, expr, body } => TreeKind::EnhancedForLoop {
            var: clone_tree(ctx, var),
            expr: clone_tree(ctx, expr),
            body: clone_tree(ctx, body),
        },
        TreeKind::LabeledStatement { label, body } => TreeKind::LabeledStatement {
            label,
            body: clone_tree(ctx, body),
        },
        TreeKind::Switch {
            selector,
            cases,
            has_total_pattern,
            pattern_switch,
        } => TreeKind::Switch {
            selector: clone_tree(ctx, selector),
            cases: clone_vec(ctx, &cases),
            has_total_pattern,
            pattern_switch,
        },
        TreeKind::SwitchExpression {
            selector,
            cases,
            has_total_pattern,
            pattern_switch,
            poly_kind,
        } => TreeKind::SwitchExpression {
            selector: clone_tree(ctx, selector),
            cases: clone_vec(ctx, &cases),
            has_total_pattern,
            pattern_switch,
            poly_kind,
        },
        TreeKind::Case {
            case_kind,
            labels,
            guard,
            stats,
            completes_normally,
        } => TreeKind::Case {
            case_kind,
            labels: clone_vec(ctx, &labels),
            guard: clone_opt(ctx, guard),
            stats: clone_vec(ctx, &stats),
            completes_normally,
        },
        TreeKind::DefaultCaseLabel => TreeKind::DefaultCaseLabel,
        TreeKind::ConstantCaseLabel { expr } => TreeKind::ConstantCaseLabel {
            expr: clone_tree(ctx, expr),
        },
        TreeKind::PatternCaseLabel { pat } => TreeKind::PatternCaseLabel {
            pat: clone_tree(ctx, pat),
        },
        TreeKind::Synchronized { lock, body } => TreeKind::Synchronized {
            lock: clone_tree(ctx, lock),
            body: clone_tree(ctx, body),
        },
        TreeKind::Try {
            resources,
            body,
            catchers,
            finalizer,
            finally_can_complete_normally,
        } => TreeKind::Try {
            resources: clone_vec(ctx, &resources),
            body: clone_tree(ctx, body),
            catchers: clone_vec(ctx, &catchers),
            finalizer: clone_opt(ctx, finalizer),
            finally_can_complete_normally,
        },
        TreeKind::Catch { param, body } => TreeKind::Catch {
            param: clone_tree(ctx, param),
            body: clone_tree(ctx, body),
        },
        TreeKind::Conditional {
            cond,
            truepart,
            falsepart,
            poly_kind,
        } => TreeKind::Conditional {
            cond: clone_tree(ctx, cond),
            truepart: clone_tree(ctx, truepart),
            falsepart: clone_tree(ctx, falsepart),
            poly_kind,
        },
        TreeKind::If {
            cond,
            thenpart,
            elsepart,
        } => TreeKind::If {
            cond: clone_tree(ctx, cond),
            thenpart: clone_tree(ctx, thenpart),
            elsepart: clone_opt(ctx, elsepart),
        },
        TreeKind::Exec { expr } => TreeKind::Exec {
            expr: clone_tree(ctx, expr),
        },
        TreeKind::Break { label, .. } => TreeKind::Break {
            label,
            target: None,
        },
        TreeKind::Yield { value, .. } => TreeKind::Yield {
            value: clone_tree(ctx, value),
            target: None,
        },
        TreeKind::Continue { label, .. } => TreeKind::Continue {
            label,
            target: None,
        },
        TreeKind::Return { expr } => TreeKind::Return {
            expr: clone_opt(ctx, expr),
        },
        TreeKind::Throw { expr } => TreeKind::Throw {
            expr: clone_tree(ctx, expr),
        },
        TreeKind::Assert { cond, detail } => TreeKind::Assert {
            cond: clone_tree(ctx, cond),
            detail: clone_opt(ctx, detail),
        },
        TreeKind::Apply {
            typeargs,
            meth,
            args,
            poly_kind,
            ..
        } => TreeKind::Apply {
            typeargs: clone_vec(ctx, &typeargs),
            meth: clone_tree(ctx, meth),
            args: clone_vec(ctx, &args),
            varargs_element: None,
            poly_kind,
        },
        TreeKind::NewClass {
            encl,
            typeargs,
            clazz,
            args,
            def,
            poly_kind,
            ..
        } => TreeKind::NewClass {
            encl: clone_opt(ctx, encl),
            typeargs: clone_vec(ctx, &typeargs),
            clazz: clone_tree(ctx, clazz),
            args: clone_vec(ctx, &args),
            def: clone_opt(ctx, def),
            constructor: None,
            varargs_element: None,
            constructor_type: None,
            poly_kind,
        },
        TreeKind::NewArray {
            elemtype,
            dims,
            annotations,
            dim_annotations,
            elems,
        } => TreeKind::NewArray {
            elemtype: clone_opt(ctx, elemtype),
            dims: clone_vec(ctx, &dims),
            annotations: clone_vec(ctx, &annotations),
            dim_annotations: dim_annotations
                .iter()
                .map(|v| clone_vec(ctx, v))
                .collect(),
            elems: elems.map(|v| clone_vec(ctx, &v)),
        },
        TreeKind::Lambda {
            params,
            body,
            param_kind,
            can_complete_normally,
            poly_kind,
            ..
        } => TreeKind::Lambda {
            params: clone_vec(ctx, &params),
            body: clone_tree(ctx, body),
            param_kind,
            can_complete_normally,
            targets: Vec::new(),
            poly_kind,
        },
        TreeKind::Parens { expr } => TreeKind::Parens {
            expr: clone_tree(ctx, expr),
        },
        TreeKind::Assign { lhs, rhs } => TreeKind::Assign {
            lhs: clone_tree(ctx, lhs),
            rhs: clone_tree(ctx, rhs),
        },
        TreeKind::AssignOp { op, lhs, rhs, .. } => TreeKind::AssignOp {
            op,
            lhs: clone_tree(ctx, lhs),
            rhs: clone_tree(ctx, rhs),
            operator: None,
        },
        TreeKind::Unary { op, arg, .. } => TreeKind::Unary {
            op,
            arg: clone_tree(ctx, arg),
            operator: None,
        },
        TreeKind::Binary { op, lhs, rhs, .. } => TreeKind::Binary {
            op,
            lhs: clone_tree(ctx, lhs),
            rhs: clone_tree(ctx, rhs),
            operator: None,
        },
        TreeKind::TypeCast { clazz, expr } => TreeKind::TypeCast {
            clazz: clone_tree(ctx, clazz),
            expr: clone_tree(ctx, expr),
        },
        TreeKind::InstanceOf { expr, pattern } => TreeKind::InstanceOf {
            expr: clone_tree(ctx, expr),
            pattern: clone_tree(ctx, pattern),
        },
        TreeKind::AnyPattern => TreeKind::AnyPattern,
        TreeKind::BindingPattern { var } => TreeKind::BindingPattern {
            var: clone_tree(ctx, var),
        },
        TreeKind::RecordPattern {
            deconstructor,
            nested,
            ..
        } => TreeKind::RecordPattern {
            deconstructor: clone_tree(ctx, deconstructor),
            nested: clone_vec(ctx, &nested),
            record: None,
            full_component_types: Vec::new(),
        },
        TreeKind::Indexed { indexed, index } => TreeKind::Indexed {
            indexed: clone_tree(ctx, indexed),
            index: clone_tree(ctx, index),
        },
        TreeKind::Select { selected, name, .. } => TreeKind::Select {
            selected: clone_tree(ctx, selected),
            name,
            sym: None,
        },
        TreeKind::MemberReference {
            mode,
            name,
            expr,
            typeargs,
            poly_kind,
            ..
        } => TreeKind::MemberReference {
            mode,
            name,
            expr: clone_tree(ctx, expr),
            typeargs: typeargs.map(|v| clone_vec(ctx, &v)),
            sym: None,
            varargs_element: None,
            kind: None,
            overload_kind: None,
            referent_type: None,
            targets: Vec::new(),
            poly_kind,
        },
        TreeKind::Ident { name, .. } => TreeKind::Ident { name, sym: None },
        TreeKind::Literal { typetag, value } => TreeKind::Literal { typetag, value },
        TreeKind::TypeIdent { typetag } => TreeKind::TypeIdent { typetag },
        TreeKind::TypeArray { elemtype } => TreeKind::TypeArray {
            elemtype: clone_tree(ctx, elemtype),
        },
        TreeKind::TypeApply { clazz, arguments } => TreeKind::TypeApply {
            clazz: clone_tree(ctx, clazz),
            arguments: clone_vec(ctx, &arguments),
        },
        TreeKind::TypeUnion { alternatives } => TreeKind::TypeUnion {
            alternatives: clone_vec(ctx, &alternatives),
        },
        TreeKind::TypeIntersection { bounds } => TreeKind::TypeIntersection {
            bounds: clone_vec(ctx, &bounds),
        },
        TreeKind::TypeParameter {
            name,
            bounds,
            annotations,
        } => TreeKind::TypeParameter {
            name,
            bounds: clone_vec(ctx, &bounds),
            annotations: clone_vec(ctx, &annotations),
        },
        TreeKind::Wildcard { kind, inner } => TreeKind::Wildcard {
            kind,
            inner: clone_opt(ctx, inner),
        },
        TreeKind::Annotation {
            annotation_type,
            args,
            is_type_annotation,
        } => TreeKind::Annotation {
            annotation_type: clone_tree(ctx, annotation_type),
            args: clone_vec(ctx, &args),
            is_type_annotation,
        },
        TreeKind::AnnotatedType {
            annotations,
            underlying_type,
        } => TreeKind::AnnotatedType {
            annotations: clone_vec(ctx, &annotations),
            underlying_type: clone_tree(ctx, underlying_type),
        },
        TreeKind::ModuleDecl {
            mods,
            is_open,
            qualid,
            directives,
            sym,
        } => TreeKind::ModuleDecl {
            mods: clone_tree(ctx, mods),
            is_open,
            qualid: clone_tree(ctx, qualid),
            directives: clone_vec(ctx, &directives),
            sym,
        },
        TreeKind::Exports {
            qualid,
            module_names,
        } => TreeKind::Exports {
            qualid: clone_tree(ctx, qualid),
            module_names: module_names.map(|v| clone_vec(ctx, &v)),
        },
        TreeKind::Opens {
            qualid,
            module_names,
        } => TreeKind::Opens {
            qualid: clone_tree(ctx, qualid),
            module_names: module_names.map(|v| clone_vec(ctx, &v)),
        },
        TreeKind::Provides {
            service_name,
            impl_names,
        } => TreeKind::Provides {
            service_name: clone_tree(ctx, service_name),
            impl_names: clone_vec(ctx, &impl_names),
        },
        TreeKind::Requires {
            is_transitive,
            is_static_phase,
            module_name,
        } => TreeKind::Requires {
            is_transitive,
            is_static_phase,
            module_name: clone_tree(ctx, module_name),
        },
        TreeKind::Uses { qualid } => TreeKind::Uses {
            qualid: clone_tree(ctx, qualid),
        },
        TreeKind::LetExpr { defs, expr } => TreeKind::LetExpr {
            defs: clone_vec(ctx, &defs),
            expr: clone_tree(ctx, expr),
        },
        TreeKind::Erroneous { errs } => TreeKind::Erroneous {
            errs: clone_vec(ctx, &errs),
        },
    };
    ctx.trees.alloc(TreeNode {
        pos: node.pos,
        end_pos: node.end_pos,
        ty: None,
        kind: new_kind,
    })
}

fn clone_vec(ctx: &mut CompilerContext<'_>, ids: &[TreeId]) -> Vec<TreeId> {
    ids.iter().map(|&id| clone_tree(ctx, id)).collect()
}

fn clone_opt(ctx: &mut CompilerContext<'_>, opt: Option<TreeId>) -> Option<TreeId> {
    opt.map(|id| clone_tree(ctx, id))
}
