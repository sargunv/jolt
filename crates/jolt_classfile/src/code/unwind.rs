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

use super::{Catch, Code, FrameHint, Insn, Invoke, Kind, Label, Op, PatternScope};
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
    pub fn scoped_region(&self, first: u16) -> Self {
        Self {
            max_locals: first,
            ..self.region()
        }
    }

    pub(super) fn position(&self, label: Label) -> Option<usize> {
        self.labels
            .get(label.0.checked_sub(self.label_base)?)
            .copied()
            .flatten()
    }

    /// Gen.genTry calls Code.newRegSegment immediately before storing
    /// the exception. The temporary's lifetime delimits the whole segment.
    pub fn store_exception(&mut self, slot: u16) {
        self.hints.push(FrameHint::Segment(self.insns.len()));
        self.store(Kind::Ref, slot);
    }

    /// Place catch-all and saved operand slots in bytecode order. A nested handler in a
    /// reusable block must see the peak left by *earlier copies* too. At
    /// each store, every previous slot either lies below the first free
    /// slot or has a `LocalEnd`, even for uninitialized or two-slot locals.
    ///
    /// Walk the emitted instructions and hints once. Only the lexical
    /// nesting of handlers and switches affects slot lookup.
    pub(super) fn assign_segments(&mut self, spills: &[Vec<Kind>]) -> Result<()> {
        struct Segment {
            base: u16,
            shift: u16,
            operands: Option<std::ops::Range<u16>>,
        }
        fn relocate(slot: u16, segments: &[Segment]) -> Result<u16> {
            let shift = segments
                .iter()
                .rev()
                .find(|segment| slot >= segment.base)
                .map_or(0, |segment| segment.shift);
            slot.checked_add(shift)
                .ok_or_else(|| "too many local variables".into())
        }

        if !self.has_spills && !self.catches.iter().any(|c| c.exception.is_none()) {
            return Ok(());
        }

        // Annotations retain source order across finalizer expansion.
        // Visit their slots in emission order without disturbing that order.
        let mut sites: Vec<_> = self
            .sites
            .iter_mut()
            .flat_map(|s| s.local_slots())
            .collect();
        sites.sort_unstable_by_key(|&(pc, _)| pc);
        let mut sites = sites.into_iter().peekable();
        let mut segments = Vec::new();
        let mut peak = 0;
        let mut hints = std::mem::take(&mut self.hints).into_iter().peekable();
        self.hints.reserve(hints.len());
        for pc in 0..=self.insns.len() {
            while hints.peek_mut().is_some_and(|h| *h.pc() == pc) {
                let mut hint = hints.next().ok_or("missing frame hint")?;
                match &mut hint {
                    FrameHint::Segment(_) => {
                        let Some(Insn::Store(Kind::Ref, first)) = self.insns.get(pc) else {
                            return Err("missing catch-all store".into());
                        };
                        let start = peak.max(relocate(*first, &segments)?);
                        segments.push(Segment {
                            base: *first,
                            shift: start - first,
                            operands: None,
                        });
                    }
                    FrameHint::Local(_, slot, _) => *slot = relocate(*slot, &segments)?,
                    FrameHint::LocalEnd(_, slot) => {
                        let last = segments
                            .last()
                            .is_some_and(|s| s.base == *slot && s.operands.is_none());
                        *slot = relocate(*slot, &segments)?;
                        peak = peak.max(slot.checked_add(1).ok_or("too many local variables")?);
                        if last {
                            segments.pop();
                        }
                    }
                    FrameHint::Entry(_) | FrameHint::Accessor(_) | FrameHint::Operand(..) => (),
                }
                self.hints.push(hint);
            }
            while let Some((_, slot)) = sites.next_if(|&(i, _)| i == pc) {
                *slot = relocate(*slot, &segments)?;
            }
            match self.insns.get_mut(pc) {
                Some(Insn::Spill(Some(first))) => {
                    let base = *first;
                    *first = relocate(base, &segments)?;
                    let mut end = *first;
                    for kind in spills.get(pc).into_iter().flatten() {
                        end = end
                            .checked_add(kind.width())
                            .ok_or("too many spill slots")?;
                    }
                    peak = peak.max(end);
                    segments.push(Segment {
                        base,
                        shift: end - base,
                        operands: Some(*first..end),
                    });
                }
                Some(Insn::SpillEnd) => {
                    let slots = segments
                        .pop()
                        .and_then(|s| s.operands)
                        .ok_or("unmatched spill end")?;
                    self.hints
                        .extend(slots.map(|slot| FrameHint::LocalEnd(pc, slot)));
                }
                Some(op) if !segments.is_empty() => {
                    if let Some(slot) = op.local_slot() {
                        *slot = relocate(*slot, &segments)?;
                    }
                }
                _ => (),
            }
        }
        if !segments.is_empty() || hints.next().is_some() {
            return Err("unterminated local segment".into());
        }
        self.reserve_locals(peak);
        Ok(())
    }

    /// Open a gap in this scope's handlers, through the end of the
    /// transfer. The saved first free slot follows any pending return.
    pub fn unwind(&mut self, scope: Label, resume: Label, first: u16) {
        self.insns.push(Insn::Unwind {
            scope,
            resume,
            first,
            enclosing_patterns: true,
        });
    }

    // Gen.unwind emits each copy under the exit's current pattern
    // configuration. A nested configuration only recognizes its own
    // accessor trees, excluding any from the enclosing finalizer.
    fn shadow_pattern_handler(&mut self, from: usize) {
        for op in &mut self.insns[from..] {
            if let Insn::Unwind {
                enclosing_patterns, ..
            } = op
            {
                *enclosing_patterns = false;
            }
        }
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

    /// Remember the verifier state at entry to a pattern-owning block.
    #[must_use]
    pub fn pattern_scope(&self) -> PatternScope {
        PatternScope {
            pc: self.insns.len(),
            hints: self.hints.len(),
            catches: self.catches.len(),
        }
    }

    /// `Gen.visitApply` protects just this synthetic accessor. Like local
    /// lifetimes, the mark follows fragment rebasing and finalizer copies.
    pub fn invoke_component(&mut self, owner: &str, name: &str, descriptor: &str) {
        self.hints.push(FrameHint::Accessor(self.insns.len()));
        self.invoke(Invoke::Virtual, owner, name, descriptor);
    }

    fn label_at(&mut self, pc: usize) -> Label {
        let label = Label(self.label_base + self.labels.len());
        self.labels.push(Some(pc));
        label
    }

    /// `Gen.generatePatternMatchingCatch` starts one handler for the
    /// block's surviving calls. Nested scopes have consumed their marks.
    /// Returns the handler's entry and the continuation to bind after it.
    #[must_use]
    pub fn gen_pattern_catch(
        &mut self,
        scope: PatternScope,
        falls: bool,
    ) -> Option<(Label, Label)> {
        if scope.pc > self.insns.len()
            || scope.hints > self.hints.len()
            || scope.catches > self.catches.len()
        {
            self.invalid = true;
            return None;
        }
        let mut calls: Vec<_> = self
            .hints
            .extract_if(scope.hints.., |hint| matches!(hint, FrameHint::Accessor(_)))
            .map(|mut hint| *hint.pc())
            .collect();
        if calls.is_empty() {
            return None;
        }
        self.shadow_pattern_handler(scope.pc);
        let live = self.reachable(&scope);
        calls.retain(|&pc| pc >= scope.pc && live.get(pc - scope.pc) == Some(&true));
        if calls.is_empty() {
            return None;
        }
        let done = self.label();
        if falls {
            self.goto(done);
        }
        let handler = self.label_at(self.insns.len());
        // A frame-only edge supplies Code.entryPoint(startState, Throwable).
        // The exception table and type annotations omit empty intervals.
        let start = self.label_at(scope.pc);
        let caught = Some("java/lang/Throwable");
        self.gen_catch(start, start, handler, caught);
        for pc in calls {
            let from = self.label_at(pc);
            let to = self.label_at(pc + 1);
            self.gen_catch(from, to, handler, caught);
        }
        Some((handler, done))
    }

    /// The two copies of a constructor's pattern handler share a source
    /// position, known only after lowering the statements after `super()`.
    pub fn prologue_handler_line(&mut self, handler: Label, line: u16) {
        let Some(pc) = self.position(handler) else {
            self.invalid = true;
            return;
        };
        let i = self.lines.partition_point(|&(at, _)| at < pc);
        if let Some((_, old)) = self.lines.get_mut(i).filter(|(at, _)| *at == pc) {
            *old = line;
        } else {
            self.lines.insert(i, (pc, line));
        }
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

    /// Gen skips a finalizer call on a dead path, for example after a
    /// constant-true conditional return. Waiting for frame analysis to
    /// discard the copy would still allocate its nested register segments.
    /// The region has one entry. Branches to enclosing labels leave it,
    /// and Gen.genTry enters each handler from its protected start.
    /// Index from the start of the region so sequential initializer
    /// blocks need no additional work for earlier blocks in this method.
    fn reachable(&self, scope: &PatternScope) -> Vec<bool> {
        let mut handlers = hashbrown::HashMap::<_, Vec<_>>::new();
        for catch in &self.catches[scope.catches..] {
            if let (Some(start), Some(target)) =
                (self.position(catch.start), self.position(catch.target))
            {
                handlers.entry(start).or_default().push(target);
            }
        }
        let mut live = vec![false; self.insns.len() - scope.pc];
        let mut work = vec![scope.pc];
        while let Some(mut pc) = work.pop() {
            while let Some(op) = self.insns.get(pc) {
                if pc < scope.pc || std::mem::replace(&mut live[pc - scope.pc], true) {
                    break;
                }
                if let Some(targets) = handlers.remove(&pc) {
                    work.extend(targets);
                }
                match op {
                    Insn::Jump(condition, target, _) => {
                        work.extend(self.position(*target));
                        if condition.is_none() {
                            break;
                        }
                    }
                    Insn::Switch(table) => {
                        work.extend(table.targets().filter_map(|target| self.position(target)));
                        break;
                    }
                    Insn::Return(_) | Insn::Plain(Op::AThrow) => break,
                    _ => (),
                }
                pc += 1;
            }
        }
        live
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
        let live = (!body.insns.is_empty()).then(|| self.reachable(&PatternScope::default()));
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
                if pc < resume_at && matches!(hint, FrameHint::Accessor(_)) {
                    continue;
                }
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
                enclosing_patterns,
            } = op
                && scope == start
            {
                // Gen.genFinalizer starts the gap with Code.curCP(),
                // even for a plain try/catch with an empty finalizer.
                rewritten.insns.push(Insn::Resolve);
                if live.as_ref().is_some_and(|live| !live[pc]) {
                    continue;
                }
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
                if !enclosing_patterns {
                    copy.hints.retain(|h| !matches!(h, FrameHint::Accessor(_)));
                    copy.shadow_pattern_handler(0);
                }
                if at > first {
                    copy.insert_local(first, at - first)?;
                }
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
