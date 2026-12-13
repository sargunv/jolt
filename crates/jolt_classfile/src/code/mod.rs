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

//! Symbolic JVM instructions. Concrete opcodes for loads, branches and
//! constants are selected when the method is assembled.

mod annotations;
mod assemble;
mod frame;
pub(super) mod types;
mod unwind;

use super::Constant;
pub(crate) use assemble::Prepared;

/// The computational types used by load, store and return instructions.
/// Java's boolean, char, byte and short use [`Kind::Int`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    Int,
    Long,
    Float,
    Double,
    Ref,
    Void,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Invoke {
    Static,
    Virtual,
    Special,
    Interface,
    StaticInterface,
    SpecialInterface,
}

/// Direct JVM implementation handle for a bootstrap method argument.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct MethodHandle {
    /// Identity of the method synthesized by an interface lookup of
    /// a public Object method (Resolve.findMethod).
    pub lookup_site: Option<u32>,
    pub kind: Invoke,
    pub owner: String,
    pub name: String,
    pub descriptor: String,
}

impl MethodHandle {
    /// JVMS §4.4.8. This tag also identifies the implementation in
    /// `java.lang.invoke.SerializedLambda`.
    #[must_use]
    pub fn reference_kind(&self) -> u8 {
        match self.kind {
            Invoke::Virtual => 5,
            Invoke::Static | Invoke::StaticInterface => 6,
            Invoke::Special if self.name == "<init>" => 8,
            Invoke::Special | Invoke::SpecialInterface => 7,
            Invoke::Interface => 9,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Field {
    GetStatic = 0xb2,
    PutStatic,
    GetField,
    PutField,
}

/// Equality and ordering on one int versus zero, two ints or two references.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Condition {
    Eq = 0x99,
    Ne,
    Lt,
    Ge,
    Gt,
    Le,
    IntEq,
    IntNe,
    IntLt,
    IntGe,
    IntGt,
    IntLe,
    RefEq,
    RefNe,
    Null = 0xc6,
    NonNull,
}

impl std::ops::Not for Condition {
    type Output = Self;
    fn not(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Lt => Self::Ge,
            Self::Ge => Self::Lt,
            Self::Gt => Self::Le,
            Self::Le => Self::Gt,
            Self::IntEq => Self::IntNe,
            Self::IntNe => Self::IntEq,
            Self::IntLt => Self::IntGe,
            Self::IntGe => Self::IntLt,
            Self::IntGt => Self::IntLe,
            Self::IntLe => Self::IntGt,
            Self::RefEq => Self::RefNe,
            Self::RefNe => Self::RefEq,
            Self::Null => Self::NonNull,
            Self::NonNull => Self::Null,
        }
    }
}

/// JVM instructions without immediate operands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Op {
    Nop = 0x00,
    AConstNull,
    IALoad = 0x2e,
    LALoad,
    FALoad,
    DALoad,
    AALoad,
    BALoad,
    CALoad,
    SALoad,
    IAStore = 0x4f,
    LAStore,
    FAStore,
    DAStore,
    AAStore,
    BAStore,
    CAStore,
    SAStore,
    Pop,
    Pop2,
    Dup,
    DupX1,
    DupX2,
    Dup2,
    Dup2X1,
    Dup2X2,
    Swap,
    IAdd,
    LAdd,
    FAdd,
    DAdd,
    ISub,
    LSub,
    FSub,
    DSub,
    IMul,
    LMul,
    FMul,
    DMul,
    IDiv,
    LDiv,
    FDiv,
    DDiv,
    IRem,
    LRem,
    FRem,
    DRem,
    INeg,
    LNeg,
    FNeg,
    DNeg,
    IShl,
    LShl,
    IShr,
    LShr,
    IUShr,
    LUShr,
    IAnd,
    LAnd,
    IOr,
    LOr,
    IXor,
    LXor,
    I2L = 0x85,
    I2F,
    I2D,
    L2I,
    L2F,
    L2D,
    F2I,
    F2L,
    F2D,
    D2I,
    D2L,
    D2F,
    I2B,
    I2C,
    I2S,
    LCmp,
    FCmpL,
    FCmpG,
    DCmpL,
    DCmpG,
    ArrayLength = 0xbe,
    AThrow,
    MonitorEnter = 0xc2,
    MonitorExit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label(usize);

/// Start of a block owning a synthetic record-pattern handler. No label
/// or stack-map entry is needed unless the block emits accessor calls.
#[derive(Clone, Copy, Default)]
pub struct PatternScope {
    pc: usize,
    hints: usize,
    catches: usize,
}

/// A static bootstrap method and its constant arguments (JVMS §4.7.23).
#[derive(Clone, Debug)]
pub struct Bootstrap {
    pub owner: String,
    pub name: String,
    pub descriptor: String,
    pub arguments: Vec<BootstrapArg>,
}

/// Additional arguments after the JVM-supplied lookup, name and method type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootstrapArg {
    Int(i32),
    Class(String),
    /// A primitive class literal, named by its JVM descriptor (e.g. `I`).
    PrimitiveClass(String),
    String(String),
    /// A qualified enum label for a type switch. The owner is the
    /// declaring enum's JVM internal name, even for a constant with a body.
    EnumDesc {
        owner: String,
        name: String,
    },
    /// A string constant whose Java code units can include lone surrogates.
    Utf16(Vec<u16>),
    GetField {
        owner: String,
        name: String,
        descriptor: String,
    },
    MethodType(String),
    Method(MethodHandle),
    /// Index into the class's deferred method handles. Used when the
    /// implementation name is assigned after lowering the call site.
    DeferredMethod(usize),
}

#[derive(Clone, Debug)]
struct Dynamic {
    name: String,
    descriptor: String,
    bootstrap: Bootstrap,
}

#[derive(Clone, Debug)]
struct Member {
    owner: String,
    name: String,
    descriptor: String,
}

impl Member {
    fn new(owner: &str, name: &str, descriptor: &str) -> Self {
        Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
            descriptor: descriptor.to_owned(),
        }
    }
}

#[derive(Clone, Debug)]
enum Insn {
    /// `Code.curCP()` resolves pending jumps and fixes the current offset.
    /// This marker separates labels bound just before and after the call.
    Resolve,
    Deferred,
    Unwind {
        scope: Label,
        resume: Label,
        first: u16,
        /// Whether the finalizer's enclosing pattern handler is active.
        enclosing_patterns: bool,
    },
    Conversion(usize),
    Plain(Op),
    Constant(Constant),
    Folded(Box<(Constant, Vec<String>)>),
    ClassLiteral(String),
    Load(Kind, u16),
    Store(Kind, u16),
    Increment(u16, i16),
    Spill(Option<u16>),
    Restore(Label),
    SpillEnd,
    New(String),
    CheckCast(String),
    InstanceOf(String),
    NewArray(String, u8),
    Invoke(Invoke, Box<Member>, Option<u32>),
    Dynamic(Box<Dynamic>),
    Field(Field, Box<Member>),
    Jump(Option<Condition>, Label, Resolution),
    Switch(Box<Switch>),
    Return(Kind),
}

impl Insn {
    fn local_slot(&mut self) -> Option<&mut u16> {
        match self {
            Self::Load(_, slot)
            | Self::Store(_, slot)
            | Self::Increment(slot, _)
            | Self::Spill(Some(slot))
            | Self::Unwind { first: slot, .. } => Some(slot),
            _ => None,
        }
    }
}

/// Most jumps wait on a chain until the target statement completes.
/// Gen.genLoop resolves the back edge immediately against the loop header.
#[derive(Clone, Copy, Debug)]
enum Resolution {
    Pending,
    BackEdge,
    /// A pending branch threaded through the loop's implicit goto.
    /// Keep the original label until reachability determines whether
    /// Gen.genLoop has a chain to resolve there.
    ThroughBackEdge(Label),
    /// A new case entered before the chain was resolved.
    Fixed,
}

#[derive(Clone, Debug)]
struct Switch {
    default: Label,
    cases: Vec<(i32, Label)>,
}

impl Switch {
    /// Gen.visitSwitch weighs one comparison like three 32-bit words.
    /// The table costs four words plus its range and three comparisons.
    /// The lookup costs three words plus two words and a comparison per key.
    fn dense_range(&self) -> Option<std::ops::RangeInclusive<i32>> {
        let low = self.cases.first()?.0;
        let high = self.cases.last()?.0;
        let width = i64::from(high) - i64::from(low) + 1;
        let n = i64::try_from(self.cases.len()).ok()?;
        (4 + width + 3 * 3 <= 3 + 2 * n + 3 * n).then_some(low..=high)
    }

    fn targets(&self) -> impl Iterator<Item = Label> + '_ {
        std::iter::once(self.default).chain(self.cases.iter().map(|&(_, label)| label))
    }
}

#[derive(Clone, Debug)]
struct Catch {
    registered: Option<usize>,
    start: Label,
    end: Label,
    target: Label,
    exception: Option<String>,
}

#[derive(Clone, Debug)]
enum FrameHint {
    Entry(usize),
    /// The invocation alone is protected, excluding any result cast.
    Accessor(usize),
    /// Code.newRegSegment at the catch-all's exception store.
    Segment(usize),
    Local(usize, u16, String),
    Operand(usize, String),
    LocalEnd(usize, u16),
}

impl FrameHint {
    fn pc(&mut self) -> &mut usize {
        match self {
            Self::Local(pc, ..)
            | Self::Entry(pc)
            | Self::Accessor(pc)
            | Self::Segment(pc)
            | Self::Operand(pc, _)
            | Self::LocalEnd(pc, _) => pc,
        }
    }
}

/// A method body or relocatable fragment. A nested region may also
/// refer to labels allocated by its parent before entry.
#[derive(Clone, Debug, Default)]
pub struct Code {
    insns: Vec<Insn>,
    label_base: usize,
    labels: Vec<Option<usize>>,
    lines: Vec<(usize, u16)>,
    sites: Option<Box<annotations::Sites>>,
    catches: Vec<Catch>,
    hints: Vec<FrameHint>,
    invalid: bool,
    has_spills: bool,
    switch_bytes: usize,
    max_locals: u16,
}

impl Code {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn label(&mut self) -> Label {
        let id = self.labels.len();
        self.labels.push(None);
        Label(self.label_base + id)
    }

    /// Bind a label to the next instruction. A referenced label must be
    /// bound exactly once.
    pub fn bind(&mut self, label: Label) {
        match self.labels.get_mut(label.0.wrapping_sub(self.label_base)) {
            Some(slot @ None) => *slot = Some(self.insns.len()),
            _ => self.invalid = true,
        }
    }

    /// Record a javac Code.entryPoint even when no jump to the start
    /// of this block survives lowering (e.g. an unguarded pattern switch).
    pub fn entry_point(&mut self) {
        self.hints.push(FrameHint::Entry(self.insns.len()));
    }

    /// Gen counts even a variable with no initializer or later store.
    pub fn reserve_locals(&mut self, limit: u16) {
        self.max_locals = self.max_locals.max(limit);
    }

    /// Give this slot its declared reference type until the next scope end.
    /// The caller must check all assignments against that type.
    pub fn reference_local(&mut self, slot: u16, name: String) {
        self.hints
            .push(FrameHint::Local(self.insns.len(), slot, name));
    }

    /// Bind a value-producing branch target with the common type to use
    /// for distinct references. All incoming values must be assignment-compatible
    /// with this internal class name or array descriptor.
    pub fn bind_reference(&mut self, label: Label, name: String) {
        self.bind(label);
        self.hints.push(FrameHint::Operand(self.insns.len(), name));
    }

    pub fn line(&mut self, line: u16) {
        if let Some((pc, old)) = self.lines.last_mut() {
            if *pc == self.insns.len() {
                *old = line;
                return;
            }
            if *old == line && !matches!(self.insns.last(), Some(Insn::Unwind { .. })) {
                return;
            }
        }
        self.lines.push((self.insns.len(), line));
    }

    /// Move a self-contained code fragment here, rebasing its labels.
    pub fn append(&mut self, mut other: Self) {
        let base = self.insns.len();
        if base == 0
            && self.label_base == other.label_base
            && self.labels.is_empty()
            && self.lines.is_empty()
            && self.sites.is_none()
            && self.catches.is_empty()
            && self.hints.is_empty()
            && !self.invalid
        {
            other.reserve_locals(self.max_locals);
            *self = other;
            return;
        }
        self.reserve_locals(other.max_locals);
        self.invalid |= other.invalid;
        self.has_spills |= other.has_spills;
        self.switch_bytes += other.switch_bytes;
        let destination = self.label_base + self.labels.len();
        if destination != other.label_base {
            let rebase = |label: &mut Label| {
                if label.0 >= other.label_base {
                    label.0 = destination + (label.0 - other.label_base);
                }
            };
            for catch in &mut other.catches {
                rebase(&mut catch.start);
                rebase(&mut catch.end);
                rebase(&mut catch.target);
            }
            for insn in &mut other.insns {
                match insn {
                    Insn::Jump(_, label, _) | Insn::Restore(label) => rebase(label),
                    Insn::Unwind { scope, resume, .. } => {
                        rebase(scope);
                        rebase(resume);
                    }
                    Insn::Switch(table) => {
                        rebase(&mut table.default);
                        for (_, label) in &mut table.cases {
                            rebase(label);
                        }
                    }
                    _ => (),
                }
            }
        }
        for hint in &mut other.hints {
            *hint.pc() += base;
        }
        self.hints.extend(other.hints);
        if let Some(sites) = other.sites {
            self.append_sites(*sites);
        }
        self.insns.extend(other.insns);
        for catch in &mut other.catches {
            if let Some(pc) = &mut catch.registered {
                *pc += base;
            }
        }
        self.catches.extend(other.catches);
        self.labels
            .extend(other.labels.into_iter().map(|pos| pos.map(|i| i + base)));
        self.lines
            .extend(other.lines.into_iter().map(|(i, line)| (i + base, line)));
    }

    /// Reserve the position and source line of an instruction sequence
    /// whose final form depends on other methods of this class.
    pub fn defer(&mut self) {
        self.insns.push(Insn::Deferred);
    }

    /// Fill a deferred site with straight-line code. A delegating constructor
    /// has no site and needs no initialization. Unfilled sites fail assembly.
    pub fn complete_deferred(&mut self, emit: impl FnOnce(&mut Self)) {
        let Some(pc) = self.insns.iter().position(|i| matches!(i, Insn::Deferred)) else {
            return;
        };
        let mut code = Self::new();
        emit(&mut code);
        if !code.straight_line() {
            self.invalid = true;
            return;
        }
        let len = code.insns.len();
        self.insns.splice(pc..=pc, code.insns);
        self.relocate(|i| if i <= pc { i } else { i - 1 + len });
    }

    fn straight_line(&self) -> bool {
        !self.invalid
            && self.labels.is_empty()
            && self.catches.is_empty()
            && self.hints.is_empty()
            && self.lines.is_empty()
            && self.sites.is_none()
            && self.insns.iter().all(|i| {
                matches!(
                    i,
                    Insn::Plain(_)
                        | Insn::Constant(_)
                        | Insn::Folded(_)
                        | Insn::Invoke(..)
                        | Insn::Load(..)
                        | Insn::Field(..)
                        | Insn::Store(..)
                )
            })
    }

    /// A yield in a finalizer can have multiple sites after unwinding.
    /// Keep the source index through copying and convert at every site.
    pub fn defer_conversion(&mut self, index: usize) {
        self.insns.push(Insn::Conversion(index));
    }

    pub fn insert_conversions(&mut self, conversions: impl IntoIterator<Item = Self>) {
        let conversions: Vec<_> = conversions.into_iter().collect();
        let mut offsets = Vec::with_capacity(self.insns.len() + 1);
        let mut rewritten = Vec::with_capacity(self.insns.len());
        for op in self.insns.drain(..) {
            offsets.push(rewritten.len());
            if let Insn::Conversion(index) = op {
                let Some(code) = conversions.get(index).filter(|c| c.straight_line()) else {
                    self.invalid = true;
                    return;
                };
                rewritten.extend_from_slice(&code.insns);
            } else {
                rewritten.push(op);
            }
        }
        offsets.push(rewritten.len());
        self.insns = rewritten;
        self.relocate(|i| offsets[i]);
    }

    /// Resolve pending jumps before starting a new case or closing a
    /// local's range. Two labels at the same offset can fall on opposite
    /// sides of this boundary. Keep their order through finalizer expansion.
    pub fn resolve_pending(&mut self) {
        if !self.labels.is_empty() {
            self.insns.push(Insn::Resolve);
        }
    }

    /// Code.branch merges pending forward jumps when emitting a goto.
    /// Visit destinations first so a chain takes linear time. The last
    /// goto can be a loop's back edge, absorbing pending forward jumps.
    /// Code.resolve also compacts a goto to the next instruction. Wait
    /// for result conversions so branches still enter their conversions.
    fn compact_jumps(&mut self) -> Vec<bool> {
        if self.labels.is_empty() {
            return Vec::new();
        }
        let mut fixed = Vec::new();
        if !self.catches.is_empty() || !self.hints.is_empty() {
            fixed.resize(self.insns.len() + 1, false);
            for hint in &self.hints {
                if let FrameHint::Entry(pc) = *hint {
                    fixed[pc] = true;
                }
            }
            for catch in &self.catches {
                if catch.registered.is_none() {
                    for label in [catch.start, catch.end] {
                        if let Some(&Some(pc)) = self.labels.get(label.0) {
                            fixed[pc] = true;
                        }
                    }
                }
            }
        }
        let mut compact = false;
        let mut case_breaks = Vec::new();
        let mut boundary = self.insns.len();
        let mut next_pc = self.insns.len();
        for i in (0..self.insns.len()).rev() {
            let Insn::Jump(condition, label, mut timing) = self.insns[i] else {
                if matches!(self.insns[i], Insn::Resolve) {
                    if fixed.get(i).copied().unwrap_or(false) {
                        boundary = i;
                    }
                    compact = true;
                }
                next_pc = i;
                continue;
            };
            let next = next_pc;
            next_pc = i;
            let Some(&Some(target)) = self.labels.get(label.0) else {
                continue;
            };
            if target <= i {
                continue;
            }
            let label = if !fixed.get(target).copied().unwrap_or(false)
                && let Some(&Insn::Jump(None, destination, resolution)) = self.insns.get(target)
            {
                timing = match resolution {
                    Resolution::BackEdge => Resolution::ThroughBackEdge(label),
                    Resolution::ThroughBackEdge(_) => resolution,
                    _ => timing,
                };
                destination
            } else if condition.is_none() && target <= next {
                if i > 0
                    && fixed.get(i - 1) == Some(&true)
                    && matches!(self.insns[i - 1], Insn::Resolve)
                {
                    case_breaks.push(i);
                }
                // The next pending jump can target this one. Record
                // compaction before visiting its predecessors.
                self.insns[i] = Insn::Resolve;
                compact = true;
                next_pc = next;
                continue;
            } else {
                label
            };
            // A break may look adjacent to its target once a following
            // case's instructions disappear. Its entry fixed the offset.
            let timing = if condition.is_none()
                && self
                    .labels
                    .get(label.0)
                    .is_some_and(|pc| pc.is_some_and(|pc| pc > boundary))
            {
                Resolution::Fixed
            } else {
                timing
            };
            self.insns[i] = Insn::Jump(condition, label, timing);
        }
        if !compact {
            return Vec::new();
        }
        let mut offsets = Vec::with_capacity(self.insns.len() + 1);
        let mut next = 0;
        self.insns.retain(|op| {
            offsets.push(next);
            let keep = !matches!(op, Insn::Resolve);
            next += usize::from(keep);
            keep
        });
        offsets.push(next);
        let retained = self.retained_frames(&case_breaks, &offsets);
        self.relocate(|i| offsets[i]);
        retained
    }

    // An empty case can emit a stack map on its break. Code.resolve
    // removes a lone goto without scheduling a replacement frame.
    // Another edge entering after the break causes a new frame after
    // local scopes end. Compare destinations before relocation while
    // the case label and exit still have distinct instruction indices.
    fn retained_frames(&self, breaks: &[usize], offsets: &[usize]) -> Vec<bool> {
        if breaks.is_empty() {
            return Vec::new();
        }
        let mut targets = vec![0; self.insns.len() + 1];
        let mut record = |label: Label| {
            if let Some(&Some(pc)) = self.labels.get(label.0) {
                let target = &mut targets[offsets[pc]];
                *target = (*target).max(pc);
            }
        };
        for op in &self.insns {
            match op {
                Insn::Jump(_, label, _) => record(*label),
                Insn::Switch(table) => table.targets().for_each(&mut record),
                _ => (),
            }
        }
        let mut retained = vec![false; targets.len()];
        for &pc in breaks {
            let index = offsets[pc];
            retained[index] = targets[index] == pc;
        }
        retained
    }

    fn relocate(&mut self, offset: impl Fn(usize) -> usize) {
        for pc in self
            .catches
            .iter_mut()
            .filter_map(|c| c.registered.as_mut())
        {
            *pc = offset(*pc);
        }
        for pc in self.labels.iter_mut().flatten() {
            *pc = offset(*pc);
        }
        for (pc, _) in &mut self.lines {
            *pc = offset(*pc);
        }
        for hint in &mut self.hints {
            let pc = hint.pc();
            *pc = offset(*pc);
        }
        if let Some(sites) = &mut self.sites {
            sites.relocate(offset);
        }
    }

    /// Reserve space for the pending operands immediately before the
    /// result slot. The caller's stack is known only after assembling the
    /// enclosing method, including its other argument expressions.
    pub fn spill_stack(&mut self, start: Label) {
        self.bind(start);
        self.insns.push(Insn::Spill(None));
        self.has_spills = true;
    }

    /// Reload the saved operands on a surviving exit, before its result.
    pub fn restore_stack(&mut self, start: Label) {
        self.insns.push(Insn::Restore(start));
    }

    /// End the saved operands' lifetimes after the switch's own locals.
    pub fn end_spill(&mut self, start: Label, first: u16) {
        // Result width and slot become known after attribution.
        let pc = self.position(start);
        match pc.and_then(|i| self.insns.get_mut(i)) {
            Some(Insn::Spill(slot @ None)) => *slot = Some(first),
            _ => self.invalid = true,
        }
        self.insns.push(Insn::SpillEnd);
    }

    pub fn emit(&mut self, op: Op) {
        self.insns.push(Insn::Plain(op));
    }

    pub fn int(&mut self, value: i32) {
        self.constant(Constant::Int(value));
    }

    /// Load the class mirror for a reference type or array.
    pub fn class_literal(&mut self, internal_name: &str) {
        self.insns.push(Insn::ClassLiteral(internal_name.into()));
    }

    pub fn string(&mut self, value: &str) {
        self.constant(Constant::String(value.to_owned()));
    }

    /// Record the class dependencies of a constant expression at the
    /// instruction that consumes it. Dead instructions add no pool entries.
    pub fn constant_with_references(&mut self, value: Constant, owners: Vec<String>) {
        if owners.is_empty() {
            self.constant(value);
        } else {
            self.insns.push(Insn::Folded(Box::new((value, owners))));
        }
    }

    pub fn constant(&mut self, value: Constant) {
        self.insns.push(Insn::Constant(value));
    }

    pub fn load(&mut self, kind: Kind, slot: u16) {
        self.insns.push(Insn::Load(kind, slot));
    }

    /// Insert a temporary before the locals of a self-contained fragment
    /// once attribution has determined its width. Relocate the instructions,
    /// stack-map hints and annotation targets together.
    ///
    /// # Errors
    /// Returns an error if the shifted locals exceed the JVM slot limit.
    pub fn insert_local(&mut self, first: u16, width: u16) -> crate::Result<()> {
        self.max_locals = self
            .max_locals
            .max(first)
            .checked_add(width)
            .ok_or("too many local variables")?;
        for slot in self.local_slots() {
            if *slot >= first {
                *slot = slot.checked_add(width).ok_or("too many local variables")?;
            }
        }
        Ok(())
    }

    /// Reorder a contiguous group of single-slot locals in a region
    /// before appending it. Each index in the permutation gives the
    /// destination of the corresponding slot starting at `first`.
    pub fn remap_locals(&mut self, first: u16, permutation: &[u16]) {
        for slot in self.local_slots() {
            if let Some(index) = slot.checked_sub(first)
                && let Some(&new) = permutation.get(usize::from(index))
            {
                *slot = new;
            }
        }
    }

    /// Turn an instance body into a static body when no instruction needs
    /// its receiver. Relocate local references before computing frames.
    #[must_use]
    pub fn remove_unused_receiver(&mut self) -> bool {
        if self.local_slots().any(|slot| *slot == 0) {
            return false;
        }
        self.max_locals = self.max_locals.saturating_sub(1);
        for slot in self.local_slots() {
            *slot -= 1;
        }
        true
    }

    fn local_slots(&mut self) -> impl Iterator<Item = &mut u16> {
        let insns = self.insns.iter_mut().filter_map(Insn::local_slot);
        let frames = self.hints.iter_mut().filter_map(|r| match r {
            FrameHint::Local(_, slot, _) | FrameHint::LocalEnd(_, slot) => Some(slot),
            FrameHint::Entry(_)
            | FrameHint::Accessor(_)
            | FrameHint::Segment(_)
            | FrameHint::Operand(_, _) => None,
        });
        let annotations = self
            .sites
            .iter_mut()
            .flat_map(|s| s.local_slots())
            .map(|(_, slot)| slot);
        insns.chain(frames).chain(annotations)
    }

    pub fn store(&mut self, kind: Kind, slot: u16) {
        self.insns.push(Insn::Store(kind, slot));
    }

    pub fn iinc(&mut self, slot: u16, change: i16) {
        self.insns.push(Insn::Increment(slot, change));
    }

    pub fn new_object(&mut self, name: &str) {
        self.insns.push(Insn::New(name.into()));
    }

    pub fn checkcast(&mut self, name: &str) {
        self.insns.push(Insn::CheckCast(name.into()));
    }

    pub fn instance_of(&mut self, name: &str) {
        self.insns.push(Insn::InstanceOf(name.into()));
    }

    /// Allocate an array of elements of the given field descriptor.
    pub fn new_array(&mut self, element: &str) {
        self.allocate_array(format!("[{element}"), 1);
    }

    /// Allocate the leading dimensions of an array. The descriptor
    /// includes any trailing dimensions left unallocated, so allocating
    /// two dimensions of `[[[I` consumes two sizes and leaves null rows.
    pub fn allocate_array(&mut self, descriptor: String, dimensions: u8) {
        self.insns.push(Insn::NewArray(descriptor, dimensions));
    }

    pub fn invoke(&mut self, kind: Invoke, owner: &str, name: &str, descriptor: &str) {
        self.insns.push(Insn::Invoke(
            kind,
            Box::new(Member::new(owner, name, descriptor)),
            None,
        ));
    }

    /// Invoke a public Object method found by interface lookup. The
    /// supplied identity is unique to the resolution within this class.
    /// Copies of an instruction (e.g. in a finally block) share it.
    pub fn invoke_interface_object(
        &mut self,
        owner: &str,
        name: &str,
        descriptor: &str,
        site: u32,
    ) {
        self.insns.push(Insn::Invoke(
            Invoke::Interface,
            Box::new(Member::new(owner, name, descriptor)),
            Some(site),
        ));
    }

    /// Link a call site using a JVM bootstrap method. Its operand stack
    /// effect depends only on the supplied call site descriptor.
    pub fn invoke_dynamic(&mut self, name: &str, descriptor: &str, bootstrap: Bootstrap) {
        self.insns.push(Insn::Dynamic(Box::new(Dynamic {
            name: name.into(),
            descriptor: descriptor.into(),
            bootstrap,
        })));
    }

    pub fn field(&mut self, kind: Field, owner: &str, name: &str, descriptor: &str) {
        self.insns.push(Insn::Field(
            kind,
            Box::new(Member::new(owner, name, descriptor)),
        ));
    }

    pub fn jump(&mut self, condition: Condition, target: Label) {
        self.insns
            .push(Insn::Jump(Some(condition), target, Resolution::Pending));
    }

    pub fn goto(&mut self, target: Label) {
        self.insns
            .push(Insn::Jump(None, target, Resolution::Pending));
    }

    /// Resolve the pending branches to an already-bound loop header.
    /// A continue is pending until this point, even with no update step.
    pub fn loop_back(&mut self, top: Label) {
        self.insns.push(Insn::Jump(None, top, Resolution::BackEdge));
    }

    /// Dispatch an int to a case target, falling back to `default`.
    /// Choose the JVM form using javac’s space and time costs.
    pub fn switch(&mut self, mut cases: Vec<(i32, Label)>, default: Label) {
        cases.sort_unstable_by_key(|&(key, _)| key);
        self.invalid |= cases.windows(2).any(|pair| pair[0].0 == pair[1].0);
        let switch = Box::new(Switch { default, cases });
        // Include worst-case padding when bounding jump displacement.
        self.switch_bytes += switch.dense_range().map_or_else(
            || 12 + 8 * switch.cases.len(),
            |keys| 16 + 4 * keys.size_hint().0,
        );
        self.insns.push(Insn::Switch(switch));
    }

    /// The largest expansion of an ordinary instruction is an inverted
    /// conditional plus `goto_w` (8 bytes). Charge all variable-size switches
    /// once to avoid an iterative layout pass.
    fn wide(&self, pc: usize, target: usize) -> bool {
        pc.abs_diff(target) * 8 + self.switch_bytes > 32767
    }

    /// Handle exceptions in the half-open range `start..end`. The JVM tries
    /// handlers in insertion order. Use `None` to catch every throwable.
    pub fn catch(&mut self, start: Label, end: Label, handler: Label, exception: Option<&str>) {
        self.catches.push(Catch {
            registered: None,
            start,
            end,
            target: handler,
            exception: exception.map(str::to_owned),
        });
    }

    pub fn return_value(&mut self, kind: Kind) {
        self.insns.push(Insn::Return(kind));
    }
}
