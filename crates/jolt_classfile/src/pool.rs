use std::hash::BuildHasher;

use hashbrown::{HashMap, HashTable, hash_map::Entry, hash_table};

use super::{Bootstrap, BootstrapArg, Constant, Invoke, Result, count, u2};

/// The serialized pool owns the keys for `CONSTANT_Utf8`. Offsets remain
/// valid when the buffer grows. All other entries have fixed-size keys.
pub(super) struct Pool {
    strings: HashTable<Utf8>,
    items: HashMap<Item, u16>,
    slots: usize,
    bytes: Vec<u8>,
    scratch: Vec<u8>,
    overflow: bool,
    bootstraps: Vec<u16>,
}

struct Utf8 {
    start: usize,
    length: u16,
    index: u16,
}

impl Utf8 {
    fn bytes<'a>(&self, pool: &'a [u8]) -> &'a [u8] {
        &pool[self.start..self.start + usize::from(self.length)]
    }
}

#[derive(Eq, Hash, PartialEq)]
enum Item {
    One(u8, u16),
    Handle(u8, u16),
    Two(u8, u16, u16),
    Bits32(u8, [u8; 4]),
    Bits64(u8, [u8; 8]),
}

impl Pool {
    pub(super) fn new() -> Self {
        Self {
            strings: HashTable::with_capacity(12),
            items: HashMap::with_capacity(12),
            slots: 0,
            bytes: Vec::with_capacity(256),
            scratch: Vec::new(),
            overflow: false,
            bootstraps: Vec::new(),
        }
    }

    pub(super) fn utf8(&mut self, text: &str) -> u16 {
        if text.is_ascii() && !text.as_bytes().contains(&0) {
            self.encoded(text.as_bytes())
        } else {
            self.modified(text.encode_utf16())
        }
    }

    pub(super) fn utf16(&mut self, units: &[u16]) -> u16 {
        self.modified(units.iter().copied())
    }

    fn modified(&mut self, units: impl Iterator<Item = u16>) -> u16 {
        let mut bytes = std::mem::take(&mut self.scratch);
        modified_utf8(&mut bytes, units);
        let index = self.encoded(&bytes);
        bytes.clear();
        self.scratch = bytes;
        index
    }

    fn encoded(&mut self, text: &[u8]) -> u16 {
        let Ok(length) = u16::try_from(text.len()) else {
            self.overflow = true;
            return 0;
        };
        let hasher = self.items.hasher();
        let entry = match self.strings.entry(
            hasher.hash_one(text),
            |key| key.bytes(&self.bytes) == text,
            |key| hasher.hash_one(key.bytes(&self.bytes)),
        ) {
            hash_table::Entry::Occupied(entry) => return entry.get().index,
            hash_table::Entry::Vacant(entry) => entry,
        };
        self.slots += 1;
        let index = u16::try_from(self.slots).unwrap_or_default();
        self.bytes.push(1);
        u2(&mut self.bytes, length);
        let start = self.bytes.len();
        self.bytes.extend_from_slice(text);
        entry.insert(Utf8 {
            start,
            length,
            index,
        });
        index
    }

    fn intern(&mut self, key: Item) -> u16 {
        let entry = match self.items.entry(key) {
            Entry::Occupied(entry) => return *entry.get(),
            Entry::Vacant(entry) => entry,
        };
        self.slots += 1;
        let index = u16::try_from(self.slots).unwrap_or_default();
        match *entry.key() {
            Item::Handle(kind, reference) => {
                self.bytes.extend([15, kind]);
                u2(&mut self.bytes, reference);
            }
            Item::One(tag, value) => {
                self.bytes.push(tag);
                u2(&mut self.bytes, value);
            }
            Item::Two(tag, a, b) => {
                self.bytes.push(tag);
                u2(&mut self.bytes, a);
                u2(&mut self.bytes, b);
            }
            Item::Bits32(tag, bits) => {
                self.bytes.push(tag);
                self.bytes.extend(bits);
            }
            Item::Bits64(tag, bits) => {
                self.bytes.push(tag);
                self.bytes.extend(bits);
                self.slots += 1;
            }
        }
        entry.insert(index);
        index
    }

    pub(super) fn constant(&mut self, value: &Constant) -> u16 {
        let key = match value {
            Constant::Int(int) => Item::Bits32(3, int.to_be_bytes()),
            Constant::Float(float) => Item::Bits32(4, float.to_be_bytes()),
            Constant::Long(long) => Item::Bits64(5, long.to_be_bytes()),
            Constant::Double(double) => Item::Bits64(6, double.to_be_bytes()),
            Constant::String(text) => Item::One(8, self.utf8(text)),
            Constant::Utf16(units) => Item::One(8, self.utf16(units)),
        };
        self.intern(key)
    }

    pub(super) fn class(&mut self, name: &str) -> u16 {
        let utf8 = self.utf8(name);
        self.intern(Item::One(7, utf8))
    }

    pub(super) fn module(&mut self, name: &str) -> u16 {
        let utf8 = self.utf8(name);
        self.intern(Item::One(19, utf8))
    }

    pub(super) fn package(&mut self, name: &str) -> u16 {
        let utf8 = self.utf8(name);
        self.intern(Item::One(20, utf8))
    }

    pub(super) fn member(&mut self, tag: u8, owner: &str, name: &str, descriptor: &str) -> u16 {
        let owner = self.class(owner);
        let ty = self.name_and_type(name, descriptor);
        self.intern(Item::Two(tag, owner, ty))
    }

    pub(super) fn name_and_type(&mut self, name: &str, descriptor: &str) -> u16 {
        let name = self.utf8(name);
        let descriptor = self.utf8(descriptor);
        self.intern(Item::Two(12, name, descriptor))
    }

    pub(super) fn dynamic(
        &mut self,
        name: &str,
        descriptor: &str,
        bootstrap: &Bootstrap,
    ) -> Result<u16> {
        let member = self.member(10, &bootstrap.owner, &bootstrap.name, &bootstrap.descriptor);
        let method = self.intern(Item::Handle(6, member));
        if self.bootstraps.is_empty() {
            self.bootstraps.push(0);
        }
        // The bootstrap index is zero-based, unlike constant pool indices.
        let index = self.bootstraps[0];
        self.bootstraps[0] = index.checked_add(1).ok_or("too many bootstrap methods")?;
        self.bootstraps.extend([
            method,
            count(bootstrap.arguments.len(), "too many bootstrap arguments")?,
        ]);
        for arg in &bootstrap.arguments {
            let id = match arg {
                BootstrapArg::Int(value) => self.constant(&Constant::Int(*value)),
                BootstrapArg::Class(name) => self.class(name),
                BootstrapArg::String(text) => {
                    let utf8 = self.utf8(text);
                    self.intern(Item::One(8, utf8))
                }
                BootstrapArg::GetField {
                    owner,
                    name,
                    descriptor,
                } => {
                    let field = self.member(9, owner, name, descriptor);
                    self.intern(Item::Handle(1, field))
                }
                BootstrapArg::MethodType(signature) => {
                    let text = self.utf8(signature);
                    self.intern(Item::One(16, text))
                }
                BootstrapArg::Method(handle) => {
                    let tag = match handle.kind {
                        Invoke::StaticInterface | Invoke::SpecialInterface | Invoke::Interface => {
                            11
                        }
                        _ => 10,
                    };
                    let member = self.member(tag, &handle.owner, &handle.name, &handle.descriptor);
                    self.intern(Item::Handle(handle.reference_kind(), member))
                }
            };
            self.bootstraps.push(id);
        }
        let ty = self.name_and_type(name, descriptor);
        Ok(self.intern(Item::Two(18, index, ty)))
    }

    pub(super) fn take_bootstraps(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.bootstraps)
    }

    pub(super) fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    pub(super) fn write(self, out: &mut Vec<u8>) -> Result<()> {
        if self.overflow {
            return Err(crate::Error::limit("UTF-8 constant exceeds 65535 bytes"));
        }
        u2(
            out,
            count(self.slots + 1, "too many constant pool entries")?,
        );
        out.extend(self.bytes);
        Ok(())
    }
}

/// JVMS §4.4.7. A NUL occupies two bytes. Supplementary characters encode
/// as two three-byte sequences, one per surrogate.
fn modified_utf8(bytes: &mut Vec<u8>, units: impl Iterator<Item = u16>) {
    for unit in units {
        let [high, low] = unit.to_be_bytes();
        let continuation = 0x80 | (low & 0x3f);
        match unit {
            1..=0x7f => bytes.push(low),
            0..=0x7ff => bytes.extend([0xc0 | (high << 2) | (low >> 6), continuation]),
            _ => bytes.extend([
                0xe0 | (high >> 4),
                0x80 | ((high & 0xf) << 2) | (low >> 6),
                continuation,
            ]),
        }
        if bytes.len() > usize::from(u16::MAX) {
            break;
        }
    }
}
