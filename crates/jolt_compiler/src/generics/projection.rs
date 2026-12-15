/*
 * Copyright (c) 2003, 2024, Oracle and/or its affiliates. All rights reserved.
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
// Modified for Jolt on 2026-12-13. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Types.TypeProjection (JLS §4.10.5). Captures belong to a use of a
//! generic type. Inferred declarations must not retain those identities.
use super::{Node, Required, Result, Symbols, Ty, unsupported};

impl Symbols<'_> {
    /// Types.cvarUpperBound. A method check sees the upper bound of
    /// a captured argument, keeping any captures inside that bound.
    pub(crate) fn capture_upper(&mut self, ty: &Ty) -> Option<Ty> {
        let Ty::Variable(name, _) = ty else {
            return None;
        };
        self.captures.wildcard(name)?;
        // Follow direct aliases. expand_aliases already rejects cyclic
        // variable bounds. A parameterized upper bound ends this walk.
        let mut upper = ty.clone();
        while let Ty::Variable(ref id, ref erasure) = upper
            && self.captures.wildcard(id).is_some()
        {
            upper = match self.read_bounds(&upper) {
                Some(bounds) => self.intersection(bounds.to_vec()),
                None => Ty::Class(erasure.clone()),
            };
        }
        Some(upper)
    }

    /// Check.checkLocalVarType and Attr.visitRecordPattern both project
    /// the attributed member type, after substituting a captured receiver.
    pub(crate) fn upward(&mut self, ty: Ty, at: Node<'_>) -> Result<Ty> {
        if self.captures.wildcards.is_empty() {
            return Ok(ty);
        }
        let mut projection = Projection {
            symbols: self,
            at,
            seen: vec![],
            remaining: 65_536,
        };
        if !projection.contains_capture(&ty, 0)? {
            return Ok(ty);
        }
        projection.project(ty, Direction::Up, 0)?.at(at)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Direction {
    Up,
    Down,
}

struct Projection<'a, 's, 'db> {
    symbols: &'a mut Symbols<'db>,
    at: Node<'s>,
    seen: Vec<crate::types::TypeVar>,
    remaining: usize,
}

impl Projection<'_, '_, '_> {
    // Bound traversal of both the original type and the expansion of
    // recursive bounds. A bound can repeat the same parameter many times.
    fn visit(&mut self, depth: usize) -> Result<usize> {
        if depth >= 64 || self.remaining == 0 {
            return Err(unsupported(self.at, "type projection limit exceeded"));
        }
        self.remaining -= 1;
        Ok(depth + 1)
    }

    fn contains_capture(&mut self, ty: &Ty, depth: usize) -> Result<bool> {
        let depth = self.visit(depth)?;
        let mut ty = ty;
        while let Ty::Array(elem) = ty {
            ty = elem;
        }
        match ty {
            Ty::Variable(name, _) if self.symbols.captures.wildcard(name).is_some() => {
                return Ok(true);
            }
            Ty::Extends(t) | Ty::Super(t) => return self.contains_capture(t, depth),
            Ty::Inner(_, t) if self.contains_capture(&t.owner, depth)? => return Ok(true),
            _ => (),
        }
        let intersection = self.symbols.intersection_bounds(ty);
        for arg in intersection.as_deref().unwrap_or_else(|| ty.arguments()) {
            if self.contains_capture(arg, depth)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // None denotes an undefined downward projection. Visit a captured
    // variable's bound with the variable marked until that branch returns.
    fn project(&mut self, ty: Ty, dir: Direction, depth: usize) -> Result<Option<Ty>> {
        let depth = self.visit(depth)?;
        let result = match ty {
            Ty::Variable(ref name, _) if self.symbols.captures.wildcard(name).is_some() => {
                if self.seen.contains(name) {
                    return Ok((dir == Direction::Up).then(|| Ty::Class("java/lang/Object".into())));
                }
                let bound = match dir {
                    Direction::Down => self.symbols.captures.lower_bound(name).cloned(),
                    Direction::Up => self.symbols.capture_upper(&ty),
                };
                let Some(bound) = bound else { return Ok(None) };
                self.seen.push(name.clone());
                let result = self.project(bound, dir, depth);
                self.seen.pop();
                return result;
            }
            Ty::Variable(..) => {
                let Some(bounds) = self.symbols.intersection_bounds(&ty) else {
                    return Ok(Some(ty));
                };
                let mut result = Vec::with_capacity(bounds.len());
                for bound in bounds.iter() {
                    let Some(t) = self.project(bound.clone(), dir, depth)? else {
                        return Ok(None);
                    };
                    result.push(t);
                }
                self.symbols.intersection(result)
            }
            Ty::Array(elem) => {
                let mut rank = 1;
                let mut elem = *elem;
                while let Ty::Array(next) = elem {
                    rank += 1;
                    elem = *next;
                }
                let Some(elem) = self.project(elem, dir, depth)? else {
                    return Ok(None);
                };
                elem.array(rank, self.at)?
            }
            Ty::Applied(owner, args) => {
                let Some(args) = self.arguments(&owner, args, dir, depth)? else {
                    return Ok(None);
                };
                Ty::Applied(owner, args)
            }
            Ty::Inner(owner, mut inner) => {
                let Some(outer) = self.project(inner.owner, dir, depth)? else {
                    return Ok(None);
                };
                let Some(args) = self.arguments(&owner, inner.arguments, dir, depth)? else {
                    return Ok(None);
                };
                inner.owner = outer;
                inner.arguments = args;
                Ty::Inner(owner, inner)
            }
            _ => ty,
        };
        Ok(Some(result))
    }

    fn arguments(
        &mut self,
        owner: &str,
        mut args: Vec<Ty>,
        dir: Direction,
        depth: usize,
    ) -> Result<Option<Vec<Ty>>> {
        let mut declared = None;
        for (index, arg) in args.iter_mut().enumerate() {
            if !self.contains_capture(arg, depth)? {
                continue;
            }
            *arg = match std::mem::replace(arg, Ty::Wildcard) {
                Ty::Extends(bound) => {
                    let Some(t) = self.project(*bound, dir, depth)? else {
                        return Ok(None);
                    };
                    Ty::Extends(Box::new(t))
                }
                Ty::Super(bound) => {
                    let reverse = if dir == Direction::Up {
                        Direction::Down
                    } else {
                        Direction::Up
                    };
                    self.project(*bound, reverse, depth)?
                        .map_or(Ty::Wildcard, |t| Ty::Super(Box::new(t)))
                }
                _ if dir == Direction::Down => return Ok(None),
                t => {
                    if declared.is_none() {
                        declared = Some(self.symbols.independent_bounds(owner, self.at)?);
                    }
                    let bounds = declared.as_ref().and_then(|b| b.get(index)).at(self.at)?;
                    self.argument(t, bounds, depth)?
                }
            };
        }
        Ok(Some(args))
    }

    // A declared bound depending on another formal is represented by
    // an empty list. It cannot justify dropping the explicit upper bound.
    fn argument(&mut self, arg: Ty, declared: &[Ty], depth: usize) -> Result<Ty> {
        let upper = self
            .project(arg.clone(), Direction::Up, depth)?
            .at(self.at)?;
        if !matches!(&upper, Ty::Class(n) if n == "java/lang/Object") {
            for bound in declared {
                if self.symbols.is_subtype(bound, &upper, self.at)? {
                    return self.lower_argument(arg, depth);
                }
            }
            return Ok(Ty::Extends(Box::new(upper)));
        }
        self.lower_argument(arg, depth)
    }

    fn lower_argument(&mut self, arg: Ty, depth: usize) -> Result<Ty> {
        Ok(self
            .project(arg, Direction::Down, depth)?
            .map_or(Ty::Wildcard, |t| Ty::Super(Box::new(t))))
    }
}
