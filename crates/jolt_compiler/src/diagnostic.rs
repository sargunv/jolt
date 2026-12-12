/*
 * Copyright (c) 1999, 2025, Oracle and/or its affiliates. All rights reserved.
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
    pub(super) detail: Option<Box<Detail>>,
}

/// Arguments to javac's diagnostic resources, captured where resolution or
/// attribution fails. The CLI never has to parse a human-readable message.
#[derive(Debug)]
pub(super) enum Detail {
    MissingVariable {
        name: String,
        owner: String,
    },
    DuplicateLocal {
        name: String,
        method: String,
    },
    Incompatible {
        found: String,
        required: String,
        lossy: bool,
    },
    MissingReturn,
    StringLimit,
    Expected(&'static str),
    IllegalStartOfExpression,
    PrematureEof,
}

impl fmt::Display for Detail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingVariable { name, owner } => write!(
                f,
                "compiler.err.cant.resolve.location: kindname.variable, {name}, , , (compiler.misc.location: kindname.class, {owner}, null)"
            ),
            Self::DuplicateLocal { name, method } => write!(
                f,
                "compiler.err.already.defined: kindname.variable, {name}, kindname.method, {method}"
            ),
            Self::Incompatible {
                found,
                required,
                lossy,
            } => {
                let reason = if *lossy {
                    "possible.loss.of.precision"
                } else {
                    "inconvertible.types"
                };
                write!(
                    f,
                    "compiler.err.prob.found.req: (compiler.misc.{reason}: {found}, {required})"
                )
            }
            Self::MissingReturn => f.write_str("compiler.err.missing.ret.stmt"),
            Self::StringLimit => f.write_str("compiler.err.limit.string"),
            Self::Expected(token) => write!(f, "compiler.err.expected: '{token}'"),
            Self::IllegalStartOfExpression => f.write_str("compiler.err.illegal.start.of.expr"),
            Self::PrematureEof => f.write_str("compiler.err.premature.eof"),
        }
    }
}

impl Error {
    pub(super) fn with_detail(mut self, detail: Detail) -> Self {
        self.detail = Some(Box::new(detail));
        self
    }
}

impl Diagnostic {
    /// Render the supported subset of javac's `-XDrawDiagnostics` format.
    /// Unported diagnostics retain their Jolt identity in the oracle.
    #[must_use]
    pub fn draw(&self) -> String {
        let Some(detail) = &self.detail else {
            return self.to_string();
        };
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        let column = self.line_text[..self.byte_column]
            .encode_utf16()
            .fold(0, |col, c| if c == 9 { (col / 8 + 1) * 8 } else { col + 1 })
            + 1;
        format!("{name}:{}:{column}: {detail}", self.line)
    }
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
            detail: d.detail,
        }
    }
}

pub(super) fn syntax(d: &jolt_syntax::Diagnostic) -> Error {
    use j::JavaSyntaxKind as K;
    use jolt_syntax::Expected;
    let mut failure = Error {
        offset: d.range.start(),
        kind: DiagnosticKind::Error,
        message: d.message.clone(),
        detail: None,
    };
    // JavacParser.accept points at the previous token's end, while
    // illegal() points at the token that cannot start an expression.
    if let Some(Expected::Token { offset, .. }) = d.expected {
        failure.offset = offset;
    }
    let detail = match d.expected {
        None => return failure,
        Some(_) if d.range.is_empty() => Detail::PrematureEof,
        Some(Expected::Expression) => Detail::IllegalStartOfExpression,
        Some(Expected::Token { kind, .. }) => Detail::Expected(match K::from_raw(kind) {
            K::Semicolon => ";",
            K::Comma => ",",
            K::Colon => ":",
            K::Dot => ".",
            K::LParen => "(",
            K::RParen => ")",
            K::LBrace => "{",
            K::RBrace => "}",
            K::LBracket => "[",
            K::RBracket => "]",
            K::Assign => "=",
            K::Gt => ">",
            K::Lt => "<",
            _ => return failure,
        }),
    };
    failure.with_detail(detail)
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
            detail: e.detail,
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
