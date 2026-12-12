//! Bytecode, branch relocation, and Code subattributes.

use super::{
    Code, Condition, Constant, Insn, Invoke, Label, Switch,
    frame::{Frame, Handler},
    types::{self, Ty},
};
use crate::{Pool, Result, access, count, u2, u4};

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

impl Code {
    pub(crate) fn write(
        &self,
        pool: &mut Pool,
        out: &mut Vec<u8>,
        owner: &str,
        flags: u16,
        name: &str,
        descriptor: &str,
    ) -> Result<()> {
        let signature = types::signature(descriptor, flags & access::STATIC == 0)?;
        let flow = self.analyze(owner, name, flags, &signature)?;
        let start = begin(out, pool.utf8("Code"));
        u2(out, count(flow.max_stack, "operand stack too deep")?);
        u2(out, count(flow.max_locals, "too many local variables")?);
        u4(out, 0);
        let base = out.len();
        let mut offsets = Vec::with_capacity(self.insns.len());
        let mut jumps = Vec::new();
        for (i, insn) in self.insns.iter().enumerate() {
            let offset = count(out.len() - base, "method code exceeds 65535 bytes")?;
            offsets.push(offset);
            if !flow.live[i] {
                continue;
            }
            match insn {
                Insn::Jump(condition, label) => {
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
                Insn::Spill | Insn::Restore(..) => {
                    flow.expand(self, i, |op| encode(&op, pool, out))?;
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
        exceptions(out, pool, &flow.handlers, &offsets)?;
        let maps = flow.entries.iter().flatten().count();
        let attributes = out.len();
        u2(out, 0);
        let mut n = u16::from(maps > 0) + u16::from(!self.lines.is_empty());
        n += self.write_annotations(out, pool, &flow, &offsets)?;
        out[attributes..attributes + 2].copy_from_slice(&n.to_be_bytes());
        if maps > 0 {
            let table = begin(out, pool.utf8("StackMapTable"));
            u2(out, count(maps, "too many stack maps")?);
            let mut next = 0;
            let mut previous = None;
            for (i, entry) in flow.entries.iter().enumerate() {
                if let Some(frame) = entry {
                    let offset = offsets[i];
                    frame.write(out, pool, &offsets, offset - next, previous)?;
                    next = offset + 1;
                    previous = Some(frame.locals.as_slice());
                }
            }
            end(out, table)?;
        }
        if !self.lines.is_empty() {
            let table = begin(out, pool.utf8("LineNumberTable"));
            u2(out, 0);
            let mut last = None;
            for &(i, line) in &self.lines {
                if let Some(&offset) = offsets.get(i)
                    && offset < length
                {
                    if last == Some(offset) {
                        out.truncate(out.len() - 4);
                    }
                    u2(out, offset);
                    u2(out, line);
                    last = Some(offset);
                }
            }
            let n = count((out.len() - table - 2) / 4, "too many line numbers")?;
            out[table..table + 2].copy_from_slice(&n.to_be_bytes());
            end(out, table)?;
        }
        end(out, start)
    }
}

fn jump(out: &mut Vec<u8>, condition: Option<Condition>, wide: bool) -> usize {
    if wide {
        if let Some(test) = condition {
            // Conditional branches have no wide opcode. Reverse the test
            // and skip the goto_w. The fall-through gets its own frame.
            let base = if matches!(test, Condition::Null | Condition::NonNull) {
                0xc6
            } else {
                0x99
            };
            let inverse = ((test as u8 - base) ^ 1) + base;
            out.extend([inverse, 0, 8]);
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
        Insn::ClassLiteral(name) => ldc(out, pool.class(name)),
        Insn::Load(kind, slot) => local(out, *kind, *slot, 0x15, 0x1a),
        Insn::Store(kind, slot) => local(out, *kind, *slot, 0x36, 0x3b),
        Insn::Increment(slot, change) => {
            if let (Ok(index), Ok(delta)) = (u8::try_from(*slot), i8::try_from(*change)) {
                out.extend([0x84, index, delta.to_be_bytes()[0]]);
            } else {
                out.extend([0xc4, 0x84]);
                u2(out, *slot);
                out.extend(change.to_be_bytes());
            }
        }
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
        Insn::Invoke(kind, member) => {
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
                pool.member(tag, &member.owner, &member.name, &member.descriptor),
            );
            if *kind == Invoke::Interface {
                out.extend([types::signature(&member.descriptor, true)?.slots, 0]);
            }
        }
        Insn::Field(kind, member) => {
            out.push(*kind as u8);
            u2(
                out,
                pool.member(9, &member.owner, &member.name, &member.descriptor),
            );
        }
        Insn::Return(kind) => out.push(0xac + *kind as u8),
        Insn::Jump(..) | Insn::Switch(_) | Insn::Spill | Insn::Restore(..) => {
            return Err("unexpanded instruction".into());
        }
    }
    Ok(())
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

impl Frame<'_> {
    fn write(
        &self,
        out: &mut Vec<u8>,
        pool: &mut Pool,
        offsets: &[u16],
        delta: u16,
        previous: Option<&[Ty<'_>]>,
    ) -> Result<()> {
        if previous == Some(&self.locals) && self.stack.len() <= 1 {
            let empty = self.stack.is_empty();
            if let Ok(n @ 0..=63) = u8::try_from(delta) {
                out.push(if empty { n } else { n + 64 });
            } else {
                out.push(if empty { 251 } else { 247 });
                u2(out, delta);
            }
        } else {
            out.push(255); // full_frame
            u2(out, delta);
            let position = out.len();
            u2(out, 0);
            let mut i = 0;
            let mut entries = 0;
            while i < self.locals.len() {
                let ty = self.locals[i];
                ty.write(out, pool, offsets);
                entries += 1;
                i += ty.slots();
            }
            out[position..position + 2]
                .copy_from_slice(&count(entries, "stack map locals")?.to_be_bytes());
            u2(out, count(self.stack.len(), "stack map operands")?);
        }
        for ty in &self.stack {
            ty.write(out, pool, offsets);
        }
        Ok(())
    }
}

impl Ty<'_> {
    fn write(self, out: &mut Vec<u8>, pool: &mut Pool, offsets: &[u16]) {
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
                u2(out, pool.class(name));
            }
            Self::Uninit(i) => {
                out.push(8);
                u2(out, offsets[i]);
            }
        }
    }
}

fn exceptions(
    out: &mut Vec<u8>,
    pool: &mut Pool,
    handlers: &[Handler<'_>],
    offsets: &[u16],
) -> Result<()> {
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
        u2(out, handler.exception.map_or(0, |name| pool.class(name)));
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
    // A table has one more header word. Each lookup needs two words.
    if let (Some(&(low, _)), Some(&(high, _))) = (table.cases.first(), table.cases.last())
        && i64::from(high) - i64::from(low) + 2 <= 2 * i64::from(count)
    {
        out[origin] = 0xaa;
        out.extend(low.to_be_bytes());
        out.extend(high.to_be_bytes());
        let mut cases = table.cases.iter().copied().peekable();
        for key in low..=high {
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
