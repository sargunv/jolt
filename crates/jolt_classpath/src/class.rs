//! The part of a JVMS §4 class file needed for symbol resolution. Pool entries
//! borrow the input, so method bodies and their private constants cost no strings.

use std::{
    collections::HashSet,
    io::{self, Result},
};

use crate::{invalid, valid_name};

/// Deprecation status of a declaration (JLS §9.6.4.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deprecation {
    /// A Deprecated attribute or an ordinary @Deprecated annotation.
    Standard,
    /// An explicit @Deprecated(forRemoval = true).
    Removal,
}

/// Binary declaration with JVM internal names, e.g. `java/util/Map$Entry`.
#[derive(Debug, Clone)]
pub struct Class {
    /// Whether the defining platform module is `jdk.unsupported`.
    pub proprietary: bool,
    /// Deprecation metadata, independent of the JVM access flags.
    pub deprecation: Option<Deprecation>,
    /// Annotation interface semantics used to check and emit annotation uses.
    pub annotation: Option<Box<AnnotationType>>,
    /// Internal name from `this_class`.
    pub name: String,
    /// A non-static member class receives an instance of this type as
    /// the first constructor parameter (JVMS §4.7.6, JLS §8.8.1).
    pub enclosing_class: Option<String>,
    /// The declaring type and simple name recorded in `InnerClasses`, including
    /// static members. Local and anonymous classes have no declaring type.
    pub member_of: Option<(String, String)>,
    /// Directly declared member types, by simple and binary name, including static ones.
    pub member_types: Vec<(String, String)>,
    /// Generic signature from the optional JVMS §4.7.9 attribute.
    pub signature: Option<String>,
    /// JVMS §4.1 access flags, including member visibility from `InnerClasses`.
    pub access: u16,
    /// Internal name of the direct superclass. Object has no superclass.
    pub super_name: Option<String>,
    /// Direct superinterfaces, in declaration order.
    pub interfaces: Vec<String>,
    /// Direct permitted subtypes of a sealed class or interface, in class
    /// file order. Empty for an unsealed declaration.
    pub permitted_subclasses: Vec<String>,
    /// Record components in declaration order. A zero-component record
    /// has an empty list. Other classes have no list.
    pub record_components: Option<Vec<RecordComponent>>,
    /// Declared fields, including synthetic fields.
    pub fields: Vec<Member>,
    /// Declared methods, constructors and the class initializer.
    pub methods: Vec<Member>,
}

/// A component of the `Record` attribute (JVMS §4.7.30).
#[derive(Debug, Clone)]
pub struct RecordComponent {
    /// Unqualified name of the component and its accessor.
    pub name: String,
    /// Erased field descriptor, also the return descriptor of the accessor.
    pub descriptor: String,
    /// Generic type from the component's optional `Signature` attribute.
    pub signature: Option<String>,
}

/// Declaration metadata needed by an annotation's users (JLS §§9.6–9.7).
#[derive(Debug, Default, Clone)]
pub struct AnnotationType {
    /// Visibility of uses in the emitted class file.
    pub retention: Retention,
    /// `ElementType` names. Absence of `Target` differs from an empty target set.
    pub targets: Option<HashSet<String>>,
    /// Internal name of the containing annotation for repeated uses.
    pub container: Option<String>,
    /// `@Documented` on the annotation declaration.
    pub documented: bool,
    /// `@Inherited` on the annotation declaration.
    pub inherited: bool,
    /// Elements for which the declaration supplies an `AnnotationDefault`.
    pub defaults: HashSet<String>,
}

/// java.lang.annotation.RetentionPolicy. CLASS is the language default.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Retention {
    Source,
    #[default]
    Class,
    Runtime,
}

impl Retention {
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "SOURCE" => Some(Self::Source),
            "CLASS" => Some(Self::Class),
            "RUNTIME" => Some(Self::Runtime),
            _ => None,
        }
    }
}

/// A binary field or method. The descriptor uses erased JVM types (JVMS §4.3).
#[derive(Debug, Clone)]
pub struct Member {
    /// Deprecation metadata, independent of the JVM access flags.
    pub deprecation: Option<Deprecation>,
    /// Unqualified name, including special names such as `<init>`.
    pub name: String,
    /// Generic signature from the optional JVMS §4.7.9 attribute.
    pub signature: Option<String>,
    /// Field or method descriptor.
    pub descriptor: String,
    /// JVMS §4.5 or §4.6 access flags.
    pub access: u16,
    /// Field value recorded by the `ConstantValue` attribute, if present.
    pub constant: Option<Constant>,
    /// Erased throws types from a method's `Exceptions` attribute (JVMS §4.7.5).
    pub exceptions: Vec<String>,
}

/// A class-file constant value (JVMS §4.7.2).
#[derive(Debug, Clone, PartialEq)]
pub enum Constant {
    /// Also used for boolean, byte, char and short fields.
    Integer(i32),
    /// A Java long.
    Long(i64),
    /// A Java float.
    Float(f32),
    /// A Java double.
    Double(f64),
    /// A decoded Java string.
    String(String),
    /// A string containing unpaired surrogate code units, impossible in Rust strings.
    Utf16(Vec<u16>),
}

impl Class {
    pub(crate) fn parse(bytes: &[u8], expected: &str, proprietary: bool) -> Result<Self> {
        let mut input = Input(bytes);
        let (major, mut pool) = Pool::header(&mut input)?;
        let mut access = input.u16()?;
        let this = input.u16()?;
        let name = pool.class(this)?;
        if name != expected {
            return Err(invalid(format!(
                "class file declares {name}, expected {expected}"
            )));
        }
        let parent = input.u16()?;
        let super_name = (parent != 0).then(|| pool.class(parent)).transpose()?;
        let interfaces: Vec<_> = (0..input.u16()?)
            .map(|_| pool.class(input.u16()?))
            .collect::<Result<_>>()?;
        if super_name
            .iter()
            .chain(&interfaces)
            .any(|parent| parent == &name)
        {
            return Err(invalid("class extends or implements itself"));
        }
        let mut annotation = (access & 0x2000 != 0).then(Box::<AnnotationType>::default);
        let fields = pool.members(&mut input, true, None)?;
        let methods = pool.members(&mut input, false, annotation.as_deref_mut())?;

        let mut deprecation = None;
        let mut member_of = None;
        let mut member_types = Vec::new();
        let mut signature = None;
        let mut permitted_subclasses = Vec::new();
        let mut record_components = None;
        // The class header alone omits private, protected and static. In
        // particular, protected member classes may have a public header.
        for _ in 0..input.u16()? {
            let (attribute, mut data) = pool.attribute(&mut input)?;
            if attribute == b"Signature" {
                pool.signature(&mut signature, data)?;
            } else if attribute == b"Record" && major >= 60 {
                if record_components.is_some()
                    || super_name.as_deref() != Some("java/lang/Record")
                    || access & 0x0010 == 0
                {
                    return Err(invalid("invalid or duplicate Record attribute"));
                }
                record_components = Some(pool.record(data)?);
            } else if attribute == b"PermittedSubclasses" && major >= 61 {
                // JVMS §4.7.31. A final class cannot have this attribute.
                if access & 0x0010 != 0 || !permitted_subclasses.is_empty() {
                    return Err(invalid(
                        "invalid or duplicate PermittedSubclasses attribute",
                    ));
                }
                let count = data.u16()?;
                if count == 0 {
                    // Java requires at least one permitted subtype. Never
                    // silently treat a sealed binary with none as extensible.
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "unsupported: empty PermittedSubclasses attribute",
                    ));
                }
                permitted_subclasses = (0..count)
                    .map(|_| pool.class(data.u16()?))
                    .collect::<Result<_>>()?;
                data.end()?;
            } else if attribute == b"Deprecated" {
                data.end()?;
                deprecation.get_or_insert(Deprecation::Standard);
            } else if attribute == b"RuntimeVisibleAnnotations" {
                pool.annotations(data, annotation.as_deref_mut(), &mut deprecation)?;
            } else if attribute == b"InnerClasses" {
                pool.inner_classes(data, this, &mut access, &mut member_of, &mut member_types)?;
            }
        }
        input.end()?;
        Ok(Self {
            proprietary,
            deprecation,
            annotation,
            name,
            enclosing_class: member_of
                .as_ref()
                .filter(|_| access & 0x0008 == 0)
                .map(|(owner, _)| owner.clone()),
            member_of,
            member_types,
            signature,
            access,
            super_name,
            interfaces,
            permitted_subclasses,
            record_components,
            fields,
            methods,
        })
    }
}

/// Each nonempty slice begins at the tag byte of one constant. Skip constants
/// irrelevant to the binary API in one pass without decoding their contents.
struct Pool<'a> {
    entries: Vec<&'a [u8]>,
    // A small input may refer to the same 64 KiB string tens of thousands
    // of times. Bound total materialized text as well as archive extraction.
    remaining: usize,
}

impl<'a> Pool<'a> {
    fn header(input: &mut Input<'a>) -> Result<(u16, Self)> {
        if input.array()? != *b"\xca\xfe\xba\xbe" {
            return Err(invalid("bad class file magic"));
        }
        let minor = input.u16()?;
        let major = input.u16()?;
        if !(45..=69).contains(&major) || major >= 56 && minor != 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported: class file version {major}.{minor}, target is Java 25"),
            ));
        }

        Ok((major, Self::read(input)?))
    }

    fn module_symbol(&mut self, index: u16, expected_tag: u8) -> Result<String> {
        match *self.entry(index)? {
            [tag, hi, lo] if tag == expected_tag => self.text(u16::from_be_bytes([hi, lo])),
            _ => Err(invalid("expected module or package constant")),
        }
    }

    fn inner_classes(
        &mut self,
        mut data: Input<'a>,
        this: u16,
        access: &mut u16,
        member_of: &mut Option<(String, String)>,
        member_types: &mut Vec<(String, String)>,
    ) -> Result<()> {
        const MEMBER_FLAGS: u16 = 0x000f;
        let name = self.class_name_index(this)?;
        for _ in 0..data.u16()? {
            let inner = data.u16()?;
            let outer = data.u16()?;
            let simple = data.u16()?;
            let flags = data.u16()?;
            if outer != 0 && simple != 0 && self.class_named(outer, name)? {
                member_types.push((self.text(simple)?, self.class(inner)?));
            }
            if self.class_named(inner, name)? {
                if outer != 0 && simple != 0 {
                    *member_of = Some((self.class(outer)?, self.text(simple)?));
                }
                *access = (*access & !MEMBER_FLAGS) | (flags & MEMBER_FLAGS);
            }
        }
        data.end()
    }

    fn read(input: &mut Input<'a>) -> Result<Self> {
        let count = usize::from(input.u16()?);
        let mut entries: Vec<&[u8]> = Vec::with_capacity(count);
        entries.push(&[]);
        while entries.len() < count {
            let start = input.0;
            let [tag] = input.array()?;
            let len = match tag {
                1 => usize::from(input.u16()?),
                3 | 4 | 9..=12 | 17 | 18 => 4,
                5 | 6 => 8,
                7 | 8 | 16 | 19 | 20 => 2,
                15 => 3,
                _ => return Err(invalid(format!("invalid constant pool tag {tag}"))),
            };
            input.take(len)?;
            entries.push(&start[..start.len() - input.0.len()]);
            if matches!(tag, 5 | 6) {
                // Long and double occupy two slots (JVMS §4.4.5).
                entries.push(&[]);
            }
        }
        if entries.len() != count {
            return Err(invalid("invalid constant pool count"));
        }
        Ok(Self {
            entries,
            remaining: 64 << 20,
        })
    }

    fn entry(&self, index: u16) -> Result<&'a [u8]> {
        self.entries
            .get(usize::from(index))
            .copied()
            .ok_or_else(|| invalid("invalid constant pool index"))
    }

    fn utf8(&self, index: u16) -> Result<&'a [u8]> {
        match self.entry(index)? {
            [1, _, _, text @ ..] => Ok(text),
            _ => Err(invalid("expected CONSTANT_Utf8")),
        }
    }

    fn symbol(&mut self, index: u16) -> Result<&'a [u8]> {
        let bytes = self.utf8(index)?;
        self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or_else(|| invalid("unsupported: expanded class symbols exceed 64 MiB"))?;
        Ok(bytes)
    }

    fn text(&mut self, index: u16) -> Result<String> {
        simd_cesu8::mutf8::decode_strict(self.symbol(index)?)
            .map(std::borrow::Cow::into_owned)
            .map_err(|_| invalid("invalid or unrepresentable modified UTF-8"))
    }

    fn class_name_index(&self, index: u16) -> Result<u16> {
        match *self.entry(index)? {
            [7, hi, lo] => Ok(u16::from_be_bytes([hi, lo])),
            _ => Err(invalid("expected CONSTANT_Class")),
        }
    }

    // Both Class and Utf8 constants can be duplicated. Compare the encoded
    // binary names without allocating strings for unrelated inner classes.
    fn class_named(&mut self, index: u16, name: u16) -> Result<bool> {
        let candidate = self.class_name_index(index)?;
        Ok(candidate == name || self.symbol(candidate)? == self.utf8(name)?)
    }

    fn class(&mut self, index: u16) -> Result<String> {
        let name = self.text(self.class_name_index(index)?)?;
        if !valid_name(&name) {
            return Err(invalid("invalid class or supertype name"));
        }
        Ok(name)
    }

    // Java strings can contain isolated surrogate halves. Decode only these
    // constants as code units. Never replace them with the replacement character.
    fn string_constant(&mut self, index: u16) -> Result<Constant> {
        let mut bytes = self.symbol(index)?;
        if let Ok(text) = simd_cesu8::mutf8::decode_strict(bytes) {
            return Ok(Constant::String(text.into_owned()));
        }

        let mut units = Vec::new();
        while !bytes.is_empty() {
            if let [0xed, hi @ 0xa0..=0xbf, lo @ 0x80..=0xbf, rest @ ..] = bytes {
                units.push(0xd000 | (u16::from(*hi & 63) << 6) | u16::from(*lo & 63));
                bytes = rest;
            } else {
                let end = bytes[1..]
                    .iter()
                    .position(|&b| b == 0xed)
                    .map_or(bytes.len(), |i| i + 1);
                let text = simd_cesu8::mutf8::decode_strict(&bytes[..end]).map_err(invalid)?;
                units.extend(text.encode_utf16());
                bytes = &bytes[end..];
            }
        }
        Ok(Constant::Utf16(units))
    }

    fn constant(&mut self, index: u16, descriptor: &str) -> Result<Constant> {
        let mut value = Input(self.entry(index)?);
        Ok(match (value.array()?, descriptor) {
            ([3], "Z" | "B" | "S" | "C" | "I") => {
                Constant::Integer(i32::from_be_bytes(value.array()?))
            }
            ([4], "F") => Constant::Float(f32::from_be_bytes(value.array()?)),
            ([5], "J") => Constant::Long(i64::from_be_bytes(value.array()?)),
            ([6], "D") => Constant::Double(f64::from_be_bytes(value.array()?)),
            ([8], "Ljava/lang/String;") => self.string_constant(value.u16()?)?,
            _ => return Err(invalid("invalid ConstantValue type")),
        })
    }

    fn attribute(&self, input: &mut Input<'a>) -> Result<(&'a [u8], Input<'a>)> {
        let name = self.utf8(input.u16()?)?;
        let length = u32::from_be_bytes(input.array()?) as usize;
        Ok((name, Input(input.take(length)?)))
    }

    fn signature(&mut self, target: &mut Option<String>, mut data: Input<'a>) -> Result<()> {
        if target.is_some() {
            return Err(invalid("duplicate Signature attribute"));
        }
        *target = Some(self.text(data.u16()?)?);
        data.end()
    }

    fn record(&mut self, mut data: Input<'a>) -> Result<Vec<RecordComponent>> {
        let mut components = Vec::new();
        for _ in 0..data.u16()? {
            let name = self.text(data.u16()?)?;
            if name.is_empty() || name.contains(['.', ';', '[', '/', '<', '>']) {
                return Err(invalid("invalid record component name"));
            }
            let descriptor = self.text(data.u16()?)?;
            let base = descriptor.trim_start_matches('[');
            if descriptor.len() - base.len() > 255
                || !(matches!(base, "B" | "C" | "D" | "F" | "I" | "J" | "S" | "Z")
                    || base
                        .strip_prefix('L')
                        .and_then(|s| s.strip_suffix(';'))
                        .is_some_and(valid_name))
            {
                return Err(invalid("invalid record component descriptor"));
            }
            let mut signature = None;
            for _ in 0..data.u16()? {
                let (attribute, nested) = self.attribute(&mut data)?;
                if attribute == b"Signature" {
                    self.signature(&mut signature, nested)?;
                }
            }
            components.push(RecordComponent {
                name,
                descriptor,
                signature,
            });
        }
        data.end()?;
        let mut names = HashSet::new();
        if components.iter().any(|c| !names.insert(c.name.as_str())) {
            return Err(invalid("duplicate record component"));
        }
        Ok(components)
    }

    /// Decode language-defined meta-annotations. Skip the remaining
    /// values structurally without allocating a tree for third-party metadata.
    fn annotations(
        &mut self,
        mut data: Input<'a>,
        mut annotation: Option<&mut AnnotationType>,
        deprecation: &mut Option<Deprecation>,
    ) -> Result<()> {
        for _ in 0..data.u16()? {
            let descriptor = self.utf8(data.u16()?)?;
            let deprecated = descriptor == b"Ljava/lang/Deprecated;";
            if deprecated {
                deprecation.get_or_insert(Deprecation::Standard);
            }
            if let Some(ty) = annotation.as_deref_mut() {
                ty.documented |= descriptor == b"Ljava/lang/annotation/Documented;";
                ty.inherited |= descriptor == b"Ljava/lang/annotation/Inherited;";
            }
            for _ in 0..data.u16()? {
                let name = self.utf8(data.u16()?)?;
                if deprecated && name == b"forRemoval" {
                    if data.array()? != *b"Z" {
                        return Err(invalid("expected boolean forRemoval"));
                    }
                    if let Constant::Integer(1) = self.constant(data.u16()?, "Z")? {
                        *deprecation = Some(Deprecation::Removal);
                    }
                    continue;
                }
                let Some(ty) = annotation.as_deref_mut() else {
                    Self::skip_value(&mut data, 0)?;
                    continue;
                };
                match (descriptor, name) {
                    (b"Ljava/lang/annotation/Repeatable;", b"value") => {
                        if data.array()? != *b"c" {
                            return Err(invalid("expected repeatable container type"));
                        }
                        let desc = self.text(data.u16()?)?;
                        let name = desc
                            .strip_prefix('L')
                            .and_then(|s| s.strip_suffix(';'))
                            .filter(|s| valid_name(s))
                            .ok_or_else(|| invalid("invalid repeatable container type"))?;
                        ty.container = Some(name.to_owned());
                    }
                    (b"Ljava/lang/annotation/Retention;", b"value") => {
                        let policy =
                            self.enum_value(&mut data, b"Ljava/lang/annotation/RetentionPolicy;")?;
                        ty.retention = Retention::from_name(&policy)
                            .ok_or_else(|| invalid("unknown RetentionPolicy"))?;
                    }
                    (b"Ljava/lang/annotation/Target;", b"value") => {
                        if data.array()? != *b"[" {
                            return Err(invalid("expected ElementType array"));
                        }
                        let mut targets = HashSet::new();
                        for _ in 0..data.u16()? {
                            targets.insert(
                                self.enum_value(&mut data, b"Ljava/lang/annotation/ElementType;")?,
                            );
                        }
                        ty.targets = Some(targets);
                    }
                    _ => Self::skip_value(&mut data, 0)?,
                }
            }
        }
        data.end()
    }

    fn enum_value(&mut self, data: &mut Input<'a>, descriptor: &[u8]) -> Result<String> {
        if data.array()? != *b"e" || self.utf8(data.u16()?)? != descriptor {
            return Err(invalid("invalid meta-annotation enum"));
        }
        self.text(data.u16()?)
    }

    // Class paths can contain untrusted bytecode. Bound recursion independently
    // of the source parser and skip each element_value exactly once (JVMS §4.7.16.1).
    fn skip_value(data: &mut Input<'_>, depth: usize) -> Result<()> {
        if depth > 64 {
            return Err(invalid("unsupported: deeply nested annotation value"));
        }
        let [tag] = data.array()?;
        match tag {
            b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' | b's' | b'c' => {
                data.take(2)?;
            }
            b'e' => {
                data.take(4)?;
            }
            b'@' | b'[' => {
                if tag == b'@' {
                    data.take(2)?;
                }
                for _ in 0..data.u16()? {
                    if tag == b'@' {
                        data.take(2)?;
                    }
                    Self::skip_value(data, depth + 1)?;
                }
            }
            _ => return Err(invalid("invalid annotation value")),
        }
        Ok(())
    }

    fn members(
        &mut self,
        input: &mut Input<'a>,
        fields: bool,
        mut annotation: Option<&mut AnnotationType>,
    ) -> Result<Vec<Member>> {
        let count = input.u16()?;
        let mut members = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let access = input.u16()?;
            let name = self.text(input.u16()?)?;
            let descriptor = self.text(input.u16()?)?;
            let mut signature = None;
            let mut deprecation = None;
            let mut constant = None;
            let mut exceptions = None;
            for _ in 0..input.u16()? {
                let (attribute, mut data) = self.attribute(input)?;
                if attribute == b"Signature" {
                    self.signature(&mut signature, data)?;
                } else if attribute == b"Deprecated" {
                    data.end()?;
                    deprecation.get_or_insert(Deprecation::Standard);
                } else if attribute == b"RuntimeVisibleAnnotations" {
                    self.annotations(data, None, &mut deprecation)?;
                } else if fields && attribute == b"ConstantValue" {
                    if constant.is_some() {
                        return Err(invalid("duplicate ConstantValue attribute"));
                    }
                    constant = Some(self.constant(data.u16()?, &descriptor)?);
                    data.end()?;
                } else if attribute == b"AnnotationDefault"
                    && let Some(ty) = &mut annotation
                {
                    if !ty.defaults.insert(name.clone()) {
                        return Err(invalid("duplicate AnnotationDefault"));
                    }
                    Self::skip_value(&mut data, 0)?;
                    data.end()?;
                } else if !fields && attribute == b"Exceptions" {
                    if exceptions.is_some() {
                        return Err(invalid("duplicate Exceptions attribute"));
                    }
                    exceptions = Some(
                        (0..data.u16()?)
                            .map(|_| self.class(data.u16()?))
                            .collect::<Result<Vec<_>>>()?,
                    );
                    data.end()?;
                }
            }
            members.push(Member {
                deprecation,
                name,
                signature,
                descriptor,
                access,
                constant,
                exceptions: exceptions.unwrap_or_default(),
            });
        }
        Ok(members)
    }
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        self.0.split_off(..n).ok_or_else(truncated)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (bytes, rest) = self.0.split_first_chunk().ok_or_else(truncated)?;
        self.0 = rest;
        Ok(*bytes)
    }

    fn u16(&mut self) -> Result<u16> {
        self.array().map(u16::from_be_bytes)
    }

    fn end(&self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(invalid("trailing class file data"))
        }
    }
}

fn truncated() -> io::Error {
    invalid("truncated class file")
}

/// A dependency from the requires table of a module descriptor (JVMS §4.7.25).
#[derive(Debug, Clone)]
pub struct ModuleRequirement {
    /// Dotted module name.
    pub name: String,
    /// Consumers of this module also read the dependency.
    pub transitive: bool,
    /// A static dependency may be absent when reading a compiled module.
    pub optional: bool,
}

/// Readability of a binary module as seen by one requesting module.
#[derive(Debug)]
pub struct BinaryModule {
    /// Version recorded in a downstream module's requires table.
    pub version: Option<String>,
    /// Dotted dependencies in class-file order, including java.base.
    pub requires: Vec<ModuleRequirement>,
    /// Slash-separated packages exported to the requesting module.
    pub exports: Vec<String>,
    /// A JAR on the module path without an explicit descriptor.
    pub automatic: bool,
}

/// Keep qualified exports until the requesting module is known.
pub(super) struct Descriptor {
    pub name: String,
    pub version: Option<String>,
    pub requires: Vec<ModuleRequirement>,
    pub exports: Vec<(String, Vec<String>)>,
    pub automatic: bool,
    pub do_not_resolve_by_default: bool,
}

impl Descriptor {
    pub(super) fn default_root(&self) -> bool {
        !self.do_not_resolve_by_default
            && self.exports.iter().any(|(_, targets)| targets.is_empty())
    }

    pub(super) fn visible_to(&self, target: &str) -> BinaryModule {
        BinaryModule {
            version: self.version.clone(),
            requires: self.requires.clone(),
            exports: self
                .exports
                .iter()
                .filter(|(_, names)| names.is_empty() || names.iter().any(|n| n == target))
                .map(|(package, _)| package.clone())
                .collect(),
            automatic: self.automatic,
        }
    }

    pub(super) fn parse(bytes: &[u8]) -> Result<Self> {
        let mut input = Input(bytes);
        let (major, mut pool) = Pool::header(&mut input)?;
        if major < 53
            || input.u16()? != 0x8000
            || pool.class(input.u16()?)? != "module-info"
            || input.array::<8>()? != [0; 8]
        {
            return Err(invalid("invalid module descriptor"));
        }
        let mut descriptor = None;
        let mut resolution = None;
        for _ in 0..input.u16()? {
            let (attribute, mut data) = pool.attribute(&mut input)?;
            if attribute == b"ModuleResolution" {
                if resolution.replace(data.u16()?).is_some() {
                    return Err(invalid("duplicate ModuleResolution attribute"));
                }
                data.end()?;
            }
            if attribute != b"Module" {
                continue;
            }
            if descriptor.is_some() {
                return Err(invalid("duplicate Module attribute"));
            }
            let name = pool.module_symbol(data.u16()?, 19)?;
            if name.is_empty() || name.contains('/') {
                return Err(invalid("invalid module name"));
            }
            data.u16()?; // module_flags
            let index = data.u16()?;
            let version = (index != 0).then(|| pool.text(index)).transpose()?;
            let mut requires = Vec::new();
            for _ in 0..data.u16()? {
                let dependency = pool.module_symbol(data.u16()?, 19)?;
                let flags = data.u16()?;
                data.u16()?; // requires_version_index
                requires.push(ModuleRequirement {
                    name: dependency,
                    transitive: flags & 0x0020 != 0,
                    optional: flags & 0x0040 != 0,
                });
            }
            let mut exports = Vec::new();
            for _ in 0..data.u16()? {
                let package = pool.module_symbol(data.u16()?, 20)?;
                if !valid_name(&package) {
                    return Err(invalid("invalid exported package"));
                }
                data.u16()?; // exports_flags
                let targets = (0..data.u16()?)
                    .map(|_| pool.module_symbol(data.u16()?, 19))
                    .collect::<Result<_>>()?;
                exports.push((package, targets));
            }
            // Opens, uses and provides do not grant source-level access.
            for _ in 0..data.u16()? {
                data.take(4)?;
                let count = data.u16()?;
                data.take(2 * usize::from(count))?;
            }
            let uses = data.u16()?;
            data.take(2 * usize::from(uses))?;
            for _ in 0..data.u16()? {
                data.u16()?;
                let count = data.u16()?;
                data.take(2 * usize::from(count))?;
            }
            data.end()?;
            descriptor = Some(Self {
                name,
                version,
                requires,
                exports,
                automatic: false,
                do_not_resolve_by_default: false,
            });
        }
        input.end()?;
        let mut descriptor = descriptor.ok_or_else(|| invalid("missing Module attribute"))?;
        descriptor.do_not_resolve_by_default = resolution.unwrap_or(0) & 1 != 0;
        Ok(descriptor)
    }
}
