//! Symbolic JVM instructions. Concrete opcodes for loads, branches and
//! constants are selected when the method is assembled.

mod annotations;
mod assemble;
mod frame;
pub(super) mod types;

use super::Constant;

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

/// A static bootstrap method and its constant arguments (JVMS §4.7.23).
#[derive(Debug)]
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
    String(String),
    GetField {
        owner: String,
        name: String,
        descriptor: String,
    },
    MethodType(String),
    Method(MethodHandle),
}

#[derive(Debug)]
struct Dynamic {
    name: String,
    descriptor: String,
    bootstrap: Bootstrap,
}

#[derive(Debug)]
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

#[derive(Debug)]
enum Insn {
    Plain(Op),
    Constant(Constant),
    ClassLiteral(String),
    Load(Kind, u16),
    Store(Kind, u16),
    Increment(u16, i16),
    Spill,
    Restore(Label, Kind),
    New(String),
    CheckCast(String),
    InstanceOf(String),
    NewArray(String, u8),
    Invoke(Invoke, Box<Member>),
    Dynamic(Box<Dynamic>),
    Field(Field, Box<Member>),
    Jump(Option<Condition>, Label),
    Switch(Box<Switch>),
    Return(Kind),
}

#[derive(Debug)]
struct Switch {
    default: Label,
    cases: Vec<(i32, Label)>,
}

impl Switch {
    fn targets(&self) -> impl Iterator<Item = Label> + '_ {
        std::iter::once(self.default).chain(self.cases.iter().map(|&(_, label)| label))
    }
}

#[derive(Debug)]
struct Catch {
    start: Label,
    end: Label,
    target: Label,
    exception: Option<String>,
}

#[derive(Debug)]
enum Reference {
    Local(u16, String),
    Operand(usize, String),
}

/// A method body or a relocatable fragment. Labels must be local to it.
#[derive(Debug, Default)]
pub struct Code {
    insns: Vec<Insn>,
    labels: Vec<Option<usize>>,
    lines: Vec<(usize, u16)>,
    sites: Option<Box<annotations::Sites>>,
    catches: Vec<Catch>,
    references: Vec<Reference>,
    invalid: bool,
    switch_bytes: usize,
}

impl Code {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn label(&mut self) -> Label {
        let id = self.labels.len();
        self.labels.push(None);
        Label(id)
    }

    /// Bind a label to the next instruction. A referenced label must be
    /// bound exactly once.
    pub fn bind(&mut self, label: Label) {
        match self.labels.get_mut(label.0) {
            Some(slot @ None) => *slot = Some(self.insns.len()),
            _ => self.invalid = true,
        }
    }

    /// Give this slot its declared reference type for stack-map joins.
    /// The caller must check all assignments against that type and reserve
    /// the slot for this variable throughout the method.
    pub fn reference_local(&mut self, slot: u16, name: String) {
        self.references.push(Reference::Local(slot, name));
    }

    /// Bind a value-producing branch target with the common type of the
    /// top operand. The incoming values must all be assignment-compatible
    /// with this internal class name or array descriptor.
    pub fn bind_reference(&mut self, label: Label, name: String) {
        self.bind(label);
        self.references
            .push(Reference::Operand(self.insns.len(), name));
    }

    pub fn line(&mut self, line: u16) {
        if let Some((pc, old)) = self.lines.last_mut() {
            if *pc == self.insns.len() {
                *old = line;
                return;
            }
            if *old == line {
                return;
            }
        }
        self.lines.push((self.insns.len(), line));
    }

    /// Move a self-contained code fragment here, rebasing its labels.
    pub fn append(&mut self, mut other: Self) {
        let base = self.insns.len();
        if base == 0
            && self.labels.is_empty()
            && self.lines.is_empty()
            && self.sites.is_none()
            && self.catches.is_empty()
            && self.references.is_empty()
            && !self.invalid
        {
            *self = other;
            return;
        }
        self.invalid |= other.invalid;
        self.switch_bytes += other.switch_bytes;
        if !self.labels.is_empty() {
            for catch in &mut other.catches {
                catch.start.0 += self.labels.len();
                catch.end.0 += self.labels.len();
                catch.target.0 += self.labels.len();
            }
            for insn in &mut other.insns {
                match insn {
                    Insn::Jump(_, label) | Insn::Restore(label, _) => label.0 += self.labels.len(),
                    Insn::Switch(table) => {
                        table.default.0 += self.labels.len();
                        for (_, label) in &mut table.cases {
                            label.0 += self.labels.len();
                        }
                    }
                    _ => (),
                }
            }
        }
        self.references.extend(
            other
                .references
                .into_iter()
                .map(|reference| match reference {
                    Reference::Operand(pc, ty) => Reference::Operand(pc + base, ty),
                    local @ Reference::Local(..) => local,
                }),
        );
        if let Some(sites) = other.sites {
            self.append_sites(*sites);
        }
        self.insns.extend(other.insns);
        self.catches.extend(other.catches);
        self.labels
            .extend(other.labels.into_iter().map(|pos| pos.map(|i| i + base)));
        self.lines
            .extend(other.lines.into_iter().map(|(i, line)| (i + base, line)));
    }

    /// Insert straight-line value conversions at their original expression
    /// sites after the common result type becomes known. Sites must be in
    /// instruction order. A branch to a site enters its conversion, and a
    /// surrounding exception region covers it. Relocate all offsets once.
    pub fn insert_conversions(&mut self, conversions: impl IntoIterator<Item = (Label, Self)>) {
        if self.invalid {
            return;
        }
        let mut offsets = Vec::with_capacity(self.insns.len() + 1);
        let mut original = std::mem::take(&mut self.insns).into_iter();
        let mut rewritten = Vec::with_capacity(original.len());
        for (site, code) in conversions {
            let Some(&Some(pc)) = self.labels.get(site.0) else {
                self.invalid = true;
                return;
            };
            if pc < offsets.len()
                || pc - offsets.len() >= original.len()
                || code.invalid
                || !code.labels.is_empty()
                || !code.catches.is_empty()
                || !code.references.is_empty()
                || !code.lines.is_empty()
                || code.sites.is_some()
                || !code
                    .insns
                    .iter()
                    .all(|i| matches!(i, Insn::Plain(_) | Insn::Invoke(..) | Insn::Store(..)))
            {
                self.invalid = true;
                return;
            }
            let preceding = pc - offsets.len();
            offsets.extend(rewritten.len()..=rewritten.len() + preceding);
            rewritten.extend(original.by_ref().take(preceding));
            rewritten.extend(code.insns);
            rewritten.extend(original.by_ref().take(1));
        }
        offsets.extend(rewritten.len()..=rewritten.len() + original.len());
        rewritten.extend(original);
        self.insns = rewritten;
        for pc in self.labels.iter_mut().flatten() {
            *pc = offsets[*pc];
        }
        for (pc, _) in &mut self.lines {
            *pc = offsets[*pc];
        }
        for reference in &mut self.references {
            if let Reference::Operand(pc, _) = reference {
                *pc = offsets[*pc];
            }
        }
        if let Some(sites) = &mut self.sites {
            sites.relocate(&offsets);
        }
    }

    /// Save pending operands across an expression containing exception
    /// handlers. A handler discards the operand stack, including operands
    /// owned by the caller of a relocatable fragment. Only the final frame
    /// pass knows their number, kinds and uninitialized-object identities.
    #[must_use]
    pub fn spill_stack(&mut self) -> Label {
        let start = self.label();
        self.bind(start);
        self.insns.push(Insn::Spill);
        // The number of stores and loads is unknown until frame analysis.
        // Use wide branches in methods containing these variable-size pairs.
        self.switch_bytes += 32768;
        start
    }

    /// Restore saved operands underneath the single expression result.
    pub fn restore_stack(&mut self, start: Label, result: Kind) {
        self.insns.push(Insn::Restore(start, result));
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

    pub fn constant(&mut self, value: Constant) {
        self.insns.push(Insn::Constant(value));
    }

    pub fn load(&mut self, kind: Kind, slot: u16) {
        self.insns.push(Insn::Load(kind, slot));
    }

    /// Turn an instance body into a static body when no instruction needs
    /// its receiver. Relocate local references before computing frames.
    #[must_use]
    pub fn remove_unused_receiver(&mut self) -> bool {
        if self.local_slots().any(|slot| *slot == 0) {
            return false;
        }
        for slot in self.local_slots() {
            *slot -= 1;
        }
        true
    }

    fn local_slots(&mut self) -> impl Iterator<Item = &mut u16> {
        let insns = self.insns.iter_mut().filter_map(|i| match i {
            Insn::Load(_, slot) | Insn::Store(_, slot) | Insn::Increment(slot, _) => Some(slot),
            _ => None,
        });
        let frames = self.references.iter_mut().filter_map(|r| match r {
            Reference::Local(slot, _) => Some(slot),
            Reference::Operand(_, _) => None,
        });
        let annotations = self.sites.iter_mut().flat_map(|s| s.local_slots());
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
        self.insns.push(Insn::Jump(Some(condition), target));
    }

    pub fn goto(&mut self, target: Label) {
        self.insns.push(Insn::Jump(None, target));
    }

    /// Dispatch an int to a case target, falling back to `default`.
    /// Select the smaller of the dense and sparse JVM forms at assembly.
    pub fn switch(&mut self, mut cases: Vec<(i32, Label)>, default: Label) {
        cases.sort_unstable_by_key(|&(key, _)| key);
        self.invalid |= cases.windows(2).any(|pair| pair[0].0 == pair[1].0);
        // lookupswitch is an upper bound including worst-case padding.
        self.switch_bytes += 12 + 8 * cases.len();
        self.insns
            .push(Insn::Switch(Box::new(Switch { default, cases })));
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
