/*
 * Copyright (c) 1999, 2025, Oracle and/or its affiliates. All rights reserved.
 * DO NOT ALTER OR REMOVE COPYRIGHT NOTICES OR THIS FILE HEADER.
 *
 * This code is free software; you can redistribute it and/or modify it
 * under the terms of the GNU General Public License version 2 only, as
 * published by the Free Software Foundation.  Oracle designates this
 * particular file as subject to the "Classpath" exception as provided
 * by Oracle in the LICENSE file that accompanied this code.
 *
 * This code is distributed in the hope that it will be useful, but WITHOUT
 * ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or
 * FITNESS FOR A PARTICULAR PURPOSE.  See the GNU General Public License
 * version 2 for more details (a copy is included in the LICENSE file that
 * accompanied this code).
 *
 * You should have received a copy of the GNU General Public License version
 * 2 along with this work; if not, write to the Free Software Foundation,
 * Inc., 51 Franklin St, Fifth Floor, Boston, MA 02110-1301 USA.
 *
 * Please contact Oracle, 500 Oracle Parkway, Redwood Shores, CA 94065 USA
 * or visit www.oracle.com if you need additional information or have any
 * questions.
 */
// Modified for Jolt on 2026-12-12. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Least upper bounds of reference types (JLS §4.10.4).
use crate::{Node, Required, Result, symbols::Symbols, types::Ty, unsupported};
use jolt_classfile::{Kind, access};
use std::collections::{HashMap, HashSet};

impl Symbols<'_> {
    /// A repeated lower bound in method inference and the arms of a
    /// standalone conditional both require a common reference type.
    pub(crate) fn join_reference(&mut self, left: &Ty, right: &Ty, at: Node<'_>) -> Result<Ty> {
        self.join(left, right, at, 0, Some(&mut 16))
    }

    /// Erased operand joins need only the first bound. Avoid inferring
    /// type arguments and introducing synthetic captures during emission.
    pub(crate) fn frame_join(&mut self, left: &Ty, right: &Ty, at: Node<'_>) -> Result<Ty> {
        self.join(&left.erasure(), &right.erasure(), at, 0, None)
    }

    fn join(
        &mut self,
        left: &Ty,
        right: &Ty,
        at: Node<'_>,
        depth: u8,
        budget: Option<&mut u8>,
    ) -> Result<Ty> {
        if self.widening(left, right, at, false)? {
            return Ok(right.clone());
        }
        if self.widening(right, left, at, false)? {
            return Ok(left.clone());
        }
        if let (Ty::Array(x), Ty::Array(y)) = (left, right)
            && x.kind() == Kind::Ref
            && y.kind() == Kind::Ref
        {
            return Ok(Ty::Array(Box::new(self.join(x, y, at, depth, budget)?)));
        }

        // Compute the minimal erased candidates before projecting any
        // arguments. Every ancestor of a common candidate is also common,
        // so removing direct parents once eliminates all nonminimal ones.
        let mut common = self.ancestors(left, at)?;
        let other = self.ancestors(right, at)?;
        common.retain(|name| other.contains(name));
        let mut parents = HashSet::new();
        for name in &common {
            let c = self.get(name, at)?;
            parents.extend(c.super_name.iter().chain(&c.interfaces).cloned());
        }
        let mut candidates = vec![];
        for name in common {
            if !parents.contains(&name) {
                let c = self.get(&name, at)?;
                candidates.push((c.access & access::INTERFACE != 0, name));
            }
        }
        if candidates.is_empty() {
            return Err(unsupported(at, "no common reference type"));
        }
        let Some(budget) = budget else {
            // Code.State.commonSuperClass uses the erasure of the LUB.
            // Prefer the class bound, otherwise use javac closure order.
            let mut ranks = HashMap::new();
            let (_, name) = candidates
                .into_iter()
                .min_by_key(|(interface, name)| {
                    (
                        *interface,
                        std::cmp::Reverse(self.rank(name, at, &mut ranks)),
                        name.replace(['/', '$'], "."),
                    )
                })
                .expect("nonempty common bounds");
            return Ok(Ty::Class(name));
        };
        // The class bound, if present, is the erasure. Keep the order of
        // interface bounds deterministic across operands and compilations.
        candidates.sort_unstable();
        let mut bounds = Vec::with_capacity(candidates.len());
        for (_, name) in candidates {
            let bound = self.common_parameterization(left, right, &name, at, depth, budget)?;
            bounds.push(bound);
        }
        Ok(self.intersection(bounds))
    }

    /// Types.rank is the longest supertype path to Object. Visit each
    /// reachable declaration at most twice, even for a binary cycle.
    pub(crate) fn rank(
        &mut self,
        name: &str,
        at: Node<'_>,
        ranks: &mut HashMap<String, usize>,
    ) -> usize {
        let mut pending = vec![(name.to_owned(), false)];
        while let Some((ty, finish)) = pending.pop() {
            if !finish && ranks.contains_key(&ty) {
                continue;
            }
            let Ok(class) = self.get(&ty, at) else {
                continue;
            };
            let parents = class.super_name.iter().chain(&class.interfaces);
            if finish {
                let rank = parents
                    .filter_map(|p| ranks.get(p))
                    .max()
                    .map_or(0, |r| r + 1);
                ranks.insert(ty, rank);
            } else {
                ranks.insert(ty.clone(), 0);
                pending.push((ty, true));
                pending.extend(parents.map(|parent| (parent.clone(), false)));
            }
        }
        ranks.get(name).copied().unwrap_or_default()
    }

    fn ancestors(&mut self, ty: &Ty, at: Node<'_>) -> Result<HashSet<String>> {
        let mut pending = if let Some(bounds) = self.read_bounds(ty) {
            bounds
                .iter()
                .map(|t| t.class_name().at(at).map(str::to_owned))
                .collect::<Result<Vec<_>>>()?
        } else if matches!(ty, Ty::Array(_)) {
            vec!["java/lang/Cloneable".into(), "java/io/Serializable".into()]
        } else {
            vec![ty.class_name().at(at)?.to_owned()]
        };
        let mut seen = HashSet::new();
        while let Some(name) = pending.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if seen.len() > 4096 {
                return Err(unsupported(at, "common type hierarchy too large"));
            }
            let class = self.get(&name, at)?;
            pending.extend(class.super_name.iter().chain(&class.interfaces).cloned());
        }
        Ok(seen)
    }

    fn common_parameterization(
        &mut self,
        left: &Ty,
        right: &Ty,
        name: &str,
        at: Node<'_>,
        depth: u8,
        budget: &mut u8,
    ) -> Result<Ty> {
        if !self
            .get(name, at)?
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
        {
            return Ok(Ty::Class(name.into()));
        }
        let a = self.supertype_arguments(left, name, at)?;
        let b = self.supertype_arguments(right, name, at)?;
        if a.is_empty() || b.is_empty() {
            return Ok(Ty::Class(name.into()));
        }
        // lcta(A, B) = ? extends lub(A, B). F-bounds can feed the
        // same pair back through Comparable<Self>. Widen to ? beyond
        // two nested projections or sixteen branches per source join.
        let mut args = Vec::with_capacity(a.len());
        for (x, y) in a.into_iter().zip(b) {
            let argument = if x == y {
                x
            } else if depth >= 2 || *budget == 0 {
                Ty::Wildcard
            } else {
                *budget -= 1;
                let upper =
                    self.join(&x.read_type(), &y.read_type(), at, depth + 1, Some(budget))?;
                if matches!(&upper, Ty::Class(name) if name == "java/lang/Object") {
                    Ty::Wildcard
                } else {
                    Ty::Extends(Box::new(upper))
                }
            };
            args.push(argument);
        }
        Ok(Ty::Applied(name.into(), args))
    }
}
