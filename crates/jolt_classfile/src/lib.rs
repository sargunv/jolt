//! Java 25 class file generation (JVMS §§4, 6).
//!
//! Names use JVM internal form (`java/lang/String`), types use field or
//! method descriptors. Each method owns its labels and instructions until it
//! is installed in its class. Only [`Class::finish`] publishes bytes.

pub mod access;
mod annotations;
mod code;
mod concat;
mod pool;

pub use annotations::{
    Annotation, Annotations, ElementValue, MethodMetadata, TypeAnnotation, TypeStep, TypeTarget,
};
pub use code::{Bootstrap, BootstrapArg, Code, Condition, Field, Invoke, Kind, Label, Op};
use pool::Pool;

type Result<T> = std::result::Result<T, String>;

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
    canonical: Option<(String, Vec<u16>)>,
    sealed: bool,
    error: Option<String>,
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

fn count(n: usize, what: &str) -> Result<u16> {
    u16::try_from(n).map_err(|_| format!("class file limit exceeded: {what}"))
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
        let mut pool = Pool::default();
        Self {
            flags,
            name: name.into(),
            this: pool.class(name),
            parent: if name == "java/lang/Object" {
                0
            } else {
                pool.class(super_name)
            },
            pool,
            interfaces: Vec::new(),
            fields: Members::default(),
            methods: Members::default(),
            attributes: Members::default(),
            canonical: None,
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
            self.error = Some("class attribute too large".into());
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
    /// and source access flags. Anonymous classes have no declaring type.
    pub fn nest(&mut self, host: &str, members: &[(&str, &str, &str, u16)]) {
        if members.is_empty() {
            return;
        }
        let Ok(size) = u16::try_from(members.len()) else {
            self.error = Some("too many nested types".into());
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
                inner.extend([class, self.pool.class(owner), self.pool.utf8(simple), flags]);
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
            self.error = Some("too many permitted subclasses".into());
            return;
        };
        self.sealed = true;
        let mut words = Vec::with_capacity(names.len() + 1);
        words.push(size);
        words.extend(names.iter().map(|name| self.pool.class(name)));
        self.attribute("PermittedSubclasses", &words);
    }

    /// Record components in declaration order. The canonical constructor
    /// also carries this list of parameter names (JVMS §§4.7.24, 4.7.30).
    pub fn record<'a>(
        &mut self,
        components: impl ExactSizeIterator<Item = (&'a str, &'a str, Option<&'a str>)>,
    ) {
        let Ok(n) = u8::try_from(components.len()) else {
            self.error = Some("too many record components".into());
            return;
        };
        let mut words = vec![u16::from(n)];
        let mut descriptor = String::from("(");
        let mut params = Vec::with_capacity(components.len());
        for (name, ty, signature) in components {
            let index = self.pool.utf8(name);
            words.extend([index, self.pool.utf8(ty), u16::from(signature.is_some())]);
            if let Some(signature) = signature {
                words.extend([self.pool.utf8("Signature"), 0, 2, self.pool.utf8(signature)]);
            }
            descriptor.push_str(ty);
            params.push(index);
        }
        descriptor.push_str(")V");
        self.canonical = Some((descriptor, params));
        self.attribute("Record", &words);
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
            self.error = Some(format!("{name}: {error}"));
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
            self.error = Some(format!(
                "{name}{descriptor}: incorrect presence of Code attribute"
            ));
            return;
        }
        let parameters = self
            .canonical
            .as_ref()
            .filter(|(desc, params)| name == "<init>" && desc == descriptor && !params.is_empty());
        self.methods.header(
            flags,
            self.pool.utf8(name),
            self.pool.utf8(descriptor),
            u16::from(body.is_some())
                + u16::from(!exceptions.is_empty())
                + u16::from(metadata.signature.is_some())
                + u16::from(parameters.is_some())
                + metadata.count(),
        );
        if let Err(e) = metadata.write(&mut self.methods.bytes, &mut self.pool) {
            self.error = Some(e);
            return;
        }
        if let Some(signature) = metadata.signature {
            write_signature(&mut self.methods.bytes, &mut self.pool, signature);
        }
        if let Some((_, params)) = parameters {
            let out = &mut self.methods.bytes;
            let Ok(n) = u8::try_from(params.len()) else {
                self.error = Some("too many record components".into());
                return;
            };
            u2(out, self.pool.utf8("MethodParameters"));
            u4(out, 1 + 4 * u32::from(n));
            out.push(n);
            for &param in params {
                u2(out, param);
                u2(out, 0);
            }
        }
        if !exceptions.is_empty() {
            let Ok(n) = u16::try_from(exceptions.len()) else {
                self.error = Some("too many declared exceptions".into());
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
            self.error = Some(format!("{name}{descriptor}: {error}"));
        }
    }

    /// Serialize this class, including all code attributes.
    ///
    /// # Errors
    /// Reports an invalid instruction sequence or a JVM encoding limit.
    pub fn finish(mut self) -> Result<Vec<u8>> {
        let words = self.pool.take_bootstraps();
        if !words.is_empty() {
            self.attribute("BootstrapMethods", &words);
        }
        if let Some(error) = self.error {
            return Err(error);
        }
        let mut bytes = Vec::new();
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
