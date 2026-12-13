/*
 * Copyright (c) 2019, 2024, Oracle and/or its affiliates. All rights reserved.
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

//! Constant pool assignment follows javac's `PoolWriter`. A new entry gets
//! its index before it refers to any other constants. Its dependencies
//! join the tail of the same FIFO, skipping entries already in the pool.
use std::hash::BuildHasher;

use hashbrown::{HashMap, HashTable, hash_table};

use super::{Bootstrap, BootstrapArg, Constant, Invoke, MethodHandle, Result, count, u2};

pub(super) struct Pool {
    pub(super) referenced: Vec<String>,
    strings: HashTable<Name>,
    names: Vec<Utf8>,
    nested_names: Vec<String>,
    text: Vec<u8>,
    scratch: Vec<u8>,
    items: HashMap<Item, u16>,
    pending: Vec<Item>,
    slots: usize,
    bytes: Vec<u8>,
    overflow: Option<&'static str>,
    bootstraps: Vec<BootstrapKey>,
    deferred_methods: Vec<Item>,
    bootstrap_indices: HashTable<u16>,
}

// A spelling gets a stable identity as soon as it is used in a key.
// Its CONSTANT_Utf8 index stays zero until the pool actually needs it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct Name(u16);

struct Utf8 {
    start: usize,
    length: u16,
    index: u16,
    nested: Option<u16>,
}

impl Utf8 {
    fn bytes<'a>(&self, text: &'a [u8]) -> &'a [u8] {
        &text[self.start..self.start + usize::from(self.length)]
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct Member {
    // Resolve.findMethod creates a new symbol for each public Object
    // method found on an interface. The identity follows its handle.
    site: Option<u32>,
    tag: u8,
    owner: Name,
    name: Name,
    descriptor: Name,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Item {
    Utf8(Name),
    Named(u8, Name),
    Member(Member),
    Handle(u8, Member),
    NameAndType(Name, Name),
    InvokeDynamic(u16, Name, Name),
    PrimitiveClass(Name),
    // A ClassDesc for the binary name, or an EnumDesc for its constant.
    Descriptor(Name, Option<Name>),
    Bits32(u8, [u8; 4]),
    Bits64(u8, [u8; 8]),
}

#[derive(Eq, Hash, PartialEq)]
struct BootstrapKey {
    method: Member,
    arguments: Vec<Item>,
}

impl Pool {
    pub(super) fn new() -> Self {
        Self {
            referenced: Vec::new(),
            strings: HashTable::with_capacity(12),
            names: Vec::with_capacity(12),
            nested_names: Vec::new(),
            text: Vec::with_capacity(128),
            scratch: Vec::new(),
            items: HashMap::with_capacity(12),
            pending: Vec::with_capacity(7),
            slots: 0,
            bytes: Vec::with_capacity(256),
            overflow: None,
            bootstraps: Vec::new(),
            deferred_methods: Vec::new(),
            bootstrap_indices: HashTable::new(),
        }
    }

    pub(super) fn utf8(&mut self, text: &str) -> u16 {
        let name = self.spelling(text);
        self.intern(Item::Utf8(name))
    }

    pub(super) fn utf16(&mut self, units: &[u16]) -> u16 {
        let name = self.modified(units.iter().copied());
        self.intern(Item::Utf8(name))
    }

    fn spelling(&mut self, text: &str) -> Name {
        if text.is_ascii() && !text.as_bytes().contains(&0) {
            self.encoded(text.as_bytes())
        } else {
            self.modified(text.encode_utf16())
        }
    }

    fn modified(&mut self, units: impl Iterator<Item = u16>) -> Name {
        let mut bytes = std::mem::take(&mut self.scratch);
        modified_utf8(&mut bytes, units);
        let index = self.encoded(&bytes);
        bytes.clear();
        self.scratch = bytes;
        index
    }

    fn encoded(&mut self, text: &[u8]) -> Name {
        let Ok(length) = u16::try_from(text.len()) else {
            self.overflow = Some("UTF-8 constant exceeds 65535 bytes");
            return self.encoded(&[]);
        };
        let hasher = self.items.hasher();
        let entry = match self.strings.entry(
            hasher.hash_one(text),
            |id| self.names[usize::from(id.0)].bytes(&self.text) == text,
            |id| hasher.hash_one(self.names[usize::from(id.0)].bytes(&self.text)),
        ) {
            hash_table::Entry::Occupied(entry) => return *entry.get(),
            hash_table::Entry::Vacant(entry) => entry,
        };
        let Ok(id) = u16::try_from(self.names.len()) else {
            // Every distinct spelling requires a pool slot. Keep an existing
            // key usable until write() reports the class-file limit.
            self.slots = usize::from(u16::MAX);
            return Name(0);
        };
        self.names.push(Utf8 {
            start: self.text.len(),
            length,
            index: 0,
            nested: None,
        });
        self.text.extend_from_slice(text);
        entry.insert(Name(id));
        Name(id)
    }

    fn enqueue(&mut self, item: Item) -> u16 {
        let index = match item {
            Item::Utf8(name) => &mut self.names[usize::from(name.0)].index,
            _ => self.items.entry(item).or_default(),
        };
        if *index == 0 && self.slots < usize::from(u16::MAX) {
            self.slots += 1;
            *index = u16::try_from(self.slots).unwrap_or_default();
            if matches!(item, Item::Bits64(..)) {
                self.slots += 1;
            }
            self.pending.push(item);
        }
        *index
    }

    fn intern(&mut self, item: Item) -> u16 {
        let index = self.enqueue(item);
        let mut next = 0;
        while next < self.pending.len() {
            self.write_constant(self.pending[next]);
            next += 1;
        }
        self.pending.clear();
        index
    }

    fn reference(&mut self, dependency: Item) {
        let id = self.enqueue(dependency);
        u2(&mut self.bytes, id);
    }

    fn write_constant(&mut self, item: Item) {
        match item {
            Item::Utf8(name) => {
                let text = &self.names[usize::from(name.0)];
                self.bytes.push(1);
                u2(&mut self.bytes, text.length);
                self.bytes.extend_from_slice(text.bytes(&self.text));
            }
            Item::Named(tag, name) => {
                if matches!(tag, 7 | 16) {
                    self.enter_inner(name, tag == 16);
                }
                self.bytes.push(tag);
                self.reference(Item::Utf8(name));
            }
            Item::Member(member) => {
                self.bytes.push(member.tag);
                self.reference(Item::Named(7, member.owner));
                self.reference(Item::NameAndType(member.name, member.descriptor));
            }
            Item::Handle(kind, member) => {
                self.bytes.extend([15, kind]);
                self.reference(Item::Member(member));
            }
            Item::NameAndType(name, descriptor) => {
                self.enter_inner(descriptor, true);
                self.bytes.push(12);
                self.reference(Item::Utf8(name));
                self.reference(Item::Utf8(descriptor));
            }
            Item::InvokeDynamic(bootstrap, name, descriptor) => {
                self.write_dynamic(18, bootstrap, name, descriptor);
            }
            Item::PrimitiveClass(name) => {
                // TransPatterns.makePrimitive uses the primitive signature
                // as the dynamic constant's name. All share one bootstrap.
                let method = self.member_key(
                    10,
                    "java/lang/invoke/ConstantBootstraps",
                    "primitiveClass",
                    concat!(
                        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;",
                        "Ljava/lang/Class;)Ljava/lang/Class;"
                    ),
                );
                let bootstrap = self.bootstrap_index(BootstrapKey {
                    method,
                    arguments: Vec::new(),
                });
                let descriptor = self.name("Ljava/lang/Class;");
                self.write_dynamic(17, bootstrap, name, descriptor);
            }
            Item::Descriptor(owner, constant) => {
                let (bootstrap, descriptor) = self.descriptor_bootstrap(owner, constant);
                let name = self.spelling("invoke");
                self.write_dynamic(17, bootstrap, name, descriptor);
            }
            Item::Bits32(tag, bits) => {
                self.bytes.push(tag);
                self.bytes.extend(bits);
            }
            Item::Bits64(tag, bits) => {
                self.bytes.push(tag);
                self.bytes.extend(bits);
            }
        }
    }

    fn write_dynamic(&mut self, tag: u8, bootstrap: u16, name: Name, descriptor: Name) {
        self.bytes.push(tag);
        u2(&mut self.bytes, bootstrap);
        self.reference(Item::NameAndType(name, descriptor));
    }

    pub(super) fn constant(&mut self, value: &Constant) -> u16 {
        let key = match value {
            Constant::Int(int) => Item::Bits32(3, int.to_be_bytes()),
            // Java Float and Double equality canonicalizes all NaNs and
            // distinguishes negative zero, as does DataOutputStream.
            Constant::Float(float) if float.is_nan() => {
                Item::Bits32(4, 0x7fc0_0000_u32.to_be_bytes())
            }
            Constant::Float(float) => Item::Bits32(4, float.to_be_bytes()),
            Constant::Long(long) => Item::Bits64(5, long.to_be_bytes()),
            Constant::Double(double) if double.is_nan() => {
                Item::Bits64(6, 0x7ff8_0000_0000_0000_u64.to_be_bytes())
            }
            Constant::Double(double) => Item::Bits64(6, double.to_be_bytes()),
            Constant::String(text) => Item::Named(8, self.spelling(text)),
            Constant::Utf16(units) => Item::Named(8, self.modified(units.iter().copied())),
        };
        self.intern(key)
    }

    // Bootstrap arguments and stack-map types can be named long before
    // they get a constant pool entry. Retain the original UTF-8 spelling
    // only for possible nested types, once per interned name.
    pub(super) fn name(&mut self, text: &str) -> Name {
        let name = self.spelling(text);
        let entry = &mut self.names[usize::from(name.0)];
        if entry.nested.is_none() && text.contains('$') {
            entry.nested = u16::try_from(self.nested_names.len()).ok();
            self.nested_names.push(text.into());
        }
        name
    }

    fn enter_inner(&mut self, name: Name, descriptor: bool) {
        let Some(i) = self.names[usize::from(name.0)].nested else {
            return;
        };
        let text = std::mem::take(&mut self.nested_names[usize::from(i)]);
        if descriptor || text.starts_with('[') {
            self.refer_descriptor(&text);
        } else if !text.is_empty() {
            self.referenced.push(text);
        }
    }

    fn refer_descriptor(&mut self, descriptor: &str) {
        if descriptor.contains('$') {
            for part in descriptor.split_terminator(';') {
                if let Some((_, name)) = part.split_once('L')
                    && name.contains('$')
                {
                    self.referenced.push(name.into());
                }
            }
        }
    }

    pub(super) fn descriptor(&mut self, descriptor: &str) -> u16 {
        self.refer_descriptor(descriptor);
        self.utf8(descriptor)
    }

    pub(super) fn class(&mut self, name: &str) -> u16 {
        let name = self.name(name);
        self.named_class(name)
    }

    pub(super) fn named_class(&mut self, name: Name) -> u16 {
        self.intern(Item::Named(7, name))
    }

    pub(super) fn module(&mut self, name: &str) -> u16 {
        let name = self.spelling(name);
        self.intern(Item::Named(19, name))
    }

    pub(super) fn package(&mut self, name: &str) -> u16 {
        let name = self.spelling(name);
        self.intern(Item::Named(20, name))
    }

    fn member_key(&mut self, tag: u8, owner: &str, name: &str, descriptor: &str) -> Member {
        Member {
            site: None,
            tag,
            owner: self.name(owner),
            name: self.spelling(name),
            descriptor: self.name(descriptor),
        }
    }

    pub(super) fn member(
        &mut self,
        tag: u8,
        owner: &str,
        name: &str,
        descriptor: &str,
        site: Option<u32>,
    ) -> u16 {
        let mut member = self.member_key(tag, owner, name, descriptor);
        member.site = site;
        self.intern(Item::Member(member))
    }

    pub(super) fn name_and_type(&mut self, name: &str, descriptor: &str) -> u16 {
        let name = self.spelling(name);
        let descriptor = self.name(descriptor);
        self.intern(Item::NameAndType(name, descriptor))
    }

    fn handle_key(&mut self, handle: &MethodHandle) -> Item {
        let tag = match handle.kind {
            Invoke::StaticInterface | Invoke::SpecialInterface | Invoke::Interface => 11,
            _ => 10,
        };
        let mut member = self.member_key(tag, &handle.owner, &handle.name, &handle.descriptor);
        member.site = handle.lookup_site;
        Item::Handle(handle.reference_kind(), member)
    }

    pub(super) fn deferred_methods(&mut self, handles: &[MethodHandle]) {
        self.deferred_methods = handles.iter().map(|h| self.handle_key(h)).collect();
    }

    fn bootstrap_argument(&mut self, arg: &BootstrapArg) -> Result<Item> {
        Ok(match arg {
            BootstrapArg::Int(value) => Item::Bits32(3, value.to_be_bytes()),
            BootstrapArg::Class(name) => Item::Named(7, self.name(name)),
            BootstrapArg::PrimitiveClass(signature) => {
                Item::PrimitiveClass(self.spelling(signature))
            }
            BootstrapArg::String(text) => Item::Named(8, self.spelling(text)),
            BootstrapArg::EnumDesc { owner, name } => Item::Descriptor(
                self.spelling(&owner.replace('/', ".")),
                Some(self.spelling(name)),
            ),
            BootstrapArg::Utf16(units) => Item::Named(8, self.modified(units.iter().copied())),
            BootstrapArg::GetField {
                owner,
                name,
                descriptor,
            } => Item::Handle(1, self.member_key(9, owner, name, descriptor)),
            BootstrapArg::MethodType(signature) => Item::Named(16, self.name(signature)),
            BootstrapArg::Method(handle) => self.handle_key(handle),
            BootstrapArg::DeferredMethod(index) => *self
                .deferred_methods
                .get(*index)
                .ok_or("unresolved bootstrap method handle")?,
        })
    }

    pub(super) fn dynamic(
        &mut self,
        name: &str,
        descriptor: &str,
        bootstrap: &Bootstrap,
    ) -> Result<u16> {
        count(bootstrap.arguments.len(), "too many bootstrap arguments")?;
        let key = BootstrapKey {
            method: self.member_key(10, &bootstrap.owner, &bootstrap.name, &bootstrap.descriptor),
            arguments: bootstrap
                .arguments
                .iter()
                .map(|a| self.bootstrap_argument(a))
                .collect::<Result<_>>()?,
        };
        let index = self.bootstrap_index(key);
        let name = self.spelling(name);
        let descriptor = self.name(descriptor);
        Ok(self.intern(Item::InvokeDynamic(index, name, descriptor)))
    }

    /// `TransPatterns.createEnumDesc` wraps EnumDesc.of(ClassDesc.of(owner),
    /// constant) in two calls to ConstantBootstraps.invoke. The class
    /// descriptor is itself a loadable constant shared by all its labels.
    fn descriptor_bootstrap(&mut self, owner: Name, constant: Option<Name>) -> (u16, Name) {
        let (descriptor, arguments) = if let Some(constant) = constant {
            let factory = self.member_key(
                10,
                "java/lang/Enum$EnumDesc",
                "of",
                "(Ljava/lang/constant/ClassDesc;Ljava/lang/String;)Ljava/lang/Enum$EnumDesc;",
            );
            (
                "Ljava/lang/Enum$EnumDesc;",
                vec![
                    Item::Handle(6, factory),
                    Item::Descriptor(owner, None),
                    Item::Named(8, constant),
                ],
            )
        } else {
            let factory = self.member_key(
                11,
                "java/lang/constant/ClassDesc",
                "of",
                "(Ljava/lang/String;)Ljava/lang/constant/ClassDesc;",
            );
            (
                "Ljava/lang/constant/ClassDesc;",
                vec![Item::Handle(6, factory), Item::Named(8, owner)],
            )
        };
        let method = self.member_key(
            10,
            "java/lang/invoke/ConstantBootstraps",
            "invoke",
            concat!(
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;",
                "Ljava/lang/Class;Ljava/lang/invoke/MethodHandle;[Ljava/lang/Object;)",
                "Ljava/lang/Object;"
            ),
        );
        let index = self.bootstrap_index(BootstrapKey { method, arguments });
        (index, self.name(descriptor))
    }

    fn bootstrap_index(&mut self, key: BootstrapKey) -> u16 {
        let hasher = self.items.hasher();
        match self.bootstrap_indices.entry(
            hasher.hash_one(&key),
            |id| self.bootstraps[usize::from(*id)] == key,
            |id| hasher.hash_one(&self.bootstraps[usize::from(*id)]),
        ) {
            hash_table::Entry::Occupied(entry) => *entry.get(),
            hash_table::Entry::Vacant(entry) => {
                let Ok(len) = u16::try_from(self.bootstraps.len() + 1) else {
                    self.overflow = Some("too many bootstrap methods");
                    return 0;
                };
                let id = len - 1;
                self.bootstraps.push(key);
                entry.insert(id);
                id
            }
        }
    }

    pub(super) fn take_bootstraps(&mut self) -> Vec<u16> {
        if self.bootstraps.is_empty() {
            return Vec::new();
        }
        // ClassWriter.writeBootstrapMethods first enters every static
        // argument. A dynamic argument can append another bootstrap to
        // this queue. Visit each exactly once before writing any handles.
        self.utf8("BootstrapMethods");
        let size = 1 + self
            .bootstraps
            .iter()
            .map(|key| 2 + key.arguments.len())
            .sum::<usize>();
        let mut words = Vec::with_capacity(size);
        words.push(0);
        let mut index = 0;
        while index < self.bootstraps.len() {
            let len = self.bootstraps[index].arguments.len();
            words.extend([0, u16::try_from(len).unwrap_or_default()]);
            for i in 0..len {
                words.push(self.intern(self.bootstraps[index].arguments[i]));
            }
            index += 1;
        }
        let methods = std::mem::take(&mut self.bootstraps);
        self.bootstrap_indices.clear();
        words[0] = u16::try_from(methods.len()).unwrap_or_default();
        let mut offset = 1;
        for key in methods {
            words[offset] = self.intern(Item::Handle(6, key.method));
            offset += 2 + key.arguments.len();
        }
        words
    }

    pub(super) fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    pub(super) fn write(self, out: &mut Vec<u8>) -> Result<()> {
        if let Some(reason) = self.overflow {
            return Err(crate::Error::limit(reason));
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
