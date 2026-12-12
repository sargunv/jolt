use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

use super::{Bootstrap, BootstrapArg, Constant, Invoke, Result, count, u2};

/// `CONSTANT_Utf8` strings have a separate index so their lookup can borrow
/// source strings. All other entries are fixed-size, keyed by their payload.
#[derive(Default)]
pub(super) struct Pool {
    strings: HashMap<Vec<u8>, u16>,
    items: HashMap<Item, u16>,
    slots: usize,
    bytes: Vec<u8>,
    overflow: bool,
    bootstraps: Vec<u16>,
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
    pub(super) fn utf8(&mut self, text: &str) -> u16 {
        if text.is_ascii() && !text.as_bytes().contains(&0) {
            self.encoded(Cow::Borrowed(text.as_bytes()))
        } else {
            self.encoded(Cow::Owned(modified_utf8(text.encode_utf16())))
        }
    }

    pub(super) fn utf16(&mut self, units: &[u16]) -> u16 {
        self.encoded(Cow::Owned(modified_utf8(units.iter().copied())))
    }

    fn encoded(&mut self, text: Cow<'_, [u8]>) -> u16 {
        if let Some(index) = self.strings.get(text.as_ref()) {
            return *index;
        }
        let Ok(length) = u16::try_from(text.len()) else {
            self.overflow = true;
            return 0;
        };
        self.slots += 1;
        let index = u16::try_from(self.slots).unwrap_or_default();
        self.bytes.push(1);
        u2(&mut self.bytes, length);
        self.bytes.extend_from_slice(&text);
        self.strings.insert(text.into_owned(), index);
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

    fn handle(&mut self, kind: Invoke, owner: &str, name: &str, descriptor: &str) -> u16 {
        let (reference, tag) = match kind {
            Invoke::Virtual => (5, 10),
            Invoke::Static => (6, 10),
            Invoke::StaticInterface => (6, 11),
            Invoke::Special if name == "<init>" => (8, 10),
            Invoke::Special => (7, 10),
            Invoke::SpecialInterface => (7, 11),
            Invoke::Interface => (9, 11),
        };
        let member = self.member(tag, owner, name, descriptor);
        self.intern(Item::Handle(reference, member))
    }

    pub(super) fn dynamic(
        &mut self,
        name: &str,
        descriptor: &str,
        bootstrap: &Bootstrap,
    ) -> Result<u16> {
        let method = self.handle(
            Invoke::Static,
            &bootstrap.owner,
            &bootstrap.name,
            &bootstrap.descriptor,
        );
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
                BootstrapArg::Method {
                    kind,
                    owner,
                    name,
                    descriptor,
                } => self.handle(*kind, owner, name, descriptor),
            };
            self.bootstraps.push(id);
        }
        let ty = self.name_and_type(name, descriptor);
        Ok(self.intern(Item::Two(18, index, ty)))
    }

    pub(super) fn take_bootstraps(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.bootstraps)
    }

    pub(super) fn write(self, out: &mut Vec<u8>) -> Result<()> {
        if self.overflow {
            return Err("class file limit exceeded: UTF-8 constant exceeds 65535 bytes".into());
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
fn modified_utf8(units: impl Iterator<Item = u16>) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(units.size_hint().0);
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
    }
    bytes
}
