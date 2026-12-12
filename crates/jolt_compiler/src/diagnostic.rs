//! Source positions and the boundary between invalid and unsupported input.
use super::{Error, Node, Source, error, item, types::Ty};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::{fmt, path::PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticKind {
    /// A source error, including unresolved symbols or a JVM encoding limit.
    Error,
    /// An unimplemented feature or a compiler resource limit.
    Unsupported,
}

#[derive(Debug)]
pub struct Diagnostic {
    pub path: PathBuf,
    offset: jolt_syntax::TextSize,
    /// One-based line number in the original source.
    pub line: usize,
    /// One-based UTF-16 code unit position within the line.
    pub column: usize,
    /// Original source line without its terminator.
    pub line_text: String,
    /// Zero-based UTF-8 offset in `line_text`.
    pub byte_column: usize,
    pub kind: DiagnosticKind,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self.kind {
            DiagnosticKind::Error => "error",
            DiagnosticKind::Unsupported => "unsupported",
        };
        write!(
            f,
            "{}:{}:{}: {label}: {}",
            self.path.display(),
            self.line,
            self.column,
            self.message
        )
    }
}

impl std::error::Error for Diagnostic {}

// Body attribution can re-enter declaration checks for a local class.
// Keep the exact failing token when propagating that unit's diagnostic.
impl From<Diagnostic> for Error {
    fn from(d: Diagnostic) -> Self {
        Self {
            offset: d.offset,
            kind: d.kind,
            message: d.message,
        }
    }
}

/// A qualified call can span many lines. Point at the method that
/// failed resolution, even inside a chain of postfix expressions.
pub(super) fn invocation(at: Node<'_>, message: String) -> Error {
    let call =
        j::QualifiedMethodInvocation::cast(at).or_else(
            || match j::MethodInvocationExpression::cast(at)?.form()? {
                j::MethodInvocationFormSyntax::QualifiedMethodInvocation(q) => Some(q),
                _ => None,
            },
        );
    let mut failure = error(at, message);
    if let Some(name) = call.and_then(j::QualifiedMethodInvocation::name) {
        failure.offset = name.element().text_range().start();
    }
    failure
}

/// Report the first excess dimension. A method can split dimensions
/// across both sides of its name, in which case identify the method.
pub(super) fn array_rank(at: Node<'_>) -> Error {
    let mut failure = error(at, "array type exceeds 255 dimensions");
    if let Some(dim) = j::ArrayType::cast(at)
        .and_then(j::ArrayType::dimensions)
        .and_then(|dims| dims.elements().nth(255))
        .and_then(item)
    {
        failure.offset = dim.syntax().text_range().start();
    } else if let Some(name) = j::MethodDeclaration::cast(at).and_then(j::MethodDeclaration::name) {
        failure.offset = name.text_range().start();
    }
    failure
}

pub(super) fn encoding(at: super::Node<'_>, failure: jolt_classfile::Error) -> Error {
    match failure {
        jolt_classfile::Error::Limit { .. } => super::error(at, failure.to_string()),
        jolt_classfile::Error::Invalid(reason) => {
            super::unsupported(at, format!("class file generation: {reason}"))
        }
    }
}

impl Source {
    pub(super) fn diagnostic(&self, e: Error) -> Diagnostic {
        let before = &self.text[..e.offset.get()];
        let bytes = before.as_bytes();
        let line = 1 + bytes
            .iter()
            .enumerate()
            .filter(|&(i, &b)| b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n')))
            .count();
        let prefix = before.rsplit(['\r', '\n']).next().unwrap_or_default();
        let suffix = self.text[e.offset.get()..]
            .split(['\r', '\n'])
            .next()
            .unwrap_or_default();
        Diagnostic {
            path: self.path.clone(),
            offset: e.offset,
            line,
            column: prefix.encode_utf16().count() + 1,
            line_text: format!("{prefix}{suffix}"),
            byte_column: prefix.len(),
            kind: e.kind,
            message: e.message,
        }
    }
}

pub(super) fn arguments(types: &[Ty]) -> String {
    types
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Void => "void",
            Self::Boolean => "boolean",
            Self::Byte => "byte",
            Self::Char => "char",
            Self::Short => "short",
            Self::Int => "int",
            Self::Long => "long",
            Self::Float => "float",
            Self::Double => "double",
            Self::Null => "null",
            Self::Wildcard => "?",
            Self::Variable(s, _) => s,
            Self::Class(name) => return f.write_str(&name.replace('/', ".")),
            Self::Applied(name, args) => {
                return write!(f, "{}<{}>", name.replace('/', "."), arguments(args));
            }
            Self::Inner(name, inner) => {
                write!(f, "{}.{}", inner.owner, inner.simple_name(name))?;
                if !inner.arguments.is_empty() {
                    write!(f, "<{}>", arguments(&inner.arguments))?;
                }
                return Ok(());
            }
            Self::Extends(bound) => return write!(f, "? extends {bound}"),
            Self::Super(bound) => return write!(f, "? super {bound}"),
            Self::Array(t) => return write!(f, "{t}[]"),
        })
    }
}
