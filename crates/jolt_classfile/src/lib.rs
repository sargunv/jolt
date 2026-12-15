/*
 * Copyright (c) 1999, 2024, Oracle and/or its affiliates. All rights reserved.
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

//! Java 25 class file generation (JVMS §§4, 6).
//!
//! Names use JVM internal form (`java/lang/String`), types use field or
//! method descriptors. Each method owns its labels and instructions until it
//! is installed in its class. Only [`Class::finish`] publishes bytes.

pub mod access;
mod annotations;
mod code;
mod concat;
mod inner;
mod module;
pub use inner::MemberClass;
mod pool;

pub use annotations::{
    Annotation, Annotations, ElementValue, MethodMetadata, TypeAnnotation, TypeStep, TypeTarget,
};
pub use code::{
    Bootstrap, BootstrapArg, Code, Condition, Field, Invoke, Kind, Label, MethodHandle, Op,
    PatternScope,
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

/// Generation assigns constant pool indices to live bytecode operands.
/// `ClassWriter` then enters the header, fields, methods and attributes in
/// class file order. Keep symbolic names until their turn in that traversal.
pub struct Class {
    flags: u16,
    name: String,
    parent: Option<String>,
    pool: Pool,
    interfaces: Vec<String>,
    fields: Vec<FieldInfo>,
    methods: Vec<MethodInfo<Code>>,
    method_order: MethodOrder,
    accessors: std::ops::Range<usize>,
    signature: Option<String>,
    source: Option<String>,
    annotations: Annotations,
    enclosing: Option<EnclosingMethod>,
    module: Option<Module>,
    nest: Option<Nest>,
    record: Option<Vec<Component>>,
    permitted: Vec<String>,
    error: Option<Error>,
}

struct EnclosingMethod {
    owner: String,
    method: Option<(String, String)>,
}

struct Nest {
    host: String,
    members: Vec<(String, bool)>,
}

struct Component {
    name: String,
    descriptor: String,
    signature: Option<String>,
    annotations: Option<Box<Annotations>>,
}

struct FieldInfo {
    flags: u16,
    component: Component,
    value: Option<Constant>,
}

enum MethodOrder {
    Source,
    Record { implicit: bool, end: usize },
    Enum { end: usize },
}

struct MethodInfo<T> {
    flags: u16,
    name: String,
    descriptor: String,
    code: Option<T>,
    exceptions: Vec<String>,
    metadata: MethodMetadata,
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
        Self {
            flags,
            name: name.into(),
            parent: parent.map(String::from),
            pool: Pool::new(),
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            method_order: MethodOrder::Source,
            accessors: 0..0,
            signature: None,
            source: None,
            annotations: Annotations::default(),
            enclosing: None,
            module: None,
            nest: None,
            record: None,
            permitted: Vec::new(),
            error: None,
        }
    }

    pub fn interface(&mut self, name: &str) {
        self.interfaces.push(name.into());
    }
    pub fn source_file(&mut self, name: &str) {
        self.source = Some(name.into());
    }
    pub fn signature(&mut self, signature: &str) {
        self.signature = Some(signature.into());
    }
    pub fn annotations(&mut self, annotations: &Annotations) {
        self.annotations.clone_from(annotations);
    }

    /// A field or initializer has no associated method (JVMS §4.7.7).
    pub fn enclosing_method(&mut self, owner: &str, method: Option<(&str, &str)>) {
        self.enclosing = Some(EnclosingMethod {
            owner: owner.into(),
            method: method.map(|(n, d)| (n.into(), d.into())),
        });
    }

    /// Supply (binary name, enclosing class) pairs in `NestMembers` order.
    /// The host lists its whole nest. Other classes need only their direct
    /// declarations for `InnerClasses`.
    pub fn nest(&mut self, host: &str, members: &[(&str, &str)]) {
        if host != self.name || !members.is_empty() {
            self.nest = Some(Nest {
                host: host.into(),
                members: members
                    .iter()
                    .map(|&(name, owner)| (name.into(), owner == self.name))
                    .collect(),
            });
        }
    }

    pub fn permitted_subclasses(&mut self, names: &[String]) {
        if !names.is_empty() {
            if !self.permitted.is_empty() || self.flags & access::FINAL != 0 {
                self.error = Some("invalid or duplicate PermittedSubclasses attribute".into());
            }
            self.permitted = names.to_vec();
        }
    }

    /// Record components in declaration order (JVMS §4.7.30).
    pub fn record<'a>(
        &mut self,
        components: impl ExactSizeIterator<
            Item = (&'a str, &'a str, Option<&'a str>, Option<&'a Annotations>),
        >,
    ) {
        self.record = Some(
            components
                .map(|(name, desc, sig, attrs)| Component::new(name, desc, sig, attrs))
                .collect(),
        );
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
        self.fields.push(FieldInfo {
            flags,
            component: Component::new(name, descriptor, signature, annotations),
            value,
        });
    }

    pub fn method(&mut self, flags: u16, name: &str, descriptor: &str, body: Option<Code>) {
        self.method_with_metadata(
            flags,
            name,
            descriptor,
            body,
            &[],
            MethodMetadata::default(),
        );
    }

    pub fn method_with_metadata(
        &mut self,
        flags: u16,
        name: &str,
        descriptor: &str,
        mut body: Option<Code>,
        exceptions: &[String],
        mut metadata: MethodMetadata,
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
        if let Some(code) = &mut body {
            code.append_method_types(&mut metadata.annotations.types);
        }
        self.methods.push(MethodInfo {
            flags,
            name: name.into(),
            descriptor: descriptor.into(),
            code: body,
            exceptions: exceptions.to_vec(),
            metadata,
        });
    }

    /// Complete constructor prologues after the enclosing instance and
    /// captured fields of this nest are known, preserving generation order.
    pub fn constructor_bodies(&mut self) -> impl Iterator<Item = &mut Code> {
        self.methods
            .iter_mut()
            .filter(|m| m.name == "<init>")
            .filter_map(|m| m.code.as_mut())
    }

    /// Enter class dependencies of constant initializers and pruned trees
    /// before generating the first method (Gen.genClass).
    pub fn reference_class(&mut self, owner: &str) {
        self.pool.class(owner);
    }

    /// Resolve [`BootstrapArg::DeferredMethod`] indices before assembly.
    /// Pool entries are still allocated in first-use order.
    pub fn deferred_methods(&mut self, handles: &[MethodHandle]) {
        self.pool.deferred_methods(handles);
    }

    /// Serialize this class, including all code attributes.
    ///
    /// # Errors
    /// Reports an invalid instruction sequence or a JVM encoding limit.
    pub fn finish(self) -> Result<Vec<u8>> {
        self.finish_with(|_| Ok(None))
    }

    /// Resolve member classes mentioned in the generated code, including
    /// signatures of bootstrap methods, for the `InnerClasses` attribute.
    ///
    /// # Errors
    /// Reports a resolution failure, invalid instruction or JVM encoding limit.
    pub fn finish_with(
        mut self,
        resolve: impl FnMut(&str) -> Result<Option<MemberClass>>,
    ) -> Result<Vec<u8>> {
        if let Some(error) = self.error {
            return Err(error);
        }
        if self.flags == access::MODULE
            && (!self.interfaces.is_empty() || !self.fields.is_empty() || !self.methods.is_empty())
        {
            return Err("module-info cannot declare interfaces, fields or methods".into());
        }
        let pool = &mut self.pool;
        let methods = self
            .method_order
            .prepare(self.methods, self.accessors, pool, &self.name)?;
        let mut data = Vec::new();
        let out = &mut data;
        u2(out, self.flags);
        u2(out, pool.class(&self.name));
        u2(out, self.parent.as_ref().map_or(0, |name| pool.class(name)));
        write_classes(out, pool, &self.interfaces, "too many interfaces")?;
        if let Some(nest) = &self.nest {
            nest.enter_inner(pool);
        }
        write_fields(out, pool, self.fields)?;
        u2(out, count(methods.len(), "too many methods")?);
        for method in methods {
            method.write(out, pool)?;
        }

        let start = out.len();
        u2(out, 0);
        let mut attributes = self.annotations.count();
        if let Some(signature) = self.signature {
            write_signature(out, pool, &signature);
            attributes += 1;
        }
        if let Some(source) = self.source {
            annotations::attribute(out, pool, "SourceFile", |out, pool| {
                u2(out, pool.utf8(&source));
                Ok(())
            })?;
            attributes += 1;
        }
        self.annotations.write(out, pool)?;
        if let Some(enclosing) = self.enclosing {
            annotations::attribute(out, pool, "EnclosingMethod", |out, pool| {
                u2(out, pool.class(&enclosing.owner));
                u2(
                    out,
                    enclosing
                        .method
                        .map_or(0, |(name, desc)| pool.name_and_type(&name, &desc)),
                );
                Ok(())
            })?;
            attributes += 1;
        }
        if let Some(module) = self.module {
            annotations::attribute(out, pool, "Module", |out, pool| {
                for word in module.encode(pool)? {
                    u2(out, word);
                }
                Ok(())
            })?;
            attributes += 1;
        }
        if let Some(nest) = &self.nest {
            nest.write_host(out, pool, &self.name)?;
            attributes += 1;
        }
        if let Some(components) = self.record {
            annotations::attribute(out, pool, "Record", |out, pool| {
                u2(out, count(components.len(), "too many record components")?);
                for component in components {
                    component.write(out, pool, None)?;
                }
                Ok(())
            })?;
            attributes += 1;
        }
        if !self.permitted.is_empty() {
            annotations::attribute(out, pool, "PermittedSubclasses", |out, pool| {
                write_classes(out, pool, &self.permitted, "too many permitted subclasses")
            })?;
            attributes += 1;
        }
        let words = pool.take_bootstraps();
        if !words.is_empty() {
            annotations::attribute(out, pool, "BootstrapMethods", |out, _| {
                for word in words {
                    u2(out, word);
                }
                Ok(())
            })?;
            attributes += 1;
        }
        attributes += inner::write(out, pool, resolve)?;
        out[start..start + 2].copy_from_slice(&attributes.to_be_bytes());
        serialize(self.pool, data)
    }
}

fn serialize(pool: Pool, data: Vec<u8>) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(10 + pool.byte_len() + data.len());
    u4(&mut bytes, 0xcafe_babe);
    u2(&mut bytes, 0);
    u2(&mut bytes, 69);
    pool.write(&mut bytes)?;
    bytes.extend(data);
    Ok(bytes)
}

fn write_classes(
    out: &mut Vec<u8>,
    pool: &mut Pool,
    names: &[String],
    limit: &'static str,
) -> Result<()> {
    u2(out, count(names.len(), limit)?);
    for name in names {
        u2(out, pool.class(name));
    }
    Ok(())
}

impl Component {
    fn new(
        name: &str,
        descriptor: &str,
        signature: Option<&str>,
        annotations: Option<&Annotations>,
    ) -> Self {
        Self {
            name: name.into(),
            descriptor: descriptor.into(),
            signature: signature.map(String::from),
            annotations: annotations.map(|a| Box::new(a.clone())),
        }
    }
    fn write(self, out: &mut Vec<u8>, pool: &mut Pool, value: Option<&Constant>) -> Result<()> {
        u2(out, pool.utf8(&self.name));
        u2(out, pool.descriptor(&self.descriptor));
        u2(
            out,
            u16::from(value.is_some())
                + u16::from(self.signature.is_some())
                + self.annotations.as_deref().map_or(0, Annotations::count),
        );
        if let Some(value) = value {
            u2(out, pool.utf8("ConstantValue"));
            u4(out, 2);
            u2(out, pool.constant(value));
        }
        if let Some(annotations) = self.annotations {
            annotations.write_member(out, pool, self.signature.as_deref())?;
        } else if let Some(signature) = self.signature {
            write_signature(out, pool, &signature);
        }
        Ok(())
    }
}

impl MethodInfo<code::Prepared> {
    fn write(self, out: &mut Vec<u8>, pool: &mut Pool) -> Result<()> {
        u2(out, self.flags);
        u2(out, pool.utf8(&self.name));
        u2(out, pool.descriptor(&self.descriptor));
        u2(
            out,
            u16::from(self.code.is_some())
                + u16::from(!self.exceptions.is_empty())
                + u16::from(self.metadata.signature.is_some())
                + u16::from(!self.metadata.method_parameters.is_empty())
                + self.metadata.count(),
        );
        if let Some(code) = self.code {
            code.write(pool, out)
                .map_err(|error| error.in_method(&self.name, &self.descriptor))?;
        }
        if !self.exceptions.is_empty() {
            annotations::attribute(out, pool, "Exceptions", |out, pool| {
                write_classes(out, pool, &self.exceptions, "too many declared exceptions")
            })?;
        }
        self.metadata.write(out, pool)
    }
}

impl Nest {
    // ClassWriter enters direct declarations after bytecode and the class
    // header, before the descriptors of the fields and methods.
    fn enter_inner(&self, pool: &mut Pool) {
        for (name, direct) in &self.members {
            if *direct {
                pool.referenced.push(name.clone());
            }
        }
    }

    fn write_host(&self, out: &mut Vec<u8>, pool: &mut Pool, class: &str) -> Result<()> {
        if self.host == class {
            annotations::attribute(out, pool, "NestMembers", |out, pool| {
                u2(out, count(self.members.len(), "too many nested types")?);
                for (name, ..) in &self.members {
                    u2(out, pool.class(name));
                }
                Ok(())
            })
        } else {
            annotations::attribute(out, pool, "NestHost", |out, pool| {
                u2(out, pool.class(&self.host));
                Ok(())
            })
        }
    }
}

fn write_fields(out: &mut Vec<u8>, pool: &mut Pool, fields: Vec<FieldInfo>) -> Result<()> {
    u2(out, count(fields.len(), "too many fields")?);
    for field in fields {
        code::types::field(&field.component.descriptor, field.value.as_ref())
            .map_err(|error| Error::Invalid(format!("{}: {error}", field.component.name)))?;
        u2(out, field.flags);
        field.component.write(out, pool, field.value.as_ref())?;
    }
    Ok(())
}

fn write_signature(out: &mut Vec<u8>, pool: &mut Pool, signature: &str) {
    inner::signature(pool, signature);
    u2(out, pool.utf8("Signature"));
    u4(out, 2);
    u2(out, pool.utf8(signature));
}

impl Class {
    /// Lower enters accessors after source members and bridges, before
    /// lambda bodies and the static initializer. The nest is still open.
    pub fn mark_accessor_position(&mut self) {
        let start = self.methods.len();
        self.accessors = start..start;
    }

    /// Lower.makeAccessible prepends each definition in turn, so Gen
    /// visits the new methods first, in reverse order of entry.
    pub fn emit_accessors(&mut self, emit: impl FnOnce(&mut Self)) {
        let first = self.methods.len();
        emit(self);
        let count = self.methods.len() - first;
        self.methods[first..].reverse();
        self.methods.rotate_right(count);
        self.accessors.end += count;
    }

    /// The synthetic enum array factory is generated first, but enters
    /// the class after the public enum methods and all source members.
    pub fn order_enum_methods(&mut self) {
        self.method_order = MethodOrder::Enum {
            end: self.methods.len(),
        };
    }

    /// Record constructors are entered before other methods. An implicit
    /// canonical constructor is generated first but entered after every
    /// source constructor.
    pub fn order_record_methods(&mut self, implicit: bool) {
        self.method_order = MethodOrder::Record {
            implicit,
            end: self.methods.len(),
        };
    }
}

impl MethodOrder {
    /// Generate method code in tree order. Only then use member order for
    /// serialization, so metadata cannot perturb instruction pool indices.
    fn prepare(
        self,
        methods: Vec<MethodInfo<Code>>,
        accessors: std::ops::Range<usize>,
        pool: &mut Pool,
        owner: &str,
    ) -> Result<Vec<MethodInfo<code::Prepared>>> {
        let mut prepared = Vec::with_capacity(methods.len());
        for m in methods {
            let code = m
                .code
                .map(|body| body.prepare(pool, owner, m.flags, &m.name, &m.descriptor))
                .transpose()
                .map_err(|e| e.in_method(&m.name, &m.descriptor))?;
            prepared.push(MethodInfo {
                flags: m.flags,
                name: m.name,
                descriptor: m.descriptor,
                code,
                exceptions: m.exceptions,
                metadata: m.metadata,
            });
        }
        if !accessors.is_empty() {
            prepared[..accessors.len()].reverse();
            prepared[..accessors.end].rotate_left(accessors.len());
        }
        match self {
            Self::Enum { end } if end > 0 => prepared[..end].rotate_left(1),
            Self::Record { implicit, end } => {
                // TypeEnter declares record members before TransTypes enters
                // bridges. Lower appends their bodies after the bridges.
                prepared[..end]
                    .sort_by_key(|m| (m.name != "<init>", m.flags & access::BRIDGE != 0));
                if implicit {
                    let count = prepared.partition_point(|m| m.name == "<init>");
                    if count > 1 {
                        prepared[..count].rotate_left(1);
                    }
                }
            }
            _ => (),
        }
        Ok(prepared)
    }
}
