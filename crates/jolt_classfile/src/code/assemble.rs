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

//! Bytecode, branch relocation, and Code subattributes.

use super::{
    Code, Condition, Constant, Insn, Invoke, Label, Switch,
    annotations::CodeAnnotations,
    frame::{Flow, Frame, Handler},
    types::{self, Ty},
};
use crate::{Pool, Result, access, count, pool::Name, u2, u4};

fn begin(bytes: &mut Vec<u8>, name: u16) -> usize {
    u2(bytes, name);
    u4(bytes, 0);
    bytes.len()
}

fn end(bytes: &mut [u8], start: usize) -> Result<()> {
    let n = u32::try_from(bytes.len() - start).map_err(|_| "attribute too large")?;
    bytes[start - 4..start].copy_from_slice(&n.to_be_bytes());
    Ok(())
}

/// Instructions use pool entries in generation order, before the class
/// header. Attribute names and verification types belong to the later
/// serialization pass. Retain only their locations and the assembled bytes.
pub(crate) struct Prepared {
    bytes: Vec<u8>,
    attributes: usize,
    lines: Option<usize>,
    maps: Option<usize>,
    classes: Vec<(usize, Name)>,
    annotations: Option<Box<CodeAnnotations>>,
}

impl Prepared {
    pub(crate) fn write(mut self, pool: &mut Pool, out: &mut Vec<u8>) -> Result<()> {
        let start = begin(out, pool.utf8("Code"));
        for (offset, name) in [
            (self.lines, "LineNumberTable"),
            (self.maps, "StackMapTable"),
        ] {
            if let Some(at) = offset {
                self.bytes[at..at + 2].copy_from_slice(&pool.utf8(name).to_be_bytes());
            }
        }
        for (at, name) in self.classes {
            self.bytes[at..at + 2].copy_from_slice(&pool.named_class(name).to_be_bytes());
        }
        out.extend(self.bytes);
        let mut n = u16::from(self.lines.is_some()) + u16::from(self.maps.is_some());
        if let Some(sites) = self.annotations {
            n += sites.write(out, pool)?;
        }
        let at = start + self.attributes;
        out[at..at + 2].copy_from_slice(&n.to_be_bytes());
        end(out, start)
    }
}

impl Code {
    pub(crate) fn prepare(
        mut self,
        pool: &mut Pool,
        owner: &str,
        flags: u16,
        name: &str,
        descriptor: &str,
    ) -> Result<Prepared> {
        let signature = types::signature(descriptor, flags & access::STATIC == 0)?;
        let spills = if self.has_spills {
            self.analyze(owner, name, flags, &signature, Vec::new())?
                .spill_kinds()
        } else {
            Vec::new()
        };
        self.assign_segments(&spills)?;
        if self.has_spills {
            self.expand_spills(&spills)?;
        }
        let retained = self.compact_jumps();
        let sites = self.sites.take();
        let mut flow = self.analyze(owner, name, flags, &signature, retained)?;
        let mut bytes = Vec::with_capacity(20 + self.insns.len() * 2 + self.lines.len() * 4);
        let out = &mut bytes;
        u2(out, count(flow.max_stack, "operand stack too deep")?);
        u2(out, count(flow.max_locals, "too many local variables")?);
        u4(out, 0);
        let base = out.len();
        let mut offsets = Vec::with_capacity(self.insns.len() + 1);
        let mut jumps = Vec::new();
        // A typed catch first references its class at the handler entry.
        let mut catches: Vec<_> = flow
            .handlers
            .iter()
            .enumerate()
            .filter_map(|(i, h)| h.exception.map(|name| (h.target, name, i)))
            .collect();
        catches.sort_by_key(|&(pc, ..)| pc);
        let mut catches = catches.into_iter().peekable();
        for (i, insn) in self.insns.iter().enumerate() {
            let offset = count(out.len() - base, "method code exceeds 65535 bytes")?;
            offsets.push(offset);
            // A handler may begin with a goto elided by Code.resolve.
            while let Some((_, name, index)) = catches.next_if(|&(pc, ..)| pc == i) {
                flow.handlers[index].index = pool.class(name);
            }
            if !flow.live[i] {
                continue;
            }
            match insn {
                Insn::Jump(condition, label, _) => {
                    let target = self.target(*label)?;
                    let wide = self.wide(i, target);
                    let position = jump(out, *condition, wide);
                    jumps.push(Relocation {
                        origin: position,
                        position: position + 1,
                        target: *label,
                        wide,
                    });
                }
                Insn::Switch(table) => dispatch(table, out, base, &mut jumps)?,
                _ => encode(insn, pool, out)?,
            }
        }
        let length = count(out.len() - base, "method code exceeds 65535 bytes")?;
        out[base - 4..base].copy_from_slice(&u32::from(length).to_be_bytes());
        for relocation in jumps {
            let target = offsets[self.target(relocation.target)?];
            relocation.patch(out, base, target)?;
        }
        offsets.push(length);
        exceptions(out, &flow.handlers, &offsets)?;
        let attributes = out.len();
        u2(out, 0);
        let lines = self.write_lines(out, &offsets, length)?;
        let mut refs = MapReferences {
            pool,
            offsets: &offsets,
            classes: Vec::new(),
        };
        let maps = flow.write_maps(out, &mut refs)?;
        let annotations = sites
            .map(|s| s.resolve(&self, &flow, &offsets).map(Box::new))
            .transpose()?;
        Ok(Prepared {
            bytes,
            attributes,
            lines,
            maps,
            classes: refs.classes,
            annotations,
        })
    }

    fn write_lines(
        &self,
        out: &mut Vec<u8>,
        offsets: &[u16],
        length: u16,
    ) -> Result<Option<usize>> {
        if self.lines.is_empty() {
            return Ok(None);
        }
        let at = out.len();
        let table = begin(out, 0);
        u2(out, 0);
        // A code fragment or eliminated instruction can share a bytecode
        // position with its successor. Keep only the last mark at that PC.
        let mut previous = None;
        for (index, &(i, line)) in self.lines.iter().enumerate() {
            let offset = offsets[i];
            if offset == length
                || previous == Some(line)
                || self
                    .lines
                    .get(index + 1)
                    .is_some_and(|&(next, _)| offsets[next] == offset)
            {
                continue;
            }
            u2(out, offset);
            u2(out, line);
            previous = Some(line);
        }
        let n = count((out.len() - table - 2) / 4, "too many line numbers")?;
        if n == 0 {
            out.truncate(at);
            return Ok(None);
        }
        out[table..table + 2].copy_from_slice(&n.to_be_bytes());
        end(out, table)?;
        Ok(Some(at))
    }
}

/// A class name is interned once, even when it recurs in a large
/// number of full frames. Its class index is assigned during writing.
struct MapReferences<'a> {
    pool: &'a mut Pool,
    offsets: &'a [u16],
    classes: Vec<(usize, Name)>,
}

impl Flow<'_> {
    fn write_maps(&self, out: &mut Vec<u8>, refs: &mut MapReferences<'_>) -> Result<Option<usize>> {
        let maps = self.entries.iter().flatten().count();
        if maps == 0 {
            return Ok(None);
        }
        let at = out.len();
        let table = begin(out, 0);
        u2(out, count(maps, "too many stack maps")?);
        let mut next = 0;
        let mut previous = self.initial_locals.as_slice();
        for (i, entry) in self.entries.iter().enumerate() {
            if let Some(frame) = entry {
                let offset = refs.offsets[i];
                frame.write(out, refs, offset - next, previous)?;
                next = offset + 1;
                previous = frame.locals();
            }
        }
        end(out, table)?;
        Ok(Some(at))
    }
}

fn jump(out: &mut Vec<u8>, condition: Option<Condition>, wide: bool) -> usize {
    if wide {
        if let Some(test) = condition {
            // Conditional branches have no wide opcode. Reverse the test
            // and skip the goto_w. The fall-through gets its own frame.
            out.extend([!test as u8, 0, 8]);
        }
        out.extend([0xc8, 0, 0, 0, 0]);
        out.len() - 5
    } else {
        out.extend([condition.map_or(0xa7, |c| c as u8), 0, 0]);
        out.len() - 3
    }
}

fn local(out: &mut Vec<u8>, kind: super::Kind, slot: u16, base: u8, compact: u8) {
    if let Ok(index) = u8::try_from(slot) {
        if index < 4 {
            out.push(compact + 4 * (kind as u8) + index);
        } else {
            out.extend([base + kind as u8, index]);
        }
    } else {
        out.extend([0xc4, base + kind as u8]);
        u2(out, slot);
    }
}

fn encode(insn: &Insn, pool: &mut Pool, out: &mut Vec<u8>) -> Result<()> {
    match insn {
        Insn::Plain(op) => out.push(*op as u8),
        Insn::Constant(value) => constant(out, pool, value),
        Insn::Folded(item) => {
            for owner in &item.1 {
                pool.class(owner);
            }
            constant(out, pool, &item.0);
        }
        Insn::ClassLiteral(name) => ldc(out, pool.class(name)),
        Insn::Load(kind, slot) => local(out, *kind, *slot, 0x15, 0x1a),
        Insn::Store(kind, slot) => local(out, *kind, *slot, 0x36, 0x3b),
        Insn::Increment(slot, change) => increment(out, *slot, *change),
        Insn::New(name) | Insn::CheckCast(name) | Insn::InstanceOf(name) => {
            out.push(match insn {
                Insn::New(_) => 0xbb,
                Insn::CheckCast(_) => 0xc0,
                _ => 0xc1,
            });
            u2(out, pool.class(name));
        }
        Insn::NewArray(array, 1) => {
            let element = &array[1..];
            if let Ty::Object(name) = types::descriptor(element)? {
                out.push(0xbd);
                u2(out, pool.class(name));
            } else {
                let atype = match element {
                    "Z" => 4,
                    "C" => 5,
                    "F" => 6,
                    "D" => 7,
                    "B" => 8,
                    "S" => 9,
                    "I" => 10,
                    "J" => 11,
                    _ => return Err("invalid array element descriptor".into()),
                };
                out.extend([0xbc, atype]);
            }
        }
        Insn::NewArray(array, dimensions) => {
            out.push(0xc5);
            u2(out, pool.class(array));
            out.push(*dimensions);
        }
        Insn::Dynamic(site) => {
            out.push(0xba);
            u2(
                out,
                pool.dynamic(&site.name, &site.descriptor, &site.bootstrap)?,
            );
            u2(out, 0);
        }
        Insn::Invoke(kind, member, site) => {
            let (opcode, tag) = match kind {
                Invoke::Virtual => (0xb6, 10),
                Invoke::Special => (0xb7, 10),
                Invoke::Static => (0xb8, 10),
                Invoke::Interface => (0xb9, 11),
                Invoke::SpecialInterface => (0xb7, 11),
                Invoke::StaticInterface => (0xb8, 11),
            };
            out.push(opcode);
            u2(
                out,
                pool.member(tag, &member.owner, &member.name, &member.descriptor, *site),
            );
            if *kind == Invoke::Interface {
                out.extend([types::signature(&member.descriptor, true)?.slots, 0]);
            }
        }
        Insn::Field(kind, member) => {
            out.push(*kind as u8);
            u2(
                out,
                pool.member(9, &member.owner, &member.name, &member.descriptor, None),
            );
        }
        Insn::Return(kind) => out.push(0xac + *kind as u8),
        Insn::Resolve
        | Insn::Unwind { .. }
        | Insn::Conversion(_)
        | Insn::Deferred
        | Insn::Jump(..)
        | Insn::Switch(_)
        | Insn::Spill(_)
        | Insn::SpillEnd
        | Insn::Restore(..) => {
            return Err("unexpanded instruction".into());
        }
    }
    Ok(())
}

fn increment(out: &mut Vec<u8>, slot: u16, change: i16) {
    if let (Ok(index), Ok(delta)) = (u8::try_from(slot), i8::try_from(change)) {
        out.extend([0x84, index, delta.to_be_bytes()[0]]);
    } else {
        out.extend([0xc4, 0x84]);
        u2(out, slot);
        out.extend(change.to_be_bytes());
    }
}

fn constant(out: &mut Vec<u8>, pool: &mut Pool, value: &Constant) {
    match *value {
        Constant::Int(n @ -1..=5) => out.push((n + 3).to_le_bytes()[0]),
        Constant::Int(n @ -128..=127) => out.extend([0x10, n.to_le_bytes()[0]]),
        Constant::Int(n @ -32768..=32767) => {
            out.push(0x11);
            out.extend(&n.to_be_bytes()[2..]);
        }
        Constant::Long(n @ 0..=1) => out.push(0x09 + n.to_le_bytes()[0]),
        Constant::Float(n) if n.to_bits() == 0 => out.push(0x0b),
        Constant::Float(1.0) => out.push(0x0c),
        Constant::Float(2.0) => out.push(0x0d),
        Constant::Double(n) if n.to_bits() == 0 => out.push(0x0e),
        Constant::Double(1.0) => out.push(0x0f),
        Constant::Long(_) | Constant::Double(_) => {
            out.push(0x14);
            u2(out, pool.constant(value));
        }
        _ => ldc(out, pool.constant(value)),
    }
}

fn ldc(out: &mut Vec<u8>, index: u16) {
    if let Ok(one) = u8::try_from(index) {
        out.extend([0x12, one]);
    } else {
        out.push(0x13);
        u2(out, index);
    }
}

/// JVMS §4.7.4 counts long and double as one verification entry, even
/// though the analysis tracks them as two local slots.
fn entries<'a>(mut slots: &[Ty<'a>]) -> impl Iterator<Item = Ty<'a>> {
    std::iter::from_fn(move || {
        let &ty = slots.first()?;
        slots = &slots[ty.slots()..];
        Some(ty)
    })
}

impl<'a> Frame<'a> {
    fn locals(&self) -> &[Ty<'a>] {
        // Omit undefined trailing locals, retaining both slots of a
        // category-two value so prefix comparisons stay slot aligned.
        let end = self
            .locals
            .iter()
            .rposition(|&ty| ty != Ty::Top)
            .map_or(0, |i| i + self.locals[i].slots());
        &self.locals[..end]
    }

    fn write(
        &self,
        out: &mut Vec<u8>,
        refs: &mut MapReferences<'_>,
        delta: u16,
        previous: &[Ty<'_>],
    ) -> Result<()> {
        let locals = self.locals();
        if previous == locals && self.stack.len() <= 1 {
            let empty = self.stack.is_empty();
            if let Ok(n @ 0..=63) = u8::try_from(delta) {
                out.push(if empty { n } else { n + 64 });
            } else {
                out.push(if empty { 251 } else { 247 });
                u2(out, delta);
            }
        } else if self.stack.is_empty()
            && let Some(extra) = locals.strip_prefix(previous)
            && let Ok(n @ 1..=3) = u8::try_from(entries(extra).count())
        {
            out.push(251 + n);
            u2(out, delta);
            for ty in entries(extra) {
                ty.write(out, refs);
            }
        } else if self.stack.is_empty()
            && let Some(removed) = previous.strip_prefix(locals)
            && let Ok(n @ 1..=3) = u8::try_from(entries(removed).count())
        {
            out.push(251 - n);
            u2(out, delta);
        } else {
            out.push(255);
            u2(out, delta);
            u2(out, count(entries(locals).count(), "stack map locals")?);
            for ty in entries(locals) {
                ty.write(out, refs);
            }
            u2(out, count(self.stack.len(), "stack map operands")?);
        }
        for ty in &self.stack {
            ty.write(out, refs);
        }
        Ok(())
    }
}

impl Ty<'_> {
    fn write(self, out: &mut Vec<u8>, refs: &mut MapReferences<'_>) {
        match self {
            Self::Top => out.push(0),
            Self::Int => out.push(1),
            Self::Float => out.push(2),
            Self::Double => out.push(3),
            Self::Long => out.push(4),
            Self::Null => out.push(5),
            Self::This => out.push(6),
            Self::Object(name) => {
                out.push(7);
                refs.classes.push((out.len(), refs.pool.name(name)));
                u2(out, 0);
            }
            Self::Uninit(i) => {
                out.push(8);
                u2(out, refs.offsets[i]);
            }
        }
    }
}

fn exceptions(out: &mut Vec<u8>, handlers: &[Handler<'_>], offsets: &[u16]) -> Result<()> {
    let count_at = out.len();
    u2(out, 0);
    let mut size = 0;
    for handler in handlers {
        let start = offsets[handler.start];
        let end = offsets[handler.end];
        if start == end {
            continue;
        }
        u2(out, start);
        u2(out, end);
        u2(out, offsets[handler.target]);
        u2(out, handler.index);
        size += 1;
    }
    out[count_at..count_at + 2]
        .copy_from_slice(&count(size, "too many exception handlers")?.to_be_bytes());
    Ok(())
}

struct Relocation {
    origin: usize,
    position: usize,
    target: Label,
    wide: bool,
}

impl Relocation {
    fn patch(self, out: &mut [u8], base: usize, target: u16) -> Result<()> {
        let from = count(self.origin - base, "branch offset")?;
        let delta = i32::from(target) - i32::from(from);
        let dest = &mut out[self.position..];
        if self.wide {
            dest[..4].copy_from_slice(&delta.to_be_bytes());
        } else {
            let delta = i16::try_from(delta).map_err(|_| "branch too far")?;
            dest[..2].copy_from_slice(&delta.to_be_bytes());
        }
        Ok(())
    }
}

fn dispatch(
    table: &Switch,
    out: &mut Vec<u8>,
    base: usize,
    jumps: &mut Vec<Relocation>,
) -> Result<()> {
    let origin = out.len();
    let mut target = |out: &mut Vec<u8>, label| {
        jumps.push(Relocation {
            origin,
            position: out.len(),
            target: label,
            wide: true,
        });
        u4(out, 0);
    };
    // Padding aligns the first operand to a word relative to the method.
    out.push(0xab);
    while !(out.len() - base).is_multiple_of(4) {
        out.push(0);
    }
    target(out, table.default);
    let count = i32::try_from(table.cases.len()).map_err(|_| "too many switch cases")?;
    if let Some(keys) = table.dense_range() {
        out[origin] = 0xaa;
        out.extend(keys.start().to_be_bytes());
        out.extend(keys.end().to_be_bytes());
        let mut cases = table.cases.iter().copied().peekable();
        for key in keys {
            let label = cases
                .next_if(|&(n, _)| n == key)
                .map_or(table.default, |(_, l)| l);
            target(out, label);
        }
    } else {
        out.extend(count.to_be_bytes());
        for &(key, label) in &table.cases {
            out.extend(key.to_be_bytes());
            target(out, label);
        }
    }
    Ok(())
}
