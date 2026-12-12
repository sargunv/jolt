//! Java 25 class file generation (JVMS §§4, 6).
//!
//! Names use JVM internal form (`java/lang/String`), types use field or
//! method descriptors. Each method owns its labels and instructions until it
//! is installed in its class. Only [`Class::finish`] publishes bytes.

pub mod access;
mod annotations;
mod code;
mod concat;
mod module;
mod pool;

pub use annotations::{
    Annotation, Annotations, ElementValue, MethodMetadata, TypeAnnotation, TypeStep, TypeTarget,
};
pub use code::{
    Bootstrap, BootstrapArg, Code, Condition, Field, Invoke, Kind, Label, MethodHandle, Op,
};
pub use module::{Exports, Module, Provides, Requires};
use pool::Pool;

type Result<T> = std::result::Result<T, Error>;

/// Encoding limits are part of the class file contract (JVMS §4.11).
/// Keep them distinct from invalid instructions supplied to the writer.
#[derive(Debug)]
pub enum Error {
    Limit {
        reason: &'static str,
        method: Option<Box<(String, String)>>,
    },
    Invalid(String),
}

impl Error {
    fn limit(reason: &'static str) -> Self {
        Self::Limit {
            reason,
            method: None,
        }
    }

    fn in_method(self, name: &str, descriptor: &str) -> Self {
        match self {
            Self::Limit { reason, .. } => Self::Limit {
                reason,
                method: Some(Box::new((name.into(), descriptor.into()))),
            },
            Self::Invalid(message) => Self::Invalid(format!("{name}{descriptor}: {message}")),
        }
    }
}

impl From<&str> for Error {
    fn from(value: &str) -> Self {
        Self::Invalid(value.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::Limit { reason, method } => {
                if let Some(key) = method {
                    write!(f, "{}{}: ", key.0, key.1)?;
                }
                write!(f, "class file limit exceeded: {reason}")
            }
        }
    }
}

impl std::error::Error for Error {}

/// A value representable by one constant load or a field's `ConstantValue`.
#[derive(Debug, Clone)]
pub enum Constant {
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    String(String),
    /// A Java string literal containing isolated surrogate code units.
    Utf16(Vec<u16>),
}

/// Class file under construction. Each class owns a fresh constant pool.
pub struct Class {
    flags: u16,
    name: String,
    this: u16,
    parent: u16,
    pool: Pool,
    interfaces: Vec<u16>,
    fields: Members,
    methods: Members,
    attributes: Members,
    sealed: bool,
    error: Option<Error>,
}

#[derive(Default)]
struct Members {
    count: usize,
    bytes: Vec<u8>,
}

fn u2(out: &mut Vec<u8>, n: u16) {
    out.extend(n.to_be_bytes());
}

fn u4(out: &mut Vec<u8>, n: u32) {
    out.extend(n.to_be_bytes());
}

fn count(n: usize, what: &'static str) -> Result<u16> {
    u16::try_from(n).map_err(|_| Error::limit(what))
}

impl Members {
    fn header(&mut self, flags: u16, name: u16, descriptor: u16, attributes: u16) {
        self.count += 1;
        for n in [flags, name, descriptor, attributes] {
            u2(&mut self.bytes, n);
        }
    }

    fn write(self, bytes: &mut Vec<u8>) -> Result<()> {
        u2(bytes, count(self.count, "too many fields or methods")?);
        bytes.extend(self.bytes);
        Ok(())
    }
}

impl Class {
    #[must_use]
    pub fn new(flags: u16, name: &str, super_name: &str) -> Self {
        let mut class = Self::header(
            flags,
            name,
            (name != "java/lang/Object").then_some(super_name),
        );
        if flags & access::MODULE != 0 {
            class.error = Some("module-info requires a Module attribute".into());
        }
        class
    }

    fn header(flags: u16, name: &str, parent: Option<&str>) -> Self {
        let mut pool = Pool::new();
        Self {
            flags,
            name: name.into(),
            this: pool.class(name),
            parent: parent.map_or(0, |name| pool.class(name)),
            pool,
            interfaces: Vec::new(),
            fields: Members::default(),
            methods: Members::default(),
            attributes: Members::default(),
            sealed: false,
            error: None,
        }
    }

    pub fn interface(&mut self, name: &str) {
        self.interfaces.push(self.pool.class(name));
    }

    pub fn source_file(&mut self, name: &str) {
        let name = self.pool.utf8(name);
        self.attribute("SourceFile", &[name]);
    }

    fn attribute(&mut self, name: &str, words: &[u16]) {
        self.attributes.count += 1;
        u2(&mut self.attributes.bytes, self.pool.utf8(name));
        let Ok(length) = u32::try_from(words.len() * 2) else {
            self.error = Some(Error::limit("class attribute too large"));
            return;
        };
        u4(&mut self.attributes.bytes, length);
        for word in words {
            u2(&mut self.attributes.bytes, *word);
        }
    }

    /// Declaration annotations on this class.
    pub fn annotations(&mut self, annotations: &Annotations) {
        self.attributes.count += usize::from(annotations.count());
        if let Err(e) = annotations.write(&mut self.attributes.bytes, &mut self.pool) {
            self.error = Some(e);
        }
    }

    /// Identify the declaration enclosing a local or anonymous class.
    /// A field or initializer has no associated method (JVMS §4.7.7).
    pub fn enclosing_method(&mut self, owner: &str, method: Option<(&str, &str)>) {
        let owner = self.pool.class(owner);
        let index = method.map_or(0, |(name, desc)| self.pool.name_and_type(name, desc));
        self.attribute("EnclosingMethod", &[owner, index]);
    }

    /// A nest host lists every member. Each member points back to its host.
    /// Entries contain the binary name, direct declaring type, simple name
    /// and source access flags. A local or anonymous class has no declaring
    /// type. Anonymous classes also have no simple name.
    pub fn nest(&mut self, host: &str, members: &[(&str, &str, &str, u16)]) {
        if members.is_empty() {
            return;
        }
        let Ok(size) = u16::try_from(members.len()) else {
            self.error = Some(Error::limit("too many nested types"));
            return;
        };
        let host_id = self.pool.class(host);
        let mut nest = vec![size];
        let mut inner = vec![size];
        for &(name, owner, simple, flags) in members {
            let class = self.pool.class(name);
            nest.push(class);
            if simple.is_empty() {
                inner.extend([class, 0, 0, flags]);
            } else {
                let declaring = if owner.is_empty() {
                    0
                } else {
                    self.pool.class(owner)
                };
                inner.extend([class, declaring, self.pool.utf8(simple), flags]);
            }
        }
        if host == self.name {
            self.attribute("NestMembers", &nest);
        } else {
            self.attribute("NestHost", &[host_id]);
        }
        self.attribute("InnerClasses", &inner);
    }

    /// Generic class signature (JVMS §4.7.9).
    pub fn signature(&mut self, signature: &str) {
        let index = self.pool.utf8(signature);
        self.attribute("Signature", &[index]);
    }

    /// Direct permitted subtypes of a sealed class or interface (JVMS §4.7.31).
    /// An empty list denotes an unsealed declaration.
    pub fn permitted_subclasses(&mut self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        if self.sealed || self.flags & access::FINAL != 0 {
            self.error = Some("invalid or duplicate PermittedSubclasses attribute".into());
            return;
        }
        let Ok(size) = u16::try_from(names.len()) else {
            self.error = Some(Error::limit("too many permitted subclasses"));
            return;
        };
        self.sealed = true;
        let mut words = Vec::with_capacity(names.len() + 1);
        words.push(size);
        words.extend(names.iter().map(|name| self.pool.class(name)));
        self.attribute("PermittedSubclasses", &words);
    }

    /// Record components in declaration order (JVMS §4.7.30).
    pub fn record<'a>(
        &mut self,
        components: impl ExactSizeIterator<
            Item = (&'a str, &'a str, Option<&'a str>, Option<&'a Annotations>),
        >,
    ) {
        self.attributes.count += 1;
        let result = annotations::attribute(
            &mut self.attributes.bytes,
            &mut self.pool,
            "Record",
            |out, pool| {
                u2(out, count(components.len(), "too many record components")?);
                for (name, ty, signature, annotations) in components {
                    u2(out, pool.utf8(name));
                    u2(out, pool.utf8(ty));
                    u2(
                        out,
                        u16::from(signature.is_some()) + annotations.map_or(0, Annotations::count),
                    );
                    if let Some(signature) = signature {
                        write_signature(out, pool, signature);
                    }
                    if let Some(annotations) = annotations {
                        annotations.write(out, pool)?;
                    }
                }
                Ok(())
            },
        );
        if let Err(error) = result {
            self.error = Some(error);
        }
    }

    pub fn field(&mut self, flags: u16, name: &str, descriptor: &str, value: Option<Constant>) {
        self.field_with_metadata(flags, name, descriptor, value, None, None);
    }

    pub fn field_with_metadata(
        &mut self,
        flags: u16,
        name: &str,
        descriptor: &str,
        value: Option<Constant>,
        signature: Option<&str>,
        annotations: Option<&Annotations>,
    ) {
        if self.error.is_some() {
            return;
        }
        if let Err(error) = code::types::field(descriptor, value.as_ref()) {
            self.error = Some(Error::Invalid(format!("{name}: {error}")));
            return;
        }
        self.fields.header(
            flags,
            self.pool.utf8(name),
            self.pool.utf8(descriptor),
            u16::from(value.is_some())
                + u16::from(signature.is_some())
                + annotations.map_or(0, Annotations::count),
        );
        if let Some(annotations) = annotations
            && let Err(e) = annotations.write(&mut self.fields.bytes, &mut self.pool)
        {
            self.error = Some(e);
            return;
        }
        if let Some(signature) = signature {
            write_signature(&mut self.fields.bytes, &mut self.pool, signature);
        }
        if let Some(value) = value {
            let out = &mut self.fields.bytes;
            u2(out, self.pool.utf8("ConstantValue"));
            u4(out, 2);
            u2(out, self.pool.constant(&value));
        }
    }

    pub fn method(&mut self, flags: u16, name: &str, descriptor: &str, body: Option<Code>) {
        self.method_with_metadata(
            flags,
            name,
            descriptor,
            body,
            &[],
            &MethodMetadata::default(),
        );
    }

    pub fn method_with_metadata(
        &mut self,
        flags: u16,
        name: &str,
        descriptor: &str,
        body: Option<Code>,
        exceptions: &[String],
        metadata: &MethodMetadata<'_>,
    ) {
        if self.error.is_some() {
            return;
        }
        if body.is_some() != (flags & (access::NATIVE | access::ABSTRACT) == 0) {
            self.error = Some(Error::Invalid(format!(
                "{name}{descriptor}: incorrect presence of Code attribute"
            )));
            return;
        }
        let parameters = &metadata.method_parameters;
        self.methods.header(
            flags,
            self.pool.utf8(name),
            self.pool.utf8(descriptor),
            u16::from(body.is_some())
                + u16::from(!exceptions.is_empty())
                + u16::from(metadata.signature.is_some())
                + u16::from(!parameters.is_empty())
                + metadata.count(),
        );
        if let Err(e) = metadata.write(&mut self.methods.bytes, &mut self.pool) {
            self.error = Some(e);
            return;
        }
        if let Some(signature) = metadata.signature {
            write_signature(&mut self.methods.bytes, &mut self.pool, signature);
        }
        if !parameters.is_empty() {
            let out = &mut self.methods.bytes;
            let Ok(n) = u8::try_from(parameters.len()) else {
                self.error = Some(Error::limit("too many method parameters"));
                return;
            };
            u2(out, self.pool.utf8("MethodParameters"));
            u4(out, 1 + 4 * u32::from(n));
            out.push(n);
            for &(name, flags) in parameters {
                u2(out, name.map_or(0, |name| self.pool.utf8(name)));
                u2(out, flags);
            }
        }
        if !exceptions.is_empty() {
            let Ok(n) = u16::try_from(exceptions.len()) else {
                self.error = Some(Error::limit("too many declared exceptions"));
                return;
            };
            let out = &mut self.methods.bytes;
            u2(out, self.pool.utf8("Exceptions"));
            u4(out, 2 + 2 * u32::from(n));
            u2(out, n);
            for name in exceptions {
                u2(out, self.pool.class(name));
            }
        }
        if let Some(body) = body
            && let Err(error) = body.write(
                &mut self.pool,
                &mut self.methods.bytes,
                &self.name,
                flags,
                name,
                descriptor,
            )
        {
            self.error = Some(error.in_method(name, descriptor));
        }
    }

    /// Serialize this class, including all code attributes.
    ///
    /// # Errors
    /// Reports an invalid instruction sequence or a JVM encoding limit.
    pub fn finish(mut self) -> Result<Vec<u8>> {
        if self.flags == access::MODULE
            && (!self.interfaces.is_empty() || self.fields.count != 0 || self.methods.count != 0)
        {
            return Err("module-info cannot declare interfaces, fields or methods".into());
        }
        let words = self.pool.take_bootstraps();
        if !words.is_empty() {
            self.attribute("BootstrapMethods", &words);
        }
        if let Some(error) = self.error {
            return Err(error);
        }
        // JVMS §4.1: 24 fixed bytes including all five table counts.
        let mut bytes = Vec::with_capacity(
            24 + self.pool.byte_len()
                + self.interfaces.len() * 2
                + self.fields.bytes.len()
                + self.methods.bytes.len()
                + self.attributes.bytes.len(),
        );
        u4(&mut bytes, 0xcafe_babe);
        u2(&mut bytes, 0);
        u2(&mut bytes, 69);
        self.pool.write(&mut bytes)?;
        u2(&mut bytes, self.flags);
        u2(&mut bytes, self.this);
        u2(&mut bytes, self.parent);
        u2(
            &mut bytes,
            count(self.interfaces.len(), "too many interfaces")?,
        );
        for interface in self.interfaces {
            u2(&mut bytes, interface);
        }
        self.fields.write(&mut bytes)?;
        self.methods.write(&mut bytes)?;
        self.attributes.write(&mut bytes)?;
        Ok(bytes)
    }
}

fn write_signature(out: &mut Vec<u8>, pool: &mut Pool, signature: &str) {
    u2(out, pool.utf8("Signature"));
    u4(out, 2);
    u2(out, pool.utf8(signature));
}
