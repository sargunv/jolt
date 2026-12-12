//! Relocate Code type annotations along with the instructions they describe.
//! A fragment's instruction and handler numbers are independent. A slot is
//! unique to its local for the entire body, including any appended fragment.

use super::{Code, Insn, frame::Flow, types::Ty};
use crate::{Pool, Result, TypeAnnotation, TypeTarget as Target, annotations::Position, count};

#[derive(Debug, Default)]
pub(super) struct Sites {
    entries: Vec<(Location, TypeAnnotation)>,
    open: Vec<(u16, TypeAnnotation)>,
}

impl Sites {
    pub(super) fn relocate(&mut self, offset: impl Fn(usize) -> usize) {
        for (location, _) in &mut self.entries {
            match location {
                Location::Instruction(i) | Location::ScopeEnd(i) => *i = offset(*i),
                Location::Handler(_) => (),
            }
        }
    }

    pub(super) fn local_slots(&mut self) -> impl Iterator<Item = &mut u16> {
        fn local(t: &mut TypeAnnotation) -> Option<&mut u16> {
            match &mut t.target {
                Target::Local(slot) | Target::Resource(slot) => Some(slot),
                _ => None,
            }
        }
        let closed = self.entries.iter_mut().filter_map(|(_, t)| local(t));
        let open = self
            .open
            .iter_mut()
            .flat_map(|(slot, t)| std::iter::once(slot).chain(local(t)));
        closed.chain(open)
    }
}

#[derive(Debug, Clone, Copy)]
enum Location {
    Instruction(usize),
    Handler(usize),
    ScopeEnd(usize),
}

impl Code {
    /// Attach type uses to the next instruction, upcoming catch alternatives,
    /// or a local's slot. The slot's lifetime begins after its first store.
    pub fn annotate(&mut self, types: Vec<TypeAnnotation>) {
        if types.is_empty() {
            return;
        }
        let sites = self.sites.get_or_insert_with(Box::default);
        for t in types {
            let site = match t.target {
                Target::Local(slot) | Target::Resource(slot) => {
                    sites.open.push((slot, t));
                    continue;
                }
                Target::Catch(i) => Location::Handler(self.catches.len().saturating_add(i)),
                Target::New
                | Target::InstanceOf
                | Target::ConstructorReference
                | Target::MethodReference
                | Target::ConstructorReferenceArgument(_)
                | Target::MethodReferenceArgument(_)
                | Target::Cast(_)
                | Target::ConstructorArgument(_)
                | Target::MethodArgument(_) => Location::Instruction(self.insns.len()),
                _ => {
                    self.invalid = true;
                    return;
                }
            };
            sites.entries.push((site, t));
        }
    }

    /// Close type annotation ranges for the locals allocated in this scope.
    /// Unclosed ranges extend to the end of the method. Stack maps track
    /// the lifetime of each individual slot through [`Self::release_local`].
    pub fn end_locals(&mut self, first_slot: u16) {
        if let Some(sites) = self.sites.as_mut() {
            while sites
                .open
                .last()
                .is_some_and(|&(slot, _)| slot >= first_slot)
            {
                if let Some((_, t)) = sites.open.pop() {
                    sites
                        .entries
                        .push((Location::ScopeEnd(self.insns.len()), t));
                }
            }
        }
    }

    pub(super) fn append_sites(&mut self, mut other: Sites) {
        for (loc, _) in &mut other.entries {
            match loc {
                Location::Instruction(i) | Location::ScopeEnd(i) => *i += self.insns.len(),
                Location::Handler(i) => *i = i.saturating_add(self.catches.len()),
            }
        }
        let sites = self.sites.get_or_insert_with(Box::default);
        sites.entries.append(&mut other.entries);
        sites.open.append(&mut other.open);
    }

    /// Within a basic block, a store initializes its slot until the next
    /// frame. At a join only the initialized slots of the merged frame carry
    /// over. The work is linear in instructions and retained frame entries.
    fn ranges(&self, locals: &mut [Ranges], flow: &Flow<'_>, offsets: &[u16]) {
        let mut frames = flow
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, f)| f.as_ref().map(|frame| (i, frame)))
            .peekable();
        for (i, insn) in self.insns.iter().enumerate() {
            if let Some((_, frame)) = frames.next_if(|(pc, _)| *pc == i) {
                let end = offsets[frames.peek().map_or(self.insns.len(), |&(pc, _)| pc)];
                for (ranges, ty) in locals.iter_mut().zip(&frame.locals) {
                    if *ty != Ty::Top {
                        ranges.extend(offsets[i], end);
                    }
                }
            }
            if let Insn::Store(_, slot) = insn
                && flow.live[i]
                && let Some(ranges) = locals.get_mut(usize::from(*slot))
            {
                let end = offsets[frames.peek().map_or(self.insns.len(), |&(pc, _)| pc)];
                ranges.extend(offsets[i + 1], end);
            }
        }
    }
}

enum Resolved {
    Instruction(u16),
    Handler(u16),
    Local(u16),
}

pub(super) struct CodeAnnotations {
    entries: Vec<(Resolved, TypeAnnotation)>,
    locals: Vec<Ranges>,
}

impl CodeAnnotations {
    pub(super) fn write(&self, out: &mut Vec<u8>, pool: &mut Pool) -> Result<u16> {
        let entries = self.entries.iter().map(|(site, annotation)| {
            let position = match *site {
                Resolved::Instruction(pc) => Position::Instruction(pc),
                Resolved::Handler(index) => Position::Handler(index),
                Resolved::Local(slot) => Position::Ranges(&self.locals[usize::from(slot)].spans),
            };
            (annotation, position)
        });
        crate::annotations::write_types(out, pool, &entries)
    }
}

impl Sites {
    pub(super) fn resolve(
        mut self,
        code: &Code,
        flow: &Flow<'_>,
        offsets: &[u16],
    ) -> Result<CodeAnnotations> {
        let end = Location::ScopeEnd(code.insns.len());
        self.entries
            .extend(self.open.into_iter().map(|(_, t)| (end, t)));
        let mut locals = Vec::new();
        for (location, t) in &self.entries {
            if let (Location::ScopeEnd(i), Target::Local(slot) | Target::Resource(slot)) =
                (location, t.target)
            {
                let slot = usize::from(slot);
                if locals.len() <= slot {
                    locals.resize_with(slot + 1, Ranges::default);
                }
                locals[slot].limit = offsets[*i];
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
        let mut result = Vec::with_capacity(self.entries.len());
        for (location, t) in self.entries {
            let pos = match location {
                Location::Instruction(i) => {
                    let next = offsets.get(i + 1).ok_or("missing annotated instruction")?;
                    if offsets[i] == *next {
                        continue;
                    }
                    Resolved::Instruction(offsets[i])
                }
                Location::Handler(i) => {
                    let Some(index) = exceptions.get(i).ok_or("missing annotated catch")? else {
                        continue;
                    };
                    Resolved::Handler(*index)
                }
                Location::ScopeEnd(_) => {
                    let (Target::Local(slot) | Target::Resource(slot)) = t.target else {
                        return Err("invalid local variable annotation".into());
                    };
                    let ranges = &locals[usize::from(slot)].spans;
                    if ranges.is_empty() {
                        continue;
                    }
                    Resolved::Local(slot)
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
    limit: u16,
    spans: Vec<(u16, u16)>,
}

impl Ranges {
    fn extend(&mut self, start: u16, end: u16) {
        let end = end.min(self.limit);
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
