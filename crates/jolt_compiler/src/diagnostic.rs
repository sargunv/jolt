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
// Modified for Jolt on 2026-12-13. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Source positions and the boundary between invalid and unsupported input.
pub(super) mod access;
pub(super) mod applicability;
pub(super) mod cycles;
mod initialization;
pub(super) mod lint;
mod modifier_lists;
mod parse;
mod receiver;
pub(super) use modifier_lists::ModifierLists;
pub(super) use parse::syntax;
pub(super) use receiver::{ReceiverError, ReceiverUse, missing_method, static_reference};
mod log;
pub(super) mod symbol;
use super::{Error, Node, Source, capture::Context, error, item, types::Ty};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
pub use log::Diagnostics;
use std::{fmt, path::PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticKind {
    Warning,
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

/// Flow.AssignAnalyzer reports errors at the use, the write or a
/// constructor exit. These checks run after attribution succeeds.
#[derive(Debug, Clone, Copy)]
pub(super) enum AssignmentIssue {
    Uninitialized,
    DefaultConstructor,
    Reassigned,
    Loop,
    Parameter,
}

impl AssignmentIssue {
    fn key(self) -> &'static str {
        match self {
            Self::Uninitialized => "var.might.not.have.been.initialized",
            Self::DefaultConstructor => "var.not.initialized.in.default.constructor",
            Self::Reassigned => "var.might.already.be.assigned",
            Self::Loop => "var.might.be.assigned.in.loop",
            Self::Parameter => "final.parameter.may.not.be.assigned",
        }
    }

    pub(super) fn error(self, name: &str, offset: jolt_syntax::TextSize) -> Error {
        self.ordered_error(name, offset, offset)
    }

    pub(super) fn ordered_error(
        self,
        name: &str,
        offset: jolt_syntax::TextSize,
        order: jolt_syntax::TextSize,
    ) -> Error {
        let message = match self {
            Self::Uninitialized => format!("{name} might not have been initialized"),
            Self::DefaultConstructor => {
                format!("{name} not initialized in the default constructor")
            }
            Self::Reassigned => format!("{name} might already have been assigned"),
            Self::Loop => format!("{name} might be assigned in a loop"),
            Self::Parameter => format!("final parameter {name} may not be assigned"),
        };
        Error {
            offset,
            kind: DiagnosticKind::Error,
            message,
            detail: Some(Box::new(Detail::Assignment {
                issue: self,
                name: name.into(),
                order,
            })),
        }
    }
}

impl Context {
    fn draw(self, f: &mut fmt::Formatter<'_>, name: &str) -> fmt::Result {
        let fragment = match self {
            Context::Lambda => "lambda",
            Context::Inner => "inner.cls",
            Context::Guard => "guard",
            Context::GuardWrite => {
                return write!(f, "compiler.err.cannot.assign.not.declared.guard: {name}");
            }
            Context::Resource => {
                return write!(
                    f,
                    "compiler.err.try.with.resources.expr.effectively.final.var: {name}"
                );
            }
        };
        write!(
            f,
            "compiler.err.cant.ref.non.effectively.final.var: {name}, (compiler.misc.{fragment})"
        )
    }

    pub(super) fn error(self, name: &str, offset: jolt_syntax::TextSize) -> Error {
        let message = match self {
            Self::GuardWrite => format!("cannot assign to {name} declared outside the guard"),
            _ => format!("{name} is not effectively final"),
        };
        Error {
            offset,
            kind: DiagnosticKind::Error,
            message,
            detail: Some(Box::new(Detail::Capture {
                context: self,
                name: name.into(),
            })),
        }
    }
}

pub(super) fn variable_position(mut at: Node<'_>) -> jolt_syntax::TextSize {
    while let Some(inner) =
        j::ParenthesizedExpression::cast(at).and_then(j::ParenthesizedExpression::expression)
    {
        at = inner.syntax();
    }
    j::FieldAccessExpression::cast(at)
        .and_then(j::FieldAccessExpression::dot)
        .map_or_else(
            || at.text_range().start(),
            |token| token.text_range().start(),
        )
}

/// `Resolve.AmbiguityError` reports the first competing declarations,
/// with their original signatures even after applicability inference.
#[derive(Debug, Clone)]
pub(super) struct AmbiguousSymbol {
    kind: &'static str,
    symbol: String,
    owner: String,
}

impl AmbiguousSymbol {
    pub(super) fn member_type(owner: String, name: &str, flags: u16, record: bool) -> Self {
        let kind = symbol::class_kind(flags, record);
        Self {
            kind,
            symbol: format!("{owner}.{name}"),
            owner,
        }
    }
}

impl fmt::Display for AmbiguousSymbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "kindname.{}, {}, {}", self.kind, self.symbol, self.owner)
    }
}

pub(super) fn ambiguous_field(
    at: Node<'_>,
    name: &str,
    first: &str,
    second: &str,
    symbols: &mut crate::symbols::Symbols<'_>,
) -> Error {
    let mut field = |owner: &str| AmbiguousSymbol {
        kind: "variable",
        symbol: name.into(),
        owner: symbol::class_name(owner, at, symbols),
    };
    ambiguous(at, name, field(first), field(second))
}

pub(super) fn ambiguous_method(
    at: Node<'_>,
    first: &crate::symbols::Resolved,
    second: &crate::symbols::Resolved,
    symbols: &mut crate::symbols::Symbols<'_>,
) -> Error {
    let constructor = first.member.name == "<init>";
    let mut declaration = |method| {
        let (symbol, owner) = symbol::method_symbol(method, at, symbols);
        AmbiguousSymbol {
            kind: if constructor { "constructor" } else { "method" },
            symbol,
            owner,
        }
    };
    let left = declaration(first);
    let name = if constructor {
        left.owner
            .rsplit('.')
            .next()
            .unwrap_or(&left.owner)
            .to_owned()
    } else {
        first.member.name.clone()
    };
    ambiguous(at, &name, left, declaration(second))
}

pub(super) fn ambiguous(
    at: Node<'_>,
    name: &str,
    first: AmbiguousSymbol,
    second: AmbiguousSymbol,
) -> Error {
    Error {
        kind: DiagnosticKind::Error,
        offset: lint::use_position(at),
        message: format!(
            "reference to {name} is ambiguous between {} in {} and {} in {}",
            first.symbol, first.owner, second.symbol, second.owner
        ),
        detail: Some(Box::new(Detail::Ambiguous(name.into(), first, second))),
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Conversion {
    Assignment,
    Cast,
    LambdaReturn,
    ReferenceReturn,
    Conditional,
    Switch,
}

impl Error {
    /// Attr.conditionalContext and switchExpressionContext pass a failed
    /// conversion to the enclosing check. Assignments inside an arm have
    /// their own context and stop that propagation.
    pub(super) fn enclosing_result(mut self, parent: Conversion) -> Self {
        if let Some(Detail::Problem(Fragment::Incompatible {
            context, branches, ..
        })) = self.detail.as_deref_mut()
        {
            branches.push(match context {
                Conversion::Conditional => "conditional",
                Conversion::Switch => "switch.expression",
                _ => return self,
            });
            *context = parent;
        }
        self
    }
}

pub(super) fn incompatible(
    at: Node<'_>,
    mut found: Ty,
    required: &Ty,
    context: Conversion,
    symbols: &mut crate::symbols::Symbols<'_>,
) -> Error {
    let mut failure = error(at, format!("cannot convert {found} to {required}"));
    failure.offset = match j::Expression::cast(at) {
        Some(j::Expression::ObjectCreationExpression(_)) | None => lint::use_position(at),
        Some(expr) => crate::body::expression_pos(expr),
    };
    // Attr checks the captured expression type against the declared target.
    if let Err(failure) = symbols.capture_arguments(std::slice::from_mut(&mut found), at) {
        return failure;
    }
    let lossy = !matches!(context, Conversion::Cast) && found.numeric() && required.numeric();
    let Some([found, required]) = symbol::conversion_types(&found, required, at, symbols) else {
        return crate::unsupported(at, "too many captures in conversion diagnostic");
    };
    failure.with_detail(Detail::Problem(Fragment::Incompatible {
        found,
        required,
        lossy,
        context,
        branches: Vec::new(),
    }))
}

/// Arguments to javac's diagnostic resources, captured where resolution or
/// attribution fails. The CLI never has to parse a human-readable message.
#[derive(Debug, Clone)]
pub(super) enum Detail {
    Access(access::AccessError),
    Receiver(ReceiverError),
    Modifier(crate::modifiers::Issue),
    Unreachable,
    TypeVarCantBeDeref,
    MissingMethod(receiver::MissingMethod),
    IncompatibleThrownTypes(String),
    FunctionalOverrideThrows(FunctionalOverrideThrows),
    Application(applicability::Application),
    // A failed specialization contributes its offending parameter to Resolve.
    ArgumentMismatch {
        index: usize,
        required: Ty,
    },
    Problem(Fragment),
    Ambiguous(String, AmbiguousSymbol, AmbiguousSymbol),
    RecursiveConstructor,
    MatchBinding,
    CyclicInheritance(String),
    CyclicAnnotation(String),
    Annotation(AnnotationIssue),
    StaticFromParameterized,
    MissingInnerArguments,
    RawEnclosingType,
    MissingImplementation {
        class: String,
        method: String,
        owner: String,
    },
    NotWithinBounds {
        argument: String,
        parameter: String,
    },
    MissingClass {
        name: String,
        owner: String,
    },
    MissingVariable {
        name: String,
        owner: String,
    },
    BinaryOperator {
        op: String,
        left: String,
        right: String,
    },
    Initialization(initialization::Issue),
    Clash(crate::unique::Clash),
    LocalInference {
        name: String,
        reason: &'static str,
    },
    InvalidSafeVarargs {
        method: String,
        variadic: bool,
    },
    Strictfp,
    InexactNonVarargsCall {
        element: String,
        order: jolt_syntax::TextSize,
    },
    Proprietary {
        symbol: String,
        order: jolt_syntax::TextSize,
    },
    RecordModifiers {
        positioned: bool,
    },
    DeprecatedForRemoval {
        order: jolt_syntax::TextSize,
        symbol: String,
        location: String,
    },
    MissingDeprecatedAnnotation {
        order: jolt_syntax::TextSize,
    },
    RelatedAlternatives {
        subtype: String,
        supertype: String,
    },
    Exception {
        issue: crate::control::ExceptionIssue,
        class_end: jolt_syntax::TextSize,
        static_init: bool,
    },
    Assignment {
        issue: AssignmentIssue,
        name: String,
        order: jolt_syntax::TextSize,
    },
    Capture {
        context: Context,
        name: String,
    },
    FinalVariable {
        name: String,
        is_static: bool,
    },
    MissingReturn,
    StringLimit,
    Expected(&'static str),
    IllegalStartOfExpression,
    PrematureEof,
}

fn write_conversion_fragment(
    f: &mut fmt::Formatter<'_>,
    found: &str,
    required: &str,
    lossy: bool,
    context: Conversion,
    branches: &[&str],
) -> fmt::Result {
    let reason = if lossy {
        "possible.loss.of.precision"
    } else {
        "inconvertible.types"
    };
    let result = match context {
        Conversion::LambdaReturn => Some("lambda"),
        Conversion::ReferenceReturn => Some("mref"),
        _ => None,
    };
    if let Some(kind) = result {
        write!(f, "(compiler.misc.incompatible.ret.type.in.{kind}: ")?;
    }
    for branch in branches.iter().rev() {
        write!(f, "(compiler.misc.incompatible.type.in.{branch}: ")?;
    }
    write!(f, "(compiler.misc.{reason}: {found}, {required})")?;
    for _ in 0..branches.len() + usize::from(result.is_some()) {
        f.write_str(")")?;
    }
    Ok(())
}

fn write_varargs(f: &mut fmt::Formatter<'_>, method: &str, variadic: bool) -> fmt::Result {
    let reason = if variadic {
        "virtual.varargs"
    } else {
        "non.varargs.meth"
    };
    write!(
        f,
        "compiler.err.varargs.invalid.trustme.anno: java.lang.SafeVarargs, (compiler.misc.varargs.trustme.on.{reason}: {method})"
    )
}

#[derive(Debug, Clone)]
pub(super) enum Fragment {
    Incompatible {
        found: String,
        required: String,
        lossy: bool,
        context: Conversion,
        branches: Vec<&'static str>,
    },
    LambdaParameters,
    LambdaStatement,
    LambdaMissingReturn(String),
    NoSuitableFunctionalInstantiation(String),
}

impl fmt::Display for Fragment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incompatible {
                found,
                required,
                lossy,
                context,
                branches,
            } => write_conversion_fragment(f, found, required, *lossy, *context, branches),
            Self::LambdaParameters => {
                f.write_str("(compiler.misc.incompatible.arg.types.in.lambda)")
            }
            Self::LambdaStatement => f.write_str("(compiler.misc.stat.expr.expected)"),
            Self::LambdaMissingReturn(ty) => write!(
                f,
                "(compiler.misc.incompatible.ret.type.in.lambda: (compiler.misc.missing.ret.val: {ty}))"
            ),
            Self::NoSuitableFunctionalInstantiation(target) => write!(
                f,
                "(compiler.misc.no.suitable.functional.intf.inst: {target})"
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) enum AnnotationIssue {
    DuplicateMember {
        name: String,
        owner: String,
    },
    MissingMembers {
        names: Vec<String>,
        owner: String,
    },
    MissingContainer(String),
    ExplicitContainer(String),
    InvalidTarget,
    InvalidTypeTarget {
        owner: String,
        order: jolt_syntax::TextSize,
    },
    InvalidContainerContext(String),
    InvalidContainerTarget(String, String),
    InvalidRepeated(String),
    NoValue(String),
    WrongValue {
        container: String,
        found: String,
        owner: String,
    },
    NoDefault(String, String),
    ContainerContract {
        reason: &'static str,
        container: String,
        owner: String,
    },
    ContainerRetention {
        container: String,
        policy: &'static str,
        owner: String,
        required: &'static str,
    },
}

impl fmt::Display for AnnotationIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateMember { name, owner } => write!(
                f,
                "compiler.err.duplicate.annotation.member.value: {name}, {owner}"
            ),
            Self::MissingMembers { names, owner } => {
                let plural = if names.len() > 1 { ".1" } else { "" };
                write!(
                    f,
                    "compiler.err.annotation.missing.default.value{plural}: {owner}, {}",
                    names.join(",")
                )
            }
            Self::MissingContainer(owner) => write!(
                f,
                "compiler.err.duplicate.annotation.missing.container: {owner}"
            ),
            Self::ExplicitContainer(owner) => write!(
                f,
                "compiler.err.invalid.repeatable.annotation.repeated.and.container.present: {owner}"
            ),
            Self::InvalidTarget => f.write_str("compiler.err.annotation.type.not.applicable"),
            Self::InvalidTypeTarget { owner, .. } => write!(
                f,
                "compiler.err.annotation.type.not.applicable.to.type: {owner}"
            ),
            Self::InvalidContainerTarget(container, symbol) => write!(
                f,
                "compiler.err.invalid.repeatable.annotation.not.applicable: {container}, {symbol}"
            ),
            Self::InvalidRepeated(owner) => write!(
                f,
                "compiler.err.duplicate.annotation.invalid.repeated: {owner}"
            ),
            Self::NoValue(container) => write!(
                f,
                "compiler.err.invalid.repeatable.annotation.no.value: {container}"
            ),
            Self::WrongValue {
                container,
                found,
                owner,
            } => write!(
                f,
                "compiler.err.invalid.repeatable.annotation.value.return: {container}, {found}, {owner}[]"
            ),
            Self::NoDefault(container, member) => write!(
                f,
                "compiler.err.invalid.repeatable.annotation.elem.nondefault: {container}, {member}()"
            ),
            Self::ContainerContract {
                reason,
                container,
                owner,
            } => write!(
                f,
                "compiler.err.invalid.repeatable.annotation.{reason}: {container}, {owner}"
            ),
            Self::ContainerRetention {
                container,
                policy,
                owner,
                required,
            } => write!(
                f,
                "compiler.err.invalid.repeatable.annotation.retention: {container}, {policy}, {owner}, {required}"
            ),
            Self::InvalidContainerContext(owner) => write!(
                f,
                "compiler.err.invalid.repeatable.annotation.not.applicable.in.context: {owner}"
            ),
        }
    }
}

fn write_missing(f: &mut fmt::Formatter<'_>, kind: &str, name: &str, owner: &str) -> fmt::Result {
    write!(
        f,
        "compiler.err.cant.resolve.location: kindname.{kind}, {name}, , , (compiler.misc.location: kindname.class, {owner}, null)"
    )
}

#[derive(Debug, Clone)]
pub(super) struct FunctionalOverrideThrows {
    pub implementation: String,
    pub host: String,
    pub method: String,
    pub owner: String,
    pub exception: String,
}

impl fmt::Display for FunctionalOverrideThrows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            implementation,
            host,
            method,
            owner,
            exception,
        } = self;
        write!(
            f,
            "compiler.err.override.meth.doesnt.throw: (compiler.misc.cant.implement: {implementation}, compiler.misc.anonymous.class: {host}$, {method}, {owner}), {exception}"
        )
    }
}

impl fmt::Display for Detail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Access(access) => access.fmt(f),
            Self::MissingMethod(issue) => issue.fmt(f),
            Self::Receiver(issue) => issue.fmt(f),
            Self::TypeVarCantBeDeref => f.write_str("compiler.err.type.var.cant.be.deref"),
            Self::Modifier(issue) => issue.fmt(f),
            Self::Unreachable => f.write_str("compiler.err.unreachable.stmt"),
            Self::IncompatibleThrownTypes(types) => {
                write!(f, "compiler.err.incompatible.thrown.types.in.mref: {types}")
            }
            Self::FunctionalOverrideThrows(issue) => issue.fmt(f),
            Self::Ambiguous(name, first, second) => {
                write!(f, "compiler.err.ref.ambiguous: {name}, {first}, {second}")
            }
            Self::MissingImplementation {
                class,
                method,
                owner,
            } => write!(
                f,
                "compiler.err.does.not.override.abstract: {class}, {method}, {owner}"
            ),
            Self::NotWithinBounds {
                argument,
                parameter,
            } => write!(f, "compiler.err.not.within.bounds: {argument}, {parameter}"),
            Self::Application(app) => app.fmt(f),
            Self::ArgumentMismatch { index, required } => {
                write!(f, "argument {} requires {required}", index + 1)
            }
            Self::RecursiveConstructor => f.write_str("compiler.err.recursive.ctor.invocation"),
            Self::MatchBinding => f.write_str("compiler.err.match.binding.exists"),
            Self::Annotation(issue) => issue.fmt(f),
            Self::CyclicAnnotation(name) => {
                write!(f, "compiler.err.cyclic.annotation.element: {name}")
            }
            Self::StaticFromParameterized => {
                f.write_str("compiler.err.cant.select.static.class.from.param.type")
            }
            Self::MissingInnerArguments => {
                f.write_str("compiler.err.improperly.formed.type.param.missing")
            }
            Self::RawEnclosingType => {
                f.write_str("compiler.err.improperly.formed.type.inner.raw.param")
            }
            Self::CyclicInheritance(name) => write!(f, "compiler.err.cyclic.inheritance: {name}"),
            Self::MissingClass { name, owner } => write_missing(f, "class", name, owner),
            Self::MissingVariable { name, owner } => write_missing(f, "variable", name, owner),
            Self::BinaryOperator { op, left, right } => write!(
                f,
                "compiler.err.operator.cant.be.applied.1: {op}, {left}, {right}"
            ),
            Self::Initialization(issue) => issue.fmt(f),
            Self::Clash(issue) => issue.fmt(f),
            Self::LocalInference { name, reason } => write!(
                f,
                "compiler.err.cant.infer.local.var.type: {name}, (compiler.misc.local.{reason})"
            ),
            Self::Problem(fragment) => write!(f, "compiler.err.prob.found.req: {fragment}"),
            Self::InvalidSafeVarargs { method, variadic } => write_varargs(f, method, *variadic),
            Self::MissingDeprecatedAnnotation { .. } => {
                f.write_str("compiler.warn.missing.deprecated.annotation")
            }
            Self::DeprecatedForRemoval {
                symbol, location, ..
            } => write!(
                f,
                "compiler.warn.has.been.deprecated.for.removal: {symbol}, {location}"
            ),
            Self::RecordModifiers { .. } => {
                f.write_str("compiler.err.record.cant.declare.field.modifiers")
            }
            Self::Strictfp => f.write_str("compiler.warn.strictfp"),
            Self::InexactNonVarargsCall { element, .. } => write!(
                f,
                "compiler.warn.inexact.non-varargs.call: {element}, {element}[]"
            ),
            Self::Proprietary { symbol, .. } => {
                write!(f, "compiler.warn.sun.proprietary: {symbol}")
            }
            Self::Assignment { issue, name, .. } => {
                write!(f, "compiler.err.{}: {name}", issue.key())
            }
            Self::RelatedAlternatives { subtype, supertype } => write!(
                f,
                "compiler.err.multicatch.types.must.be.disjoint: {subtype}, {supertype}"
            ),
            Self::Exception { issue, .. } => issue.fmt(f),
            Self::Capture { context, name } => context.draw(f, name),
            Self::FinalVariable { name, is_static } => {
                let flags = if *is_static { "static final" } else { "final" };
                write!(f, "compiler.err.cant.assign.val.to.var: {flags}, {name}")
            }
            Self::MissingReturn => f.write_str("compiler.err.missing.ret.stmt"),
            Self::StringLimit => f.write_str("compiler.err.limit.string"),
            Self::Expected(token) => write!(f, "compiler.err.expected: '{token}'"),
            Self::IllegalStartOfExpression => f.write_str("compiler.err.illegal.start.of.expr"),
            Self::PrematureEof => f.write_str("compiler.err.premature.eof"),
        }
    }
}

/// A failed functional component diagnoses the entire grounded target,
/// including the implicit Object superclass of an interface intersection.
pub(super) fn invalid_functional(components: &[Ty], at: Node<'_>) -> Error {
    let mut target = String::new();
    if components.len() > 1 && components[0].class_name() != Some("java/lang/Object") {
        target.push_str("java.lang.Object");
    }
    for component in components {
        if !target.is_empty() {
            target.push('&');
        }
        target.push_str(&component.to_string().replace('$', ".").replace(", ", ","));
    }
    error(
        at,
        format!("no suitable functional interface instantiation for {target}"),
    )
    .with_detail(Detail::Problem(
        Fragment::NoSuitableFunctionalInstantiation(target),
    ))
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
        if matches!(**detail, Detail::ArgumentMismatch { .. }) {
            return self.to_string();
        }
        if matches!(**detail, Detail::RecordModifiers { positioned: false }) {
            return format!("- {detail}");
        }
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
            DiagnosticKind::Warning => "warning",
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
    fn position(&self, offset: jolt_syntax::TextSize) -> (usize, &str) {
        let before = &self.text[..offset.get()];
        let bytes = before.as_bytes();
        let line = 1 + bytes
            .iter()
            .enumerate()
            .filter(|&(i, &b)| b == b'\n' || (b == b'\r' && bytes.get(i + 1) != Some(&b'\n')))
            .count();
        let prefix = before.rsplit(['\r', '\n']).next().unwrap_or_default();
        (line, prefix)
    }

    pub(super) fn diagnostic(&self, e: Error) -> Diagnostic {
        let (line, prefix) = self.position(e.offset);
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

/// The source signature used by javac's method diagnostics, without
/// synthetic constructor parameters or an erased return type.
pub(super) fn method_name(
    class: &crate::Declaration<'_>,
    method: &crate::declarations::Method<'_>,
) -> String {
    let mut text = String::new();
    if let Some(params) =
        crate::generics::parameters(method.node).and_then(j::TypeParameterList::parameters)
    {
        text.push('<');
        for (index, name) in params
            .elements()
            .filter_map(item)
            .filter_map(j::TypeParameter::name)
            .enumerate()
        {
            if index != 0 {
                text.push(',');
            }
            text.push_str(class.unit.text(name));
        }
        text.push('>');
    }
    text.push_str(if method.member.name == "<init>" {
        class.header.name
    } else {
        &method.member.name
    });
    append_parameters(
        text,
        &method.member,
        method.params.iter().map(|(_, ty, _)| ty),
    )
}

pub(super) fn append_parameters<'a>(
    text: String,
    method: &jolt_classpath::Member,
    params: impl ExactSizeIterator<Item = &'a Ty>,
) -> String {
    use std::fmt::Write;
    symbol::append_parameters(text, method, params, |text, ty| {
        write!(text, "{ty}").unwrap();
    })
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
            Self::Variable(s, _) => return write!(f, "{s}"),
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
