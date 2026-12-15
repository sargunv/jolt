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

//! Gen.doHandleSwitchExpression saves pending operands from top to
//! bottom. Compute their kinds on the complete method, then expand to
//! ordinary instructions before branch sizing and stack map generation.

use super::{Code, Flow, Frame, Insn, Kind, Result, Ty};

#[derive(Default)]
pub(super) struct Spills<'a>(Vec<Vec<Ty<'a>>>);

impl<'a> Spills<'a> {
    pub(super) fn step(&mut self, code: &Code, pc: usize, state: &mut Frame<'a>) -> Result<()> {
        match code.insns[pc] {
            Insn::Spill(_) => {
                if self.0.len() <= pc {
                    self.0.resize_with(pc + 1, Vec::new);
                }
                self.0[pc] = std::mem::take(&mut state.stack);
                state.depth = 0;
            }
            Insn::Restore(label) => {
                if !state.stack.is_empty() {
                    return Err("protected expression must reload onto an empty stack".into());
                }
                for &ty in self
                    .0
                    .get(code.target(label)?)
                    .ok_or("missing stack spill")?
                {
                    state.push(ty);
                }
            }
            _ => return Err("invalid spill marker".into()),
        }
        Ok(())
    }
}

impl Flow<'_> {
    pub(in crate::code) fn spill_kinds(self) -> Vec<Vec<Kind>> {
        self.spills.map_or_else(Vec::new, |spills| {
            spills
                .0
                .into_iter()
                .map(|stack| stack.into_iter().rev().map(Ty::kind).collect())
                .collect()
        })
    }
}

impl Code {
    pub(in crate::code) fn expand_spills(&mut self, spills: &[Vec<Kind>]) -> Result<()> {
        let mut offsets = Vec::with_capacity(self.insns.len() + 1);
        let original = std::mem::take(&mut self.insns);
        self.insns.reserve(original.len());
        for (pc, op) in original.into_iter().enumerate() {
            offsets.push(self.insns.len());
            match op {
                Insn::Spill(None) => return Err("unclosed spill".into()),
                Insn::Spill(Some(mut slot)) => {
                    for &kind in spills.get(pc).into_iter().flatten() {
                        self.store(kind, slot);
                        slot = slot
                            .checked_add(kind.width())
                            .ok_or("too many spill slots")?;
                    }
                }
                Insn::Restore(label) => {
                    let start = self
                        .labels
                        .get(label.0)
                        .copied()
                        .flatten()
                        .ok_or("missing stack spill")?;
                    let count = spills.get(start).map_or(0, Vec::len);
                    let first = *offsets.get(start).ok_or("invalid stack spill")?;
                    for i in (first..first + count).rev() {
                        let Some(&Insn::Store(kind, slot)) = self.insns.get(i) else {
                            return Err("missing stack store".into());
                        };
                        self.load(kind, slot);
                    }
                }
                Insn::SpillEnd => (),
                _ => self.insns.push(op),
            }
            if self.insns.len() > usize::from(u16::MAX) {
                return Err("too many instructions".into());
            }
        }
        offsets.push(self.insns.len());
        self.relocate(|pc| offsets[pc]);
        self.has_spills = false;
        Ok(())
    }
}

impl Kind {
    pub(in crate::code) fn width(self) -> u16 {
        1 + u16::from(matches!(self, Self::Long | Self::Double))
    }
}
