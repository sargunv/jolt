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
use super::Functional;
use crate::{
    Node, Required, Result,
    body::Body,
    declarations::Unit,
    error,
    expression::{Receiver, invocation},
    generics::Inference,
    symbols::{Call, Invocation, MethodLookup, Phase, Symbols},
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
    InterfaceSuper,
}

struct Reference {
    implementation: MethodHandle,
    captures: String,
    result: Ty,
    thrown: Vec<Ty>,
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
        let mut call =
            symbols.reference_call(caller, receiver, name, &sam.parameters, binding, at)?;
        if matches!(receiver, Ty::Variable(..)) && call.method.member.access & access::PRIVATE != 0
        {
            return Err(error(
                at,
                "private method is not inherited by a type variable",
            ));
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
        } else if matches!(binding, Binding::Super | Binding::InterfaceSuper) {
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
    fn reference_call(
        &mut self,
        caller: &str,
        receiver: &Ty,
        name: &str,
        args: &[Ty],
        binding: Binding,
        at: Node<'_>,
    ) -> Result<Call> {
        let owner = receiver.class_name().unwrap_or("java/lang/Object");
        let lookup = |symbols: &mut Self, args: &[Ty]| {
            symbols.overload(
                caller,
                MethodLookup::Type(owner),
                name,
                Invocation {
                    args,
                    receiver: receiver.arguments(),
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
            return Err(error(at, format!("unreported exception {ty}")));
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
        let mut sam = self.symbols.functional(target, at)?;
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
        // javac records the start of receiver evaluation, before the
        // null check of a bound method reference.
        self.annotate_invocation(expr.target_type_arguments())?;
        let (mut ty, mut binding) = self.reference_receiver(expr, new)?;
        self.annotate_reference(
            expr,
            new,
            if binding == Binding::Type {
                ty.class_name()
            } else {
                None
            },
        )?;
        self.reference_bounds(&mut ty, &mut binding, &sam, name, at)?;
        let reference = if let Ty::Array(component) = &ty
            && (new || name == "clone")
        {
            self.array_reference(&ty, component, binding, name, &sam, at)?
        } else {
            self.reference_target(&ty, binding, name, &explicit, &sam, at)?
        };
        let Reference {
            implementation,
            captures,
            result,
            thrown,
        } = reference;
        if sam.result != Ty::Void && !self.symbols.convertible(&result, &sam.result, at)? {
            return Err(error(
                at,
                format!("method reference returns {result}, expected {}", sam.result),
            ));
        }
        let mut refinement = if sam.result.infer_lambda_result(target) {
            let result = result
                .wrapper()
                .map_or(result, |name| Ty::Class(name.into()));
            self.symbols
                .refine_lambda_result(target, &sam.method, result, at)?
        } else {
            None
        };
        self.symbols.check_exceptions(&thrown, &sam, at)?;
        self.refine_throws(target, &sam, &thrown, &mut refinement, at)?;
        sam.instantiate_result(result_slot, refinement.as_ref());
        sam.bind(self, at, &captures, implementation)?;
        Ok(refinement)
    }

    /// Select a secondary interface for `T::m` or `t::m`. For `I::m` the
    /// receiver can instead be the SAM's first parameter, e.g. a stream
    /// element captured from `? extends T` where `T extends Base & I`.
    fn reference_bounds(
        &mut self,
        ty: &mut Ty,
        binding: &mut Binding,
        sam: &Functional,
        name: &str,
        at: Node<'_>,
    ) -> Result<()> {
        if let Ty::Variable(var, erasure) = &*ty
            && let Some(bound) =
                self.symbols
                    .secondary_method_bound(self.class.unit, var, erasure, name, at)?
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
            } else {
                self.code.checkcast(bound.class_name().at(at)?);
            }
            *ty = bound;
        } else if *binding == Binding::Type
            && name != "<init>"
            && let Some(first @ Ty::Variable(..)) = sam.parameters.first()
        {
            let bounds = self.symbols.read_bounds(first);
            let source = bounds.as_deref().and_then(|b| b.first()).unwrap_or(first);
            if self.secondary_assignment(source, ty, at)? {
                *binding = Binding::Secondary;
            }
        }
        Ok(())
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

    fn reference_receiver(
        &mut self,
        expr: j::MethodReferenceExpression<'s>,
        new: bool,
    ) -> Result<(Ty, Binding)> {
        let at = expr.syntax();
        let node = expr.receiver().at(at)?.syntax();
        if let Some(ty) = j::Type::cast(node) {
            return Ok((self.symbols.ty(self.class.unit, ty)?, Binding::Type));
        }
        let value = j::Expression::cast(node).at(at)?;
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
                if crate::inner::needs_null_check(value, &ty, &self.class.name) {
                    crate::inner::check_qualifier(&mut self.code);
                }
                Ok((ty, Binding::Bound))
            }
            Receiver::Super => {
                self.load_this(at)?;
                Ok((self.this_type(&self.class.name), Binding::Super))
            }
            Receiver::OuterSuper { outer, .. } => Ok((self.this_type(&outer), Binding::Super)),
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
        let parent;
        let (caller, receiver) = if binding == Binding::Super {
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
                Binding::Bound => receiver.descriptor(),
                Binding::Super | Binding::InterfaceSuper => format!("L{caller};"),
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
        let thrown = self.symbols.effective_throws(
            receiver,
            &call.method.owner,
            &call.method.member,
            specialized,
            at,
        )?;
        let result = call.ret.clone();
        let implementation = self.link_reference(owner, binding, call, &captures, sam, at)?;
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
    ) -> Result<MethodHandle> {
        let caller = &self.class.name;
        let resolved = &mut call.method;
        // The JVM resolves an interface redeclaration of these methods to
        // Object. SerializedLambda reports that resolved virtual handle.
        if sam.serializable
            && resolved.interface
            && matches!(
                (
                    resolved.member.name.as_str(),
                    resolved.member.descriptor.as_str()
                ),
                ("hashCode", "()I")
                    | ("equals", "(Ljava/lang/Object;)Z")
                    | ("toString", "()Ljava/lang/String;")
            )
        {
            resolved.owner = "java/lang/Object".into();
            resolved.interface = false;
        }
        let needs_adapter = resolved.qualify(self.symbols, caller, owner, at)?;
        let kind = if resolved.member.name == "<init>" {
            Invoke::Special
        } else if matches!(binding, Binding::Super | Binding::InterfaceSuper) {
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
            || resolved.member.name == "<init>" && self.symbols.local_types.is_capturing(owner)
            || sam.parameters.iter().any(|t| matches!(t, Ty::Variable(..)))
            || call.spread.is_some()
            || matches!(
                binding,
                Binding::Super | Binding::InterfaceSuper | Binding::Secondary
            )
        {
            return self.reference_adapter(call, kind, captures, sam, binding, at);
        }
        let resolved = call.method;
        Ok(MethodHandle {
            kind,
            owner: resolved.owner,
            name: resolved.member.name,
            descriptor: resolved.member.descriptor,
        })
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
        let mut code = Code::new();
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
                code.load(Kind::Int, 0);
                code.new_array(&component.descriptor());
                "I"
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
                code.checkcast(&array);
                &array
            }
            _ => return Err(error(at, "invalid array method reference")),
        };
        code.return_value(Kind::Ref);
        Ok(Reference {
            implementation: self.bridge(code, format!("({arg}){array}"), vec![], sam, at)?,
            captures,
            result: ty.clone(),
            thrown: vec![],
        })
    }

    // LambdaMetafactory needs direct access to the declaring class even when
    // ordinary bytecode can invoke the method via its public subclass.
    fn reference_adapter(
        &mut self,
        call: Call,
        kind: Invoke,
        captures: &str,
        sam: &Functional,
        binding: Binding,
        at: Node<'_>,
    ) -> Result<MethodHandle> {
        let target = &call.method.member;
        let owner = &call.method.owner;
        let constructor = target.name == "<init>";
        let mut code = Code::new();
        if constructor {
            code.new_object(owner);
            code.emit(Op::Dup);
        }
        // The metafactory adapts SAM arguments to this flattened signature.
        // The adapter supplies the receiver and packs the trailing array.
        let mut descriptor = String::from("(");
        let mut slot = 0;
        if !captures.is_empty() || (!constructor && target.access & access::STATIC == 0) {
            code.load(Kind::Ref, slot);
            if binding == Binding::Secondary {
                // The erased SAM receiver can be unrelated to the bound
                // that declares the method. Adapt before invokeinterface.
                descriptor.push_str(&sam.parameters[0].descriptor());
                code.checkcast(owner);
            } else if captures.is_empty() {
                descriptor.push_str(&Ty::Class(owner.clone()).descriptor());
            } else {
                descriptor.push_str(captures);
            }
            slot += 1;
        }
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
        if sam.parameters.iter().any(|t| matches!(t, Ty::Variable(..))) {
            let (erased, _) =
                self.symbols
                    .source_parameters(owner, &target.name, &target.descriptor, at)?;
            let offset = usize::from(
                !constructor && captures.is_empty() && target.access & access::STATIC == 0,
            );
            for (i, ty) in call.params[..fixed].iter().enumerate() {
                let source = sam.parameters.get(i + offset).at(at)?;
                let dest = erased.get(i).at(at)?;
                if matches!(source, Ty::Variable(..))
                    && dest.kind() == Kind::Ref
                    && source.descriptor() != dest.descriptor()
                {
                    load(source, &mut code);
                    code.checkcast(dest.class_name().unwrap_or(&dest.descriptor()));
                } else {
                    load(ty, &mut code);
                }
            }
        } else {
            for ty in &call.params[..fixed] {
                load(ty, &mut code);
            }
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
        descriptor.push_str(&call.ret.descriptor());
        self.invoke_adapter(&mut code, &call, kind, binding, captures, at)?;
        self.bridge(code, descriptor, call.method.member.exceptions, sam, at)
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
        if binding == Binding::Super
            && let Some(outer) = captures.strip_prefix('L').and_then(|s| s.strip_suffix(';'))
            && outer != self.class.name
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
        if target.name != "<init>"
            && call.ret.kind() == Kind::Ref
            && !target
                .descriptor
                .ends_with(&format!("){}", call.ret.descriptor()))
        {
            code.checkcast(call.ret.class_name().unwrap_or(&call.ret.descriptor()));
        }
        code.return_value(call.ret.kind());
        Ok(())
    }

    fn bridge(
        &mut self,
        code: Code,
        descriptor: String,
        exceptions: Vec<String>,
        sam: &Functional,
        at: Node<'_>,
    ) -> Result<MethodHandle> {
        let name = self.synthetic_name(at, sam.serializable)?;
        let method = Member {
            deprecation: None,
            access: access::PRIVATE | access::STATIC | access::SYNTHETIC,
            name: name.clone(),
            descriptor: descriptor.clone(),
            signature: None,
            constant: None,
            exceptions,
        };
        self.lambdas.methods.push((method, code, vec![]));
        Ok(MethodHandle {
            kind: invocation(
                access::STATIC,
                self.class.header.flags & access::INTERFACE != 0,
            ),
            owner: self.class.name.clone(),
            name,
            descriptor,
        })
    }
}
