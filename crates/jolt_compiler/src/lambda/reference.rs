/*
 * Copyright (c) 2010, 2025, Oracle and/or its affiliates. All rights reserved.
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

//! Method and constructor references (JLS §15.13). Resolve against the
//! source-level functional type before choosing a JVM method handle.
//! Capture bound receivers once, including the eager null check.
use super::{Functional, intersection::IntersectionCast};
use crate::{
    Node, Required, Result,
    body::Body,
    declarations::Unit,
    error,
    expression::{Receiver, invocation},
    generics::Inference,
    symbols::{Call, Invocation, MethodLookup, Phase, Symbols, package},
    types::Ty,
    unsupported,
};
use jolt_classfile::{Code, Invoke, Kind, MethodHandle, Op, access};
use jolt_classpath::Member;
use jolt_java_syntax::{self as j, JavaSyntaxKind as K};
use jolt_syntax::AstNode;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Type,
    /// Unbound reference to a method on a secondary interface bound.
    Secondary,
    Bound,
    Super,
    QualifiedSuper,
    InterfaceSuper,
}

impl Binding {
    fn super_dispatch(self) -> bool {
        matches!(
            self,
            Self::Super | Self::QualifiedSuper | Self::InterfaceSuper
        )
    }
}

// Direct handles need no method. Converted references have a lambda
// body whose return conversion depends on the final inferred SAM type.
enum Link {
    Direct(MethodHandle),
    Adapter {
        code: Box<Code>,
        parameters: String,
        instance: bool,
        erased: Option<Ty>,
    },
}

struct Reference {
    implementation: Link,
    captures: String,
    result: Ty,
    thrown: Vec<Ty>,
}

fn captured_owner(captures: &str) -> Option<&str> {
    captures.strip_prefix('L')?.strip_suffix(';')
}

struct ReferenceSite<'a> {
    caller: &'a str,
    receiver: &'a Ty,
    name: &'a str,
    explicit: &'a [Ty],
    binding: Binding,
    diamond: bool,
    sam: &'a Functional,
}

impl ReferenceSite<'_> {
    /// The invocation target and the arguments of a generic receiver must
    /// be inferred with the same bounds in scope as overload resolution.
    fn resolve(
        self,
        symbols: &mut Symbols<'_>,
        unit: &Unit<'_>,
        at: Node<'_>,
    ) -> Result<(Call, Vec<Ty>)> {
        let Self {
            caller,
            receiver,
            name,
            explicit,
            binding,
            diamond,
            sam,
        } = self;
        let owner = receiver.class_name().unwrap_or("java/lang/Object");
        let mut call = symbols.reference_call(&self, at)?;
        if matches!(receiver, Ty::Variable(..)) && call.method.member.access & access::PRIVATE != 0
        {
            return Err(symbols.member_access_error(&call.method, at));
        }
        let new = name == "<init>";
        let unbound = matches!(binding, Binding::Type | Binding::Secondary)
            && !new
            && call.method.member.access & access::STATIC == 0;
        let inferred = if diamond {
            Some(symbols.diamond_arguments(owner, Some(&sam.result), at)?)
        } else if let Ty::Variable(name, _) = receiver {
            Some(symbols.bound_arguments(unit, name, at)?)
        } else if unbound && symbols.raw_receiver(owner, receiver.arguments(), at)? {
            Some(symbols.supertype_arguments(&sam.parameters[0], owner, at)?)
        } else if binding.super_dispatch() {
            Some(symbols.supertype_arguments(&symbols.implicit_type(caller), owner, at)?)
        } else {
            None
        };
        let specialized = symbols.specialize_call(
            owner,
            &mut call,
            Inference {
                receiver: inferred.as_deref().unwrap_or_else(|| receiver.arguments()),
                enclosing: receiver.enclosing_type(),
                explicit,
                diamond,
                target: (!new && !sam.result.has_open_argument()).then_some(&sam.result),
                ..Inference::default()
            },
            &sam.parameters[usize::from(unbound)..],
            at,
        )?;
        Ok((call, specialized))
    }
}

impl Symbols<'_> {
    // Type::method has two independent searches. The second consumes the
    // first functional parameter as the receiver (JLS §15.13.1).
    fn reference_call(&mut self, site: &ReferenceSite<'_>, at: Node<'_>) -> Result<Call> {
        let ReferenceSite {
            caller,
            receiver,
            name,
            binding,
            sam,
            diamond,
            ..
        } = *site;
        let args = &sam.parameters;
        let owner = receiver.class_name().unwrap_or("java/lang/Object");
        let lookup = |symbols: &mut Self, args: &[Ty]| {
            symbols.overload(
                caller,
                MethodLookup::Type(owner),
                name,
                Invocation {
                    args,
                    explicit: &[],
                    enclosing: receiver.enclosing_type(),
                    receiver: receiver.arguments(),
                    diamond,
                    source: None,
                    first: Phase::Strict,
                },
                at,
            )
        };
        let direct = lookup(self, args);
        if name == "<init>" {
            return direct;
        }
        if matches!(binding, Binding::Type | Binding::Secondary)
            && let Some((first, rest)) = args.split_first()
            && (binding == Binding::Secondary || self.assignable(first, receiver, at)?)
            && let Ok(unbound) = lookup(self, rest)
        {
            // A more specific method of the wrong kind cannot make a
            // competing applicable method disappear (JLS §15.13.1).
            let instance = unbound.method.member.access & access::STATIC == 0;
            if (instance || unbound.mixed_dispatch)
                && direct
                    .as_ref()
                    .is_ok_and(|c| c.method.member.access & access::STATIC != 0 || c.mixed_dispatch)
            {
                return Err(error(at, "ambiguous method reference"));
            }
            if instance {
                return Ok(unbound);
            }
        }
        let direct = direct?;
        let is_static = direct.method.member.access & access::STATIC != 0;
        if !is_static && matches!(binding, Binding::Type | Binding::Secondary) {
            return Err(error(at, "method reference requires a receiver"));
        }
        if is_static && binding != Binding::Type {
            return Err(error(at, "bound reference to static method"));
        }
        if is_static && !receiver.arguments().is_empty() {
            return Err(error(at, "static reference through parameterized type"));
        }
        Ok(direct)
    }

    fn check_exceptions(&mut self, thrown: &[Ty], sam: &Functional, at: Node<'_>) -> Result<()> {
        'throws: for ty in thrown {
            for allowed in sam.throws.iter().chain(&[
                Ty::Class("java/lang/RuntimeException".into()),
                Ty::Class("java/lang/Error".into()),
            ]) {
                if self.assignable(ty, allowed, at)? {
                    continue 'throws;
                }
            }
            // Attr.checkReferenceCompatible reports the entire referent
            // throws clause, including types handled by the descriptor.
            let mut printer = crate::diagnostic::symbol::TypePrinter::default();
            let types = thrown
                .iter()
                .map(|ty| printer.ty(ty, at, self))
                .collect::<Result<Vec<_>>>()?
                .join(",");
            return Err(error(at, format!("unreported exception {ty}"))
                .with_detail(crate::diagnostic::Detail::IncompatibleThrownTypes(types)));
        }
        Ok(())
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(crate) fn method_reference(
        &mut self,
        expr: j::MethodReferenceExpression<'s>,
        target: &Ty,
        result_slot: Option<usize>,
    ) -> Result<Option<Ty>> {
        let at = expr.syntax();
        self.symbols
            .check_reference_access(self.class.unit, target, at)?;
        let mut sam = self.functional_descriptor(target, at)?;
        let token = expr.target().at(at)?;
        let new = token.kind() == K::NewKw.to_raw();
        let name = if new {
            "<init>"
        } else {
            self.class.unit.text(token)
        };
        let explicit =
            self.symbols
                .invocation_types(self.class.unit, expr.target_type_arguments(), at)?;
        // TreeScanner.visitReference visits the annotated receiver type
        // before the explicit arguments. Bound receivers instead need the
        // offset at the start of evaluation, before their null check.
        let annotated_type = self.class.unit.lexical.annotated.contains(&at.id());
        if !annotated_type {
            self.annotate_invocation(expr.target_type_arguments())?;
        }
        let mut cast = None;
        let (ty, binding) = self.reference_receiver(expr, new, &mut cast)?;
        if annotated_type {
            let owner = if binding == Binding::Type {
                ty.class_name()
            } else {
                None
            };
            self.annotate_reference(expr, new, owner)?;
            self.annotate_invocation(expr.target_type_arguments())?;
        }
        let mut reference = if let Ty::Array(component) = &ty
            && (new || name == "clone")
        {
            self.array_reference(&ty, component, binding, name, &sam, at)?
        } else {
            self.reference_target(&ty, binding, name, &explicit, &sam, at)?
        };
        let constant = if binding == Binding::Bound {
            let value = j::Expression::cast(expr.receiver().at(at)?.syntax()).at(at)?;
            self.bound_receiver(value, &ty, cast, &mut reference)?
        } else {
            None
        };
        let Reference {
            implementation,
            captures,
            result,
            thrown,
        } = reference;
        if sam.result != Ty::Void && !self.symbols.convertible(&result, &sam.result, at)? {
            return Err(crate::diagnostic::incompatible(
                at,
                result,
                &sam.result,
                crate::diagnostic::Conversion::ReferenceReturn,
                self.symbols,
            ));
        }
        // A provisional array or parameterized target guides constructor
        // inference. Narrow it only for an open invocation variable, never
        // for a declaration's fixed wildcard such as ? extends List<T>.
        let mut refinement = if let Some(index) = result_slot
            && matches!(sam.result, Ty::Array(_) | Ty::Applied(..))
            && let Ty::Applied(owner, args) = target
            && matches!(args.get(index), Some(Ty::Extends(_)))
        {
            let mut args = args.clone();
            args[index] = result.clone();
            Some(Ty::Applied(owner.clone(), args))
        } else if sam.result.infer_lambda_result(target) {
            let result = result
                .wrapper()
                .map_or_else(|| result.clone(), |name| Ty::Class(name.into()));
            self.symbols
                .refine_lambda_result(target, &sam.method, result, at)?
        } else {
            None
        };
        self.symbols.check_exceptions(&thrown, &sam, at)?;
        self.refine_throws(target, &sam, &thrown, &mut refinement, at)?;
        sam.instantiate_result(result_slot, refinement.as_ref());
        // MemberReferenceToLambda eagerly saves a bound reference's
        // null-checked receiver in a synthetic LetExpr local.
        let first = self.next_slot;
        let adapted = matches!(implementation, Link::Adapter { .. });
        if binding == Binding::Bound && adapted {
            let slot = self.temp(&ty, at)?;
            self.code.store(Kind::Ref, slot);
            self.code.load(Kind::Ref, slot);
        }
        let implementation = self.finish_reference(
            implementation,
            &result,
            &sam,
            (binding == Binding::Bound).then_some(&ty),
            at,
        )?;
        sam.bind(self, at, &captures, constant, adapted, implementation)?;
        self.end_scopes(first);
        Ok(refinement)
    }

    /// Select a secondary interface for `T::m` or `t::m`. For `I::m` the
    /// receiver can instead be the SAM's first parameter, e.g. a stream
    /// element captured from `? extends T` where `T extends Base & I`.
    fn reference_bounds(
        &mut self,
        ty: &Ty,
        binding: &mut Binding,
        sam: &Functional,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        if let Ty::Variable(var, erasure) = ty
            && let crate::generics::MethodBound::Secondary(bound) =
                self.symbols
                    .method_bound(self.class.unit, var, erasure, name, at)?
        {
            if *binding == Binding::Type {
                let first = sam
                    .parameters
                    .first()
                    .ok_or_else(|| error(at, "method reference requires a receiver"))?;
                if !self.symbols.assignable(first, ty, at)? {
                    return Err(error(at, "incompatible method reference receiver"));
                }
                *binding = Binding::Secondary;
            }
            return Ok(Some(bound));
        } else if *binding == Binding::Type
            && name != "<init>"
            && let Some(first @ Ty::Variable(..)) = sam.parameters.first()
        {
            // The first descriptor parameter is the receiver for an
            // unbound invocation. Capture, inferred intersection and
            // dependent variable bounds all participate in that lookup.
            let bounds = self.symbols.read_bounds(first);
            let source = bounds.as_deref().and_then(|b| b.first()).unwrap_or(first);
            // TransTypes.visitSelect tests erased receiver types.
            // T::method on its own primary bound needs no adapter.
            if !self
                .symbols
                .assignable(&first.erasure(), &ty.erasure(), at)?
            {
                if self.symbols.assignable(first, ty, at)? {
                    *binding = Binding::Secondary;
                } else if let Ty::Variable(var, _) = source {
                    for bound in self.symbols.secondary_bounds(self.class.unit, var, at)? {
                        if self.symbols.assignable(&bound, ty, at)? {
                            *binding = Binding::Secondary;
                            break;
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    pub(super) fn reference_variable(&mut self, node: Node<'s>) -> Result<Option<Ty>> {
        let Some(token) = j::NameExpression::cast(node).and_then(j::NameExpression::identifier)
        else {
            return Ok(None);
        };
        let name = self.class.unit.text(token);
        if let Some(ty) = self.symbols.variable_type(self.class.unit, name, node)?
            && !self.locals.iter().any(|l| l.name == name)
            && self
                .symbols
                .simple_field(self.class.unit, &self.class.name, name, node)?
                .is_none()
        {
            return Ok(Some(ty));
        }
        Ok(None)
    }

    fn bound_receiver(
        &mut self,
        value: j::Expression<'s>,
        ty: &Ty,
        cast: Option<IntersectionCast<'s>>,
        reference: &mut Reference,
    ) -> Result<Option<jolt_classfile::Constant>> {
        let at = value.syntax();
        // TransTypes.visitReference uses the declaring class for a
        // compound receiver. A converted reference captures the original
        // erasure in a local and selects the method inside its adapter.
        let owner = match &reference.implementation {
            Link::Direct(handle)
                if matches!(ty, Ty::Variable(..))
                    && !self
                        .symbols
                        .hierarchy(ty.class_name().at(at)?, at, |c| c.name == handle.owner)? =>
            {
                reference.captures = format!("L{};", handle.owner);
                Some(handle.owner.as_str())
            }
            Link::Adapter { .. } if matches!(ty, Ty::Variable(..)) => ty.class_name(),
            _ => None,
        };
        if let Some(cast) = cast {
            self.finish_intersection_cast(cast, owner)?;
        }
        if let Some(owner) = owner {
            self.code.checkcast(owner);
        }
        if !crate::inner::needs_null_check(value, ty, &self.class.name) {
            return Ok(None);
        }
        let pos = crate::body::expression_pos(value);
        self.symbols.maker_position = self.symbols.maker_position.max(pos);
        // Gen folds a constant String even through the synthetic
        // null check and the cast in the deserialization case.
        if ty.class_name() == Some("java/lang/String")
            && let Some((_, constant)) = crate::constants::expression(self, value)?
        {
            return Ok(Some(crate::literals::constant(&constant)));
        }
        crate::inner::check_qualifier(&mut self.code, self.class.unit.lexical.line(pos));
        Ok(None)
    }

    fn reference_receiver(
        &mut self,
        expr: j::MethodReferenceExpression<'s>,
        new: bool,
        pending: &mut Option<IntersectionCast<'s>>,
    ) -> Result<(Ty, Binding)> {
        let at = expr.syntax();
        let node = expr.receiver().at(at)?.syntax();
        if let Some(ty) = j::Type::cast(node) {
            return Ok((self.symbols.ty(self.class.unit, ty)?, Binding::Type));
        }
        let value = j::Expression::cast(node).at(at)?;
        if !new
            && let j::Expression::CastExpression(cast) = crate::operators::unparenthesized(value)?
            && let Some(j::Type::IntersectionType(bounds)) = cast.r#type()
        {
            let cast =
                self.prepare_intersection_cast(bounds, cast.expression().at(at)?, cast.syntax())?;
            let ty = cast.target.clone();
            *pending = Some(cast);
            return Ok((ty, Binding::Bound));
        }
        if let Some(ty) = self.reference_variable(node)? {
            if new {
                return Err(error(at, "cannot instantiate a type variable"));
            }
            return Ok((ty, Binding::Type));
        }
        let args = expr.receiver_type_arguments().or_else(|| {
            j::FieldAccessExpression::cast(node).and_then(j::FieldAccessExpression::type_arguments)
        });
        // A constructor reference always names a type, even if an
        // expression in scope has the same name.
        let receiver = if (new || args.is_some())
            && let Some(n) = j::NameExpression::cast(node)
        {
            let name = self.class.unit.text(n.identifier().at(at)?);
            Receiver::Type(
                self.symbols
                    .resolve(self.class.unit, name, node)?
                    .ok_or_else(|| error(node, format!("cannot resolve type {name}")))?,
            )
        } else {
            self.receiver(value)?
        };
        match receiver {
            Receiver::Type(owner) => {
                let ty = if let Some(args) = args {
                    self.symbols
                        .applied_type(self.class.unit, owner, args, at)?
                } else {
                    Ty::Class(owner)
                };
                Ok((ty, Binding::Type))
            }
            _ if new || args.is_some() => Err(error(at, "expected a reference type")),
            Receiver::Value(ty) => {
                if ty.kind() != Kind::Ref || ty == Ty::Null {
                    return Err(error(at, "invalid method reference receiver"));
                }
                Ok((ty, Binding::Bound))
            }
            Receiver::Super => {
                self.load_this(at)?;
                Ok((self.this_type(&self.class.name), Binding::Super))
            }
            Receiver::OuterSuper { outer, .. } => {
                Ok((self.this_type(&outer), Binding::QualifiedSuper))
            }
            Receiver::InterfaceSuper(owner) => Ok((Ty::Class(owner), Binding::InterfaceSuper)),
            _ => Err(unsupported(at, "method reference receiver")),
        }
    }

    fn constructor_capture(
        &mut self,
        receiver: &Ty,
        owner: &str,
        mixed_arguments: bool,
        at: Node<'_>,
    ) -> Result<String> {
        if self.symbols.get(owner, at)?.access & (access::ABSTRACT | access::ENUM) != 0 {
            return Err(error(at, "cannot instantiate abstract type"));
        }
        if mixed_arguments {
            return Err(error(
                at,
                "cannot combine inferred class and explicit constructor type arguments",
            ));
        }
        if receiver
            .arguments()
            .iter()
            .any(|t| matches!(t, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)))
        {
            return Err(error(at, "wildcard in constructor type"));
        }
        // MemberReferenceToLambda creates a new-expression inside the
        // adapter. Capture the lexical receiver, even for a sibling type.
        // A constructor instead has the hidden enclosing parameter.
        if self.enclosing_parameter().is_none()
            && self.symbols.get(owner, at)?.enclosing_class.is_some()
        {
            self.load_this(at)?;
            return Ok(format!("L{};", self.class.name));
        }
        Ok(self
            .implicit_outer(owner, false, at)?
            .map_or_else(String::new, |outer| format!("L{outer};")))
    }

    fn reference_target(
        &mut self,
        receiver: &Ty,
        binding: Binding,
        name: &str,
        explicit: &[Ty],
        sam: &Functional,
        at: Node<'_>,
    ) -> Result<Reference> {
        let mut binding = binding;
        let original = receiver;
        let bound = self.reference_bounds(receiver, &mut binding, sam, name, at)?;
        let receiver = bound.as_ref().unwrap_or(receiver);
        let parent;
        let (caller, receiver) = if matches!(binding, Binding::Super | Binding::QualifiedSuper) {
            let caller = receiver.class_name().at(at)?;
            parent = Ty::Class(self.symbols.source[caller].super_name.clone().at(at)?);
            (caller, &parent)
        } else {
            (self.class.name.as_str(), receiver)
        };
        let owner = match receiver {
            Ty::Array(_) => "java/lang/Object",
            _ => receiver
                .class_name()
                .ok_or_else(|| error(at, "invalid method reference receiver"))?,
        };
        let new = name == "<init>";
        let diamond = new && self.symbols.raw_receiver(owner, receiver.arguments(), at)?;
        let mut captures = if new {
            self.constructor_capture(receiver, owner, diamond && !explicit.is_empty(), at)?
        } else {
            match binding {
                Binding::Type | Binding::Secondary => String::new(),
                Binding::Bound => original.descriptor(),
                Binding::Super | Binding::QualifiedSuper | Binding::InterfaceSuper => {
                    format!("L{caller};")
                }
            }
        };
        let site = ReferenceSite {
            caller,
            receiver,
            name,
            explicit,
            binding,
            diamond,
            sam,
        };
        let (mut call, specialized) =
            self.symbols
                .with_argument_bounds(self.class.unit, &sam.parameters, at, |symbols| {
                    symbols.with_sam_bounds(&sam.bounds, |symbols| {
                        site.resolve(symbols, self.class.unit, at)
                    })
                })?;
        if new && !diamond {
            call.ret = receiver.clone();
        } else if name == "getClass" && call.method.owner == "java/lang/Object" {
            let erased = receiver.erasure().into_owned();
            call.ret = Ty::Applied(
                "java/lang/Class".into(),
                vec![Ty::Extends(Box::new(erased))],
            );
        }
        self.deprecated_member(&call.method, at);
        // Attr.checkMethod issues unchecked invocation diagnostics only
        // for the selected referent, after its receiver is specialized.
        if call.unchecked {
            crate::diagnostic::lint::unchecked(self.class, self.symbols, at, &self.locals);
        }
        let thrown = self.symbols.effective_throws(
            receiver,
            &call.method.owner,
            &call.method.member,
            specialized,
            at,
        )?;
        let result = call.ret.clone();
        let implementation = self.link_reference(owner, binding, call, &captures, sam, at)?;
        if binding == Binding::QualifiedSuper {
            let instance = matches!(implementation, Link::Adapter { instance: true, .. });
            captures = format!("L{};", self.super_capture(instance, at)?);
        }
        if new && self.symbols.local_types.is_capturing(owner) {
            self.pass_captures(owner, at)?;
            for capture in &*self.symbols.local_types.get(owner).at(at)?.captures {
                captures.push_str(&capture.ty.descriptor());
            }
        }
        Ok(Reference {
            implementation,
            captures,
            result,
            thrown,
        })
    }

    fn link_reference(
        &mut self,
        owner: &str,
        binding: Binding,
        mut call: Call,
        captures: &str,
        sam: &Functional,
        at: Node<'_>,
    ) -> Result<Link> {
        let caller = &self.class.name;
        let resolved = &mut call.method;
        // Resolve.findMethod supplies a fresh symbol on the interface
        // only after exhausting declared and inherited methods.
        let lookup_site = if resolved.owner == "java/lang/Object"
            && owner != resolved.owner
            && self.symbols.get(owner, at)?.access & access::INTERFACE != 0
        {
            owner.clone_into(&mut resolved.owner);
            resolved.interface = true;
            Some(u32::try_from(at.id().index()).ok().at(at)?)
        } else {
            None
        };
        // A protected superclass member from another package needs
        // an invocation through the subclass in the adapter body.
        let protected = resolved.member.access & access::PROTECTED != 0
            && package(caller) != package(&resolved.owner);
        let needs_adapter = resolved.qualify(self.symbols, caller, owner, at)? || protected;
        if protected {
            owner.clone_into(&mut resolved.owner);
        }
        let kind = if resolved.member.name == "<init>" {
            Invoke::Special
        } else if binding.super_dispatch() {
            if resolved.member.access & access::ABSTRACT != 0 {
                return Err(error(at, "cannot invoke abstract method through super"));
            }
            if binding == Binding::InterfaceSuper {
                self.check_default_call(owner, resolved, at)?;
                owner.clone_into(&mut resolved.owner);
                Invoke::SpecialInterface
            } else {
                owner.clone_into(&mut resolved.owner);
                Invoke::Special
            }
        } else {
            invocation(resolved.member.access, resolved.interface)
        };
        if needs_adapter
            || resolved.member.name == "<init>"
                && (!captures.is_empty() || self.symbols.local_types.get(owner).is_some())
            || self.intersection_parameter(sam, at)?
            || call.spread.is_some()
            || binding.super_dispatch()
            || binding == Binding::Secondary
        {
            return self.reference_adapter(&call, kind, captures, sam, binding, at);
        }
        let resolved = call.method;
        Ok(Link::Direct(MethodHandle {
            lookup_site,
            kind,
            owner: resolved.owner,
            name: resolved.member.name,
            descriptor: resolved.member.descriptor,
        }))
    }

    // TransTypes.needsConversionToLambda follows type variables to their
    // upper bounds. Only an intersection can lose a required supertype
    // at erasure. Descriptor variables are scoped to this reference.
    fn intersection_parameter(&mut self, sam: &Functional, at: Node<'_>) -> Result<bool> {
        self.symbols.with_sam_bounds(&sam.bounds, |symbols| {
            for ty in &sam.parameters {
                if let Ty::Variable(name, _) = ty
                    && !symbols
                        .secondary_bounds(self.class.unit, name, at)?
                        .is_empty()
                {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }

    // MemberReferenceToLambda builds the adapter expression at the
    // start of the method reference.
    fn adapter_code(&self, at: Node<'_>) -> Box<Code> {
        let mut code = Box::new(Code::new());
        if let Some(line) = self.class.unit.lexical.line(at.text_range().start()) {
            code.line(line);
        }
        code
    }

    fn array_reference(
        &mut self,
        ty: &Ty,
        component: &Ty,
        binding: Binding,
        name: &str,
        sam: &Functional,
        at: Node<'_>,
    ) -> Result<Reference> {
        let array = ty.descriptor();
        let mut code = self.adapter_code(at);
        let mut captures = String::new();
        let arg = match name {
            "<init>" => {
                if !ty.reifiable() {
                    return Err(error(at, "generic array creation"));
                }
                if sam.parameters.len() != 1
                    || !self.symbols.convertible(&sam.parameters[0], &Ty::Int, at)?
                {
                    return Err(error(at, "array constructor requires one int parameter"));
                }
                let size = &sam.parameters[0];
                code.load(size.kind(), 0);
                size.adapt(&Ty::Int, &mut code);
                code.new_array(&component.descriptor());
                size.descriptor()
            }
            "clone" => {
                if binding == Binding::Bound {
                    if !sam.parameters.is_empty() {
                        return Err(error(at, "array clone takes no arguments"));
                    }
                    captures.clone_from(&array);
                } else if sam.parameters.len() != 1
                    || !self.symbols.assignable(&sam.parameters[0], ty, at)?
                {
                    return Err(error(at, "expected a compatible array receiver"));
                }
                code.load(Kind::Ref, 0);
                code.invoke(Invoke::Virtual, &array, "clone", "()Ljava/lang/Object;");
                array
            }
            _ => return Err(error(at, "invalid array method reference")),
        };
        Ok(Reference {
            implementation: Link::Adapter {
                code,
                parameters: format!("({arg})"),
                instance: false,
                erased: (name == "clone").then(|| Ty::Class("java/lang/Object".into())),
            },
            captures,
            result: ty.clone(),
            thrown: vec![],
        })
    }

    fn constructor_outer(&mut self, code: &mut Code, owner: &str, at: Node<'_>) -> Result<()> {
        let outer = self
            .symbols
            .get(owner, at)?
            .enclosing_class
            .clone()
            .at(at)?;
        if let Some(receiver) = self.outer_receiver(owner, &outer, false, at)? {
            self.symbols
                .outer_fields(code, &self.class.name, false, &receiver, at)?;
        }
        Ok(())
    }

    fn super_capture(&self, instance: bool, at: Node<'_>) -> Result<&str> {
        if instance {
            Ok(&self.class.name)
        } else {
            self.symbols.source[&self.class.name]
                .enclosing_class
                .as_deref()
                .at(at)
        }
    }

    fn adapter_instance(&self, binding: Binding, constructor: bool, captures: &str) -> bool {
        let this = captured_owner(captures) == Some(&self.class.name);
        match binding {
            Binding::Super | Binding::InterfaceSuper => true,
            Binding::QualifiedSuper => this || self.enclosing_parameter().is_none(),
            _ => constructor && this,
        }
    }

    fn adapter_receiver(
        &mut self,
        code: &mut Code,
        binding: Binding,
        captures: &str,
        call: &Call,
        sam: &Functional,
        at: Node<'_>,
    ) -> Result<(String, bool, u16)> {
        let target = &call.method.member;
        let owner = &call.method.owner;
        let constructor = target.name == "<init>";
        let mut descriptor = String::from("(");
        let instance = self.adapter_instance(binding, constructor, captures);
        let mut slot = 0;
        if !captures.is_empty() || (!constructor && target.access & access::STATIC == 0) {
            code.load(Kind::Ref, slot);
            if binding == Binding::QualifiedSuper {
                if !instance {
                    descriptor.push('L');
                    descriptor.push_str(self.super_capture(instance, at)?);
                    descriptor.push(';');
                }
                self.symbols.outer_fields(
                    code,
                    &self.class.name,
                    !instance,
                    captured_owner(captures).at(at)?,
                    at,
                )?;
            } else if constructor && instance {
                self.constructor_outer(code, owner, at)?;
            } else if binding == Binding::Secondary {
                // The erased SAM receiver can be unrelated to the bound
                // that declares the method. Adapt before invokeinterface.
                descriptor.push_str(&sam.parameters[0].descriptor());
                code.checkcast(owner);
            } else if captures.is_empty() {
                descriptor.push_str(&sam.parameters.first().at(at)?.descriptor());
            } else if !instance {
                descriptor.push_str(captures);
                if binding == Binding::Bound
                    && let Some(receiver) = captured_owner(captures)
                    && receiver != owner
                    && !self.symbols.hierarchy(receiver, at, |c| c.name == *owner)?
                {
                    code.checkcast(owner);
                }
            }
            slot += 1;
        }
        Ok((descriptor, instance, slot))
    }

    // LambdaMetafactory needs direct access to the declaring class even when
    // ordinary bytecode can invoke the method via its public subclass.
    fn reference_adapter(
        &mut self,
        call: &Call,
        kind: Invoke,
        captures: &str,
        sam: &Functional,
        binding: Binding,
        at: Node<'_>,
    ) -> Result<Link> {
        let target = &call.method.member;
        let owner = &call.method.owner;
        let constructor = target.name == "<init>";
        let mut code = self.adapter_code(at);
        if constructor {
            code.new_object(owner);
            code.emit(Op::Dup);
        }
        // The metafactory adapts SAM arguments to this flattened signature.
        // The adapter supplies the receiver and packs the trailing array.
        let (mut descriptor, instance, mut slot) =
            self.adapter_receiver(&mut code, binding, captures, call, sam, at)?;
        // The metafactory binds a prefix, but constructors take captured
        // locals *after* source arguments. Reserve their slots here and
        // load them only after packing the arguments, including varargs.
        let local_captures = self
            .symbols
            .local_types
            .get(owner)
            .filter(|_| constructor)
            .map(|local| local.captures.clone());
        let locals = local_captures.as_deref().unwrap_or_default();
        let mut capture_slot = slot;
        for local in locals {
            descriptor.push_str(&local.ty.descriptor());
            slot += 1 + u16::from(local.ty.wide());
        }
        let mut load = |ty: &Ty, code: &mut Code| {
            descriptor.push_str(&ty.descriptor());
            code.load(ty.kind(), slot);
            slot += 1 + u16::from(ty.wide());
        };
        let fixed = call.spread.as_ref().map_or(call.params.len(), |(n, _)| *n);
        // TransTypes.MemberReferenceToLambda copies fixed parameters
        // from the descriptor, but flattens varargs using the component.
        let (erased, ret) =
            self.symbols
                .source_parameters(owner, &target.name, &target.descriptor, at)?;
        let offset =
            usize::from(!constructor && captures.is_empty() && target.access & access::STATIC == 0);
        for i in 0..fixed {
            let source = sam.parameters.get(i + offset).at(at)?;
            let dest = erased.get(i).at(at)?;
            load(source, &mut code);
            // MemberReferenceToLambda.expressionNew sets the erased
            // constructor type. For calls, visitApply instead translates
            // against the instantiated referent's parameter types.
            let parameter = if constructor {
                dest
            } else {
                call.params.get(i).at(at)?
            };
            if matches!(source, Ty::Variable(..))
                && dest.kind() == Kind::Ref
                && let Some(name) = self.coercion(source, &source.erasure(), parameter, at)?
            {
                code.checkcast(&name);
            }
            source.adapt(dest, &mut code);
        }
        if let Some((_, component)) = &call.spread {
            let length = i32::try_from(call.params.len() - fixed)
                .map_err(|_| error(at, "too many arguments"))?;
            code.int(length);
            code.new_array(&component.descriptor());
            for index in 0..length {
                code.emit(Op::Dup);
                code.int(index);
                load(component, &mut code);
                code.emit(component.array_ops().1);
            }
        }
        for local in locals {
            code.load(local.ty.kind(), capture_slot);
            capture_slot += 1 + u16::from(local.ty.wide());
        }
        descriptor.push(')');
        self.invoke_adapter(&mut code, call, kind, binding, captures, at)?;
        Ok(Link::Adapter {
            code,
            parameters: descriptor,
            instance,
            erased: (ret.kind() == Kind::Ref).then_some(ret),
        })
    }

    fn invoke_adapter(
        &mut self,
        code: &mut Code,
        call: &Call,
        kind: Invoke,
        binding: Binding,
        captures: &str,
        at: Node<'_>,
    ) -> Result<()> {
        let target = &call.method.member;
        let owner = &call.method.owner;
        if binding == Binding::QualifiedSuper
            && let Some(outer) = captured_owner(captures)
        {
            self.symbols.access_outer(
                outer,
                &call.method,
                crate::inner::Access::Super,
                code,
                at,
            )?;
        } else {
            code.invoke(kind, owner, &target.name, &target.descriptor);
        }
        Ok(())
    }

    fn finish_reference(
        &mut self,
        link: Link,
        result: &Ty,
        sam: &Functional,
        receiver: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<MethodHandle> {
        let (mut code, mut descriptor, instance, erased) = match link {
            Link::Direct(handle) => return Ok(handle),
            Link::Adapter {
                code,
                parameters,
                instance,
                erased,
            } => (code, parameters, instance, erased),
        };
        if sam.result == Ty::Void {
            if *result != Ty::Void {
                code.emit(if result.wide() { Op::Pop2 } else { Op::Pop });
            }
        } else {
            if let Some(erased) = erased
                && let Some(name) = self.coercion(result, &erased, &sam.result, at)?
            {
                code.checkcast(&name);
            }
            result.adapt(&sam.result, &mut code);
        }
        code.return_value(sam.result.kind());
        descriptor.push_str(&sam.result.descriptor());
        let flags = if instance { 0 } else { access::STATIC };
        let name = self.synthetic_name(at, sam, &[], receiver)?;
        let method = Member {
            deprecation: None,
            access: access::PRIVATE | flags | access::SYNTHETIC,
            name: name.clone(),
            descriptor: descriptor.clone(),
            signature: None,
            constant: None,
            exceptions: sam
                .throws
                .iter()
                .filter_map(Ty::class_name)
                .map(str::to_owned)
                .collect(),
        };
        self.lambdas
            .methods
            .insert(crate::constants::position(at), (method, *code, vec![]));
        Ok(MethodHandle {
            lookup_site: None,
            kind: invocation(flags, self.class.header.flags & access::INTERFACE != 0),
            owner: self.class.name.clone(),
            name,
            descriptor,
        })
    }
}
