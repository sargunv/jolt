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

//! Check.checkFlags and Check.checkDisjoint. The declaration supplies its
//! own position and owner. Check the explicit flags before adding implicit
//! ones, and retain the permitted bits for subsequent attribution.
use crate::{DiagnosticKind, Diagnostics, Error, Source, diagnostic::Detail};
use jolt_classfile::access::{
    ABSTRACT, ANNOTATION, FINAL, INTERFACE, NATIVE, PRIVATE, PROTECTED, PUBLIC, STATIC, STRICT,
    SYNCHRONIZED, TRANSIENT, VOLATILE,
};
use jolt_java_syntax::{self as j, JavaSyntaxKind as K};
use jolt_syntax::SyntaxToken;
use std::fmt;

pub(super) const VIS: u16 = PUBLIC | PRIVATE | PROTECTED;
// Compact the source-only flags into unused bits of the *modifier* set.
// These bits must be removed before combining with JVM access flags.
pub(super) const DEFAULT: u16 = 0x1000;
pub(super) const SEALED: u16 = 0x4000;
pub(super) const NON_SEALED: u16 = 0x8000;
const SEALING: u16 = SEALED | NON_SEALED;

pub(super) fn flag(kind: K) -> u16 {
    match kind {
        K::PublicKw => PUBLIC,
        K::PrivateKw => PRIVATE,
        K::ProtectedKw => PROTECTED,
        K::StaticKw => STATIC,
        K::FinalKw => FINAL,
        K::SynchronizedKw => SYNCHRONIZED,
        K::VolatileKw => VOLATILE,
        K::TransientKw => TRANSIENT,
        K::NativeKw => NATIVE,
        K::AbstractKw => ABSTRACT,
        K::StrictfpKw => STRICT,
        K::DefaultKw => DEFAULT,
        // The only identifier in ModifierList is the contextual keyword sealed.
        K::Identifier => SEALED,
        _ => 0,
    }
}

pub(super) fn explicit(list: Option<j::ModifierList<'_>>) -> u16 {
    let Some(list) = list else { return 0 };
    list.items().fold(0, |bits, element| {
        bits | match element {
            j::ModifierElement::Token(t) => flag(K::from_raw(t.kind())),
            j::ModifierElement::NonSealedModifier(_) => NON_SEALED,
            // The parser also uses this on recovered fields and permits clauses.
            j::ModifierElement::Annotation(_) | j::ModifierElement::Bogus(_) => 0,
        }
    })
}

// Flags.asFlagSet iterates in enum order. TreeInfo.firstFlag selects by
// bit position, which differs from enum order for strictfp and default.
fn names(bits: u16) -> String {
    [
        (PUBLIC, "public"),
        (PRIVATE, "private"),
        (PROTECTED, "protected"),
        (STATIC, "static"),
        (FINAL, "final"),
        (SYNCHRONIZED, "synchronized"),
        (VOLATILE, "volatile"),
        (TRANSIENT, "transient"),
        (NATIVE, "native"),
        (INTERFACE, "interface"),
        (ABSTRACT, "abstract"),
        (DEFAULT, "default"),
        (STRICT, "strictfp"),
        (ANNOTATION, "annotation"),
        (SEALED, "sealed"),
        (NON_SEALED, "non-sealed"),
    ]
    .into_iter()
    .filter_map(|(bit, name)| (bits & bit != 0).then_some(name))
    .collect::<Vec<_>>()
    .join(",")
}

#[derive(Debug, Clone)]
pub(super) enum Issue {
    Repeated,
    NoSealedSupertype(String),
    CantInheritFromSealed(String),
    Forbidden(u16),
    Conflict(u16, u16),
    LocalAnnotation,
    NoSubclasses,
    InvalidPermits(&'static str),
    RecordField,
    RecordInitializer,
    MissingSealing { interface: bool },
    MissingBody,
    AbstractBody,
    NativeBody,
    InterfaceBody,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("compiler.err.")?;
        match *self {
            Self::Repeated => f.write_str("repeated.modifier"),
            Self::NoSealedSupertype(ref name) => {
                write!(f, "non.sealed.with.no.sealed.supertype: {name}")
            }
            Self::CantInheritFromSealed(ref name) => write!(f, "cant.inherit.from.sealed: {name}"),
            Self::Forbidden(bits) => write!(f, "mod.not.allowed.here: {}", names(bits)),
            Self::Conflict(a, b) => write!(
                f,
                "illegal.combination.of.modifiers: {}, {}",
                names(a),
                names(b)
            ),
            Self::InvalidPermits(kind) => write!(
                f,
                "invalid.permits.clause: (compiler.misc.class.is.not.sealed: {kind})"
            ),
            Self::RecordField => f.write_str("record.cannot.declare.instance.fields"),
            Self::RecordInitializer => f.write_str("instance.initializer.not.allowed.in.records"),
            Self::NoSubclasses => f.write_str("sealed.class.must.have.subclasses"),
            Self::MissingSealing { interface: true } => {
                f.write_str("non.sealed.or.sealed.expected")
            }
            Self::MissingSealing { interface: false } => {
                f.write_str("non.sealed.sealed.or.final.expected")
            }
            Self::LocalAnnotation => f.write_str("annotation.decl.not.allowed.here"),
            Self::MissingBody => f.write_str("missing.meth.body.or.decl.abstract"),
            Self::AbstractBody => f.write_str("abstract.meth.cant.have.body"),
            Self::NativeBody => f.write_str("native.meth.cant.have.body"),
            Self::InterfaceBody => f.write_str("intf.meth.cant.have.body"),
        }
    }
}

impl Issue {
    pub(super) fn error(self, pos: SyntaxToken<'_>) -> Error {
        let message = match self {
            Self::Repeated => "repeated modifier".into(),
            Self::NoSealedSupertype(_) => {
                "non-sealed declaration requires a direct sealed supertype".into()
            }
            Self::CantInheritFromSealed(ref name) => {
                format!("not permitted to extend or implement {name}")
            }
            Self::Forbidden(bits) => format!("modifier {} not allowed here", names(bits)),
            Self::Conflict(a, b) => format!(
                "illegal combination of modifiers: {} and {}",
                names(a),
                names(b)
            ),
            Self::InvalidPermits(kind) => format!("permits requires a sealed {kind}"),
            Self::RecordField => "instance fields are not allowed in records".into(),
            Self::RecordInitializer => "instance initializers are not allowed in records".into(),
            Self::NoSubclasses => "sealed class must have subclasses".into(),
            Self::MissingSealing { interface: true } => "sealed or non-sealed expected".into(),
            Self::MissingSealing { interface: false } => {
                "sealed, non-sealed or final expected".into()
            }
            Self::LocalAnnotation => "annotation type declaration not allowed here".into(),
            Self::MissingBody => "missing method body, or declare abstract".into(),
            Self::AbstractBody => "abstract methods cannot have a body".into(),
            Self::NativeBody => "native methods cannot have a body".into(),
            Self::InterfaceBody => "interface abstract methods cannot have a body".into(),
        };
        Error {
            offset: pos.text_range().start(),
            kind: DiagnosticKind::Error,
            message,
            detail: Some(Box::new(Detail::Modifier(self))),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Owner {
    Package,
    Member { interface: bool, inner: bool },
    Local,
}

#[derive(Clone, Copy)]
pub(super) enum Form {
    Class,
    Interface,
    Annotation,
    Enum,
    Record,
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Type(Owner, Form),
    Field { interface: bool },
    Constructor { enumeration: bool },
    AnnotationElement,
    InterfaceMethod,
    Method { record: bool },
}

impl Kind {
    pub(super) fn check(
        self,
        list: Option<j::ModifierList<'_>>,
        pos: SyntaxToken<'_>,
        source: &Source,
        log: &mut Diagnostics,
    ) -> u16 {
        self.flags(list).at(pos, source, log)
    }

    pub(super) fn flags(self, list: Option<j::ModifierList<'_>>) -> Checked {
        const CLASS: u16 = FINAL | ABSTRACT | STRICT;
        const METHOD: u16 = VIS | ABSTRACT | STATIC | SYNCHRONIZED | FINAL | STRICT;
        const INTERFACE_METHOD: u16 = ABSTRACT | PUBLIC;
        let mut flags = explicit(list);
        let (mask, implicit) = match self {
            Self::Type(owner, form) => {
                let mut mask = CLASS
                    | match owner {
                        Owner::Package => PUBLIC | SEALING,
                        Owner::Member { interface, inner } => {
                            // Enter.visitClassDef adds these *before* checkFlags.
                            if interface {
                                flags |= PUBLIC | STATIC;
                            }
                            if inner && matches!(form, Form::Annotation) {
                                VIS | SEALING
                            } else {
                                VIS | STATIC | SEALING
                            }
                        }
                        Owner::Local => STATIC,
                    };
                let mut implicit = 0;
                if matches!(form, Form::Interface | Form::Annotation) {
                    flags |= INTERFACE;
                    mask |= INTERFACE;
                    implicit |= ABSTRACT;
                }
                if matches!(form, Form::Annotation) {
                    flags |= ANNOTATION;
                    mask |= ANNOTATION;
                }
                if matches!(form, Form::Enum) {
                    mask &= !(ABSTRACT | FINAL | SEALING);
                }
                if matches!(form, Form::Record) {
                    mask &= !ABSTRACT;
                    implicit |= FINAL;
                }
                if !matches!(owner, Owner::Package) && !matches!(form, Form::Class) {
                    implicit |= STATIC;
                }
                (mask, implicit)
            }
            Self::Field { interface: true } => (PUBLIC | STATIC | FINAL, PUBLIC | STATIC | FINAL),
            Self::Field { interface: false } => (VIS | FINAL | STATIC | VOLATILE | TRANSIENT, 0),
            Self::Constructor { enumeration: true } => (PRIVATE, PRIVATE),
            Self::Constructor { enumeration: false } => (VIS, 0),
            Self::AnnotationElement => (INTERFACE_METHOD, INTERFACE_METHOD),
            Self::InterfaceMethod if flags & (DEFAULT | STATIC | PRIVATE) == 0 => {
                (INTERFACE_METHOD, INTERFACE_METHOD)
            }
            Self::InterfaceMethod => {
                let visibility = if flags & PRIVATE == 0 { PUBLIC } else { 0 };
                (
                    INTERFACE_METHOD | PRIVATE | STATIC | STRICT | DEFAULT,
                    visibility,
                )
            }
            Self::Method { record: true } => (METHOD, 0),
            Self::Method { record: false } => (METHOD | NATIVE, 0),
        };
        let illegal = flags & !mask;
        let issue = if illegal != 0 {
            Some(Issue::Forbidden(illegal))
        } else if flags.count_ones() > 1 {
            conflict(flags, matches!(self, Self::Type(..)))
        } else {
            None
        };
        // Java 25 does not write ACC_STRICT. Default methods are concrete
        // in the classfile even though javac marks them ABSTRACT | DEFAULT.
        Checked {
            bits: (flags & mask & !STRICT) | implicit,
            issue,
        }
    }
}

pub(super) struct Checked {
    bits: u16,
    issue: Option<Issue>,
}

impl Checked {
    // Each declarator gets its own diagnostic, but they share one modifier list.
    pub(super) fn at(&self, pos: SyntaxToken<'_>, source: &Source, log: &mut Diagnostics) -> u16 {
        if let Some(issue) = &self.issue {
            log.at(source, issue.clone().error(pos));
        }
        self.bits
    }
}

fn conflict(flags: u16, ty: bool) -> Option<Issue> {
    let member_only = if ty { 0 } else { ABSTRACT | NATIVE };
    for (left, right) in [
        (member_only & ABSTRACT, PRIVATE | STATIC | DEFAULT),
        (STATIC | PRIVATE, DEFAULT),
        (ABSTRACT | INTERFACE, FINAL | NATIVE | SYNCHRONIZED),
        (PUBLIC, PRIVATE | PROTECTED),
        (PRIVATE, PUBLIC | PROTECTED),
        (FINAL, VOLATILE),
        (member_only, STRICT),
        (FINAL, SEALING),
        (SEALED, FINAL | NON_SEALED),
        (SEALED, ANNOTATION),
    ] {
        let a = flags & left;
        let b = flags & right;
        if a != 0 && b != 0 {
            return Some(Issue::Conflict(a & a.wrapping_neg(), b & b.wrapping_neg()));
        }
    }
    None
}

/// `Attr.visitMethodDef` checks the body after `MemberEnter` has completed
/// every signature. The position for an interface body is its opening brace.
pub(super) fn method_body(method: &crate::declarations::Method<'_>, owner: u16) -> Option<Error> {
    use crate::declarations::Implementation;
    use jolt_syntax::AstNode;
    let flags = method.member.access;
    let declaration = j::MethodDeclaration::cast(method.node)?;
    let name = declaration.name()?;
    match method.body {
        Implementation::Abstract if flags & (ABSTRACT | NATIVE) == 0 => {
            Some(Issue::MissingBody.error(name))
        }
        Implementation::Block(body) if flags & (ABSTRACT | PRIVATE) == ABSTRACT => {
            if owner & INTERFACE != 0 {
                Some(Issue::InterfaceBody.error(body.open_brace()?))
            } else {
                Some(Issue::AbstractBody.error(name))
            }
        }
        Implementation::Block(_) if flags & NATIVE != 0 => Some(Issue::NativeBody.error(name)),
        _ => None,
    }
}
