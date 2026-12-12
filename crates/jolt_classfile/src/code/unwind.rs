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

//! Expand Gen's finalizer calls in lexical order. Branch destinations in
//! the caller keep their identities. Only labels and locals introduced
//! by the finalizer get a fresh identity at each copy.

use super::{Catch, Code, Insn, Label};
use crate::Result;

impl Code {
    /// Start a region whose outgoing jumps can still name enclosing targets.
    /// Its parent's instructions are untouched when rewriting the region.
    #[must_use]
    pub fn region(&self) -> Self {
        Self {
            label_base: self.label_base + self.labels.len(),
            max_locals: self.max_locals,
            ..Self::new()
        }
    }

    /// Start a reusable block. Its local peak is relative to the point
    /// where the caller's live locals end.
    #[must_use]
    pub fn finalizer_region(&self, first: u16) -> Self {
        Self {
            max_locals: first,
            ..self.region()
        }
    }

    fn position(&self, label: Label) -> Option<usize> {
        self.labels
            .get(label.0.checked_sub(self.label_base)?)
            .copied()
            .flatten()
    }

    /// Code.newRegSegment reserves space beyond every local used so far,
    /// including the finalizer's temporaries at all earlier exits.
    ///
    /// # Errors
    /// Reject local slots outside the JVM range.
    pub fn finalizer_segment(&self, start: Label, first: u16, body: &Self) -> Result<u16> {
        let mut peak = self.max_locals.max(first);
        for op in &self.insns {
            if let Insn::Unwind {
                scope, first: site, ..
            } = op
                && *scope == start
            {
                peak = peak.max(
                    site.checked_add(body.max_locals.saturating_sub(first))
                        .ok_or("too many local variables")?,
                );
            }
        }
        Ok(peak)
    }

    /// Open a gap in this scope's handlers, through the end of the
    /// transfer. The saved first free slot follows any pending return.
    pub fn unwind(&mut self, scope: Label, resume: Label, first: u16) {
        self.insns.push(Insn::Unwind {
            scope,
            resume,
            first,
        });
    }

    /// Record a handler from Gen.genTry. Its entry frame exists even
    /// if compression later drops the corresponding table entry.
    pub fn gen_catch(&mut self, start: Label, end: Label, target: Label, exception: Option<&str>) {
        self.catches.push(Catch {
            registered: Some(self.insns.len()),
            start,
            end,
            target,
            exception: exception.map(str::to_owned),
        });
    }

    /// Gen.genCatch and the catch-all handler use the same gaps, with
    /// different end points. Empty intervals need no exception entry.
    pub fn protected_ranges(&mut self, start: Label, end: Label) -> Vec<(Label, Label)> {
        let (Some(begin), Some(stop)) = (self.position(start), self.position(end)) else {
            self.invalid = true;
            return Vec::new();
        };
        let mut cursor = begin;
        let mut from = start;
        let mut ranges = Vec::new();
        let mut endpoints = Vec::new();
        for pc in begin..stop {
            if let Insn::Unwind { scope, resume, .. } = self.insns[pc]
                && scope == start
            {
                // Gen enters a handler with the initial try state even
                // when the first exit leaves no protected instruction.
                // Keep this frame edge until the exception table is written.
                if cursor < pc || pc == begin {
                    let to = Label(self.label_base + self.labels.len() + endpoints.len());
                    endpoints.push(Some(pc));
                    ranges.push((from, to));
                }
                from = resume;
                let Some(next) = self.position(resume) else {
                    self.invalid = true;
                    return Vec::new();
                };
                cursor = next;
            }
        }
        // Gen.genTry compares bytecode offsets after curCP resolves all
        // pending branches. Neither scope ends nor a goto compacted into
        // its immediate successor (e.g. an empty constant if) count.
        if (cursor..stop).any(|pc| match self.insns[pc] {
            Insn::Resolve => false,
            Insn::Jump(None, target, _) => self.position(target) != Some(pc + 1),
            _ => true,
        }) {
            ranges.push((from, end));
        }
        self.labels.extend(endpoints);
        ranges
    }

    /// Replace this region's calls with copies of the checked block. A
    /// monitor or resource already emitted its own release at the gap.
    /// Nested regions expand inside out. The compiler limits lexical
    /// depth, and each level scans only its own region and emitted copies.
    ///
    /// # Errors
    /// Reject expansion past the JVM code or local variable limits.
    pub fn expand_finalizer(
        &mut self,
        start: Label,
        first: u16,
        body: &Self,
        completes: bool,
    ) -> Result<()> {
        let mut rewritten = self.region();
        let mut resume_at = 0;
        // Empty statements can have many scope boundaries but emit
        // no bytecode. Bound copied metadata separately from code size.
        let mut metadata_budget = 4_usize * 1024 * 1024;
        let metadata = body.hints.len() + body.labels.len() + body.catches.len() + body.lines.len();
        let mut offsets = Vec::with_capacity(self.insns.len() + 1);
        let mut lines = std::mem::take(&mut self.lines).into_iter().peekable();
        let mut hints = std::mem::take(&mut self.hints).into_iter().peekable();
        for (pc, op) in self.insns.drain(..).enumerate() {
            offsets.push(rewritten.insns.len());
            while let Some((_, line)) = lines.next_if(|&(i, _)| i == pc) {
                if pc >= resume_at {
                    rewritten.line(line);
                }
            }
            while hints.peek_mut().is_some_and(|h| *h.pc() == pc) {
                let mut hint = hints.next().ok_or("missing frame hint")?;
                *hint.pc() = rewritten.insns.len();
                rewritten.hints.push(hint);
            }
            if pc < resume_at {
                continue;
            }
            if let Insn::Unwind {
                scope,
                first: at,
                resume,
            } = op
                && scope == start
            {
                if rewritten.insns.len() + body.insns.len() > usize::from(u16::MAX) {
                    return Err("method code exceeds 65535 bytes".into());
                }
                // An abrupt finalizer replaces the pending transfer.
                // Gen marks the code dead up to the end of this gap.
                if !completes {
                    resume_at = resume
                        .0
                        .checked_sub(self.label_base)
                        .and_then(|i| self.labels.get(i))
                        .copied()
                        .flatten()
                        .ok_or("missing finalizer continuation")?;
                }
                metadata_budget = metadata_budget
                    .checked_sub(metadata)
                    .ok_or("finalizer expansion limit exceeded")?;
                let mut copy = body.clone();
                if at > first {
                    copy.insert_local(first, at - first)?;
                }
                // Gen.genFinalizer starts the gap with Code.curCP(),
                // even for a plain try/catch with an empty finalizer.
                rewritten.insns.push(Insn::Resolve);
                rewritten.append(copy);
            } else {
                rewritten.insns.push(op);
            }
        }
        offsets.push(rewritten.insns.len());
        for (_, line) in lines {
            rewritten.line(line);
        }
        for mut hint in hints {
            *hint.pc() = rewritten.insns.len();
            rewritten.hints.push(hint);
        }
        self.relocate(|i| offsets[i]);
        self.append(rewritten);
        Ok(())
    }
}
