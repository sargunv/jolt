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

//! Forward type propagation over basic blocks (JVMS §4.10). The worklist
//! revisits a block only when its entry loses precision at a join.

mod spill;

use super::{
    Code, Condition, Constant, Field, FrameHint, Insn, Invoke, Kind, Op,
    types::{self, Signature, Ty},
};
use crate::{Result, access};

#[derive(Clone, Default)]
pub(super) struct Frame<'a> {
    // Locals are indexed by slot, including the second half of long/double.
    pub(super) locals: Vec<Ty<'a>>,
    // A store belongs to one lexical lifetime of a reusable slot. The
    // instruction count is bounded by u16::MAX before analysis starts.
    defined_at: Vec<u16>,
    // Stack entries are indexed by value. Depth counts slots.
    pub(super) stack: Vec<Ty<'a>>,
    depth: usize,
}

impl<'a> Frame<'a> {
    fn initial(owner: &'a str, name: &str, flags: u16, signature: &Signature<'a>) -> Self {
        let mut frame = Self::default();
        if flags & access::STATIC == 0 {
            let receiver = if name == "<init>" && owner != "java/lang/Object" {
                Ty::This
            } else {
                Ty::Object(owner)
            };
            frame.store(0, receiver, 0);
        }
        for &arg in &signature.args {
            frame.store(frame.locals.len(), arg, 0);
        }
        frame
    }

    fn store(&mut self, index: usize, value: Ty<'a>, pc: usize) {
        let end = index + value.slots();
        if self.locals.len() < end {
            self.locals.resize(end, Ty::Top);
            self.defined_at.resize(end, 0);
        }
        if index > 0 && self.locals[index - 1].slots() == 2 {
            self.locals[index - 1] = Ty::Top;
        }
        self.locals[index] = value;
        self.defined_at[index] = u16::try_from(pc).expect("method size checked");
        if value.slots() == 2 {
            self.locals[index + 1] = Ty::Top;
        }
    }

    fn load(&self, slot: u16, kind: Kind) -> Result<Ty<'a>> {
        if let Some(&ty) = self.locals.get(usize::from(slot))
            && ty != Ty::Top
            && ty.kind() == kind
        {
            return Ok(ty);
        }
        Err(crate::Error::Invalid(format!(
            "local {slot} is not initialized as {kind:?}"
        )))
    }

    fn push(&mut self, ty: Ty<'a>) {
        self.stack.push(ty);
        self.depth += ty.slots();
    }

    fn pop(&mut self, kind: Kind) -> Result<Ty<'a>> {
        let ty = self.stack.pop().ok_or("operand stack underflow")?;
        if ty.kind() != kind {
            return Err(crate::Error::Invalid(format!(
                "expected {kind:?} operand, got {ty:?}"
            )));
        }
        self.depth -= ty.slots();
        Ok(ty)
    }

    fn merge(
        &mut self,
        other: &Self,
        locals: &[Slot<'a>],
        target: usize,
        top: Option<&'a str>,
    ) -> Result<bool> {
        if self.stack.len() != other.stack.len() {
            return Err("inconsistent stack heights at branch target".into());
        }
        let mut changed = self.locals.len() > other.locals.len();
        self.locals.truncate(other.locals.len());
        self.defined_at.truncate(other.locals.len());
        for (i, (old, &next)) in self.locals.iter_mut().zip(&other.locals).enumerate() {
            let next = locals
                .get(i)
                .map_or(next, |slot| slot.project(next, other.defined_at[i], target));
            let merged = old.merge(next, None);
            changed |= merged != *old;
            *old = merged;
        }
        for (depth, (old, &next)) in self.stack.iter_mut().zip(&other.stack).rev().enumerate() {
            let merged = old.merge(next, if depth == 0 { top } else { None });
            if merged == Ty::Top {
                return Err("inconsistent stack types at branch target".into());
            }
            changed |= merged != *old;
            *old = merged;
        }
        Ok(changed)
    }

    fn constant_type(value: &Constant) -> Ty<'static> {
        match value {
            Constant::Int(_) => Ty::Int,
            Constant::Long(_) => Ty::Long,
            Constant::Float(_) => Ty::Float,
            Constant::Double(_) => Ty::Double,
            Constant::String(_) | Constant::Utf16(_) => Ty::Object("java/lang/String"),
        }
    }

    fn pop_arguments(&mut self, descriptor: &'a str, receiver: bool) -> Result<Option<Ty<'a>>> {
        let signature = types::signature(descriptor, receiver)?;
        for arg in signature.args.iter().rev() {
            self.pop(arg.kind())?;
        }
        Ok(signature.result)
    }

    fn step(
        &mut self,
        insn: &'a Insn,
        pc: usize,
        owner: &'a str,
        result: Kind,
        locals: &[Slot<'a>],
    ) -> Result<()> {
        match insn {
            Insn::Resolve | Insn::Unwind { .. } | Insn::Conversion(_) | Insn::Deferred => {
                return Err("unfilled deferred instruction".into());
            }
            Insn::Spill(_) | Insn::Restore(_) | Insn::SpillEnd => {
                return Err("unexpanded stack spill".into());
            }
            Insn::Plain(op) => self.plain(*op)?,
            Insn::ClassLiteral(_) => self.push(Ty::Object("java/lang/Class")),
            Insn::Constant(value) => self.push(Self::constant_type(value)),
            Insn::Folded(item) => self.push(Self::constant_type(&item.0)),
            Insn::Load(kind, slot) => {
                let value = self.load(*slot, *kind)?;
                // Code.emitop0 and emitop1w push the type of the local
                // symbol on aload. A branch in a later argument can
                // expose this operand before any join widens the local.
                self.push(match (*kind, locals.get(usize::from(*slot))) {
                    (Kind::Ref, Some(local)) => local.declared(value, local.lifetime(pc)),
                    _ => value,
                });
            }
            Insn::Store(kind, slot) => {
                let value = self.pop(*kind)?;
                self.store(usize::from(*slot), value, pc);
            }
            Insn::Increment(slot, _) => {
                self.load(*slot, Kind::Int)?;
            }
            Insn::New(_) => self.push(Ty::Uninit(pc)),
            Insn::CheckCast(name) => {
                self.pop(Kind::Ref)?;
                self.push(Ty::Object(name));
            }
            Insn::InstanceOf(_) => {
                self.pop(Kind::Ref)?;
                self.push(Ty::Int);
            }
            Insn::NewArray(array, dimensions) => self.allocate_array(array, *dimensions)?,
            Insn::Dynamic(site) => {
                let result = self.pop_arguments(&site.descriptor, false)?;
                if let Some(ty) = result {
                    self.push(ty);
                }
            }
            Insn::Invoke(kind, member, _) => {
                let receiver = !matches!(kind, Invoke::Static | Invoke::StaticInterface);
                let result = self.pop_arguments(&member.descriptor, receiver)?;
                if receiver {
                    let object = self.pop(Kind::Ref)?;
                    if member.name == "<init>" {
                        // All aliases of this allocation become initialized.
                        let initialized = match object {
                            Ty::This => Ty::Object(owner),
                            Ty::Uninit(_) => Ty::Object(&member.owner),
                            _ => return Err("constructor called on initialized object".into()),
                        };
                        for ty in self.locals.iter_mut().chain(&mut self.stack) {
                            if *ty == object {
                                *ty = initialized;
                            }
                        }
                    }
                }
                if let Some(ty) = result {
                    self.push(ty);
                }
            }
            Insn::Field(kind, member) => {
                let ty = types::descriptor(&member.descriptor)?;
                if matches!(kind, Field::PutField | Field::PutStatic) {
                    self.pop(ty.kind())?;
                }
                if matches!(kind, Field::PutField | Field::GetField) {
                    self.pop(Kind::Ref)?;
                }
                if matches!(kind, Field::GetField | Field::GetStatic) {
                    self.push(ty);
                }
            }
            Insn::Switch(_) => {
                self.pop(Kind::Int)?;
            }
            Insn::Jump(condition, _, _) => {
                if let Some(condition) = condition {
                    self.branch(*condition)?;
                }
            }
            Insn::Return(kind) => {
                if *kind != result {
                    return Err("return opcode does not match method descriptor".into());
                }
                if result != Kind::Void {
                    self.pop(result)?;
                }
                if self.locals.contains(&Ty::This) {
                    return Err("return before a constructor initialized this".into());
                }
            }
        }
        Ok(())
    }

    fn branch(&mut self, condition: Condition) -> Result<()> {
        use Condition::{Eq, Ge, Gt, Le, Lt, Ne, NonNull, Null, RefEq, RefNe};
        let kind = if matches!(condition, Null | NonNull | RefEq | RefNe) {
            Kind::Ref
        } else {
            Kind::Int
        };
        self.pop(kind)?;
        if !matches!(condition, Null | NonNull | Eq | Ne | Lt | Ge | Gt | Le) {
            self.pop(kind)?;
        }
        Ok(())
    }

    fn plain(&mut self, op: Op) -> Result<()> {
        match op {
            Op::Nop => (),
            Op::AConstNull => self.push(Ty::Null),
            Op::IALoad
            | Op::LALoad
            | Op::FALoad
            | Op::DALoad
            | Op::AALoad
            | Op::BALoad
            | Op::CALoad
            | Op::SALoad
            | Op::IAStore
            | Op::LAStore
            | Op::FAStore
            | Op::DAStore
            | Op::AAStore
            | Op::BAStore
            | Op::CAStore
            | Op::SAStore => {
                self.array(op)?;
            }
            Op::Pop
            | Op::Pop2
            | Op::Dup
            | Op::DupX1
            | Op::DupX2
            | Op::Dup2
            | Op::Dup2X1
            | Op::Dup2X2
            | Op::Swap => self.permute(op)?,
            Op::IAdd
            | Op::ISub
            | Op::IMul
            | Op::IDiv
            | Op::IRem
            | Op::IAnd
            | Op::IOr
            | Op::IXor
            | Op::IShl
            | Op::IShr
            | Op::IUShr => {
                self.binary(Ty::Int, Ty::Int)?;
            }
            Op::LAdd
            | Op::LSub
            | Op::LMul
            | Op::LDiv
            | Op::LRem
            | Op::LAnd
            | Op::LOr
            | Op::LXor => {
                self.binary(Ty::Long, Ty::Long)?;
            }
            Op::FAdd | Op::FSub | Op::FMul | Op::FDiv | Op::FRem => {
                self.binary(Ty::Float, Ty::Float)?;
            }
            Op::DAdd | Op::DSub | Op::DMul | Op::DDiv | Op::DRem => {
                self.binary(Ty::Double, Ty::Double)?;
            }
            Op::LShl | Op::LShr | Op::LUShr => {
                self.pop(Kind::Int)?;
                self.unary(Kind::Long, Ty::Long)?;
            }
            Op::INeg | Op::I2B | Op::I2C | Op::I2S => self.unary(Kind::Int, Ty::Int)?,
            Op::I2L => self.unary(Kind::Int, Ty::Long)?,
            Op::I2F => self.unary(Kind::Int, Ty::Float)?,
            Op::I2D => self.unary(Kind::Int, Ty::Double)?,
            Op::LNeg => self.unary(Kind::Long, Ty::Long)?,
            Op::L2I => self.unary(Kind::Long, Ty::Int)?,
            Op::L2F => self.unary(Kind::Long, Ty::Float)?,
            Op::L2D => self.unary(Kind::Long, Ty::Double)?,
            Op::FNeg => self.unary(Kind::Float, Ty::Float)?,
            Op::F2I => self.unary(Kind::Float, Ty::Int)?,
            Op::F2L => self.unary(Kind::Float, Ty::Long)?,
            Op::F2D => self.unary(Kind::Float, Ty::Double)?,
            Op::DNeg => self.unary(Kind::Double, Ty::Double)?,
            Op::D2I => self.unary(Kind::Double, Ty::Int)?,
            Op::D2L => self.unary(Kind::Double, Ty::Long)?,
            Op::D2F => self.unary(Kind::Double, Ty::Float)?,
            Op::LCmp => self.binary(Ty::Long, Ty::Int)?,
            Op::FCmpL | Op::FCmpG => self.binary(Ty::Float, Ty::Int)?,
            Op::DCmpL | Op::DCmpG => self.binary(Ty::Double, Ty::Int)?,
            Op::ArrayLength => self.unary(Kind::Ref, Ty::Int)?,
            Op::AThrow | Op::MonitorEnter | Op::MonitorExit => {
                self.pop(Kind::Ref)?;
            }
        }
        Ok(())
    }

    fn unary(&mut self, kind: Kind, output: Ty<'a>) -> Result<()> {
        self.pop(kind)?;
        self.push(output);
        Ok(())
    }

    fn binary(&mut self, input: Ty<'a>, output: Ty<'a>) -> Result<()> {
        self.pop(input.kind())?;
        self.unary(input.kind(), output)
    }

    fn allocate_array(&mut self, array: &'a str, dimensions: u8) -> Result<()> {
        let rank = array.len() - array.trim_start_matches('[').len();
        if dimensions == 0 || usize::from(dimensions) > rank {
            return Err("invalid number of array dimensions".into());
        }
        for _ in 0..dimensions {
            self.pop(Kind::Int)?;
        }
        self.push(types::descriptor(array)?);
        Ok(())
    }

    fn array(&mut self, op: Op) -> Result<()> {
        let kind = match op {
            Op::LAStore | Op::LALoad => Kind::Long,
            Op::FAStore | Op::FALoad => Kind::Float,
            Op::DAStore | Op::DALoad => Kind::Double,
            Op::AAStore | Op::AALoad => Kind::Ref,
            _ => Kind::Int,
        };
        let store = op as u8 >= Op::IAStore as u8;
        if store {
            self.pop(kind)?;
        }
        self.pop(Kind::Int)?;
        let component = match self.pop(Kind::Ref)? {
            Ty::Object(name) if name.starts_with('[') => types::descriptor(&name[1..])?,
            Ty::Null => match kind {
                Kind::Long => Ty::Long,
                Kind::Float => Ty::Float,
                Kind::Double => Ty::Double,
                Kind::Ref => Ty::Null,
                _ => Ty::Int,
            },
            _ => return Err("array instruction requires an array".into()),
        };
        if component.kind() != kind {
            return Err("array instruction does not match component type".into());
        }
        if !store {
            self.push(component);
        }
        Ok(())
    }

    /// Locate a boundary relative to the stack top, rejecting attempts to
    /// split a category-two value in the middle.
    fn boundary(&self, mut slots: usize) -> Result<usize> {
        let mut end = self.stack.len();
        while slots != 0 {
            end = end.checked_sub(1).ok_or("operand stack underflow")?;
            slots = slots
                .checked_sub(self.stack[end].slots())
                .ok_or("invalid category-two stack operation")?;
        }
        Ok(end)
    }

    fn permute(&mut self, op: Op) -> Result<()> {
        let slots = usize::from(matches!(op, Op::Pop2 | Op::Dup2 | Op::Dup2X1 | Op::Dup2X2)) + 1;
        let start = self.boundary(slots)?;
        if matches!(op, Op::Pop | Op::Pop2) {
            self.stack.truncate(start);
            self.depth -= slots;
            return Ok(());
        }
        let under = match op {
            Op::DupX1 | Op::Dup2X1 | Op::Swap => 1,
            Op::DupX2 | Op::Dup2X2 => 2,
            _ => 0,
        };
        let at = self.boundary(under + slots)?;
        if op == Op::Swap {
            self.stack.swap(at, start);
        } else {
            let values = self.stack.len() - start;
            self.stack.extend_from_within(start..);
            self.stack[at..].rotate_right(values);
            self.depth += slots;
        }
        Ok(())
    }
}

pub(super) struct Handler<'a> {
    pub(super) source: usize,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) target: usize,
    pub(super) exception: Option<&'a str>,
    pub(super) index: u16,
}

/// Releases arrive in instruction order, including in appended fragments.
/// Each one separates two unrelated variables, even if their types agree.
#[derive(Default)]
struct Slot<'a> {
    closed: Vec<(usize, Option<&'a str>)>,
    current: Option<&'a str>,
}

impl<'a> Slot<'a> {
    fn lifetime(&self, pc: usize) -> usize {
        self.closed.partition_point(|&(end, _)| end <= pc)
    }

    fn declared(&self, ty: Ty<'a>, lifetime: usize) -> Ty<'a> {
        ty.declared(
            self.closed
                .get(lifetime)
                .map_or(self.current, |&(_, name)| name),
        )
    }

    fn project(&self, ty: Ty<'a>, store: u16, target: usize) -> Ty<'a> {
        let i = self.lifetime(target);
        if self.lifetime(usize::from(store)) != i {
            return Ty::Top;
        }
        self.declared(ty, i)
    }
}

pub(super) struct Flow<'a> {
    retained: Vec<bool>,
    spills: Option<Box<spill::Spills<'a>>>,
    local_types: Vec<Slot<'a>>,
    results: Vec<Option<&'a str>>,
    pub(super) initial_locals: Vec<Ty<'a>>,
    pub(super) handlers: Vec<Handler<'a>>,
    pub(super) entries: Vec<Option<Box<Frame<'a>>>>,
    pub(super) live: Vec<bool>,
    pub(super) max_stack: usize,
    pub(super) max_locals: usize,
}

impl<'a> Flow<'a> {
    fn register_types(&mut self, code: &'a Code, starts: &[bool]) {
        if !starts.contains(&true)
            && !code
                .hints
                .iter()
                .any(|h| matches!(h, FrameHint::LocalEnd(..)))
        {
            return;
        }
        for hint in &code.hints {
            match *hint {
                FrameHint::Entry(_) | FrameHint::Accessor(_) | FrameHint::Segment(_) => (),
                FrameHint::Operand(pc, ref name) => {
                    if self.results.len() <= pc {
                        self.results.resize(pc + 1, None);
                    }
                    self.results[pc] = Some(name);
                }
                FrameHint::Local(_, slot, ref name) => self.local(slot).current = Some(name),
                FrameHint::LocalEnd(pc, slot) => {
                    let slot = self.local(slot);
                    slot.closed.push((pc, slot.current.take()));
                }
            }
        }
    }

    fn local(&mut self, slot: u16) -> &mut Slot<'a> {
        let i = usize::from(slot);
        if self.local_types.len() <= i {
            self.local_types.resize_with(i + 1, Slot::default);
        }
        &mut self.local_types[i]
    }

    pub(super) fn scope_end(&self, slot: usize, pc: usize, len: usize) -> usize {
        self.local_types
            .get(slot)
            .and_then(|s| s.closed.get(s.lifetime(pc)))
            .map_or(len, |&(end, _)| end)
    }

    fn incoming(
        &mut self,
        index: usize,
        state: &Frame<'a>,
        work: &mut Vec<usize>,
        budget: &mut usize,
    ) -> Result<()> {
        let result = self.results.get(index).copied().flatten();
        let scope = if self.retained.get(index) == Some(&true) {
            index.saturating_sub(1)
        } else {
            index
        };
        match &mut self.entries[index] {
            Some(previous) => {
                if previous.merge(state, &self.local_types, scope, result)? {
                    work.push(index);
                }
            }
            entry @ None => {
                *budget = budget
                    .checked_sub(state.locals.len() + state.stack.len())
                    .ok_or("stack map analysis limit exceeded")?;
                // Project locals on the first edge. Operand types come
                // from the instructions until another edge joins them.
                let mut first = Box::new(state.clone());
                for (i, (ty, slot)) in first.locals.iter_mut().zip(&self.local_types).enumerate() {
                    *ty = slot.project(*ty, first.defined_at[i], scope);
                }
                *entry = Some(first);
                work.push(index);
            }
        }
        Ok(())
    }
}

impl Code {
    fn handlers(&self, starts: &mut [bool]) -> Result<Vec<Handler<'_>>> {
        let mut handlers = Vec::with_capacity(self.catches.len());
        let offset = |label: super::Label| {
            self.labels
                .get(label.0)
                .copied()
                .flatten()
                .ok_or("unbound exception range")
        };
        for (source, catch) in self.catches.iter().enumerate() {
            let start = offset(catch.start)?;
            let end = offset(catch.end)?;
            if start == end && catch.registered.is_none() {
                continue;
            }
            if start > end || start >= starts.len() {
                return Err("backwards exception range".into());
            }
            let target = self.target(catch.target)?;
            starts[target] = true;
            handlers.push(Handler {
                source,
                start,
                end,
                target,
                exception: catch.exception.as_deref(),
                index: 0,
            });
        }
        // Finalizers can introduce nested handlers at an earlier pc.
        // Keep source indices for type annotations. Code.compressCatchTable
        // drops a one-byte exception store at a handler entry.
        // Explicit Code.catch entries retain their insertion order.
        for group in handlers.chunk_by_mut(|a, b| {
            self.catches[a.source].registered.is_some()
                && self.catches[b.source].registered.is_some()
        }) {
            if group.len() > 1 {
                group.sort_by_key(|h| self.catches[h.source].registered);
            }
        }
        handlers.retain(|h| {
            !(self.catches[h.source].registered.is_some()
                && starts[h.start]
                && h.end == h.start + 1
                && matches!(self.insns[h.start], Insn::Store(Kind::Ref, 0..=3)))
        });
        Ok(handlers)
    }

    pub(super) fn target(&self, label: super::Label) -> Result<usize> {
        self.labels
            .get(label.0)
            .copied()
            .flatten()
            .filter(|&pos| pos < self.insns.len())
            .ok_or_else(|| "jump to missing instruction".into())
    }

    fn mark_starts(&self, starts: &mut [bool], include: impl Fn(usize) -> bool) -> Result<()> {
        for hint in &self.hints {
            if let FrameHint::Entry(pc) = *hint {
                *starts.get_mut(pc).ok_or("missing block entry")? = true;
            }
        }
        for (i, op) in self.insns.iter().enumerate() {
            if !include(i) {
                continue;
            }
            if let Insn::Switch(table) = op {
                for label in table.targets() {
                    starts[self.target(label)?] = true;
                }
            }
            if let Insn::Jump(condition, label, _) = op {
                let target = self.target(*label)?;
                starts[target] = true;
                if condition.is_some() && self.wide(i, target) && i + 1 < starts.len() {
                    starts[i + 1] = true;
                }
            }
        }
        Ok(())
    }

    /// Code.resolve drops a forward goto when no code was emitted between
    /// it and its destination. Keep the instruction indices stable for the
    /// assembler's offset table, including source and annotation positions.
    fn resolve(&self, flow: &mut Flow<'_>, starts: &mut [bool]) -> Result<()> {
        // Only a live branch can contribute to a pending chain. Use the
        // block bitmap as scratch until we rebuild the final frame starts.
        starts.fill(false);
        for (pc, op) in self.insns.iter().enumerate() {
            if flow.live[pc]
                && let Insn::Jump(_, _, super::Resolution::ThroughBackEdge(label)) = op
            {
                starts[self.target(*label)?] = true;
            }
        }
        let mut next = self.insns.len();
        let mut fixed_pc = false;
        for (pc, op) in self.insns.iter().enumerate().rev() {
            if !flow.live[pc] {
                // Code.resolve fixes the offset only for a nonempty
                // chain. A dead loop with no pending jumps has none.
                fixed_pc |= starts[pc];
                continue;
            }
            // Adjacent jumps survived compact_jumps only if curCP fixed
            // their offset. Reconsider only jumps over newly dead code.
            if !fixed_pc
                && next > pc + 1
                && let Insn::Jump(None, label, super::Resolution::Pending) = op
                && self.target(*label)? == next
            {
                flow.live[pc] = false;
            }
            fixed_pc = false;
            next = pc;
        }
        // The handler code still needs an entry frame even when its
        // protected range vanishes with the last jump (JVMS §4.10.1.6).
        starts.fill(false);
        for handler in &flow.handlers {
            starts[handler.target] = true;
        }
        // A protected range may have contained only a goto. Dropping
        // empty ranges here also avoids interning unused catch types.
        // exception_edges already bounded the total range lengths.
        flow.handlers
            .retain(|h| flow.live[h.start..h.end].contains(&true));
        // Dead branches and elided gotos no longer require a frame.
        // Several entries can now share a bytecode offset. Any surviving
        // edge to the group needs the final, fully merged frame there.
        self.mark_starts(starts, |pc| flow.live[pc])?;
        let mut required = false;
        for (pc, entry) in flow.entries.iter_mut().enumerate() {
            if entry.is_none() {
                continue;
            }
            required |= starts[pc];
            if required && flow.live[pc] {
                required = false;
            } else {
                *entry = None;
            }
        }
        Ok(())
    }

    pub(super) fn analyze<'a>(
        &'a self,
        owner: &'a str,
        name: &str,
        flags: u16,
        signature: &Signature<'a>,
        retained: Vec<bool>,
    ) -> Result<Flow<'a>> {
        let len = self.insns.len();
        if self.invalid || len == 0 || len > usize::from(u16::MAX) {
            return Err("invalid label, empty code or too many instructions".into());
        }
        let mut starts = vec![false; len];
        let handlers = self.handlers(&mut starts)?;
        self.mark_starts(&mut starts, |_| true)?;
        let exception_edges = exception_edges(&handlers, &starts, &self.insns)?;
        let mut exception = Frame::default();
        let mut flow = Flow {
            retained,
            spills: None,
            local_types: Vec::new(),
            results: Vec::new(),
            initial_locals: Vec::new(),
            handlers,
            entries: vec![None; len],
            live: vec![false; len],
            max_stack: 0,
            max_locals: usize::from(u16::from(signature.slots).max(self.max_locals)),
        };
        flow.register_types(self, &starts);
        let mut work = Vec::new();
        // A method may have 65K locals and almost as many branch targets.
        // Bound total retained state even for pathological code.
        let mut budget = 4 * 1024 * 1024;
        let initial = Frame::initial(owner, name, flags, signature);
        flow.incoming(0, &initial, &mut work, &mut budget)?;
        flow.initial_locals = initial.locals;
        let result = signature.result.map_or(Kind::Void, Ty::kind);
        while let Some(start) = work.pop() {
            let mut state = flow.entries[start]
                .as_deref()
                .ok_or("missing block frame")?
                .clone();
            let mut pc = start;
            loop {
                let insn = self
                    .insns
                    .get(pc)
                    .ok_or("control falls off the end of the method")?;
                if let Some(edges) = exception_edges.get(pc)
                    && !edges.is_empty()
                {
                    // An exception discards all operands, preserving only
                    // locals and the caught throwable (JVMS §4.10.1.6).
                    std::mem::swap(&mut exception.locals, &mut state.locals);
                    std::mem::swap(&mut exception.defined_at, &mut state.defined_at);
                    flow.max_stack = flow.max_stack.max(1);
                    for &index in edges {
                        let handler = &flow.handlers[index];
                        let ty = Ty::Object(handler.exception.unwrap_or("java/lang/Throwable"));
                        exception.stack.clear();
                        exception.depth = 0;
                        exception.push(ty);
                        flow.incoming(handler.target, &exception, &mut work, &mut budget)?;
                    }
                    std::mem::swap(&mut exception.locals, &mut state.locals);
                    std::mem::swap(&mut exception.defined_at, &mut state.defined_at);
                }
                flow.live[pc] = true;
                match insn {
                    Insn::Spill(_) | Insn::Restore(_) => flow
                        .spills
                        .get_or_insert_with(Box::default)
                        .step(self, pc, &mut state),
                    Insn::Resolve | Insn::SpillEnd if self.has_spills => Ok(()),
                    _ => state.step(insn, pc, owner, result, &flow.local_types),
                }
                .map_err(|e| crate::Error::Invalid(format!("instruction {pc}: {e}")))?;
                flow.max_stack = flow.max_stack.max(state.depth);
                flow.max_locals = flow.max_locals.max(state.locals.len());
                match insn {
                    Insn::Jump(condition, label, _) => {
                        flow.incoming(self.target(*label)?, &state, &mut work, &mut budget)?;
                        if condition.is_none() {
                            break;
                        }
                    }
                    Insn::Switch(table) => {
                        for label in table.targets() {
                            flow.incoming(self.target(label)?, &state, &mut work, &mut budget)?;
                        }
                        break;
                    }
                    Insn::Return(_) | Insn::Plain(Op::AThrow) => break,
                    _ => (),
                }
                pc += 1;
                if pc < len && starts[pc] {
                    flow.incoming(pc, &state, &mut work, &mut budget)?;
                    break;
                }
            }
        }
        if flow.live.contains(&false) {
            self.resolve(&mut flow, &mut starts)?;
        } else if !starts[0] {
            flow.entries[0] = None;
        }
        Ok(flow)
    }
}

/// Consecutive instructions with unchanged locals have identical handler
/// frames. Only propagate at joins, range starts, and after local changes.
fn exception_edges(
    handlers: &[Handler<'_>],
    starts: &[bool],
    insns: &[Insn],
) -> Result<Vec<Vec<usize>>> {
    if handlers.is_empty() {
        return Ok(Vec::new());
    }
    let mut edges = vec![vec![]; starts.len()];
    let mut budget = 4_usize * 1024 * 1024;
    for (index, handler) in handlers.iter().enumerate() {
        budget = budget
            .checked_sub(handler.end - handler.start)
            .ok_or("exception analysis limit exceeded")?;
        // Gen.genTry calls entryPoint(stateTry, catchType) even for a
        // return at the start of a try. Such an edge seeds the frame but
        // has no exception table bytes (Code.compressCatchTable).
        if handler.start == handler.end {
            edges[handler.start].push(index);
        }
        for pc in handler.start..handler.end {
            if pc == handler.start
                || starts[pc]
                || matches!(
                    insns[pc - 1],
                    Insn::Store(..)
                        | Insn::Spill(_)
                        | Insn::Restore(..)
                        | Insn::Invoke(Invoke::Special, ..)
                )
            {
                edges[pc].push(index);
            }
        }
    }
    Ok(edges)
}
