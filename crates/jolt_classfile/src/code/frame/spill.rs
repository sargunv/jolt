//! Spill a stack prefix to private locals around a protected expression.
//! The same expansion drives the verifier and the bytecode writer.

use std::collections::{HashMap, hash_map::Entry};

use super::{Code, Flow, Frame, Insn, Kind, Op, Result};

pub(super) struct Spills {
    next: usize,
    saved: HashMap<usize, Saved>,
}

struct Saved {
    operands: Vec<(Kind, u16)>,
    result: u16,
}

impl Spills {
    fn new(code: &Code, parameters: usize) -> Self {
        let mut next = parameters;
        for insn in &code.insns {
            match insn {
                Insn::Load(kind, slot) | Insn::Store(kind, slot) => {
                    let wide = matches!(kind, Kind::Long | Kind::Double);
                    next = next.max(usize::from(*slot) + 1 + usize::from(wide));
                }
                Insn::Increment(slot, _) => next = next.max(usize::from(*slot) + 1),
                _ => (),
            }
        }
        Self {
            next,
            saved: HashMap::new(),
        }
    }

    fn reserve(&mut self, pc: usize, state: &Frame<'_>) -> Result<()> {
        if let Entry::Vacant(entry) = self.saved.entry(pc) {
            let mut operands = Vec::with_capacity(state.stack.len());
            for ty in &state.stack {
                let slot = u16::try_from(self.next).map_err(|_| "too many spill slots")?;
                operands.push((ty.kind(), slot));
                self.next += ty.slots();
            }
            let result = u16::try_from(self.next).map_err(|_| "too many spill slots")?;
            if !operands.is_empty() {
                self.next += 2; // Reserve space even for a long or double result.
            }
            entry.insert(Saved { operands, result });
        }
        Ok(())
    }
}

impl Flow<'_> {
    pub(super) fn spill(&mut self, code: &Code, pc: usize, state: &mut Frame<'_>) -> Result<()> {
        if matches!(code.insns[pc], Insn::Spill) {
            self.spills
                .get_or_insert_with(|| {
                    Box::new(Spills::new(
                        code,
                        self.max_locals.max(self.local_types.len()),
                    ))
                })
                .reserve(pc, state)?;
        } else if let Insn::Restore(_, kind) = code.insns[pc]
            && !matches!(state.stack.as_slice(), [result] if result.kind() == kind)
        {
            return Err(
                "protected expression must produce one operand of the expected kind".into(),
            );
        }
        self.expand(code, pc, |op| {
            match op {
                Insn::Load(kind, slot) => state.push(state.load(slot, kind)?),
                Insn::Store(kind, slot) => {
                    let value = state.pop(kind)?;
                    state.store(usize::from(slot), value, pc);
                }
                Insn::Plain(Op::Nop) => (),
                _ => return Err("invalid spill instruction".into()),
            }
            Ok(())
        })
    }

    pub(in crate::code) fn expand(
        &self,
        code: &Code,
        pc: usize,
        mut emit: impl FnMut(Insn) -> Result<()>,
    ) -> Result<()> {
        let (start, result) = match code.insns[pc] {
            Insn::Spill => (pc, None),
            Insn::Restore(label, kind) => (code.target(label)?, Some(kind)),
            _ => return Err("invalid spill marker".into()),
        };
        let saved = self
            .spills
            .as_ref()
            .and_then(|s| s.saved.get(&start))
            .ok_or("missing stack spill")?;
        if saved.operands.is_empty() {
            // Keep distinct branch targets at distinct bytecode offsets.
            return emit(Insn::Plain(Op::Nop));
        }
        if let Some(kind) = result {
            emit(Insn::Store(kind, saved.result))?;
            for &(kind, slot) in &saved.operands {
                emit(Insn::Load(kind, slot))?;
            }
            emit(Insn::Load(kind, saved.result))?;
        } else {
            for &(kind, slot) in saved.operands.iter().rev() {
                emit(Insn::Store(kind, slot))?;
            }
        }
        Ok(())
    }
}
