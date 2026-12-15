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

//! Relocate Code type annotations along with the instructions they describe.
//! Instruction and handler numbers are independent. A slot and the end
//! of its scope identify a variable across appended fragments.

use std::collections::HashMap;

use super::{Code, FrameHint, Insn, frame::Flow, types::Ty};
use crate::{Pool, Result, TypeAnnotation, TypeTarget as Target, annotations::Position, count};

#[derive(Clone, Debug, Default)]
pub(super) struct Sites {
    // Annotate.TypeAnnotate scans expressions on the method. TypeAnnotations
    // later appends annotations from variable symbols in declaration order.
    instructions: Vec<(usize, TypeAnnotation)>,
    variables: Vec<(Location, TypeAnnotation)>,
    open: Vec<usize>,
    positions: HashMap<usize, std::ops::Range<usize>>,
    method: Vec<TypeAnnotation>,
}

impl Sites {
    pub(super) fn relocate(&mut self, offset: impl Fn(usize) -> usize) {
        for (pc, _) in &mut self.instructions {
            *pc = offset(*pc);
        }
        for (location, _) in &mut self.variables {
            if let Location::Scope { start, end } = location {
                *start = offset(*start);
                *end = end.map(&offset);
            }
        }
    }

    pub(super) fn local_slots(&mut self) -> impl Iterator<Item = (usize, &mut u16)> {
        self.variables
            .iter_mut()
            .filter_map(|(location, t)| match (location, &mut t.target) {
                (Location::Scope { start, .. }, Target::Local(slot) | Target::Resource(slot)) => {
                    Some((*start, slot))
                }
                _ => None,
            })
    }
}

#[derive(Debug, Clone, Copy)]
enum Location {
    Handler(usize),
    Scope { start: usize, end: Option<usize> },
}

impl Code {
    /// Record the expression's identity as well as the current instruction.
    /// A later synthetic cast can share the expression's source position.
    pub fn annotate_at(&mut self, source: usize, types: Vec<TypeAnnotation>) {
        if types.is_empty() {
            return;
        }
        let sites = self.sites.get_or_insert_with(Box::default);
        let start = sites.instructions.len();
        sites
            .instructions
            .extend(types.into_iter().map(|t| (self.insns.len(), t)));
        sites
            .positions
            .insert(source, start..sites.instructions.len());
    }

    /// Gen.setTypeAnnotationPositions updates all annotations at the
    /// original expression when Gen visits the cast introduced by `TransTypes`.
    pub fn update_annotation_position(&mut self, source: usize) {
        if let Some(sites) = &mut self.sites
            && let Some(range) = sites.positions.remove(&source)
        {
            for (pc, _) in &mut sites.instructions[range] {
                *pc = self.insns.len();
            }
        }
    }

    /// Attach type uses to the next instruction, upcoming catch alternatives,
    /// or a local's slot. The slot's lifetime begins after its first store.
    pub fn annotate(&mut self, types: Vec<TypeAnnotation>) {
        if types.is_empty() {
            return;
        }
        let sites = self.sites.get_or_insert_with(Box::default);
        for t in types {
            match t.target {
                Target::Local(_) | Target::Resource(_) => {
                    sites.open.push(sites.variables.len());
                    sites.variables.push((
                        Location::Scope {
                            start: self.insns.len(),
                            end: None,
                        },
                        t,
                    ));
                }
                // ClassWriter.writeTypeAnnotations partitions by target.
                // A non-local target from the body belongs to method_info.
                Target::Superclass => sites.method.push(t),
                Target::Catch(i) => sites
                    .variables
                    .push((Location::Handler(self.catches.len().saturating_add(i)), t)),
                Target::New
                | Target::InstanceOf
                | Target::ConstructorReference
                | Target::MethodReference
                | Target::ConstructorReferenceArgument(_)
                | Target::MethodReferenceArgument(_)
                | Target::Cast(_)
                | Target::ConstructorArgument(_)
                | Target::MethodArgument(_) => sites.instructions.push((self.insns.len(), t)),
                _ => {
                    self.invalid = true;
                    return;
                }
            }
        }
    }

    pub(crate) fn append_method_types(&mut self, types: &mut Vec<TypeAnnotation>) {
        if let Some(sites) = &mut self.sites {
            types.append(&mut sites.method);
        }
    }

    /// Close the same lifetime for stack maps and type annotations.
    /// Unclosed ranges extend to the end of the method. Only a local with
    /// a live range in the last generated block fixes the current offset.
    pub fn end_locals(&mut self, slots: std::ops::Range<u16>, initialized: bool) {
        if slots.is_empty() {
            return;
        }
        if initialized {
            self.resolve_pending();
        }
        let limit = self.insns.len();
        self.hints
            .extend(slots.clone().map(|slot| FrameHint::LocalEnd(limit, slot)));
        if let Some(sites) = self.sites.as_mut() {
            while let Some(i) = sites.open.pop_if(|i| {
                matches!(sites.variables[*i].1.target, Target::Local(slot) | Target::Resource(slot) if slots.contains(&slot))
            }) {
                if let Location::Scope { end, .. } = &mut sites.variables[i].0 {
                    *end = Some(limit);
                }
            }
        }
    }

    pub(super) fn append_sites(&mut self, mut other: Sites) {
        other.relocate(|i| i + self.insns.len());
        for (loc, _) in &mut other.variables {
            if let Location::Handler(i) = loc {
                *i = i.saturating_add(self.catches.len());
            }
        }
        let sites = self.sites.get_or_insert_with(Box::default);
        let base = sites.instructions.len();
        sites.positions.extend(
            other
                .positions
                .into_iter()
                .map(|(source, r)| (source, base + r.start..base + r.end)),
        );
        let base = sites.variables.len();
        sites.open.extend(other.open.into_iter().map(|i| base + i));
        sites.instructions.append(&mut other.instructions);
        sites.variables.append(&mut other.variables);
        sites.method.append(&mut other.method);
    }

    /// Within a basic block, a store initializes its slot until the next
    /// frame. At a join only the initialized slots of the merged frame carry
    /// over. Each store and live frame entry takes one binary search
    /// among the releases for its slot.
    fn ranges(
        &self,
        locals: &mut HashMap<(usize, usize), Ranges>,
        flow: &Flow<'_>,
        offsets: &[u16],
    ) {
        let mut extend = |slot, pc, start, end: u16| {
            let limit = flow.scope_end(slot, pc, self.insns.len());
            if let Some(ranges) = locals.get_mut(&(slot, limit)) {
                ranges.extend(start, end.min(offsets[limit]));
            }
        };
        let mut frames = flow
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, f)| f.as_ref().map(|frame| (i, frame)))
            .peekable();
        for (i, insn) in self.insns.iter().enumerate() {
            if let Some((_, frame)) = frames.next_if(|(pc, _)| *pc == i) {
                let end = offsets[frames.peek().map_or(self.insns.len(), |&(pc, _)| pc)];
                for (slot, ty) in frame.locals.iter().enumerate() {
                    if *ty != Ty::Top {
                        extend(slot, i, offsets[i], end);
                    }
                }
            }
            if let Insn::Store(_, slot) = insn
                && flow.live[i]
            {
                let end = offsets[frames.peek().map_or(self.insns.len(), |&(pc, _)| pc)];
                extend(usize::from(*slot), i, offsets[i + 1], end);
            }
        }
    }
}

enum Resolved {
    Instruction(u16),
    Handler(u16),
    Local(usize, usize),
}

pub(super) struct CodeAnnotations {
    entries: Vec<(Resolved, TypeAnnotation)>,
    locals: HashMap<(usize, usize), Ranges>,
}

impl CodeAnnotations {
    pub(super) fn write(&self, out: &mut Vec<u8>, pool: &mut Pool) -> Result<u16> {
        let entries = self.entries.iter().map(|(site, annotation)| {
            let position = match *site {
                Resolved::Instruction(pc) => Position::Instruction(pc),
                Resolved::Handler(index) => Position::Handler(index),
                Resolved::Local(slot, end) => Position::Ranges(&self.locals[&(slot, end)].spans),
            };
            (annotation, position)
        });
        crate::annotations::write_types(out, pool, &entries)
    }
}

impl Sites {
    pub(super) fn resolve(
        self,
        code: &Code,
        flow: &Flow<'_>,
        offsets: &[u16],
    ) -> Result<CodeAnnotations> {
        let mut locals = HashMap::new();
        for (location, t) in &self.variables {
            if let (Location::Scope { end, .. }, Target::Local(slot) | Target::Resource(slot)) =
                (location, t.target)
            {
                locals
                    .entry((usize::from(slot), end.unwrap_or(code.insns.len())))
                    .or_default();
            }
        }
        if !locals.is_empty() {
            code.ranges(&mut locals, flow, offsets);
        }
        let mut exceptions = vec![None; code.catches.len()];
        let mut next = 0;
        for handler in &flow.handlers {
            if offsets[handler.start] != offsets[handler.end] {
                exceptions[handler.source] = Some(count(next, "too many catch annotations")?);
                next += 1;
            }
        }
        let mut result = Vec::with_capacity(self.instructions.len() + self.variables.len());
        for (i, t) in self.instructions {
            let next = offsets.get(i + 1).ok_or("missing annotated instruction")?;
            if offsets[i] != *next {
                result.push((Resolved::Instruction(offsets[i]), t));
            }
        }
        for (location, t) in self.variables {
            let pos = match location {
                Location::Handler(i) => {
                    let Some(index) = exceptions.get(i).ok_or("missing annotated catch")? else {
                        continue;
                    };
                    Resolved::Handler(*index)
                }
                Location::Scope { start, end } => {
                    let end = end.unwrap_or(code.insns.len());
                    // Two consecutive scopes can end at the same instruction.
                    if start >= end {
                        continue;
                    }
                    let (Target::Local(slot) | Target::Resource(slot)) = t.target else {
                        return Err("invalid local variable annotation".into());
                    };
                    let slot = usize::from(slot);
                    let ranges = &locals[&(slot, end)].spans;
                    if ranges.is_empty() {
                        continue;
                    }
                    Resolved::Local(slot, end)
                }
            };
            result.push((pos, t));
        }
        Ok(CodeAnnotations {
            entries: result,
            locals,
        })
    }
}

#[derive(Default)]
struct Ranges {
    spans: Vec<(u16, u16)>,
}

impl Ranges {
    fn extend(&mut self, start: u16, end: u16) {
        if start >= end {
            return;
        }
        if let Some((_, prev)) = self.spans.last_mut()
            && *prev >= start
        {
            *prev = end;
        } else {
            self.spans.push((start, end));
        }
    }
}
