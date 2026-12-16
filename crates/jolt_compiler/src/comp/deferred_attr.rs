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

use std::cell::RefCell;

use hashbrown::HashMap;

use crate::code::{
    Completer, InferenceBound, Kind, SymData, SymId, SymKind, SymbolMetadata, TypeData, TypeId,
    TypeKind, TypeMetadata, TypeTag, flags, types,
};
use crate::comp::attr;
use crate::comp::env::EnvId;
use crate::comp::infer::{self, InferenceContext, InferenceException};
use crate::comp::resolve::MethodResolutionPhase;
use crate::context::CompilerContext;
use crate::tree::{LambdaParamKind, RefMode, ReferenceKind, TreeId, TreeKind, TreeNode, tree_info};
use crate::util::{Diagnostic, DiagnosticKind};

/// Frame pushed onto the thread-local stack while a `Check`-mode `DeferredAttrContext` attributes
/// a lambda body whose target return type still contains unsolved inference variables.
///
/// Mirrors OpenJDK `DeferredAttr.java:782-799`: if an inner generic invocation inside the lambda
/// body has a stuck deferred argument whose input variables depend on an unsolved inference
/// variable owned by this enclosing frame, the inner node is propagated up to this frame and
/// attributed once the rest of the lambda body has constrained the enclosing variable.
struct ParentPropagationFrame {
    owned_undets: Vec<TypeId>,
    propagated: Vec<DeferredAttrNode>,
    propagated_vars: Vec<(TypeId, TypeId)>,
    suppress_var_propagation: bool,
}

thread_local! {
    static PARENT_PROPAGATION_STACK: RefCell<Vec<ParentPropagationFrame>> =
        const { RefCell::new(Vec::new()) };
}

struct ParentPropagationGuard;

impl ParentPropagationGuard {
    fn push(owned_undets: Vec<TypeId>) -> Self {
        PARENT_PROPAGATION_STACK.with(|stack| {
            stack.borrow_mut().push(ParentPropagationFrame {
                owned_undets,
                propagated: Vec::new(),
                propagated_vars: Vec::new(),
                suppress_var_propagation: false,
            });
        });
        Self
    }

    fn drain(self) -> (Vec<DeferredAttrNode>, Vec<(TypeId, TypeId)>) {
        let res = PARENT_PROPAGATION_STACK.with(|stack| {
            stack.borrow_mut().pop().map_or_else(
                || (Vec::new(), Vec::new()),
                |f| (f.propagated, f.propagated_vars),
            )
        });
        std::mem::forget(self);
        res
    }
}

impl Drop for ParentPropagationGuard {
    fn drop(&mut self) {
        PARENT_PROPAGATION_STACK.with(|stack| {
            let _ = stack.borrow_mut().pop();
        });
    }
}

/// Barrier guard preventing speculative overload/constructor candidate checks (such as
/// `find_diamond`'s candidate loop) from propagating local inference variables into an
/// enclosing poly call's `ParentPropagationFrame`.
pub(crate) struct SuppressVarPropagationGuard;

impl SuppressVarPropagationGuard {
    pub(crate) fn push() -> Self {
        PARENT_PROPAGATION_STACK.with(|stack| {
            stack.borrow_mut().push(ParentPropagationFrame {
                owned_undets: Vec::new(),
                propagated: Vec::new(),
                propagated_vars: Vec::new(),
                suppress_var_propagation: true,
            });
        });
        Self
    }
}

impl Drop for SuppressVarPropagationGuard {
    fn drop(&mut self) {
        PARENT_PROPAGATION_STACK.with(|stack| {
            let _ = stack.borrow_mut().pop();
        });
    }
}

/// Return all currently active `UndetVar`s owned by enclosing `ParentPropagationFrame`s (including
/// variables previously propagated from sibling poly arguments).
pub(crate) fn active_parent_frame_undets() -> Vec<TypeId> {
    PARENT_PROPAGATION_STACK.with(|stack| {
        let mut out = Vec::new();
        for frame in stack.borrow().iter() {
            for &u in &frame.owned_undets {
                if !out.contains(&u) {
                    out.push(u);
                }
            }
            for &(_, u) in &frame.propagated_vars {
                if !out.contains(&u) {
                    out.push(u);
                }
            }
        }
        out
    })
}

/// Try to propagate unsolved local `(inferencevar, undetvar)` pairs from a nested poly call
/// up to the immediately enclosing `ParentPropagationFrame` if it owns at least one `UndetVar`
/// in `outer_undets` (1:1 with OpenJDK `Infer.instantiateMethod` `shouldPropagate` + `dupTo`,
/// which propagates strictly to the immediate `resultInfo.checkContext.inferenceContext()`).
pub(crate) fn try_propagate_vars_to_parent(
    outer_undets: &[TypeId],
    vars: &[(TypeId, TypeId)],
) -> bool {
    PARENT_PROPAGATION_STACK.with(|stack| {
        let mut s = stack.borrow_mut();
        let Some(frame) = s.last_mut() else {
            return false;
        };
        if frame.suppress_var_propagation {
            return false;
        }
        if outer_undets.iter().any(|u| frame.owned_undets.contains(u)) {
            for &(iv, uv) in vars {
                if !frame
                    .propagated_vars
                    .iter()
                    .any(|&(existing, _)| existing == iv)
                {
                    frame.propagated_vars.push((iv, uv));
                }
            }
            return true;
        }
        false
    })
}

/// Try to propagate a stuck deferred argument from an inner generic call up to an enclosing
/// `Check`-mode `DeferredAttrContext` that owns at least one of `blocking_outer_undets`.
fn try_propagate_to_parent(
    blocking_outer_undets: &[TypeId],
    node: DeferredAttrNode,
) -> Option<DeferredAttrNode> {
    PARENT_PROPAGATION_STACK.with(|stack| {
        let mut s = stack.borrow_mut();
        for frame in s.iter_mut().rev() {
            if blocking_outer_undets
                .iter()
                .any(|u| frame.owned_undets.contains(u))
            {
                frame.propagated.push(node);
                return None;
            }
        }
        Some(node)
    })
}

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
    pub(crate) fn complete(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        inf_ctx: &mut InferenceContext,
    ) -> Result<(), InferenceException> {
        self.complete_with_context(ctx, inf_ctx, self.mode == DeferredAttrMode::Check, &[])
    }

    /// Dependency-ordered resolution of deferred arguments with full awareness of whether target
    /// type information is available (`has_target_pt`) and which `UndetVar`s belong to an outer
    /// `InferenceContext` (`outer_undets`).
    pub(crate) fn complete_with_context(
        &mut self,
        ctx: &mut CompilerContext<'_>,
        inf_ctx: &mut InferenceContext,
        has_target_pt: bool,
        outer_undets: &[TypeId],
    ) -> Result<(), InferenceException> {
        // JLS §18.2.1.2 / §18.5.1: Extract parameter equality constraints from all explicitly-typed
        // lambdas up front (before attributing any deferred argument bodies) so e.g.
        // `Collector.of(LinkedHashMultiset::create, ..., (Multiset<E> m) -> ...)` constrains
        // `A = Multiset<E>` before the supplier argument is inferred!
        if !inf_ctx.is_empty() {
            for i in 0..self.nodes.len() {
                if !self.nodes[i].resolved {
                    let tree = self.nodes[i].tree;
                    let env = self.nodes[i].env;
                    let formal_type = self.nodes[i].formal_type;
                    constrain_explicit_lambda_params(
                        ctx,
                        tree,
                        env,
                        formal_type,
                        inf_ctx,
                        outer_undets,
                    )?;
                }
            }
        }

        // OpenJDK `DeferredAttr.DeferredAttrContext.insideOverloadPhase()`:
        // true when attributing nested poly calls inside an enclosing `Speculative` overload check.
        let in_speculative_env = self
            .nodes
            .iter()
            .any(|n| ctx.envs[n.env].info.is_speculative);

        // Maximum iterations scales with nodes (including any propagated inner nodes).
        let mut steps = 0usize;
        while steps < self.nodes.len() * 4 + 16 {
            steps += 1;

            // 1. Prefer an unresolved node that is currently unstuck
            let mut next_idx: Option<usize> = None;
            for (i, node) in self.nodes.iter().enumerate() {
                if !node.resolved
                    && !is_stuck_in_env(ctx, node.tree, node.env, node.formal_type, inf_ctx)
                {
                    next_idx = Some(i);
                    break;
                }
            }

            // 2. If all remaining nodes are stuck:
            if next_idx.is_none() {
                let unresolved: Vec<usize> = self
                    .nodes
                    .iter()
                    .enumerate()
                    .filter_map(|(i, n)| (!n.resolved).then_some(i))
                    .collect();
                if unresolved.is_empty() {
                    break;
                }

                // In Speculative overload applicability checking without a target type
                // (`DeferredAttr.java:774-777`), NEVER force-solve input variables of stuck
                // non-pertinent expressions (implicit lambdas / inexact method references).
                // Instead perform structural congruence checking (`StructuralStuckChecker`).
                if self.mode == DeferredAttrMode::Speculative && !has_target_pt {
                    for idx in unresolved {
                        let tree = self.nodes[idx].tree;
                        let formal_type = self.nodes[idx].formal_type;
                        check_structural_stuck(ctx, tree, formal_type, inf_ctx)?;
                        self.nodes[idx].resolved = true;
                    }
                    break;
                }

                // Pick the stuck deferred node to unstick via Tarjan SCC dependency ordering
                // (`DeferredAttr.pickDeferredNode`, JLS §18.5.2.2).
                let idx = self.pick_deferred_node(ctx, &unresolved, inf_ctx);
                let tree = self.nodes[idx].tree;
                let env = self.nodes[idx].env;
                let formal_type = self.nodes[idx].formal_type;
                let inputs = stuck_policy_input_vars_in_env(ctx, tree, env, formal_type, inf_ctx);

                // Inside an outer poly call/lambda (`DeferredAttr.java:782-799`), if this stuck
                // node's inputs depend on an unsolved outer `UndetVar` that has no proper bounds
                // yet, propagate the deferred node up to the enclosing context (or, when inside
                // an enclosing speculative overload check where the outer target type is not yet
                // available, perform structural congruence checking instead of force-solving
                // ungrounded input variables to `Object` / unsolved outer type variables).
                if !outer_undets.is_empty() && !inputs.is_empty() {
                    let closure = inf_ctx.dependency_closure(ctx, &inputs);
                    let blocking_outer: Vec<TypeId> = outer_undets
                        .iter()
                        .copied()
                        .filter(|&ou| {
                            if let TypeKind::UndetVar(d) = &ctx.types[ou].kind {
                                d.inst.is_none()
                                    && closure.contains(&d.qtype)
                                    && !inf_ctx.has_proper_bounds(ctx, d.qtype)
                            } else {
                                false
                            }
                        })
                        .collect();
                    if !blocking_outer.is_empty() {
                        let mapped_formal =
                            map_local_eq_to_outer(ctx, formal_type, inf_ctx, outer_undets);
                        let propagated = DeferredAttrNode {
                            tree,
                            env,
                            formal_type: mapped_formal,
                            resolved: false,
                            resolved_type: None,
                        };
                        if try_propagate_to_parent(&blocking_outer, propagated).is_none() {
                            self.nodes[idx].resolved = true;
                            continue;
                        }
                        if in_speculative_env {
                            check_structural_stuck(ctx, tree, formal_type, inf_ctx)?;
                            self.nodes[idx].resolved = true;
                            continue;
                        }
                    }
                }

                if !inputs.is_empty() {
                    inf_ctx.solve_subset_excluding(ctx, &inputs, outer_undets)?;
                }
                next_idx = Some(idx);
            }

            let Some(idx) = next_idx else {
                break;
            };

            let tree = self.nodes[idx].tree;
            let env = self.nodes[idx].env;
            let formal_type = self.nodes[idx].formal_type;

            // For explicitly-typed lambdas `(P1 x1, ...) -> body`, extract `Pi = Ui` parameter
            // equality constraints BEFORE attributing the lambda body (JLS §18.5.1 / §18.5.2.1)!
            if !inf_ctx.is_empty() {
                constrain_explicit_lambda_params(
                    ctx,
                    tree,
                    env,
                    formal_type,
                    inf_ctx,
                    outer_undets,
                )?;
            }

            // Prepare the target type `pt` passed into `attrib_expr_with_pt`.
            let target_pt = prepare_deferred_target(ctx, tree, formal_type, inf_ctx);

            // If we are attributing a lambda/conditional/switch while `inf_ctx` still has unsolved
            // variables, push a parent propagation frame so stuck inner poly arguments (like
            // `return pick(x -> src); return src;`) can propagate up to us in BOTH Speculative
            // and Check modes!
            let inner_node = tree_info::skip_parens(&ctx.trees, tree);
            let inner_kind_can_propagate = matches!(
                ctx.trees[inner_node].kind,
                TreeKind::Lambda { .. }
                    | TreeKind::Conditional { .. }
                    | TreeKind::SwitchExpression { .. }
                    | TreeKind::Apply { .. }
                    | TreeKind::NewClass { .. }
            );
            let push_guard =
                inner_kind_can_propagate && !inf_ctx.unsolved_undetvars(ctx).is_empty();

            // For `MemberReference`, `resolve::resolve_method_reference` runs speculative Search 2
            // (`is_subtype(first_param, site)`) and `attr::attrib_member_reference` runs read-only
            // post-checks (`is_assignable(raw_recv, desc_ret)`, `is_unchecked_exception`) that can
            // pollute `UndetVar`s with spurious bounds (e.g. `Upper: Entry` on static `Entry::make`
            // or `Entry::handle`, or `Lower: raw LinkedHashMap`). Save `inf_ctx` before attributing
            // a `MemberReference` and restore it immediately after, then let
            // `incorporate_deferred_result` record the exact winning constraints!
            let is_mref = matches!(ctx.trees[inner_node].kind, TreeKind::MemberReference { .. });
            let saved_mref_inf = (is_mref && !inf_ctx.is_empty()).then(|| inf_ctx.save(ctx));

            // Save upper bounds of any unsolved inference variables appearing in the descriptor's
            // `throws` clause before attributing a Lambda, so read-only post-checks like
            // `is_unchecked_exception(UndetVar(E))` in `attr.rs` cannot pollute `E` with a
            // spurious `Upper: RuntimeException` bound!
            let saved_throws_uppers =
                if matches!(ctx.trees[inner_node].kind, TreeKind::Lambda { .. })
                    && !inf_ctx.is_empty()
                {
                    save_lambda_throws_uppers(ctx, formal_type, inf_ctx)
                } else {
                    Vec::new()
                };

            // OpenJDK `ArgumentAttr.argumentTypeCache`: during speculative attribution of a nested
            // `Apply` argument (with arguments), cache its standalone speculative type once per
            // canonical `TreeId` and reuse it in O(1) when compatible with `formal_type`, avoiding
            // quadratic/exponential re-attribution of nested generic invocations like
            // `and(p, and(p, ...))`.
            // Only skip the standalone speculative apply cache when the call contains a
            // target-dependent poly argument (diamond `new Box<>()`, lambda, or method reference)
            // inside an active inference context — otherwise standalone attribution of
            // `combine(mark(), combine(mark(), ...))` caches in O(N) instead of O(2^N).
            let has_nested_poly = match &ctx.trees[inner_node].kind {
                TreeKind::Apply { args, .. } => {
                    args.iter().any(|&a| has_target_dependent_poly(ctx, a))
                }
                _ => false,
            };
            if (self.mode == DeferredAttrMode::Speculative || ctx.envs[env].info.is_speculative)
                && ctx.envs[env].info.speculative_implicit_lambda_depth == 0
                && matches!(ctx.trees[inner_node].kind, TreeKind::Apply { ref args, .. } if !args.is_empty())
                && (inf_ctx.is_empty() || !has_nested_poly)
                && let Some(standalone_ty) =
                    try_speculative_apply_cache(ctx, tree, env, formal_type, self.phase, inf_ctx)
            {
                self.nodes[idx].resolved = true;
                self.nodes[idx].resolved_type = Some(standalone_ty);
                continue;
            }

            let arg_env = if matches!(
                ctx.trees[inner_node].kind,
                TreeKind::SwitchExpression { .. }
            ) {
                let mut info = ctx.envs[env].info.clone();
                info.invocation_strict = Some(self.phase == MethodResolutionPhase::Basic);
                ctx.envs.dup(env, tree, info)
            } else {
                env
            };

            let (res_ty, attributed_tree, propagated_children, propagated_vars) = match self.mode {
                DeferredAttrMode::Speculative => {
                    let (ty, cloned, diags, children, pvars) = if push_guard {
                        let owned = inf_ctx.unsolved_undetvars(ctx);
                        let guard = ParentPropagationGuard::push(owned);
                        let (ty, cloned, diags) =
                            attrib_speculative_with_tree(ctx, tree, arg_env, target_pt);
                        let (children, pvars) = guard.drain();
                        (ty, cloned, diags, children, pvars)
                    } else {
                        let _suppress = SuppressVarPropagationGuard::push();
                        let (ty, cloned, diags) =
                            attrib_speculative_with_tree(ctx, tree, arg_env, target_pt);
                        (ty, cloned, diags, Vec::new(), Vec::new())
                    };
                    if let Some(saved) = saved_mref_inf {
                        inf_ctx.restore(ctx, saved);
                    }
                    for (u, uppers) in saved_throws_uppers {
                        if let TypeKind::UndetVar(ref mut d) = ctx.types[u].kind {
                            d.upper = uppers;
                        }
                    }
                    if has_error_diag(&diags) || ctx.types[ty].tag == TypeTag::Error {
                        return Err(speculative_arg_mismatch_err(&diags));
                    }
                    (ty, cloned, children, pvars)
                }
                DeferredAttrMode::Check => {
                    let (ty, children, pvars) = if push_guard {
                        let owned = inf_ctx.unsolved_undetvars(ctx);
                        let guard = ParentPropagationGuard::push(owned);
                        let ty = attr::attrib_expr_with_pt(ctx, tree, arg_env, target_pt);
                        let (children, pvars) = guard.drain();
                        (ty, children, pvars)
                    } else {
                        let _suppress = SuppressVarPropagationGuard::push();
                        let ty = attr::attrib_expr_with_pt(ctx, tree, arg_env, target_pt);
                        (ty, Vec::new(), Vec::new())
                    };
                    if let Some(saved) = saved_mref_inf {
                        inf_ctx.restore(ctx, saved);
                    }
                    for (u, uppers) in saved_throws_uppers {
                        if let TypeKind::UndetVar(ref mut d) = ctx.types[u].kind {
                            d.upper = uppers;
                        }
                    }
                    (ty, tree, children, pvars)
                }
            };

            self.nodes[idx].resolved = true;
            self.nodes[idx].resolved_type = Some(res_ty);

            // Merge any inference variables propagated from nested poly calls (1:1 with OpenJDK
            // `Infer.instantiateMethod` `dupTo`) BEFORE incorporating this argument's result type!
            for (iv, uv) in propagated_vars {
                if !inf_ctx.inferencevars.contains(&iv) {
                    inf_ctx.inferencevars.push(iv);
                    inf_ctx.undetvars.push(uv);
                }
            }

            // Append any deferred nodes propagated from inner poly calls (e.g. `return pick(x -> src);`)
            for child in propagated_children {
                self.nodes.push(child);
            }

            // Harvest output constraints from the attributed expression into `inf_ctx`
            incorporate_deferred_result(
                ctx,
                attributed_tree,
                env,
                res_ty,
                formal_type,
                self.phase,
                inf_ctx,
            )?;
        }

        Ok(())
    }

    /// Pick the stuck deferred node to unstick (`DeferredAttrContext.pickDeferredNode`).
    ///
    /// Builds the dependency graph among `unresolved` nodes where `n1` depends on `n2` iff
    /// `n2`'s output variables can influence `n1`'s input variables in the inference graph,
    /// then runs Tarjan SCC and selects the first leaf SCC of size 1 (or the first node).
    fn pick_deferred_node(
        &self,
        ctx: &mut CompilerContext<'_>,
        unresolved: &[usize],
        inf_ctx: &mut InferenceContext,
    ) -> usize {
        if unresolved.len() <= 1 {
            return unresolved[0];
        }
        let _ = inf_ctx.do_incorporation(ctx);
        let m = unresolved.len();
        let mut inputs_per: Vec<Vec<TypeId>> = Vec::with_capacity(m);
        let mut outputs_per: Vec<Vec<TypeId>> = Vec::with_capacity(m);
        for &idx in unresolved {
            let n = &self.nodes[idx];
            let ins = stuck_policy_input_vars_in_env(ctx, n.tree, n.env, n.formal_type, inf_ctx);
            let outs = deferred_output_vars(ctx, n.tree, n.formal_type, inf_ctx);
            inputs_per.push(ins);
            outputs_per.push(outs);
        }

        // Edge `i -> j` means node `i` depends on node `j` (node `j`'s outputs influence `i`'s inputs).
        let mut deps: Vec<Vec<usize>> = vec![Vec::new(); m];
        for i in 0..m {
            let closure_i = inf_ctx.dependency_closure(ctx, &inputs_per[i]);
            for (j, outputs_j) in outputs_per.iter().enumerate() {
                if i == j {
                    continue;
                }
                if outputs_j.iter().any(|ov| closure_i.contains(ov)) {
                    deps[i].push(j);
                }
            }
        }

        let reachable = vec![true; m];
        let sccs = infer::tarjan_sccs(m, &reachable, &deps);
        if let Some(leaf) = sccs.first()
            && leaf.len() == 1
        {
            return unresolved[leaf[0]];
        }
        unresolved[0]
    }

    /// Patch attributed deferred AST nodes in `Check` mode after `inf_ctx.solve` completes so
    /// every `Lambda`, `MemberReference`, and nested expression carries its final solved types
    /// (e.g. `targets = [Task<IOException>]` for `Flow` and `LambdaToMethod`).
    pub(crate) fn patch_resolved_nodes(
        &self,
        ctx: &mut CompilerContext<'_>,
        inf_ctx: &InferenceContext,
    ) {
        if inf_ctx.is_empty() {
            return;
        }
        for node in &self.nodes {
            if !node.resolved {
                continue;
            }
            let final_formal = inf_ctx.as_inst_type(ctx, node.formal_type);
            let inner = tree_info::skip_parens(&ctx.trees, node.tree);
            match ctx.trees[inner].kind.clone() {
                TreeKind::Lambda {
                    params, param_kind, ..
                } => {
                    let explicit_pts = if param_kind == LambdaParamKind::Explicit {
                        let pts: Vec<TypeId> =
                            params.iter().filter_map(|&p| ctx.trees[p].ty).collect();
                        (pts.len() == params.len()).then_some(pts)
                    } else {
                        None
                    };
                    let grounded = infer::instantiate_functional_interface(
                        ctx,
                        final_formal,
                        explicit_pts.as_deref(),
                    )
                    .unwrap_or_else(|_| types::remove_wildcards(ctx, final_formal));
                    if ctx.types[grounded].tag != TypeTag::Error {
                        if let TreeKind::Lambda {
                            ref mut targets, ..
                        } = ctx.trees[inner].kind
                        {
                            *targets = vec![grounded];
                        }
                        patch_parens_ty(ctx, node.tree, grounded);
                    }
                    patch_tree_types(ctx, inner, inf_ctx);
                }
                TreeKind::MemberReference { .. } => {
                    let grounded = infer::instantiate_functional_interface(ctx, final_formal, None)
                        .unwrap_or_else(|_| types::remove_wildcards(ctx, final_formal));
                    if ctx.types[grounded].tag != TypeTag::Error {
                        if let TreeKind::MemberReference {
                            ref mut targets, ..
                        } = ctx.trees[inner].kind
                        {
                            *targets = vec![grounded];
                        }
                        patch_parens_ty(ctx, node.tree, grounded);
                    }
                    patch_tree_types(ctx, inner, inf_ctx);
                }
                _ => {
                    patch_tree_types(ctx, node.tree, inf_ctx);
                }
            }
        }
    }
}

/// Save upper bounds of unsolved inference variables appearing in a lambda descriptor's `throws`.
#[inline(never)]
fn save_lambda_throws_uppers(
    ctx: &mut CompilerContext<'_>,
    formal_type: TypeId,
    inf_ctx: &InferenceContext,
) -> Vec<(TypeId, Vec<TypeId>)> {
    let inst_f = inf_ctx.as_inst_type(ctx, formal_type);
    if let Some(desc) = types::find_descriptor_type(ctx, inst_f) {
        let f_thrown = types::thrown_types(ctx, desc);
        inf_ctx
            .restvars(ctx)
            .into_iter()
            .filter(|&v| f_thrown.iter().any(|&th| types::contains(ctx, th, v)))
            .filter_map(|v| {
                let u = inf_ctx.undet_for(v)?;
                match &ctx.types[u].kind {
                    TypeKind::UndetVar(d) => Some((u, d.upper.clone())),
                    _ => None,
                }
            })
            .collect()
    } else {
        Vec::new()
    }
}

#[inline(never)]
fn try_speculative_apply_cache(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    formal_type: TypeId,
    phase: MethodResolutionPhase,
    inf_ctx: &mut InferenceContext,
) -> Option<TypeId> {
    let canon = ctx.canonical_tree(tree);
    let cached_standalone = if let Some(&cached) = ctx.speculative_apply_cache.get(&canon) {
        cached
    } else {
        let (ty, _cloned, diags) = attrib_speculative_with_tree(ctx, tree, env, ctx.symtab.no_type);
        let res = (!has_error_diag(&diags) && ctx.types[ty].tag != TypeTag::Error).then_some(ty);
        ctx.speculative_apply_cache.insert(canon, res);
        res
    };
    let standalone_ty = cached_standalone?;
    let saved = (!inf_ctx.is_empty()).then(|| inf_ctx.save(ctx));
    let ok =
        incorporate_deferred_result(ctx, tree, env, standalone_ty, formal_type, phase, inf_ctx)
            .is_ok()
            && inf_ctx.do_incorporation(ctx).is_ok();
    if ok {
        Some(standalone_ty)
    } else {
        if let Some(saved) = saved {
            inf_ctx.restore(ctx, saved);
        }
        None
    }
}

/// Set `ty` on `tree` and any surrounding `Parens` wrappers.
fn patch_parens_ty(ctx: &mut CompilerContext<'_>, mut tree: TreeId, ty: TypeId) {
    loop {
        ctx.trees[tree].ty = Some(ty);
        if let TreeKind::Parens { expr } = ctx.trees[tree].kind {
            tree = expr;
        } else {
            break;
        }
    }
}

/// Recursively substitute solved inference variables (and unwrap any remaining `UndetVar`s)
/// inside `ctx.trees[id].ty` across a deferred AST subtree.
fn patch_tree_types(ctx: &mut CompilerContext<'_>, id: TreeId, inf_ctx: &InferenceContext) {
    if let Some(ty) = ctx.trees[id].ty {
        let norm = types::map_undet_to_typevar(ctx, ty, 0);
        let inst = inf_ctx.as_inst_type(ctx, norm);
        if inst != ty {
            ctx.trees[id].ty = Some(inst);
        }
    }
    match ctx.trees[id].kind.clone() {
        TreeKind::Parens { expr } => patch_tree_types(ctx, expr, inf_ctx),
        TreeKind::Lambda {
            params,
            body,
            targets,
            ..
        } => {
            if !targets.is_empty() {
                let patched: Vec<TypeId> = targets
                    .iter()
                    .map(|&t| {
                        let norm = types::map_undet_to_typevar(ctx, t, 0);
                        inf_ctx.as_inst_type(ctx, norm)
                    })
                    .collect();
                if let TreeKind::Lambda {
                    targets: ref mut t_mut,
                    ..
                } = ctx.trees[id].kind
                {
                    *t_mut = patched;
                }
            }
            for p in params {
                patch_tree_types(ctx, p, inf_ctx);
            }
            patch_tree_types(ctx, body, inf_ctx);
        }
        TreeKind::MemberReference {
            expr,
            targets,
            referent_type,
            ..
        } => {
            let patched_targets: Vec<TypeId> = targets
                .iter()
                .map(|&t| {
                    let norm = types::map_undet_to_typevar(ctx, t, 0);
                    inf_ctx.as_inst_type(ctx, norm)
                })
                .collect();
            let patched_ref = referent_type.map(|rt| {
                let norm = types::map_undet_to_typevar(ctx, rt, 0);
                inf_ctx.as_inst_type(ctx, norm)
            });
            if let TreeKind::MemberReference {
                targets: ref mut t_mut,
                referent_type: ref mut rt_mut,
                ..
            } = ctx.trees[id].kind
            {
                *t_mut = patched_targets;
                *rt_mut = patched_ref;
            }
            patch_tree_types(ctx, expr, inf_ctx);
        }
        TreeKind::Block { stats, .. } => {
            for s in stats {
                patch_tree_types(ctx, s, inf_ctx);
            }
        }
        TreeKind::Return { expr: Some(e) } | TreeKind::Exec { expr: e } => {
            patch_tree_types(ctx, e, inf_ctx);
        }
        TreeKind::If {
            cond,
            thenpart,
            elsepart,
        } => {
            patch_tree_types(ctx, cond, inf_ctx);
            patch_tree_types(ctx, thenpart, inf_ctx);
            if let Some(ep) = elsepart {
                patch_tree_types(ctx, ep, inf_ctx);
            }
        }
        TreeKind::Conditional {
            cond,
            truepart,
            falsepart,
            ..
        } => {
            patch_tree_types(ctx, cond, inf_ctx);
            patch_tree_types(ctx, truepart, inf_ctx);
            patch_tree_types(ctx, falsepart, inf_ctx);
        }
        TreeKind::Apply {
            meth,
            args,
            varargs_element,
            ..
        } => {
            if let Some(ve) = varargs_element {
                let norm = types::map_undet_to_typevar(ctx, ve, 0);
                let inst = inf_ctx.as_inst_type(ctx, norm);
                if inst != ve
                    && let TreeKind::Apply {
                        varargs_element: ref mut ve_mut,
                        ..
                    } = ctx.trees[id].kind
                {
                    *ve_mut = Some(inst);
                }
            }
            patch_tree_types(ctx, meth, inf_ctx);
            for a in args {
                patch_tree_types(ctx, a, inf_ctx);
            }
        }
        TreeKind::NewClass {
            clazz,
            args,
            constructor_type,
            varargs_element,
            ..
        } => {
            let patched_ct = constructor_type.map(|ct| {
                let norm = types::map_undet_to_typevar(ctx, ct, 0);
                inf_ctx.as_inst_type(ctx, norm)
            });
            let patched_ve = varargs_element.map(|ve| {
                let norm = types::map_undet_to_typevar(ctx, ve, 0);
                inf_ctx.as_inst_type(ctx, norm)
            });
            if let TreeKind::NewClass {
                constructor_type: ref mut ct_mut,
                varargs_element: ref mut ve_mut,
                ..
            } = ctx.trees[id].kind
            {
                *ct_mut = patched_ct;
                *ve_mut = patched_ve;
            }
            patch_tree_types(ctx, clazz, inf_ctx);
            for a in args {
                patch_tree_types(ctx, a, inf_ctx);
            }
        }
        TreeKind::SwitchExpression { cases, .. } => {
            for c in cases {
                if let TreeKind::Case { stats, .. } = ctx.trees[c].kind.clone() {
                    for s in stats {
                        patch_tree_types(ctx, s, inf_ctx);
                    }
                }
            }
        }
        TreeKind::Yield { value, .. } => patch_tree_types(ctx, value, inf_ctx),
        _ => {}
    }
}

/// Replace any local inference variables in `formal_type` that have an equality bound to an
/// adopted outer inference variable with that outer variable, so a propagated deferred node
/// expresses its target type directly in terms of the parent `InferenceContext`.
fn map_local_eq_to_outer(
    ctx: &mut CompilerContext<'_>,
    formal_type: TypeId,
    inf_ctx: &InferenceContext,
    outer_undets: &[TypeId],
) -> TypeId {
    let outer_qtypes: Vec<TypeId> = outer_undets
        .iter()
        .filter_map(|&u| match &ctx.types[u].kind {
            TypeKind::UndetVar(d) => Some(d.qtype),
            _ => None,
        })
        .collect();
    let mut from = Vec::new();
    let mut to = Vec::new();
    for (&iv, &uv) in inf_ctx.inferencevars.iter().zip(inf_ctx.undetvars.iter()) {
        if outer_undets.contains(&uv) {
            continue;
        }
        if let TypeKind::UndetVar(d) = &ctx.types[uv].kind {
            if let Some(inst) = d.inst {
                from.push(iv);
                to.push(inst);
            } else if let Some(&oq) = d.eq.iter().find(|&&e| outer_qtypes.contains(&e)) {
                from.push(iv);
                to.push(oq);
            } else if let Some(&ou) = d
                .upper
                .iter()
                .find(|&&u| outer_qtypes.iter().any(|&oq| types::contains(ctx, u, oq)))
            {
                from.push(iv);
                to.push(ou);
            }
        }
    }
    if from.is_empty() {
        formal_type
    } else {
        types::subst(ctx, formal_type, &from, &to)
    }
}

/// Extract equality constraints `Pi = Ui` from an explicitly-typed lambda's parameter types BEFORE
/// attributing its body (JLS §18.5.1 / §18.5.2.1), and solve constrained parameter variables so
/// `attr::attrib_lambda` receives matching descriptor parameter types.
fn constrain_explicit_lambda_params(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    formal_type: TypeId,
    inf_ctx: &mut InferenceContext,
    outer_undets: &[TypeId],
) -> Result<(), InferenceException> {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    let TreeKind::Lambda {
        params,
        param_kind: LambdaParamKind::Explicit,
        ..
    } = ctx.trees[inner].kind.clone()
    else {
        return Ok(());
    };

    // Speculatively attribute explicit lambda parameter types without mutating real AST
    let mut explicit_tys = Vec::with_capacity(params.len());
    ctx.log.push_deferred();
    for &p in &params {
        if let TreeKind::VarDecl {
            vartype: Some(vt), ..
        } = ctx.trees[p].kind
        {
            let cloned_vt = clone_tree(ctx, vt);
            explicit_tys.push(attr::attrib_type(ctx, cloned_vt, env));
        } else {
            explicit_tys.push(ctx.symtab.err_type);
        }
    }
    let diags = ctx.log.pop_deferred();
    if has_error_diag(&diags) {
        return Ok(());
    }

    let inst_formal = inf_ctx.as_inst_type(ctx, formal_type);
    if inf_ctx.is_var(inst_formal) {
        return Ok(());
    }
    let grounded = infer::instantiate_functional_interface(ctx, inst_formal, Some(&explicit_tys))
        .unwrap_or_else(|_| types::remove_wildcards(ctx, inst_formal));
    let Some(desc_ty) = types::find_descriptor_type(ctx, grounded) else {
        return Ok(());
    };
    let desc_params = types::param_types(ctx, desc_ty);
    if desc_params.len() != explicit_tys.len() {
        return Err(InferenceException::new(
            "compiler.misc.incompatible.arg.types.in.lambda",
            "incompatible parameter count in lambda expression",
        ));
    }

    let mut param_vars = Vec::new();
    let rest = inf_ctx.restvars(ctx);
    for (&dp, &ep) in desc_params.iter().zip(explicit_tys.iter()) {
        if ctx.types[ep].tag == TypeTag::Error || ctx.types[dp].tag == TypeTag::Error {
            continue;
        }
        for &v in &rest {
            if types::contains(ctx, dp, v) {
                push_unique(&mut param_vars, v);
            }
        }
        let dp_u = inf_ctx.as_undet_var(ctx, dp);
        if !types::is_same_type(ctx, dp_u, ep) {
            return Err(InferenceException::new(
                "compiler.misc.incompatible.arg.types.in.lambda",
                "incompatible parameter types in lambda expression",
            ));
        }
    }

    if !param_vars.is_empty() {
        inf_ctx.do_incorporation(ctx)?;
        inf_ctx.solve_subset_excluding(ctx, &param_vars, outer_undets)?;
    }
    Ok(())
}

#[inline(never)]
fn speculative_arg_mismatch_err(diags: &[Diagnostic]) -> InferenceException {
    let msg = diags
        .iter()
        .find(|d| matches!(d.kind, DiagnosticKind::Error | DiagnosticKind::Unsupported))
        .map_or_else(
            || "deferred argument mismatch".to_owned(),
            |d| {
                if d.key.as_deref() == Some("compiler.err.prob.found.req")
                    && let Some(arg) = d.raw_args.first()
                    && arg.starts_with("(compiler.misc.")
                {
                    arg.clone()
                } else {
                    d.message.clone()
                }
            },
        );
    InferenceException::new("compiler.misc.incompatible.arg.types.in.lambda", msg)
}

#[inline(never)]
fn functional_intf_inference_err(
    ctx: &CompilerContext<'_>,
    err: &types::FunctionalIntfError,
) -> InferenceException {
    let frag = crate::comp::resolve::format_functional_intf_error(ctx, err);
    InferenceException::new("compiler.misc.not.a.functional.intf", frag)
}

/// Structural congruence check for stuck non-pertinent arguments during `Speculative` overload
/// applicability checking (`DeferredAttr.StructuralStuckChecker`, JLS §15.12.2.1).
fn check_structural_stuck(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    formal_type: TypeId,
    inf_ctx: &InferenceContext,
) -> Result<(), InferenceException> {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    let inst_formal = inf_ctx.as_inst_type(ctx, formal_type);

    // If the formal type is itself an unsolved inference variable, any poly expression is
    // potentially compatible (JLS §15.12.2.1).
    if inf_ctx.is_var(inst_formal) && inf_ctx.free(ctx, inst_formal) {
        return Ok(());
    }

    match ctx.trees[inner].kind.clone() {
        TreeKind::Lambda { params, body, .. } => {
            let desc = match types::find_descriptor_type_result(ctx, inst_formal) {
                Ok(d) => d,
                Err(err) => return Err(functional_intf_inference_err(ctx, &err)),
            };
            if matches!(ctx.types[desc].kind, TypeKind::ForAll { .. }) {
                return Err(InferenceException::new(
                    "compiler.misc.illegal.generic.lambda",
                    "target method is generic",
                ));
            }
            let desc_params = types::param_types(ctx, desc);
            if desc_params.len() != params.len() {
                return Err(InferenceException::new(
                    "compiler.misc.incompatible.arg.types.in.lambda",
                    format!(
                        "incompatible parameter count in lambda: expected {}, found {}",
                        desc_params.len(),
                        params.len()
                    ),
                ));
            }
            let desc_ret = types::return_type(ctx, desc);
            let is_void = ctx.types[desc_ret].tag == TypeTag::Void;
            let is_block = matches!(ctx.trees[body].kind, TreeKind::Block { .. });
            if is_block {
                let (has_val_ret, has_void_ret) = scan_block_returns(ctx, body);
                if is_void && has_val_ret {
                    return Err(InferenceException::new(
                        "compiler.misc.incompatible.ret.type.in.lambda",
                        "unexpected return value in void lambda",
                    ));
                }
                if !is_void && has_void_ret {
                    return Err(InferenceException::new(
                        "compiler.misc.incompatible.ret.type.in.lambda",
                        "missing return value in value-returning lambda",
                    ));
                }
            } else if is_void && !is_syntactic_statement_expr(ctx, body) {
                return Err(InferenceException::new(
                    "compiler.misc.bad.stmt.expr.in.lambda",
                    "bad return type in lambda expression: not a statement expression",
                ));
            }
            Ok(())
        }
        TreeKind::MemberReference { .. } => {
            if let Err(err) = types::find_descriptor_type_result(ctx, inst_formal) {
                return Err(functional_intf_inference_err(ctx, &err));
            }
            Ok(())
        }
        TreeKind::Conditional {
            truepart,
            falsepart,
            ..
        } => {
            check_structural_stuck(ctx, truepart, formal_type, inf_ctx)?;
            check_structural_stuck(ctx, falsepart, formal_type, inf_ctx)
        }
        TreeKind::SwitchExpression { cases, .. } => {
            let mut yields = Vec::new();
            collect_switch_yield_exprs(ctx, &cases, &mut yields);
            for value in yields {
                check_structural_stuck(ctx, value, formal_type, inf_ctx)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Scan a block lambda body (without descending into nested lambdas or classes) for `(has_value_return, has_void_return)`.
fn scan_block_returns(ctx: &CompilerContext<'_>, tree: TreeId) -> (bool, bool) {
    let mut has_val = false;
    let mut has_void = false;
    fn walk(ctx: &CompilerContext<'_>, id: TreeId, has_val: &mut bool, has_void: &mut bool) {
        match &ctx.trees[id].kind {
            TreeKind::Return { expr } => {
                if expr.is_some() {
                    *has_val = true;
                } else {
                    *has_void = true;
                }
            }
            TreeKind::Lambda { .. } | TreeKind::ClassDecl { .. } => {}
            TreeKind::Block { stats, .. } => {
                for &s in stats {
                    walk(ctx, s, has_val, has_void);
                }
            }
            TreeKind::If {
                thenpart, elsepart, ..
            } => {
                walk(ctx, *thenpart, has_val, has_void);
                if let Some(ep) = elsepart {
                    walk(ctx, *ep, has_val, has_void);
                }
            }
            TreeKind::WhileLoop { body, .. }
            | TreeKind::DoWhileLoop { body, .. }
            | TreeKind::ForLoop { body, .. }
            | TreeKind::EnhancedForLoop { body, .. }
            | TreeKind::LabeledStatement { body, .. }
            | TreeKind::Synchronized { body, .. } => walk(ctx, *body, has_val, has_void),
            TreeKind::Try {
                body,
                catchers,
                finalizer,
                ..
            } => {
                walk(ctx, *body, has_val, has_void);
                for &c in catchers {
                    if let TreeKind::Catch { body: cb, .. } = ctx.trees[c].kind {
                        walk(ctx, cb, has_val, has_void);
                    }
                }
                if let Some(fin) = finalizer {
                    walk(ctx, *fin, has_val, has_void);
                }
            }
            TreeKind::Switch { cases, .. } => {
                for &c in cases {
                    if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
                        for &s in stats {
                            walk(ctx, s, has_val, has_void);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    walk(ctx, tree, &mut has_val, &mut has_void);
    (has_val, has_void)
}

/// JLS §14.8 syntactic statement expression check for void-compatible expression lambdas.
fn is_syntactic_statement_expr(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    matches!(
        ctx.trees[inner].kind,
        TreeKind::Apply { .. }
            | TreeKind::NewClass { .. }
            | TreeKind::Assign { .. }
            | TreeKind::AssignOp { .. }
            | TreeKind::Unary {
                op: crate::tree::UnaryOp::PreInc
                    | crate::tree::UnaryOp::PreDec
                    | crate::tree::UnaryOp::PostInc
                    | crate::tree::UnaryOp::PostDec,
                ..
            }
    )
}

/// Prepare the target type `pt` passed when attributing a deferred argument `tree`.
///
/// Substitutes unsolved inference variables with their `UndetVar` handles so nested poly calls,
/// diamonds, block lambda returns, and exact unbound method references can incorporate bounds
/// directly against `inf_ctx` without seeing rigid `Object`-bounded `TypeVar`s!
fn prepare_deferred_target(
    ctx: &mut CompilerContext<'_>,
    _tree: TreeId,
    formal_type: TypeId,
    inf_ctx: &mut InferenceContext,
) -> TypeId {
    if inf_ctx.is_empty() {
        formal_type
    } else {
        inf_ctx.as_undet_var(ctx, formal_type)
    }
}

/// Feed constraints from the attributed deferred expression `res_ty` back into `inf_ctx` against `formal_type`.
fn incorporate_deferred_result(
    ctx: &mut CompilerContext<'_>,
    attributed_tree: TreeId,
    env: EnvId,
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
    let inst_formal = inf_ctx.as_inst_type(ctx, formal_type);
    let inner = tree_info::skip_parens(&ctx.trees, attributed_tree);

    match ctx.trees[inner].kind.clone() {
        TreeKind::Lambda { body, .. } => {
            if let Some(formal_desc) = types::find_descriptor_type(ctx, inst_formal) {
                let f_ret = types::return_type(ctx, formal_desc);
                let f_ret_u = inf_ctx.as_undet_var(ctx, f_ret);
                if ctx.types[f_ret].tag != TypeTag::Void {
                    let ret_tys = collect_lambda_return_expr_types(ctx, body);
                    if ret_tys.is_empty() {
                        // Fallback to `res_ty`'s refined descriptor return type if body didn't
                        // record individual expression types.
                        if let Some(actual_desc) = types::find_descriptor_type(ctx, res_ty) {
                            let a_ret = types::return_type(ctx, actual_desc);
                            if ctx.types[a_ret].tag != TypeTag::Void
                                && ctx.types[a_ret].tag != TypeTag::Error
                                && ctx.types[a_ret].tag != TypeTag::Bot
                            {
                                constrain_return_expr(ctx, a_ret, f_ret_u, inf_ctx)?;
                            }
                        }
                    } else {
                        for a_ret in ret_tys {
                            if ctx.types[a_ret].tag == TypeTag::Error
                                || ctx.types[a_ret].tag == TypeTag::Bot
                            {
                                continue;
                            }
                            if already_captured_into_formal_undets(ctx, a_ret, f_ret_u) {
                                continue;
                            }
                            constrain_return_expr(ctx, a_ret, f_ret_u, inf_ctx)?;
                        }
                    }
                }

                // Harvest thrown exception constraints for inference variables in `throws`
                // (JLS §18.2.5 / §18.5.2.1 — e.g. `Task<E>.run() throws E`!).
                let f_thrown = types::thrown_types(ctx, formal_desc);
                let thrown_vars: Vec<TypeId> = inf_ctx
                    .restvars(ctx)
                    .into_iter()
                    .filter(|&v| f_thrown.iter().any(|&th| types::contains(ctx, th, v)))
                    .collect();
                if !thrown_vars.is_empty() {
                    for &tv in &thrown_vars {
                        inf_ctx.mark_throws_var(ctx, tv);
                    }
                    let body_thrown = collect_lambda_thrown_types(ctx, body);
                    incorporate_thrown_constraints(
                        ctx,
                        &body_thrown,
                        &f_thrown,
                        &thrown_vars,
                        inf_ctx,
                    );
                }
            }
            // Only record a Lower bound on `formal_u` when `formal_u` itself is an `UndetVar`!
            // NEVER run `is_subtype_unchecked(res_ty, formal_u)` on a functional interface like
            // `Supplier<T>`, because that turns `T :> String` into `T = String` (breaking JLS §18.2.1)!
            if ctx.types[formal_u].tag == TypeTag::UndetVar {
                inf_ctx.add_bound(ctx, formal_u, InferenceBound::Lower, res_ty);
            }
        }
        TreeKind::MemberReference {
            mode,
            name,
            expr,
            sym,
            referent_type,
            kind: ref_kind,
            ..
        } => {
            if let Some(formal_desc) = types::find_descriptor_type(ctx, inst_formal) {
                let f_ret = types::return_type(ctx, formal_desc);
                let f_ret_u = inf_ctx.as_undet_var(ctx, f_ret);
                if ctx.types[f_ret].tag != TypeTag::Void {
                    if mode == RefMode::New {
                        // Constructor reference (`Class::new` / `T[]::new`): `referent_type` has
                        // return type `void`, so the actual return type is the constructed type!
                        if let Some(recv_ty) = ctx.trees[expr].ty
                            && ctx.types[recv_ty].tag != TypeTag::Error
                        {
                            let actual_ctor_ret = if types::is_raw(ctx, recv_ty)
                                && let Some(csym) = ctx.types[recv_ty].tsym
                            {
                                // `attr::attrib_member_reference` checks `is_assignable(recv_ty, desc_ret)`
                                // which may have recorded raw `recv_ty` as a lower bound on `f_ret_u`.
                                // Replace it with the diamond-parameterized `C<fresh_vars>` per JLS §18.2.1.3!
                                if let TypeKind::UndetVar(ref mut d) = ctx.types[f_ret_u].kind {
                                    d.lower.retain(|&l| l != recv_ty);
                                }
                                instantiate_raw_ctor_ref_type(ctx, csym, sym, formal_desc, inf_ctx)
                            } else {
                                recv_ty
                            };
                            constrain_return_expr(ctx, actual_ctor_ret, f_ret_u, inf_ctx)?;
                        }
                    } else if let Some(ref_mt) = referent_type {
                        let raw_ret = types::return_type(ctx, ref_mt);
                        let r_ret = if name == ctx.names.get_class
                            && types::param_types(ctx, ref_mt).is_empty()
                            && let Some(recv_ty) = ctx.trees[expr].ty
                            && ctx.types[recv_ty].tag != TypeTag::Error
                        {
                            // JLS §15.13.2 / §4.3.2: `X::getClass` / `x::getClass` returns `Class<? extends |X|>`.
                            let erased_site = types::erasure(ctx, recv_ty);
                            let class_sym = ctx.types[ctx.symtab.class_type]
                                .tsym
                                .unwrap_or(ctx.symtab.no_symbol);
                            let wc = ctx.types.alloc_wildcard(
                                erased_site,
                                crate::code::BoundKind::Extends,
                                ctx.symtab.bound_class,
                                None,
                            );
                            ctx.types
                                .alloc_class(ctx.symtab.no_type, vec![wc], class_sym)
                        } else {
                            raw_ret
                        };
                        if ctx.types[r_ret].tag == TypeTag::Void {
                            return Err(InferenceException::new(
                                "compiler.misc.incompatible.ret.type.in.mref",
                                "incompatible return type in method reference: void cannot be converted",
                            ));
                        }
                        if ctx.types[r_ret].tag != TypeTag::Error
                            && ctx.types[r_ret].tag != TypeTag::Bot
                        {
                            constrain_return_expr(ctx, r_ret, f_ret_u, inf_ctx)?;
                        }
                    }
                }

                // For exact method references (JLS §18.2.1.3), constrain formal descriptor params
                // against the referent method's parameter types (`desc_param <: ref_param`).
                if !inf_ctx.is_empty()
                    && let Some(ref_mt) = referent_type
                    && is_exact_method_reference(ctx, attributed_tree, env)
                {
                    let f_params = types::param_types(ctx, formal_desc);
                    let r_params = types::param_types(ctx, ref_mt);
                    if ref_kind == Some(ReferenceKind::Unbound) {
                        if let Some((&first_f, rest_f)) = f_params.split_first() {
                            if let Some(recv_ty) = ctx.trees[expr].ty
                                && ctx.types[recv_ty].tag != TypeTag::Error
                            {
                                let first_u = inf_ctx.as_undet_var(ctx, first_f);
                                let mut warn = false;
                                let _ =
                                    types::is_subtype_unchecked(ctx, first_u, recv_ty, &mut warn);
                            }
                            for (&fp, &rp) in rest_f.iter().zip(r_params.iter()) {
                                let fp_u = inf_ctx.as_undet_var(ctx, fp);
                                let mut warn = false;
                                let _ = types::is_convertible(ctx, fp_u, rp, &mut warn);
                            }
                        }
                    } else if f_params.len() == r_params.len() {
                        for (&fp, &rp) in f_params.iter().zip(r_params.iter()) {
                            let fp_u = inf_ctx.as_undet_var(ctx, fp);
                            let mut warn = false;
                            let _ = types::is_convertible(ctx, fp_u, rp, &mut warn);
                        }
                    }
                }

                // Harvest thrown exception constraints from `referent_type` (e.g. `Entry::checked`)
                if let Some(ref_mt) = referent_type {
                    let f_thrown = types::thrown_types(ctx, formal_desc);
                    let thrown_vars: Vec<TypeId> = inf_ctx
                        .restvars(ctx)
                        .into_iter()
                        .filter(|&v| f_thrown.iter().any(|&th| types::contains(ctx, th, v)))
                        .collect();
                    if !thrown_vars.is_empty() {
                        for &tv in &thrown_vars {
                            inf_ctx.mark_throws_var(ctx, tv);
                        }
                        let ref_thrown = types::thrown_types(ctx, ref_mt);
                        incorporate_thrown_constraints(
                            ctx,
                            &ref_thrown,
                            &f_thrown,
                            &thrown_vars,
                            inf_ctx,
                        );
                    }
                }
            }
            if ctx.types[formal_u].tag == TypeTag::UndetVar {
                inf_ctx.add_bound(ctx, formal_u, InferenceBound::Lower, res_ty);
            }
        }
        TreeKind::Conditional {
            truepart,
            falsepart,
            poly_kind,
            ..
        } if poly_kind == crate::tree::PolyKind::Poly && !types::is_primitive(ctx, res_ty) => {
            if let Some(tty) = ctx.trees[truepart].ty {
                incorporate_deferred_result(ctx, truepart, env, tty, formal_type, phase, inf_ctx)?;
            }
            if let Some(fty) = ctx.trees[falsepart].ty {
                incorporate_deferred_result(ctx, falsepart, env, fty, formal_type, phase, inf_ctx)?;
            }
            return Ok(());
        }
        TreeKind::SwitchExpression {
            cases, poly_kind, ..
        } if poly_kind == crate::tree::PolyKind::Poly && !types::is_primitive(ctx, res_ty) => {
            let mut yields = Vec::new();
            collect_switch_yield_exprs(ctx, &cases, &mut yields);
            for value in yields {
                if let Some(vty) = ctx.trees[value].ty {
                    incorporate_deferred_result(ctx, value, env, vty, formal_type, phase, inf_ctx)?;
                }
            }
            return Ok(());
        }
        TreeKind::NewClass {
            clazz,
            def: Some(_),
            ..
        } if matches!(
            &ctx.trees[clazz].kind,
            TreeKind::TypeApply { arguments, .. } if arguments.is_empty()
        ) =>
        {
            // JLS §15.9.5: diamond anonymous class expression's type in poly context is its
            // inferred supertype (not the anonymous subclass `Main$1`), so outer inference gets
            // the supertype rather than an inaccessible anonymous type.
            let eff_ty = ctx.trees[clazz].ty.unwrap_or(res_ty);
            let eff_u = if inf_ctx.is_empty() {
                eff_ty
            } else {
                inf_ctx.as_undet_var(ctx, eff_ty)
            };
            let mut warn = false;
            let compatible = if phase == MethodResolutionPhase::Basic {
                types::is_subtype_unchecked(ctx, eff_u, formal_u, &mut warn)
            } else {
                types::is_convertible(ctx, eff_u, formal_u, &mut warn)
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
        _ => {
            let res_u = if inf_ctx.is_empty() {
                res_ty
            } else {
                inf_ctx.as_undet_var(ctx, res_ty)
            };
            let mut warn = false;
            let compatible = if phase == MethodResolutionPhase::Basic {
                types::is_subtype_unchecked(ctx, res_u, formal_u, &mut warn)
            } else {
                let res_boxed = if types::is_primitive(ctx, res_u)
                    && ctx.types[formal_u].tag == TypeTag::UndetVar
                {
                    types::boxed_type_or_type(ctx, res_u)
                } else {
                    res_u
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

/// Return true if `a_ret` is a wildcard-parameterized type whose wildcards were already captured
/// into `Eq` bounds on `UndetVar`s inside parameterized `f_ret_u` during `attr::attrib_lambda`
/// (preventing a second capture `#CAP2 != #CAP1` of the exact same lambda return expression).
fn already_captured_into_formal_undets(
    ctx: &CompilerContext<'_>,
    a_ret: TypeId,
    f_ret_u: TypeId,
) -> bool {
    if ctx.types[a_ret].tag != TypeTag::Class || ctx.types[f_ret_u].tag != TypeTag::Class {
        return false;
    }
    let a_args = types::type_args(ctx, a_ret);
    let wildcards: Vec<TypeId> = a_args
        .into_iter()
        .filter(|&a| ctx.types[a].tag == TypeTag::Wildcard)
        .collect();
    if wildcards.is_empty() {
        return false;
    }
    let mut f_undets = Vec::new();
    types::collect_undet_vars(ctx, f_ret_u, &mut f_undets);
    if f_undets.is_empty() {
        return false;
    }
    wildcards.iter().all(|&w| {
        f_undets.iter().any(|&u| {
            if let TypeKind::UndetVar(d) = &ctx.types[u].kind {
                d.eq.iter().any(|&eb| types::is_capture_of(ctx, eb, w))
            } else {
                false
            }
        })
    })
}

/// Constrain a lambda or method-reference return expression type `actual_ret` against the
/// descriptor's expected return type `f_ret_u` (JLS §18.2.1).
fn constrain_return_expr(
    ctx: &mut CompilerContext<'_>,
    actual_ret: TypeId,
    f_ret_u: TypeId,
    inf_ctx: &mut InferenceContext,
) -> Result<(), InferenceException> {
    let actual_u = if inf_ctx.is_empty() {
        actual_ret
    } else {
        inf_ctx.as_undet_var(ctx, actual_ret)
    };
    let a_ret_boxed =
        if types::is_primitive(ctx, actual_u) && ctx.types[f_ret_u].tag == TypeTag::UndetVar {
            types::boxed_type_or_type(ctx, actual_u)
        } else {
            actual_u
        };
    let mut warn = false;
    if !types::is_convertible(ctx, a_ret_boxed, f_ret_u, &mut warn) {
        return Err(InferenceException::new(
            "compiler.misc.infer.no.conforming.assignment.exists",
            "incompatible return type in lambda expression",
        ));
    }
    if warn {
        inf_ctx.unchecked = true;
    }
    Ok(())
}

/// For a raw generic constructor reference like `LinkedHashSet::new` or `TemporaryPair::new`,
/// allocate fresh inference variables in `inf_ctx` for `csym`'s class type parameters, constrain
/// them from the constructor's formal parameters against `formal_desc`'s parameter types, and
/// return `C<UndetVar(fresh_1), ...>` so `C<fresh> <: R` infers the diamond type arguments from
/// both parameter types and `R`'s upper bounds (JLS §18.2.1.3)!
fn instantiate_raw_ctor_ref_type(
    ctx: &mut CompilerContext<'_>,
    csym: SymId,
    ctor_sym: Option<SymId>,
    formal_desc: TypeId,
    inf_ctx: &mut InferenceContext,
) -> TypeId {
    ctx.complete(csym);
    let decl_ty = ctx.syms[csym].ty;
    let formals = types::type_args(ctx, decl_ty);
    if formals.is_empty() {
        return decl_ty;
    }
    let mut fresh_tvars = Vec::with_capacity(formals.len());
    for &f in &formals {
        let name = ctx.types[f]
            .tsym
            .map_or(ctx.names.empty, |s| ctx.syms[s].name);
        let tv_sym = ctx.syms.alloc(SymData {
            kind: Kind::Typ,
            flags: flags::SYNTHETIC,
            name,
            owner: Some(csym),
            ty: ctx.symtab.no_type,
            erasure_field: None,
            completer: Completer::None,
            metadata: SymbolMetadata::default(),
            detail: SymKind::TypeVariable,
        });
        let tv = ctx.types.alloc(TypeData {
            tag: TypeTag::TypeVar,
            tsym: Some(tv_sym),
            metadata: TypeMetadata::default(),
            kind: TypeKind::TypeVar {
                bound: Some(ctx.symtab.object_type),
                lower: ctx.symtab.bot_type,
            },
        });
        ctx.syms[tv_sym].ty = tv;
        fresh_tvars.push(tv);
    }
    // Copy declared upper bounds (substituting formals -> fresh_tvars)
    for (&f, &ftv) in formals.iter().zip(fresh_tvars.iter()) {
        let ub = types::upper_bound(ctx, f);
        let sub_ub = types::subst(ctx, ub, &formals, &fresh_tvars);
        if let TypeKind::TypeVar { ref mut bound, .. } = ctx.types[ftv].kind {
            *bound = Some(sub_ub);
        }
    }
    let mut fresh_undets = Vec::with_capacity(fresh_tvars.len());
    for &ftv in &fresh_tvars {
        fresh_undets.push(inf_ctx.add_var(ctx, ftv));
    }

    // Constrain `fresh_tvars` against the functional interface descriptor's parameter types via
    // the resolved constructor's formal parameters (e.g. `TemporaryPair(A, B)` vs `(A, B) -> R`).
    if let Some(ctor) = ctor_sym
        && ctx.syms[ctor].kind == Kind::Mth
    {
        let raw_ctor_ty = ctx.syms[ctor].ty;
        let (ctor_mt, extra_from, extra_to) = match ctx.types[raw_ctor_ty].kind.clone() {
            TypeKind::ForAll { tvars, qtype } => {
                let extra_tvars = types::new_instances(ctx, &tvars);
                let mut extra_undets = Vec::with_capacity(extra_tvars.len());
                for &etv in &extra_tvars {
                    extra_undets.push(inf_ctx.add_var(ctx, etv));
                }
                (qtype, tvars, extra_undets)
            }
            _ => (raw_ctor_ty, Vec::new(), Vec::new()),
        };
        let mut ctor_params = types::subst_list(
            ctx,
            &types::param_types(ctx, ctor_mt),
            &formals,
            &fresh_undets,
        );
        if !extra_from.is_empty() {
            ctor_params = types::subst_list(ctx, &ctor_params, &extra_from, &extra_to);
        }
        let desc_params = types::param_types(ctx, formal_desc);
        let f_params: &[TypeId] = if desc_params.len() == ctor_params.len() + 1
            && (ctx.syms[csym].flags & flags::STATIC) == 0
            && types::enclosing_type(ctx, decl_ty) != ctx.symtab.no_type
        {
            &desc_params[1..]
        } else {
            &desc_params
        };
        let is_varargs = (ctx.syms[ctor].flags & flags::VARARGS) != 0 && !ctor_params.is_empty();
        if f_params.len() == ctor_params.len() {
            for (&fp, &cp) in f_params.iter().zip(ctor_params.iter()) {
                let mut warn = false;
                let _ =
                    infer::check_structural_invocation_arg(ctx, fp, cp, true, inf_ctx, &mut warn);
            }
        } else if is_varargs && f_params.len() + 1 >= ctor_params.len() {
            let fixed = ctor_params.len() - 1;
            for (&fp, &cp) in f_params[..fixed].iter().zip(ctor_params[..fixed].iter()) {
                let mut warn = false;
                let _ =
                    infer::check_structural_invocation_arg(ctx, fp, cp, true, inf_ctx, &mut warn);
            }
            if let Some(va_elem) = types::elemtype(ctx, ctor_params[fixed]) {
                for &fp in &f_params[fixed..] {
                    let mut warn = false;
                    let _ = infer::check_structural_invocation_arg(
                        ctx, fp, va_elem, true, inf_ctx, &mut warn,
                    );
                }
            }
        }
    }

    let outer = types::enclosing_type(ctx, decl_ty);
    ctx.types.alloc_class(outer, fresh_undets, csym)
}

/// Collect the types of all result expressions of a lambda body `body` (JLS §15.27.2 / §18.2.1),
/// descending through parens, conditionals, switch expressions, and block `return` statements
/// (without entering nested lambdas or local/anonymous classes).
fn collect_lambda_return_expr_types(ctx: &CompilerContext<'_>, body: TreeId) -> Vec<TypeId> {
    let mut out = Vec::new();
    fn collect_expr(ctx: &CompilerContext<'_>, id: TreeId, out: &mut Vec<TypeId>) {
        let inner = tree_info::skip_parens(&ctx.trees, id);
        match &ctx.trees[inner].kind {
            TreeKind::Conditional {
                truepart,
                falsepart,
                ..
            } => {
                // Only split conditional branches when the conditional itself is a reference
                // conditional (not numeric/boolean primitive conditional).
                let is_prim = ctx.trees[inner]
                    .ty
                    .is_some_and(|t| types::is_primitive(ctx, t));
                if is_prim {
                    if let Some(t) = ctx.trees[inner].ty {
                        out.push(t);
                    }
                } else {
                    collect_expr(ctx, *truepart, out);
                    collect_expr(ctx, *falsepart, out);
                }
            }
            TreeKind::SwitchExpression { cases, .. } => {
                for &c in cases {
                    if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
                        for &s in stats {
                            if let TreeKind::Yield { value, .. } = ctx.trees[s].kind {
                                collect_expr(ctx, value, out);
                            }
                        }
                    }
                }
            }
            _ => {
                if let Some(t) = ctx.trees[inner].ty {
                    out.push(t);
                }
            }
        }
    }

    fn collect_block(ctx: &CompilerContext<'_>, id: TreeId, out: &mut Vec<TypeId>) {
        match &ctx.trees[id].kind {
            TreeKind::Return { expr: Some(e) } => collect_expr(ctx, *e, out),
            TreeKind::Lambda { .. } | TreeKind::ClassDecl { .. } => {}
            TreeKind::Block { stats, .. } => {
                for &s in stats {
                    collect_block(ctx, s, out);
                }
            }
            TreeKind::If {
                thenpart, elsepart, ..
            } => {
                collect_block(ctx, *thenpart, out);
                if let Some(ep) = elsepart {
                    collect_block(ctx, *ep, out);
                }
            }
            TreeKind::WhileLoop { body, .. }
            | TreeKind::DoWhileLoop { body, .. }
            | TreeKind::ForLoop { body, .. }
            | TreeKind::EnhancedForLoop { body, .. }
            | TreeKind::LabeledStatement { body, .. }
            | TreeKind::Synchronized { body, .. } => collect_block(ctx, *body, out),
            TreeKind::Try {
                body,
                catchers,
                finalizer,
                ..
            } => {
                collect_block(ctx, *body, out);
                for &c in catchers {
                    if let TreeKind::Catch { body: cb, .. } = ctx.trees[c].kind {
                        collect_block(ctx, cb, out);
                    }
                }
                if let Some(fin) = finalizer {
                    collect_block(ctx, *fin, out);
                }
            }
            TreeKind::Switch { cases, .. } => {
                for &c in cases {
                    if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
                        for &s in stats {
                            collect_block(ctx, s, out);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if matches!(ctx.trees[body].kind, TreeKind::Block { .. }) {
        collect_block(ctx, body, &mut out);
    } else {
        collect_expr(ctx, body, &mut out);
    }
    out
}

/// Collect uncaught checked exception types thrown by a lambda body (JLS §18.2.5).
fn collect_lambda_thrown_types(ctx: &mut CompilerContext<'_>, body: TreeId) -> Vec<TypeId> {
    fn add_if_checked_uncaught(
        ctx: &mut CompilerContext<'_>,
        ex: TypeId,
        caught: &[TypeId],
        out: &mut Vec<TypeId>,
    ) {
        if ctx.types[ex].tag == TypeTag::Error || !is_checked_exception(ctx, ex) {
            return;
        }
        if caught.iter().any(|&c| types::is_subtype(ctx, ex, c)) {
            return;
        }
        if !out.contains(&ex) {
            out.push(ex);
        }
    }

    fn catch_param_reassigned(ctx: &CompilerContext<'_>, id: TreeId, psym: SymId) -> bool {
        match &ctx.trees[id].kind {
            TreeKind::Assign { lhs, rhs } | TreeKind::AssignOp { lhs, rhs, .. } => {
                let l = tree_info::skip_parens(&ctx.trees, *lhs);
                matches!(ctx.trees[l].kind, TreeKind::Ident { sym: Some(s), .. } if s == psym)
                    || catch_param_reassigned(ctx, *rhs, psym)
            }
            TreeKind::Block { stats, .. } => {
                stats.iter().any(|&s| catch_param_reassigned(ctx, s, psym))
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                catch_param_reassigned(ctx, *cond, psym)
                    || catch_param_reassigned(ctx, *thenpart, psym)
                    || elsepart.is_some_and(|e| catch_param_reassigned(ctx, e, psym))
            }
            TreeKind::Exec { expr }
            | TreeKind::Parens { expr }
            | TreeKind::Return { expr: Some(expr) }
            | TreeKind::Throw { expr } => catch_param_reassigned(ctx, *expr, psym),
            _ => false,
        }
    }

    let mut out = Vec::new();
    fn walk(
        ctx: &mut CompilerContext<'_>,
        id: TreeId,
        caught: &[TypeId],
        precise: &[(SymId, Vec<TypeId>)],
        out: &mut Vec<TypeId>,
    ) {
        match ctx.trees[id].kind.clone() {
            TreeKind::Lambda { .. } | TreeKind::ClassDecl { .. } => {}
            TreeKind::Throw { expr } => {
                walk(ctx, expr, caught, precise, out);
                let inner = tree_info::skip_parens(&ctx.trees, expr);
                if let TreeKind::Ident { sym: Some(s), .. } = ctx.trees[inner].kind
                    && let Some((_, exs)) = precise.iter().rev().find(|(ps, _)| *ps == s)
                {
                    for &ex in exs {
                        add_if_checked_uncaught(ctx, ex, caught, out);
                    }
                    return;
                }
                if let Some(ty) = ctx.trees[expr].ty {
                    add_if_checked_uncaught(ctx, ty, caught, out);
                }
            }
            TreeKind::Apply { meth, args, .. } => {
                walk(ctx, meth, caught, precise, out);
                for a in args {
                    walk(ctx, a, caught, precise, out);
                }
                if let Some(mt) = ctx.trees[meth].ty {
                    for th in types::thrown_types(ctx, mt) {
                        add_if_checked_uncaught(ctx, th, caught, out);
                    }
                }
            }
            TreeKind::NewClass {
                encl,
                args,
                constructor_type,
                ..
            } => {
                if let Some(e) = encl {
                    walk(ctx, e, caught, precise, out);
                }
                for a in args {
                    walk(ctx, a, caught, precise, out);
                }
                if let Some(mt) = constructor_type {
                    for th in types::thrown_types(ctx, mt) {
                        add_if_checked_uncaught(ctx, th, caught, out);
                    }
                }
            }
            TreeKind::Block { stats, .. } => {
                for s in stats {
                    walk(ctx, s, caught, precise, out);
                }
            }
            TreeKind::Exec { expr }
            | TreeKind::Parens { expr }
            | TreeKind::Return { expr: Some(expr) }
            | TreeKind::Yield { value: expr, .. }
            | TreeKind::TypeCast { expr, .. }
            | TreeKind::Unary { arg: expr, .. } => walk(ctx, expr, caught, precise, out),
            TreeKind::VarDecl {
                init: Some(init), ..
            } => walk(ctx, init, caught, precise, out),
            TreeKind::Assign { lhs, rhs }
            | TreeKind::AssignOp { lhs, rhs, .. }
            | TreeKind::Binary { lhs, rhs, .. } => {
                walk(ctx, lhs, caught, precise, out);
                walk(ctx, rhs, caught, precise, out);
            }
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => {
                walk(ctx, cond, caught, precise, out);
                walk(ctx, thenpart, caught, precise, out);
                if let Some(ep) = elsepart {
                    walk(ctx, ep, caught, precise, out);
                }
            }
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                ..
            } => {
                walk(ctx, cond, caught, precise, out);
                walk(ctx, truepart, caught, precise, out);
                walk(ctx, falsepart, caught, precise, out);
            }
            TreeKind::WhileLoop { cond, body } | TreeKind::DoWhileLoop { body, cond } => {
                walk(ctx, cond, caught, precise, out);
                walk(ctx, body, caught, precise, out);
            }
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => {
                for i in init {
                    walk(ctx, i, caught, precise, out);
                }
                if let Some(c) = cond {
                    walk(ctx, c, caught, precise, out);
                }
                for s in step {
                    walk(ctx, s, caught, precise, out);
                }
                walk(ctx, body, caught, precise, out);
            }
            TreeKind::EnhancedForLoop { expr, body, .. } => {
                walk(ctx, expr, caught, precise, out);
                walk(ctx, body, caught, precise, out);
            }
            TreeKind::LabeledStatement { body, .. } | TreeKind::Synchronized { body, .. } => {
                walk(ctx, body, caught, precise, out);
            }
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                ..
            } => {
                let mut inner_caught = caught.to_vec();
                let mut catch_types: Vec<Vec<TypeId>> = Vec::with_capacity(catchers.len());
                for &c in &catchers {
                    let mut alts = Vec::new();
                    if let TreeKind::Catch { param, .. } = ctx.trees[c].kind
                        && let Some(pty) = ctx.trees[param].ty
                    {
                        if let TypeKind::Class(cl) = &ctx.types[pty].kind
                            && cl.is_union
                        {
                            alts.extend_from_slice(&cl.alternatives);
                        } else {
                            alts.push(pty);
                        }
                    }
                    inner_caught.extend_from_slice(&alts);
                    catch_types.push(alts);
                }
                // Collect checked exceptions thrown by the try block itself for JLS §11.2.2 precise rethrow
                let mut try_thrown = Vec::new();
                for &r in &resources {
                    walk(ctx, r, &[], precise, &mut try_thrown);
                }
                walk(ctx, body, &[], precise, &mut try_thrown);
                for &ex in &try_thrown {
                    add_if_checked_uncaught(ctx, ex, &inner_caught, out);
                }
                let mut prev_caught: Vec<TypeId> = Vec::new();
                for (c, c_alts) in catchers.into_iter().zip(catch_types) {
                    if let TreeKind::Catch { param, body: cb } = ctx.trees[c].kind {
                        let mut next_precise = precise.to_vec();
                        if let TreeKind::VarDecl {
                            sym: Some(psym), ..
                        } = ctx.trees[param].kind
                            && !catch_param_reassigned(ctx, cb, psym)
                        {
                            let rethrown: Vec<TypeId> = try_thrown
                                .iter()
                                .copied()
                                .filter(|&ex| {
                                    c_alts.iter().any(|&ca| types::is_subtype(ctx, ex, ca))
                                        && !prev_caught
                                            .iter()
                                            .any(|&pc| types::is_subtype(ctx, ex, pc))
                                })
                                .collect();
                            next_precise.push((psym, rethrown));
                        }
                        walk(ctx, cb, caught, &next_precise, out);
                    }
                    prev_caught.extend_from_slice(&c_alts);
                }
                if let Some(fin) = finalizer {
                    walk(ctx, fin, caught, precise, out);
                }
            }
            TreeKind::Switch {
                selector, cases, ..
            }
            | TreeKind::SwitchExpression {
                selector, cases, ..
            } => {
                walk(ctx, selector, caught, precise, out);
                for c in cases {
                    if let TreeKind::Case { stats, .. } = ctx.trees[c].kind.clone() {
                        for s in stats {
                            walk(ctx, s, caught, precise, out);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    walk(ctx, body, &[], &[], &mut out);
    out
}

fn is_checked_exception(ctx: &mut CompilerContext<'_>, ty: TypeId) -> bool {
    let rt = ctx.symtab.runtime_exception_type;
    let err = ctx.symtab.error_type;
    !types::is_subtype(ctx, ty, rt) && !types::is_subtype(ctx, ty, err)
}

/// Add lower bounds on thrown inference variables `thrown_vars` for every checked exception in
/// `actual_thrown` not already covered by a concrete type in `formal_thrown` (JLS §18.2.5).
fn incorporate_thrown_constraints(
    ctx: &mut CompilerContext<'_>,
    actual_thrown: &[TypeId],
    formal_thrown: &[TypeId],
    thrown_vars: &[TypeId],
    inf_ctx: &mut InferenceContext,
) {
    let concrete_thrown: Vec<TypeId> = formal_thrown
        .iter()
        .copied()
        .filter(|&th| !thrown_vars.iter().any(|&v| types::contains(ctx, th, v)))
        .collect();
    for &ex in actual_thrown {
        if !is_checked_exception(ctx, ex) {
            continue;
        }
        if concrete_thrown
            .iter()
            .any(|&c| types::is_subtype(ctx, ex, c))
        {
            continue;
        }
        for &tv in thrown_vars {
            if let Some(u) = inf_ctx.undet_for(tv) {
                inf_ctx.add_bound(ctx, u, InferenceBound::Lower, ex);
            }
        }
    }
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
    collect_input_vars(ctx, tree, None, formal_ty, inf_ctx, &rest, &mut inputs);
    inputs
}

/// Environment-aware `stuck_policy_input_vars` that distinguishes exact vs inexact method references.
fn stuck_policy_input_vars_in_env(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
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
    collect_input_vars(ctx, tree, Some(env), formal_ty, inf_ctx, &rest, &mut inputs);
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

fn is_stuck_in_env(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    formal_ty: TypeId,
    inf_ctx: &InferenceContext,
) -> bool {
    !stuck_policy_input_vars_in_env(ctx, tree, env, formal_ty, inf_ctx).is_empty()
}

/// Compute the unsolved output inference variables (`depVars`) that a deferred expression can
/// constrain once attributed (used to build the stuck-node dependency graph in `pick_deferred_node`).
fn deferred_output_vars(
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
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    let inst_formal = inf_ctx.as_inst_type(ctx, formal_ty);
    let mut out = Vec::new();
    match ctx.trees[inner].kind {
        TreeKind::Lambda { .. } | TreeKind::MemberReference { .. } => {
            if rest.contains(&inst_formal) {
                push_unique(&mut out, inst_formal);
            } else if let Some(desc) = types::find_descriptor_type(ctx, inst_formal) {
                let desc_ret = types::return_type(ctx, desc);
                let thrown = types::thrown_types(ctx, desc);
                for &v in &rest {
                    if types::contains(ctx, desc_ret, v)
                        || thrown.iter().any(|&th| types::contains(ctx, th, v))
                    {
                        push_unique(&mut out, v);
                    }
                }
            }
        }
        _ => {
            for &v in &rest {
                if types::contains(ctx, inst_formal, v) {
                    push_unique(&mut out, v);
                }
            }
        }
    }
    out
}

fn collect_input_vars(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: Option<EnvId>,
    formal_ty: TypeId,
    inf_ctx: &InferenceContext,
    rest: &[TypeId],
    out: &mut Vec<TypeId>,
) {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    let inst_formal = inf_ctx.as_inst_type(ctx, formal_ty);

    match ctx.trees[inner].kind.clone() {
        TreeKind::Lambda {
            param_kind, body, ..
        } => {
            // If target type itself is an unsolved inference variable, it is an input variable!
            if rest.contains(&inst_formal) {
                push_unique(out, inst_formal);
                return;
            }
            if let Some(desc) = types::find_descriptor_type(ctx, inst_formal) {
                if param_kind == LambdaParamKind::Implicit {
                    let params = types::param_types(ctx, desc);
                    for &v in rest {
                        if params.iter().any(|&p| types::contains(ctx, p, v)) {
                            push_unique(out, v);
                        }
                    }
                }
                // JLS §18.5.2.2: recursively collect input variables from lambda return
                // expressions (e.g. `s -> () -> {}` with target `Mapper<T, R>` depends on `R`
                // as an input variable for the inner lambda `() -> {}`).
                let ret = types::return_type(ctx, desc);
                if ctx.types[ret].tag != TypeTag::Void {
                    let mut ret_exprs = Vec::new();
                    collect_return_expr_trees(ctx, body, &mut ret_exprs);
                    for re in ret_exprs {
                        collect_input_vars(ctx, re, env, ret, inf_ctx, rest, out);
                    }
                }
            }
        }
        TreeKind::MemberReference { .. } => {
            if rest.contains(&inst_formal) {
                push_unique(out, inst_formal);
                return;
            }
            // Per JLS §15.13.1 / §18.5.2.2, an EXACT method reference has NO parameter input
            // variables (its compile-time declaration is uniquely known without solving param vars)!
            if let Some(e) = env
                && is_exact_method_reference(ctx, inner, e)
            {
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
            collect_input_vars(ctx, truepart, env, formal_ty, inf_ctx, rest, out);
            collect_input_vars(ctx, falsepart, env, formal_ty, inf_ctx, rest, out);
        }
        TreeKind::SwitchExpression { cases, .. } => {
            let mut yields = Vec::new();
            collect_switch_yield_exprs(ctx, &cases, &mut yields);
            for value in yields {
                collect_input_vars(ctx, value, env, formal_ty, inf_ctx, rest, out);
            }
        }
        _ => {}
    }
}

/// Determine whether a `TreeKind::MemberReference` is an **exact** method reference (JLS §15.13.1):
/// uniquely resolves to a single non-generic, non-varargs method/constructor without needing target
/// parameter types.
pub(crate) fn is_exact_method_reference(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    let TreeKind::MemberReference {
        mode,
        name,
        expr,
        typeargs,
        ..
    } = ctx.trees[inner].kind.clone()
    else {
        return false;
    };

    if mode == RefMode::New {
        let expr_inner = tree_info::skip_parens(&ctx.trees, expr);
        if matches!(ctx.trees[expr_inner].kind, TreeKind::TypeArray { .. }) {
            return true;
        }
        // Speculatively attribute receiver type
        let cloned = clone_tree(ctx, expr);
        ctx.log.push_deferred();
        let recv_ty = attr::attrib_type(ctx, cloned, env);
        let diags = ctx.log.pop_deferred();
        if has_error_diag(&diags)
            || ctx.types[recv_ty].tag != TypeTag::Class
            || types::is_raw(ctx, recv_ty)
        {
            return false;
        }
        let Some(csym) = ctx.types[recv_ty].tsym else {
            return false;
        };
        ctx.complete(csym);
        let scope = match &ctx.syms[csym].detail {
            SymKind::Class(c) => c.members_field,
            _ => None,
        };
        let Some(scope) = scope else {
            return false;
        };
        let ctors: Vec<SymId> = ctx
            .scopes
            .get_symbols_by_name(scope, ctx.names.init)
            .into_iter()
            .filter(|&s| ctx.syms[s].kind == Kind::Mth)
            .collect();
        if ctors.len() != 1 {
            return false;
        }
        let ctor = ctors[0];
        let cf = ctx.syms[ctor].flags;
        (cf & flags::VARARGS) == 0
            && !matches!(ctx.types[ctx.syms[ctor].ty].kind, TypeKind::ForAll { .. })
    } else {
        // `RefMode::Invoke`: try attributing receiver as a type name first (`Type::method`,
        // using `KindSelector::TYP`), then fall back to expression attribution (`expr::method`)!
        let mut recv_ty = ctx.symtab.err_type;
        let expr_inner = tree_info::skip_parens(&ctx.trees, expr);
        if matches!(
            ctx.trees[expr_inner].kind,
            TreeKind::Ident { .. }
                | TreeKind::Select { .. }
                | TreeKind::TypeApply { .. }
                | TreeKind::AnnotatedType { .. }
        ) {
            let cloned_ty = clone_tree(ctx, expr);
            ctx.log.push_deferred();
            let candidate = attr::attrib_type(ctx, cloned_ty, env);
            let ty_diags = ctx.log.pop_deferred();
            if !has_error_diag(&ty_diags) && ctx.types[candidate].tag == TypeTag::Class {
                recv_ty = candidate;
            }
        }
        if ctx.types[recv_ty].tag != TypeTag::Class {
            let cloned = clone_tree(ctx, expr);
            let mut spec_info = ctx.envs[env].info.clone();
            spec_info.is_speculative = true;
            spec_info.scope = ctx.scopes.dup(spec_info.scope);
            let spec_env = ctx.envs.dup(env, cloned, spec_info);
            ctx.log.push_deferred();
            let candidate = attr::attrib_expr_with_pt(ctx, cloned, spec_env, ctx.symtab.no_type);
            let diags = ctx.log.pop_deferred();
            if has_error_diag(&diags) || ctx.types[candidate].tag != TypeTag::Class {
                return false;
            }
            recv_ty = candidate;
        }
        if types::is_raw(ctx, recv_ty) {
            return false;
        }
        // Collect distinct (non-overridden) methods with `name` on `recv_ty`
        let all_members = types::members_closure_symbols(ctx, recv_ty, false);
        let mut found: Vec<SymId> = Vec::new();
        for sym in all_members {
            if ctx.syms[sym].kind != Kind::Mth || ctx.syms[sym].name != name {
                continue;
            }
            if (ctx.syms[sym].flags & flags::SYNTHETIC) != 0 {
                continue;
            }
            let mt = types::member_type(ctx, recv_ty, sym);
            let already_overridden = found.iter().any(|&prev| {
                let prev_mt = types::member_type(ctx, recv_ty, prev);
                types::override_equivalent(ctx, prev_mt, mt)
            });
            if !already_overridden {
                found.push(sym);
                if found.len() > 1 {
                    return false;
                }
            }
        }
        let Some(&msym) = found.first() else {
            return false;
        };
        let mf = ctx.syms[msym].flags;
        if (mf & flags::VARARGS) != 0 {
            return false;
        }
        if matches!(ctx.types[ctx.syms[msym].ty].kind, TypeKind::ForAll { .. }) {
            // Generic method is exact only if explicit type arguments were supplied
            typeargs.as_ref().is_some_and(|v| !v.is_empty())
        } else {
            true
        }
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
///
/// Note: `attr.rs` handles `TreeKind::Apply` explicitly for poly conditionals (via
/// `is_poly_apply_speculative`), while cast expressions (`JLS §15.16` / `Attr.visitTypeCast`) must
/// NOT propagate the cast type as a target type into method invocations like `(T) foo(x)`.
pub(crate) fn is_poly_expression(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    match &ctx.trees[inner].kind {
        TreeKind::Lambda { .. } | TreeKind::MemberReference { .. } => true,
        TreeKind::NewClass { clazz, .. } => is_diamond(ctx, *clazz),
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
/// Collect all `yield <expr>` expressions belonging to a `SwitchExpression` (descending into
/// blocks, conditionals, loops, try/catch, etc., without entering nested switch expressions,
/// lambdas, or local/anonymous classes).
fn collect_switch_yield_exprs(ctx: &CompilerContext<'_>, cases: &[TreeId], out: &mut Vec<TreeId>) {
    fn walk_stmt(ctx: &CompilerContext<'_>, id: TreeId, out: &mut Vec<TreeId>) {
        match &ctx.trees[id].kind {
            TreeKind::Yield { value, .. } => out.push(*value),
            TreeKind::SwitchExpression { .. }
            | TreeKind::Lambda { .. }
            | TreeKind::ClassDecl { .. } => {}
            TreeKind::Block { stats, .. } => {
                for &s in stats {
                    walk_stmt(ctx, s, out);
                }
            }
            TreeKind::If {
                thenpart, elsepart, ..
            } => {
                walk_stmt(ctx, *thenpart, out);
                if let Some(ep) = elsepart {
                    walk_stmt(ctx, *ep, out);
                }
            }
            TreeKind::WhileLoop { body, .. }
            | TreeKind::DoWhileLoop { body, .. }
            | TreeKind::ForLoop { body, .. }
            | TreeKind::EnhancedForLoop { body, .. }
            | TreeKind::LabeledStatement { body, .. }
            | TreeKind::Synchronized { body, .. }
            | TreeKind::Catch { body, .. } => walk_stmt(ctx, *body, out),
            TreeKind::Try {
                body,
                catchers,
                finalizer,
                ..
            } => {
                walk_stmt(ctx, *body, out);
                for &c in catchers {
                    walk_stmt(ctx, c, out);
                }
                if let Some(fin) = finalizer {
                    walk_stmt(ctx, *fin, out);
                }
            }
            TreeKind::Switch { cases, .. } => {
                for &c in cases {
                    if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
                        for &s in stats {
                            walk_stmt(ctx, s, out);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    for &c in cases {
        if let TreeKind::Case { stats, .. } = &ctx.trees[c].kind {
            for &s in stats {
                walk_stmt(ctx, s, out);
            }
        }
    }
}

pub(crate) fn is_pertinent_to_applicability(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let inner = tree_info::skip_parens(&ctx.trees, tree);
    match &ctx.trees[inner].kind {
        TreeKind::Lambda {
            param_kind, body, ..
        } => {
            if *param_kind != LambdaParamKind::Explicit {
                return false;
            }
            let mut rets = Vec::new();
            collect_return_expr_trees(ctx, *body, &mut rets);
            rets.iter()
                .all(|&re| is_pertinent_to_applicability(ctx, re))
        }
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
            let mut yields = Vec::new();
            collect_switch_yield_exprs(ctx, cases, &mut yields);
            yields
                .iter()
                .all(|&v| is_pertinent_to_applicability(ctx, v))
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
    let (ty, _cloned, diags) = attrib_speculative_with_tree(ctx, tree, env, pt);
    (ty, diags)
}

/// Like `attrib_speculative`, also returning the attributed cloned `TreeId` so callers can inspect
/// resolved `referent_type`, lambda return expressions, and thrown types without mutating the real AST.
pub(crate) fn attrib_speculative_with_tree(
    ctx: &mut CompilerContext<'_>,
    tree: TreeId,
    env: EnvId,
    pt: TypeId,
) -> (TypeId, TreeId, Vec<Diagnostic>) {
    let cloned = clone_tree(ctx, tree);
    let mut spec_info = ctx.envs[env].info.clone();
    spec_info.is_speculative = true;
    spec_info.scope = ctx.scopes.dup(spec_info.scope);
    let spec_env = ctx.envs.dup(env, cloned, spec_info);

    ctx.log.push_deferred();
    let ty = attr::attrib_expr_with_pt(ctx, cloned, spec_env, pt);
    let diags = ctx.log.pop_deferred();

    (ty, cloned, diags)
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
        let inner = tree_info::skip_parens(&ctx.trees, arg);
        let should_defer = match &ctx.trees[inner].kind {
            TreeKind::Apply { typeargs, args, .. } => {
                if args.iter().any(|&a| is_deferred_arg(ctx, a)) {
                    true
                } else if typeargs.is_empty() {
                    is_poly_apply_speculative(ctx, arg, env)
                } else {
                    false
                }
            }
            _ => is_deferred_arg(ctx, arg),
        };
        if should_defer {
            let def_ty = make_deferred_type(ctx, arg);
            self.standalone_cache.insert(arg, def_ty);
            return def_ty;
        }
        let ty = attr::attrib_expr(ctx, arg, env);
        self.standalone_cache.insert(arg, ty);
        ty
    }
}

fn collect_return_expr_trees(ctx: &CompilerContext<'_>, tree: TreeId, out: &mut Vec<TreeId>) {
    match &ctx.trees[tree].kind {
        TreeKind::Block { stats, .. } => {
            for &s in stats {
                collect_return_expr_trees_in_stat(ctx, s, out);
            }
        }
        _ => out.push(tree),
    }
}

fn collect_return_expr_trees_in_stat(
    ctx: &CompilerContext<'_>,
    tree: TreeId,
    out: &mut Vec<TreeId>,
) {
    match &ctx.trees[tree].kind {
        TreeKind::Return { expr: Some(e) } => out.push(*e),
        TreeKind::Lambda { .. } | TreeKind::ClassDecl { .. } => {}
        TreeKind::Block { stats, .. } => {
            for &s in stats {
                collect_return_expr_trees_in_stat(ctx, s, out);
            }
        }
        TreeKind::If {
            thenpart, elsepart, ..
        } => {
            collect_return_expr_trees_in_stat(ctx, *thenpart, out);
            if let Some(ep) = elsepart {
                collect_return_expr_trees_in_stat(ctx, *ep, out);
            }
        }
        TreeKind::WhileLoop { body, .. }
        | TreeKind::DoWhileLoop { body, .. }
        | TreeKind::ForLoop { body, .. }
        | TreeKind::EnhancedForLoop { body, .. }
        | TreeKind::LabeledStatement { body, .. }
        | TreeKind::Synchronized { body, .. } => {
            collect_return_expr_trees_in_stat(ctx, *body, out);
        }
        TreeKind::Try {
            body,
            catchers,
            finalizer,
            ..
        } => {
            collect_return_expr_trees_in_stat(ctx, *body, out);
            for &c in catchers {
                if let TreeKind::Catch { body: cb, .. } = ctx.trees[c].kind {
                    collect_return_expr_trees_in_stat(ctx, cb, out);
                }
            }
            if let Some(fin) = finalizer {
                collect_return_expr_trees_in_stat(ctx, *fin, out);
            }
        }
        _ => {}
    }
}

/// Probe speculatively whether a bare `Apply` argument (with no explicit type arguments and no
/// poly sub-arguments) resolves to a poly generic method whose return type depends on one of its
/// own method type parameters (`JLS §15.12` / `ArgumentAttr.ResolvedMethodType`).
///
/// Standalone calls (like `read()` or `n.get(0)`) return `false` so they are attributed eagerly
/// as normal arguments, preserving exact error reporting and capture types!
pub(crate) fn is_poly_apply_speculative(
    ctx: &mut CompilerContext<'_>,
    arg: TreeId,
    env: EnvId,
) -> bool {
    let can_cache = ctx.envs[env].info.speculative_implicit_lambda_depth == 0;
    let canon = ctx.canonical_tree(arg);
    if can_cache && let Some(&cached) = ctx.poly_apply_cache.get(&canon) {
        return cached;
    }
    let cloned = clone_tree(ctx, arg);
    let mut info = ctx.envs[env].info.clone();
    info.is_speculative = true;
    let spec_env = ctx.envs.dup(env, cloned, info);
    ctx.log.push_deferred();
    let _ = attr::attrib_expr(ctx, cloned, spec_env);
    let _ = ctx.log.pop_deferred();

    let inner = tree_info::skip_parens(&ctx.trees, cloned);
    let TreeKind::Apply { meth, .. } = ctx.trees[inner].kind else {
        return false;
    };
    let Some(msym) = tree_info::symbol_for(&ctx.trees, meth) else {
        return false;
    };
    let is_poly_method = |ctx: &CompilerContext<'_>, s: SymId| -> bool {
        if ctx.syms[s].kind != Kind::Mth {
            return false;
        }
        let mty = ctx.syms[s].ty;
        if let TypeKind::ForAll { ref tvars, qtype } = ctx.types[mty].kind
            && !tvars.is_empty()
        {
            let ret = types::return_type(ctx, qtype);
            return tvars.iter().any(|&tv| types::contains(ctx, ret, tv));
        }
        false
    };
    let res = if is_poly_method(ctx, msym) {
        true
    } else if ctx.syms[msym].kind == Kind::Ambiguous
        && let SymKind::ResolveError(ref err) = ctx.syms[msym].detail
    {
        err.candidates.iter().any(|&c| is_poly_method(ctx, c))
    } else {
        false
    };
    if can_cache {
        ctx.poly_apply_cache.insert(canon, res);
    }
    res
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
        // JLS §15.28.1 / `DeferredAttr.deferredChecker`: a switch expression in an invocation
        // context is always a poly expression so it receives the parameter's target type.
        TreeKind::SwitchExpression { .. } => true,
        _ => false,
    }
}

/// Returns true if `tree` contains a target-dependent poly expression (diamond `new Foo<>()`,
/// lambda, or method reference) whose standalone attribution without target type would lose
/// outer inference constraints.
fn has_target_dependent_poly(ctx: &CompilerContext<'_>, tree: TreeId) -> bool {
    let mut stack = vec![tree];
    let mut visited = 0usize;
    while let Some(cur) = stack.pop() {
        visited += 1;
        if visited > 1024 {
            return true;
        }
        let inner = tree_info::skip_parens(&ctx.trees, cur);
        match &ctx.trees[inner].kind {
            TreeKind::Lambda { .. } | TreeKind::MemberReference { .. } => return true,
            TreeKind::NewClass { clazz, args, .. } => {
                if is_diamond(ctx, *clazz) {
                    return true;
                }
                stack.extend(args.iter().copied());
            }
            TreeKind::Apply { args, .. } => {
                stack.extend(args.iter().copied());
            }
            TreeKind::Conditional {
                truepart,
                falsepart,
                ..
            } => {
                stack.push(*truepart);
                stack.push(*falsepart);
            }
            TreeKind::SwitchExpression { cases, .. } => {
                let mut yields = Vec::new();
                collect_switch_yield_exprs(ctx, cases, &mut yields);
                stack.extend(yields);
            }
            _ => {}
        }
    }
    false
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

/// Deep-clone an AST subtree iteratively in `ctx.trees` (O(1) call stack) so speculative
/// attribution can freely populate `ty`, `sym`, `constructor`, `targets`, etc. without mutating
/// the original AST.
#[expect(
    clippy::too_many_lines,
    reason = "exhaustive iterative clone across all TreeKind variants"
)]
pub(crate) fn clone_tree(ctx: &mut CompilerContext<'_>, root: TreeId) -> TreeId {
    fn schedule(
        ctx: &mut CompilerContext<'_>,
        worklist: &mut Vec<(TreeId, TreeId)>,
        id: TreeId,
    ) -> TreeId {
        let pos = ctx.trees[id].pos;
        let end_pos = ctx.trees[id].end_pos;
        let new_id = ctx.trees.alloc(TreeNode {
            pos,
            end_pos,
            ty: None,
            kind: TreeKind::Skip,
        });
        let orig = ctx.canonical_tree(id);
        ctx.cloned_from.insert(new_id, orig);
        worklist.push((id, new_id));
        new_id
    }
    fn schedule_vec(
        ctx: &mut CompilerContext<'_>,
        worklist: &mut Vec<(TreeId, TreeId)>,
        ids: &[TreeId],
    ) -> Vec<TreeId> {
        ids.iter().map(|&id| schedule(ctx, worklist, id)).collect()
    }
    fn schedule_opt(
        ctx: &mut CompilerContext<'_>,
        worklist: &mut Vec<(TreeId, TreeId)>,
        opt: Option<TreeId>,
    ) -> Option<TreeId> {
        opt.map(|id| schedule(ctx, worklist, id))
    }

    let mut worklist = Vec::new();
    let root_clone = schedule(ctx, &mut worklist, root);
    let wl = &mut worklist;

    while let Some((id, dst)) = wl.pop() {
        let kind = ctx.trees[id].kind.clone();
        let new_kind = match kind {
            TreeKind::CompilationUnit {
                source_index,
                defs,
                packge,
                named_import_scope,
                star_import_scope,
                module_import_scope,
                modle,
                toplevel_scope,
            } => TreeKind::CompilationUnit {
                source_index,
                defs: schedule_vec(ctx, wl, &defs),
                packge,
                named_import_scope,
                star_import_scope,
                module_import_scope,
                modle,
                toplevel_scope,
            },
            TreeKind::PackageDecl {
                annotations,
                pid,
                packge,
            } => TreeKind::PackageDecl {
                annotations: schedule_vec(ctx, wl, &annotations),
                pid: schedule(ctx, wl, pid),
                packge,
            },
            TreeKind::Import {
                qualid,
                static_import,
                is_module,
            } => TreeKind::Import {
                qualid: schedule(ctx, wl, qualid),
                static_import,
                is_module,
            },
            TreeKind::Modifiers { flags, annotations } => TreeKind::Modifiers {
                flags,
                annotations: schedule_vec(ctx, wl, &annotations),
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
                mods: schedule(ctx, wl, mods),
                name,
                typarams: schedule_vec(ctx, wl, &typarams),
                extending: schedule_opt(ctx, wl, extending),
                implementing: schedule_vec(ctx, wl, &implementing),
                permitting: schedule_vec(ctx, wl, &permitting),
                defs: schedule_vec(ctx, wl, &defs),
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
                mods: schedule(ctx, wl, mods),
                name,
                restype: schedule_opt(ctx, wl, restype),
                typarams: schedule_vec(ctx, wl, &typarams),
                recvparam: schedule_opt(ctx, wl, recvparam),
                params: schedule_vec(ctx, wl, &params),
                thrown: schedule_vec(ctx, wl, &thrown),
                body: schedule_opt(ctx, wl, body),
                default_value: schedule_opt(ctx, wl, default_value),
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
                mods: schedule(ctx, wl, mods),
                name,
                nameexpr: schedule_opt(ctx, wl, nameexpr),
                vartype: schedule_opt(ctx, wl, vartype),
                init: schedule_opt(ctx, wl, init),
                sym: None,
            },
            TreeKind::Skip => TreeKind::Skip,
            TreeKind::Block {
                flags,
                stats,
                endpos,
            } => TreeKind::Block {
                flags,
                stats: schedule_vec(ctx, wl, &stats),
                endpos,
            },
            TreeKind::DoWhileLoop { body, cond } => TreeKind::DoWhileLoop {
                body: schedule(ctx, wl, body),
                cond: schedule(ctx, wl, cond),
            },
            TreeKind::WhileLoop { cond, body } => TreeKind::WhileLoop {
                cond: schedule(ctx, wl, cond),
                body: schedule(ctx, wl, body),
            },
            TreeKind::ForLoop {
                init,
                cond,
                step,
                body,
            } => TreeKind::ForLoop {
                init: schedule_vec(ctx, wl, &init),
                cond: schedule_opt(ctx, wl, cond),
                step: schedule_vec(ctx, wl, &step),
                body: schedule(ctx, wl, body),
            },
            TreeKind::EnhancedForLoop { var, expr, body } => TreeKind::EnhancedForLoop {
                var: schedule(ctx, wl, var),
                expr: schedule(ctx, wl, expr),
                body: schedule(ctx, wl, body),
            },
            TreeKind::LabeledStatement { label, body } => TreeKind::LabeledStatement {
                label,
                body: schedule(ctx, wl, body),
            },
            TreeKind::Switch {
                selector,
                cases,
                has_total_pattern,
                pattern_switch,
            } => TreeKind::Switch {
                selector: schedule(ctx, wl, selector),
                cases: schedule_vec(ctx, wl, &cases),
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
                selector: schedule(ctx, wl, selector),
                cases: schedule_vec(ctx, wl, &cases),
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
                labels: schedule_vec(ctx, wl, &labels),
                guard: schedule_opt(ctx, wl, guard),
                stats: schedule_vec(ctx, wl, &stats),
                completes_normally,
            },
            TreeKind::DefaultCaseLabel => TreeKind::DefaultCaseLabel,
            TreeKind::ConstantCaseLabel { expr } => TreeKind::ConstantCaseLabel {
                expr: schedule(ctx, wl, expr),
            },
            TreeKind::PatternCaseLabel { pat } => TreeKind::PatternCaseLabel {
                pat: schedule(ctx, wl, pat),
            },
            TreeKind::Synchronized { lock, body } => TreeKind::Synchronized {
                lock: schedule(ctx, wl, lock),
                body: schedule(ctx, wl, body),
            },
            TreeKind::Try {
                resources,
                body,
                catchers,
                finalizer,
                finally_can_complete_normally,
            } => TreeKind::Try {
                resources: schedule_vec(ctx, wl, &resources),
                body: schedule(ctx, wl, body),
                catchers: schedule_vec(ctx, wl, &catchers),
                finalizer: schedule_opt(ctx, wl, finalizer),
                finally_can_complete_normally,
            },
            TreeKind::Catch { param, body } => TreeKind::Catch {
                param: schedule(ctx, wl, param),
                body: schedule(ctx, wl, body),
            },
            TreeKind::Conditional {
                cond,
                truepart,
                falsepart,
                poly_kind,
            } => TreeKind::Conditional {
                cond: schedule(ctx, wl, cond),
                truepart: schedule(ctx, wl, truepart),
                falsepart: schedule(ctx, wl, falsepart),
                poly_kind,
            },
            TreeKind::If {
                cond,
                thenpart,
                elsepart,
            } => TreeKind::If {
                cond: schedule(ctx, wl, cond),
                thenpart: schedule(ctx, wl, thenpart),
                elsepart: schedule_opt(ctx, wl, elsepart),
            },
            TreeKind::Exec { expr } => TreeKind::Exec {
                expr: schedule(ctx, wl, expr),
            },
            TreeKind::Break { label, .. } => TreeKind::Break {
                label,
                target: None,
            },
            TreeKind::Yield { value, .. } => TreeKind::Yield {
                value: schedule(ctx, wl, value),
                target: None,
            },
            TreeKind::Continue { label, .. } => TreeKind::Continue {
                label,
                target: None,
            },
            TreeKind::Return { expr } => TreeKind::Return {
                expr: schedule_opt(ctx, wl, expr),
            },
            TreeKind::Throw { expr } => TreeKind::Throw {
                expr: schedule(ctx, wl, expr),
            },
            TreeKind::Assert { cond, detail } => TreeKind::Assert {
                cond: schedule(ctx, wl, cond),
                detail: schedule_opt(ctx, wl, detail),
            },
            TreeKind::Apply {
                typeargs,
                meth,
                args,
                poly_kind,
                ..
            } => TreeKind::Apply {
                typeargs: schedule_vec(ctx, wl, &typeargs),
                meth: schedule(ctx, wl, meth),
                args: schedule_vec(ctx, wl, &args),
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
                encl: schedule_opt(ctx, wl, encl),
                typeargs: schedule_vec(ctx, wl, &typeargs),
                clazz: schedule(ctx, wl, clazz),
                args: schedule_vec(ctx, wl, &args),
                def: schedule_opt(ctx, wl, def),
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
                elemtype: schedule_opt(ctx, wl, elemtype),
                dims: schedule_vec(ctx, wl, &dims),
                annotations: schedule_vec(ctx, wl, &annotations),
                dim_annotations: dim_annotations
                    .iter()
                    .map(|v| schedule_vec(ctx, wl, v))
                    .collect(),
                elems: elems.map(|v| schedule_vec(ctx, wl, &v)),
            },
            TreeKind::Lambda {
                params,
                body,
                param_kind,
                can_complete_normally,
                poly_kind,
                ..
            } => TreeKind::Lambda {
                params: schedule_vec(ctx, wl, &params),
                body: schedule(ctx, wl, body),
                param_kind,
                can_complete_normally,
                targets: Vec::new(),
                poly_kind,
            },
            TreeKind::Parens { expr } => TreeKind::Parens {
                expr: schedule(ctx, wl, expr),
            },
            TreeKind::Assign { lhs, rhs } => TreeKind::Assign {
                lhs: schedule(ctx, wl, lhs),
                rhs: schedule(ctx, wl, rhs),
            },
            TreeKind::AssignOp { op, lhs, rhs, .. } => TreeKind::AssignOp {
                op,
                lhs: schedule(ctx, wl, lhs),
                rhs: schedule(ctx, wl, rhs),
                operator: None,
            },
            TreeKind::Unary { op, arg, .. } => TreeKind::Unary {
                op,
                arg: schedule(ctx, wl, arg),
                operator: None,
            },
            TreeKind::Binary { op, lhs, rhs, .. } => TreeKind::Binary {
                op,
                lhs: schedule(ctx, wl, lhs),
                rhs: schedule(ctx, wl, rhs),
                operator: None,
            },
            TreeKind::TypeCast { clazz, expr } => TreeKind::TypeCast {
                clazz: schedule(ctx, wl, clazz),
                expr: schedule(ctx, wl, expr),
            },
            TreeKind::InstanceOf { expr, pattern } => TreeKind::InstanceOf {
                expr: schedule(ctx, wl, expr),
                pattern: schedule(ctx, wl, pattern),
            },
            TreeKind::AnyPattern => TreeKind::AnyPattern,
            TreeKind::BindingPattern { var } => TreeKind::BindingPattern {
                var: schedule(ctx, wl, var),
            },
            TreeKind::RecordPattern {
                deconstructor,
                nested,
                ..
            } => TreeKind::RecordPattern {
                deconstructor: schedule(ctx, wl, deconstructor),
                nested: schedule_vec(ctx, wl, &nested),
                record: None,
                full_component_types: Vec::new(),
            },
            TreeKind::Indexed { indexed, index } => TreeKind::Indexed {
                indexed: schedule(ctx, wl, indexed),
                index: schedule(ctx, wl, index),
            },
            TreeKind::Select { selected, name, .. } => TreeKind::Select {
                selected: schedule(ctx, wl, selected),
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
                expr: schedule(ctx, wl, expr),
                typeargs: typeargs.map(|v| schedule_vec(ctx, wl, &v)),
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
                elemtype: schedule(ctx, wl, elemtype),
            },
            TreeKind::TypeApply { clazz, arguments } => TreeKind::TypeApply {
                clazz: schedule(ctx, wl, clazz),
                arguments: schedule_vec(ctx, wl, &arguments),
            },
            TreeKind::TypeUnion { alternatives } => TreeKind::TypeUnion {
                alternatives: schedule_vec(ctx, wl, &alternatives),
            },
            TreeKind::TypeIntersection { bounds } => TreeKind::TypeIntersection {
                bounds: schedule_vec(ctx, wl, &bounds),
            },
            TreeKind::TypeParameter {
                name,
                bounds,
                annotations,
            } => TreeKind::TypeParameter {
                name,
                bounds: schedule_vec(ctx, wl, &bounds),
                annotations: schedule_vec(ctx, wl, &annotations),
            },
            TreeKind::Wildcard { kind, inner } => TreeKind::Wildcard {
                kind,
                inner: schedule_opt(ctx, wl, inner),
            },
            TreeKind::Annotation {
                annotation_type,
                args,
                is_type_annotation,
            } => TreeKind::Annotation {
                annotation_type: schedule(ctx, wl, annotation_type),
                args: schedule_vec(ctx, wl, &args),
                is_type_annotation,
            },
            TreeKind::AnnotatedType {
                annotations,
                underlying_type,
            } => TreeKind::AnnotatedType {
                annotations: schedule_vec(ctx, wl, &annotations),
                underlying_type: schedule(ctx, wl, underlying_type),
            },
            TreeKind::ModuleDecl {
                mods,
                is_open,
                qualid,
                directives,
                sym,
            } => TreeKind::ModuleDecl {
                mods: schedule(ctx, wl, mods),
                is_open,
                qualid: schedule(ctx, wl, qualid),
                directives: schedule_vec(ctx, wl, &directives),
                sym,
            },
            TreeKind::Exports {
                qualid,
                module_names,
            } => TreeKind::Exports {
                qualid: schedule(ctx, wl, qualid),
                module_names: module_names.map(|v| schedule_vec(ctx, wl, &v)),
            },
            TreeKind::Opens {
                qualid,
                module_names,
            } => TreeKind::Opens {
                qualid: schedule(ctx, wl, qualid),
                module_names: module_names.map(|v| schedule_vec(ctx, wl, &v)),
            },
            TreeKind::Provides {
                service_name,
                impl_names,
            } => TreeKind::Provides {
                service_name: schedule(ctx, wl, service_name),
                impl_names: schedule_vec(ctx, wl, &impl_names),
            },
            TreeKind::Requires {
                is_transitive,
                is_static_phase,
                module_name,
            } => TreeKind::Requires {
                is_transitive,
                is_static_phase,
                module_name: schedule(ctx, wl, module_name),
            },
            TreeKind::Uses { qualid } => TreeKind::Uses {
                qualid: schedule(ctx, wl, qualid),
            },
            TreeKind::LetExpr { defs, expr } => TreeKind::LetExpr {
                defs: schedule_vec(ctx, wl, &defs),
                expr: schedule(ctx, wl, expr),
            },
            TreeKind::Erroneous { errs } => TreeKind::Erroneous {
                errs: schedule_vec(ctx, wl, &errs),
            },
        };
        ctx.trees[dst].kind = new_kind;
    }

    root_clone
}
