//! Declaration annotations (JVMS §§4.7.16–19, 4.7.22).
use super::{Constant, Pool, Result, count, u2, u4};

/// A single use, identified by a JVM type descriptor. Omitted elements
/// take their defaults from the annotation interface at lookup time.
#[derive(Clone)]
pub struct Annotation {
    pub descriptor: String,
    pub elements: Vec<(String, ElementValue)>,
}

/// A JVM `element_value` (JVMS §4.7.16.1).
#[derive(Clone)]
pub enum ElementValue {
    /// The tag distinguishes integral types sharing one constant pool entry.
    /// Strings use `s`, primitives use their one-byte descriptor.
    Constant(u8, Constant),
    /// Class literal descriptor, including primitives, arrays or void.
    Class(String),
    /// Enum type descriptor and unqualified constant name.
    Enum(String, String),
    Annotation(Annotation),
    Array(Vec<Self>),
}

/// Runtime-visible and runtime-invisible annotations on one declaration.
/// Source-retention annotations do not appear in a class file.
#[derive(Default, Clone)]
pub struct Annotations {
    /// The independent `Deprecated` attribute (JVMS §4.7.15).
    pub deprecated: bool,
    pub visible: Vec<Annotation>,
    pub invisible: Vec<Annotation>,
}

/// Optional generic signature and annotation attributes for a method.
#[derive(Default)]
pub struct MethodMetadata<'a> {
    pub signature: Option<&'a str>,
    pub annotations: Annotations,
    pub default: Option<ElementValue>,
    /// If any parameter carries annotations, include every parameter in order.
    pub parameters: Vec<Annotations>,
}

/// Reserve the attribute length, then fill it without a temporary payload.
fn attribute(
    out: &mut Vec<u8>,
    pool: &mut Pool,
    name: &str,
    write: impl FnOnce(&mut Vec<u8>, &mut Pool) -> Result<()>,
) -> Result<()> {
    u2(out, pool.utf8(name));
    let start = out.len();
    u4(out, 0);
    write(out, pool)?;
    let size =
        u32::try_from(out.len() - start - 4).map_err(|_| "annotation attribute too large")?;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
    Ok(())
}

impl Annotation {
    fn write(&self, out: &mut Vec<u8>, pool: &mut Pool) -> Result<()> {
        u2(out, pool.utf8(&self.descriptor));
        u2(
            out,
            count(self.elements.len(), "too many annotation elements")?,
        );
        for (key, value) in &self.elements {
            u2(out, pool.utf8(key));
            value.write(out, pool)?;
        }
        Ok(())
    }
}

impl ElementValue {
    fn write(&self, out: &mut Vec<u8>, pool: &mut Pool) -> Result<()> {
        match self {
            Self::Constant(tag, constant) => {
                out.push(*tag);
                // A string annotation value directly indexes CONSTANT_Utf8.
                let index = match (tag, constant) {
                    (b's', Constant::String(text)) => pool.utf8(text),
                    (b's', Constant::Utf16(units)) => pool.utf16(units),
                    (b'B' | b'C' | b'I' | b'S' | b'Z', Constant::Int(_))
                    | (b'D', Constant::Double(_))
                    | (b'F', Constant::Float(_))
                    | (b'J', Constant::Long(_)) => pool.constant(constant),
                    _ => return Err("invalid annotation constant".into()),
                };
                u2(out, index);
            }
            Self::Class(descriptor) => {
                out.push(b'c');
                u2(out, pool.utf8(descriptor));
            }
            Self::Enum(descriptor, constant) => {
                out.push(b'e');
                u2(out, pool.utf8(descriptor));
                u2(out, pool.utf8(constant));
            }
            Self::Annotation(value) => {
                out.push(b'@');
                value.write(out, pool)?;
            }
            Self::Array(values) => {
                out.push(b'[');
                u2(
                    out,
                    count(values.len(), "too many annotation array values")?,
                );
                for value in values {
                    value.write(out, pool)?;
                }
            }
        }
        Ok(())
    }
}

fn write_list(out: &mut Vec<u8>, pool: &mut Pool, list: &[Annotation]) -> Result<()> {
    u2(out, count(list.len(), "too many annotations")?);
    for ann in list {
        ann.write(out, pool)?;
    }
    Ok(())
}

impl Annotations {
    pub(super) fn count(&self) -> u16 {
        u16::from(!self.visible.is_empty())
            + u16::from(!self.invisible.is_empty())
            + u16::from(self.deprecated)
    }
    pub(super) fn write(&self, out: &mut Vec<u8>, pool: &mut Pool) -> Result<()> {
        if self.deprecated {
            u2(out, pool.utf8("Deprecated"));
            u4(out, 0);
        }
        for (name, list) in [
            ("RuntimeVisibleAnnotations", &self.visible),
            ("RuntimeInvisibleAnnotations", &self.invisible),
        ] {
            if !list.is_empty() {
                attribute(out, pool, name, |out, pool| write_list(out, pool, list))?;
            }
        }
        Ok(())
    }
}

impl MethodMetadata<'_> {
    pub(super) fn count(&self) -> u16 {
        self.annotations.count()
            + u16::from(self.default.is_some())
            + u16::from(self.parameters.iter().any(|p| !p.visible.is_empty()))
            + u16::from(self.parameters.iter().any(|p| !p.invisible.is_empty()))
    }
    pub(super) fn write(&self, out: &mut Vec<u8>, pool: &mut Pool) -> Result<()> {
        self.annotations.write(out, pool)?;
        if let Some(value) = &self.default {
            attribute(out, pool, "AnnotationDefault", |out, pool| {
                value.write(out, pool)
            })?;
        }
        for (name, visible) in [
            ("RuntimeVisibleParameterAnnotations", true),
            ("RuntimeInvisibleParameterAnnotations", false),
        ] {
            let lists = self
                .parameters
                .iter()
                .map(|p| if visible { &p.visible } else { &p.invisible });
            if lists.clone().any(|v| !v.is_empty()) {
                attribute(out, pool, name, |out, pool| {
                    out.push(
                        u8::try_from(self.parameters.len()).map_err(|_| "too many parameters")?,
                    );
                    for list in lists {
                        write_list(out, pool, list)?;
                    }
                    Ok(())
                })?;
            }
        }
        Ok(())
    }
}
