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

//! Target-typed lambda conversion, JLS §§9.8 and 15.27. A private synthetic
//! method takes captures followed by the functional interface parameters.
//! The JVM links captures with `LambdaMetafactory` at the `invokedynamic` site.

mod chain;
mod intersection;
mod overload;
pub(super) use overload::FunctionalSelection;
mod reference;
mod serialization;

use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap, HashSet},
};

use jolt_classfile::{Class, Code, MethodHandle, TypeAnnotation, access};
use jolt_classpath::Member;
use jolt_java_syntax::{self as j, JavaSyntaxKind as K};
use jolt_syntax::{AstNode, TextSize};

use crate::{
    Node, Required, Result,
    body::{Body, LambdaContext},
    declarations::{Implementation, Method},
    diagnostic::{Conversion, Detail, Fragment},
    error,
    expression::invocation,
    item,
    symbols::{Symbols, dimensions},
    types::Ty,
    unsupported,
};

const MAX_LAMBDA_DEPTH: usize = 32;

/// Attr.FunctionalReturnContext forwards return conversions to the
/// enclosing check. An assignment or cast inside the body, including
/// one that supplies its own lambda target, has a separate context.
pub(super) fn argument_failure(
    arg: j::Expression<'_>,
    failure: &crate::Error,
    inferred_inputs: bool,
) -> Option<bool> {
    let j::Expression::LambdaExpression(lambda) = arg else {
        return None;
    };
    let Detail::Problem(fragment) = failure.detail.as_deref()? else {
        return None;
    };
    let result = match fragment {
        Fragment::Incompatible {
            context: Conversion::LambdaReturn,
            ..
        }
        | Fragment::LambdaStatement => true,
        // Attr.setFunctionalInfo validates the grounded descriptor again
        // after inference. This check reports at the lambda itself.
        Fragment::NoSuitableFunctionalInstantiation(_) if !inferred_inputs => false,
        Fragment::LambdaParameters | Fragment::LambdaMissingReturn(_) => false,
        _ => return None,
    };
    let mut node = lambda.syntax();
    while let Some(child) = node
        .children()
        .filter_map(jolt_syntax::SyntaxElement::as_node)
        .find(|child| {
            let range = child.text_range();
            range.start() <= failure.offset && failure.offset < range.end()
        })
    {
        if j::LambdaExpression::cast(child).is_some() || j::ClassBody::cast(child).is_some() {
            return None;
        }
        node = child;
    }
    // Arity and structural checks apply even to a stuck expression.
    // Only an implicit lambda's body is checked after method selection.
    Some(
        result
            && lambda
                .parameters()?
                .elements()
                .filter_map(item)
                .any(|p| p.r#type().is_none()),
    )
}

// LambdaToMethod.KlassInfo prepends each method after translating its
// children. Recover that postorder from source ends (inner first for a
// shared end), since Gen emits field initializers inside constructors
// and <clinit>, out of declaration order.
type Position = (TextSize, Reverse<TextSize>);
type Methods = BTreeMap<Position, (Member, Code, Vec<TypeAnnotation>)>;

#[derive(Default)]
pub(super) struct Lambdas<'s> {
    pending: Option<Box<chain::Child<'s>>>,
    projections: HashMap<jolt_syntax::NodeId, Ty>,
    methods: Methods,
    names: Option<Box<Names>>,
    depth: usize,
    serialization: Option<Box<serialization::Serialization>>,
}

impl Lambdas<'_> {
    pub(super) fn write(mut self, out: &mut Class) {
        if let Some(mut names) = self.names {
            names.number(&mut self.methods);
            out.deferred_methods(&names.handles);
        }
        if let Some(serialization) = self.serialization {
            serialization.write(out);
        }
        for (method, code, types) in self.methods.into_values().rev() {
            out.method_with_metadata(
                method.access,
                &method.name,
                &method.descriptor,
                Some(code),
                &method.exceptions,
                jolt_classfile::MethodMetadata {
                    annotations: jolt_classfile::Annotations {
                        types,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
        }
    }
}

/// LambdaToMethod.KlassInfo numbers ordinary lambdas by the source
/// method's name. Overloads share one counter, and nested lambdas
/// inherit the same owner even inside a serializable lambda.
#[derive(Default)]
struct Names {
    owner: String,
    owner_signature: String,
    reserved: HashSet<String>,
    sites: BTreeMap<TextSize, (Position, usize)>,
    handles: Vec<MethodHandle>,
}

impl Names {
    // LambdaToMethod allocates a name before visiting a lambda body.
    // A converted method reference follows evaluation of its qualifier
    // (TransTypes.MemberReferenceToLambda). Direct handles take no number.
    fn bind(&mut self, at: Node<'_>, handle: MethodHandle) -> usize {
        let range = at.text_range();
        let order = if j::LambdaExpression::cast(at).is_some() {
            range.start()
        } else {
            range.end()
        };
        self.sites
            .entry(order)
            .or_insert_with(|| {
                let slot = self.handles.len();
                self.handles.push(handle);
                (crate::constants::position(at), slot)
            })
            .1
    }

    // Only attribution can determine which references became lambdas.
    // Assign ordinals once all sites are known, before pool assembly.
    fn number(&mut self, methods: &mut Methods) {
        let mut counters = HashMap::new();
        for &(position, slot) in self.sites.values() {
            // An erroneous body can leave its attribution incomplete.
            let Some((method, ..)) = methods.get_mut(&position) else {
                continue;
            };
            let handle = &mut self.handles[slot];
            let next = counters
                .entry(std::mem::take(&mut handle.name))
                .or_insert(0_usize);
            let prefix = method.name.len();
            loop {
                use std::fmt::Write;
                let _ = write!(method.name, "{next}");
                *next += 1;
                if !self.reserved.contains(&method.name) {
                    break;
                }
                method.name.truncate(prefix);
            }
            handle.name.clone_from(&method.name);
        }
    }
}

impl Body<'_, '_, '_> {
    fn synthetic_name(
        &mut self,
        at: Node<'_>,
        sam: &Functional,
        captures: &[Captured<'_>],
        receiver: Option<&Ty>,
    ) -> Result<String> {
        // A single instance initializer can run in several constructors.
        // It was translated only once before Gen.normalizeMethod copied it.
        // Separate source sites stay distinct when emitting line numbers.
        if let Some((method, ..)) = self.lambdas.methods.get(&crate::constants::position(at)) {
            return Ok(method.name.clone());
        }
        let names = self.lambdas.names.get_or_insert_with(|| {
            let mut names = Names::default();
            for m in &self.class.methods {
                if m.member.name.starts_with("lambda$") {
                    names.reserved.insert(m.member.name.clone());
                }
            }
            Box::new(names)
        });
        if self.lambdas.depth == 0 {
            // Attr.lambdaEnv gives a field lambda an initializer method.
            // A reference becomes a lambda only in TransTypes and keeps
            // the original field owner, including in a multi-declarator.
            let field = if self.initializing.is_some()
                && j::MethodReferenceExpression::cast(at).is_some()
            {
                std::iter::successors(at.parent(), |n| n.parent())
                    .take_while(|n| n.id() != self.class.header.node.id())
                    .find_map(|node| {
                        let var = j::VariableDeclarator::cast(node)?;
                        j::FieldDeclaration::cast(node.parent()?.parent()?)?;
                        var.name().map(j::lexical_text)
                    })
            } else {
                None
            };
            let owner = field
                .as_deref()
                .unwrap_or(match self.method.member.name.as_str() {
                    "<init>" => "new",
                    "<clinit>" => "static",
                    name => name,
                });
            owner.clone_into(&mut names.owner);
            let member = &self.method.member;
            let signature = if self.initializing.is_some() {
                "()V"
            } else {
                member.signature.as_deref().unwrap_or(&member.descriptor)
            };
            signature.clone_into(&mut names.owner_signature);
        }
        if sam.serializable {
            return self.serialized_name(at, &sam.descriptor_owner, captures, receiver);
        }
        Ok(format!("lambda${}$", names.owner))
    }
}

impl Symbols<'_> {
    fn functional_method(
        &mut self,
        interface: &str,
        at: Node<'_>,
    ) -> Result<Option<(String, Member, bool)>> {
        let target = self.get(interface, at)?;
        let flags = target.access;
        let invalid = || error(at, format!("{interface} is not a functional interface"));
        if flags & (access::INTERFACE | access::ANNOTATION) != access::INTERFACE
            || !target.permitted_subclasses.is_empty()
        {
            return Err(invalid());
        }
        // An abstract declaration overriding a public Object method does not
        // count. A more specific default method also hides its inherited one.
        let key = |m: &Member| {
            let (name, args) = crate::validate::key(m);
            (name.to_owned(), args.to_owned())
        };
        let mut seen: HashSet<_> = self
            .get("java/lang/Object", at)?
            .methods
            .iter()
            .filter(|m| m.access & access::PUBLIC != 0)
            .map(key)
            .collect();
        let mut candidates = Vec::new();
        let mut inherited = false;
        let mut serializable = false;
        let mut protected_default = None;
        self.hierarchy(interface, at, |class| {
            serializable |= class.name == "java/io/Serializable";
            for method in &class.methods {
                if method.access & (access::STATIC | access::PRIVATE | access::BRIDGE) != 0 {
                    continue;
                }
                let first = seen.insert(key(method));
                if method.access & access::ABSTRACT != 0 {
                    inherited |= !first;
                    if first {
                        candidates.push((class.name.clone(), method.clone()));
                    }
                } else if first
                    && class.access & access::INTERFACE != 0
                    && matches!(method.name.as_str(), "clone" | "finalize")
                    && method.descriptor.starts_with("()")
                {
                    protected_default = Some(method.name.clone());
                }
            }
            false
        })?;
        // An interface may declare a default for a protected Object
        // method. A lambda's implementation class inherits the protected
        // method, which cannot implement the public interface contract.
        if let Some(name) = protected_default
            && (j::LambdaExpression::cast(at).is_some()
                || j::MethodReferenceExpression::cast(at).is_some())
        {
            return Err(error(
                at,
                format!("protected Object.{name} cannot implement a public default method"),
            ));
        }
        if inherited || candidates.len() > 1 {
            // Specialization can merge abstract overloads with different
            // descriptors, or leave a more specific inherited result.
            return Ok(None);
        }
        let (owner, method) = candidates.pop().ok_or_else(invalid)?;
        Ok(Some((owner, method, serializable)))
    }

    pub(super) fn check_functional(&mut self, name: &str, at: Node<'_>) -> Result<()> {
        if self.functional_method(name, at)?.is_none() {
            let ty = self.implicit_type(name);
            if self.intersection_contracts(vec![ty], true, at)?.is_empty() {
                return Err(error(at, format!("{name} is not a functional interface")));
            }
        }
        Ok(())
    }
}

/// Captures precede declared parameters. A local class used in the body
/// may require a value that has no corresponding token in the lambda.
pub(super) struct Captured<'s> {
    pub name: &'s str,
    pub ty: Ty,
    pub source: Capture,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Capture {
    Local(usize),
    Enclosing(usize),
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn lambda(
        &mut self,
        expr: j::LambdaExpression<'s>,
        target: &Ty,
        context: crate::generics::FunctionalContext<'_>,
        recovered: bool,
    ) -> Result<(Option<Ty>, bool)> {
        let at = expr.syntax();
        // Each nested body needs its own capture walk over the references
        // below it. Bound both the number of visits and Rust stack usage.
        if self.lambdas.depth >= MAX_LAMBDA_DEPTH {
            return Err(unsupported(at, "lambda nesting exceeds 32"));
        }
        self.symbols
            .check_reference_access(self.class.unit, target, at)?;
        let explicit = self.explicit_lambda_target(expr, target)?;
        let sam = self
            .symbols
            .functional(explicit.as_ref().unwrap_or(target), at)?;
        let (locals, constants) = self.captures(expr)?;
        // A nested lambda plus its result invocation consumes six of the
        // 96 body-depth units. Switch to iteration before half are spent.
        let deferred = if self.lambdas.depth >= 8 && locals.is_empty() && constants.is_empty() {
            self.independent_child(expr, &sam, target)?
        } else {
            None
        };
        let mut sam = if let Some(ty) = deferred.as_ref().filter(|ty| *ty != target) {
            self.symbols.functional(ty, at)?
        } else {
            sam
        };
        let name = self.synthetic_name(at, &sam, &locals, None)?;
        let mut method = sam.implementation(expr, &name, recovered);
        if self.is_static() {
            method.member.access |= access::STATIC;
        }
        let annotations = self.lambda_parameters(expr, &sam.parameters, &mut method)?;
        method.member.descriptor = sam.implementation_descriptor(&locals);

        if let Some(ty) = deferred {
            self.queue_child(sam, method, name)?;
            return Ok((Some(ty), false));
        }
        self.lambdas.depth += 1;
        let body = Body::compile(
            self.class,
            &method,
            self.symbols,
            self.lambdas,
            self.initializing,
            Some(LambdaContext {
                captures: &locals,
                constants: &constants,
                enclosing: &self.locals,
                parent: self.lambda_context.as_ref(),
                infer_result: sam.result.infer_lambda_result(target),
                finals: self.lambda_context.map_or(&self.finals, |c| c.finals),
                early: self.early_receiver(),
            }),
        );
        self.lambdas.depth -= 1;
        let (code, inferred) = body?;
        self.finish_children()?;
        let mut code = code.at(at)?;
        // A null-only or abrupt supplier contributes no lower bound.
        // Invocation inference defaults an open throws variable (§18.4).
        let result = inferred
            .result
            .or_else(|| sam.result.exception_bound().then_some(Ty::Null));
        let mut refinement = if inferred.unchecked {
            None
        } else if let Some(result) = result {
            self.symbols
                .refine_lambda_result(target, &sam.method, result, at)?
        } else {
            None
        };
        // LambdaToMethod emits the throws types of the instantiated
        // descriptor. Only an invocation can infer an open throws variable.
        if let Some((slot, index, ty)) =
            self.refine_throws(target, &sam, &inferred.thrown, &mut refinement, at)?
            && matches!(
                context.formal.and_then(|t| t.arguments().get(slot)),
                Some(Ty::Variable(..))
            )
            && let Some(class) = ty.class_name()
            && let Some(entry) = method.member.exceptions.get_mut(index)
        {
            class.clone_into(entry);
        }
        if let Some(actual) = refinement.as_mut()
            && context.refine_inputs(expr, target, actual)
        {
            sam = self.symbols.functional(actual, at)?;
            method.member.descriptor = sam.implementation_descriptor(&locals);
        } else if sam.instantiate_lambda_result(context, refinement.as_ref()) {
            let descriptor = &mut method.member.descriptor;
            descriptor.truncate(descriptor.find(')').at(at)? + 1);
            descriptor.push_str(&sam.result.descriptor());
        }
        let mut captures = self.capture_receiver(&mut code, &mut method, at)?;
        for capture in locals {
            match capture.source {
                Capture::Local(index) => self.code.load(capture.ty.kind(), self.locals[index].slot),
                Capture::Enclosing(index) => self.load_capture(index, at)?,
            }
            captures.push_str(&capture.ty.descriptor());
        }
        self.bind_lambda(sam, &method, name, &captures)?;
        self.lambdas.methods.insert(
            crate::constants::position(at),
            (method.member, code, annotations),
        );
        Ok((refinement, inferred.unchecked))
    }

    fn bind_lambda(
        &mut self,
        sam: Functional,
        method: &Method<'s>,
        name: String,
        captures: &str,
    ) -> Result<()> {
        let is_interface = self.symbols.source[&self.class.name].access & access::INTERFACE != 0;
        let kind = invocation(method.member.access, is_interface);
        sam.bind(
            self,
            method.node,
            captures,
            None,
            true,
            MethodHandle {
                lookup_site: None,
                kind,
                owner: self.class.name.clone(),
                name,
                descriptor: method.member.descriptor.clone(),
            },
        )
    }

    /// Only resolution can tell whether an unqualified access uses an
    /// instance. In an early construction context slot zero can hold the
    /// enclosing instance, never the receiver under construction (§8.8.7).
    fn capture_receiver(
        &mut self,
        code: &mut Code,
        method: &mut Method<'s>,
        at: Node<'_>,
    ) -> Result<String> {
        if self.is_static() || code.remove_unused_receiver() {
            method.member.access |= access::STATIC;
            return Ok(String::new());
        }
        if self.early_receiver() {
            let outer = self.symbols.source[&self.class.name]
                .enclosing_class
                .clone()
                .ok_or_else(|| error(at, "no enclosing instance"))?;
            self.load_receiver(Some(&outer), crate::diagnostic::ReceiverUse::This, at)?;
            let descriptor = format!("L{outer};");
            method.member.access |= access::STATIC;
            method.member.descriptor.insert_str(1, &descriptor);
            return Ok(descriptor);
        }
        self.load_this(at)?;
        Ok(format!("L{};", self.class.name))
    }

    /// JLS §§18.2.5 and 18.4. Concrete throws clauses cover their own
    /// exceptions. Remaining checked exceptions constrain the open variable.
    fn refine_throws<'a>(
        &mut self,
        target: &Ty,
        sam: &Functional,
        thrown: &[Ty],
        refinement: &'a mut Option<Ty>,
        at: Node<'_>,
    ) -> Result<Option<(usize, usize, &'a Ty)>> {
        let Some((slot, variable)) = self.symbols.lambda_throws_slot(target, &sam.method, at)?
        else {
            return Ok(None);
        };
        let mut inferred = None;
        'exception: for ty in thrown {
            if self.unchecked(ty, at)? {
                continue;
            }
            for (i, other) in sam.throws.iter().enumerate() {
                if i != variable && self.symbols.assignable(ty, other, at)? {
                    continue 'exception;
                }
            }
            inferred = Some(if let Some(prev) = inferred {
                self.join_reference(&prev, ty, at)?
            } else {
                ty.clone()
            });
        }
        if let Ty::Applied(_, args) = refinement.get_or_insert_with(|| target.clone()) {
            args[slot] = inferred.unwrap_or_else(|| Ty::Class("java/lang/RuntimeException".into()));
            return Ok(Some((slot, variable, &args[slot])));
        }
        Ok(None)
    }

    // Traverse lexical references in source order, including those needed
    // by nested lambdas. A field after a dot is never a local reference.
    fn captures(
        &mut self,
        expr: j::LambdaExpression<'s>,
    ) -> Result<(Vec<Captured<'s>>, Vec<usize>)> {
        if self.locals.is_empty() && self.class.captures.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut by_name: HashMap<_, _> = self
            .locals
            .iter()
            .enumerate()
            .map(|(i, l)| (l.name, Some(i)))
            .collect();
        // Capture an enclosing local's value directly, even if this
        // method gets it from a local or anonymous class's synthetic field.
        let mut enclosing: HashMap<_, _> = self
            .class
            .captures
            .iter()
            .enumerate()
            .filter(|(_, c)| c.lexical && c.constant.is_none())
            .map(|(i, c)| (c.name.as_str(), i))
            .collect();
        let mut captured = Vec::new();
        let mut constants = Vec::new();
        for (name, _) in crate::anonymous::free_references(self.class.unit, expr.syntax()) {
            let Some(index) = by_name.get_mut(name) else {
                if let Some(index) = enclosing.remove(name) {
                    captured.push(Captured {
                        // A class capture can be shadowed by a lambda local.
                        // Resolve its uses through the class's lexical index.
                        name: "_",
                        ty: self.class.captures[index].ty.clone(),
                        source: Capture::Enclosing(index),
                    });
                }
                continue;
            };
            let Some(index) = index.take() else {
                continue;
            };
            let local = &mut self.locals[index];

            if local.constant.is_some() {
                constants.push(index);
                continue;
            }
            captured.push(Captured {
                name,
                ty: local.ty.clone(),
                source: Capture::Local(index),
            });
        }
        self.forward_lambda_captures(expr, &mut by_name, &mut captured)?;
        for capture in &captured {
            if let Capture::Local(index) = capture.source {
                self.locals[index].binding(&mut self.symbols.capture_flow);
            }
        }
        Ok((captured, constants))
    }

    fn forward_lambda_captures(
        &self,
        expr: j::LambdaExpression<'s>,
        by_name: &mut HashMap<&str, Option<usize>>,
        captured: &mut Vec<Captured<'s>>,
    ) -> Result<()> {
        if !self.symbols.local_types.has_bindings() {
            return Ok(());
        }
        let mut remaining: HashMap<_, _> = self
            .class
            .captures
            .iter()
            .enumerate()
            .map(|(i, c)| ((c.origin, c.name.as_str()), i))
            .collect();
        for value in captured.iter() {
            if let Capture::Enclosing(index) = value.source {
                let c = &self.class.captures[index];
                remaining.remove(&(c.origin, c.name.as_str()));
            }
        }
        self.forward_captures(expr.syntax(), None, |_, c| {
            let (name, source) = if c.origin == self.class.header.node.id() {
                let Some(index) = by_name.get_mut(c.name.as_str()).and_then(Option::take) else {
                    return;
                };
                (self.locals[index].name, Capture::Local(index))
            } else {
                let Some(index) = remaining.remove(&(c.origin, c.name.as_str())) else {
                    return;
                };
                // An indirect capture has no lexical use in this body.
                ("_", Capture::Enclosing(index))
            };
            captured.push(Captured {
                name,
                source,
                ty: c.ty.clone(),
            });
        })
    }

    fn lambda_parameters(
        &mut self,
        expr: j::LambdaExpression<'s>,
        types: &[Ty],
        method: &mut Method<'s>,
    ) -> Result<Vec<TypeAnnotation>> {
        let mut annotations = vec![];
        let at = expr.syntax();
        let mut params = expr.parameters().at(at)?.elements().filter_map(item);
        for (index, ty) in types.iter().enumerate() {
            let param = params.next().ok_or_else(|| {
                error(at, "too few lambda parameters")
                    .with_detail(Detail::Problem(Fragment::LambdaParameters))
            })?;
            let node = param.syntax();
            let name = param.name().at(node)?;
            let mut is_final = false;
            for modifier in param
                .modifiers()
                .into_iter()
                .flat_map(j::LambdaModifierList::items)
            {
                match modifier {
                    j::LambdaModifier::Annotation(_) => (),
                    j::LambdaModifier::Token(t) if t.kind() == K::FinalKw.to_raw() && !is_final => {
                        is_final = true;
                    }
                    j::LambdaModifier::Token(t) if j::is_contextual(t, "var") => (),
                    _ => return Err(error(node, "invalid lambda parameter modifier")),
                }
            }
            self.lambda_annotations(param, index, &mut annotations)?;
            if let Some(explicit) = param.r#type() {
                let dims = dimensions(param.dimensions()) + usize::from(param.ellipsis().is_some());
                let declared = self
                    .symbols
                    .ty(self.class.unit, explicit)?
                    .array(dims, node)?;
                if &declared != ty {
                    return Err(error(at, "incompatible lambda parameter type")
                        .with_detail(Detail::Problem(Fragment::LambdaParameters)));
                }
            } else if dimensions(param.dimensions()) != 0 {
                return Err(error(node, "unexpected lambda parameter dimensions"));
            }
            method.params.push((name, ty.clone(), is_final));
        }
        if params.next().is_some() {
            return Err(error(at, "too many lambda parameters")
                .with_detail(Detail::Problem(Fragment::LambdaParameters)));
        }
        Ok(annotations)
    }

    pub(super) fn lambda_body(&mut self, expr: j::LambdaExpression<'s>) -> Result<bool> {
        let body = expr.body().at(expr.syntax())?;
        if let j::LambdaBodySyntax::Block(block) = body {
            let falls = self.block(block)?;
            if falls && self.method.ret != Ty::Void {
                let expected = crate::diagnostic::symbol::TypePrinter::default().ty(
                    &self.method.ret,
                    expr.syntax(),
                    self.symbols,
                )?;
                return Err(error(expr.syntax(), "missing lambda return value")
                    .with_detail(Detail::Problem(Fragment::LambdaMissingReturn(expected))));
            }
            return Ok(falls);
        }
        let at = body.syntax();
        let value = j::Expression::cast(at).at(at)?;
        self.line(at);
        if self.method.ret == Ty::Void {
            if !statement_expression(value) {
                return Err(error(at, "void lambda requires a statement expression")
                    .with_detail(Detail::Problem(Fragment::LambdaStatement)));
            }
            self.discard(value)?;
        } else {
            self.lambda_return(value)?;
        }
        // makeLambdaExpressionBody puts the return at the expression
        // start, even if a nested invocation changed the current line.
        self.line(at);
        self.code.return_value(self.method.ret.kind());
        Ok(false)
    }

    pub(super) fn lambda_return(&mut self, value: j::Expression<'s>) -> Result<()> {
        let at = value.syntax();
        let infer = self.lambda_context.is_some_and(|c| c.infer_result)
            && !crate::expression::functional_operand(value);
        let ty = if infer {
            // A nested generic invocation can still need the upper bound
            // as a target. Keep standalone branch joins for conditionals.
            let mut operand = value;
            while let j::Expression::ParenthesizedExpression(p) = operand {
                operand = p.expression().at(p.syntax())?;
            }
            let ty = if self.method.ret.exception_bound()
                && matches!(operand, j::Expression::MethodInvocationExpression(_))
            {
                let value = self.operand(operand, Some(&self.method.ret))?;
                self.retype(&value, &self.method.ret, at)?;
                value.ty
            } else {
                self.expr(value)?
            };
            if !self.symbols.convertible(&ty, &self.method.ret, at)? {
                return Err(crate::diagnostic::incompatible(
                    at,
                    ty,
                    &self.method.ret,
                    Conversion::LambdaReturn,
                    self.symbols,
                ));
            }
            ty.adapt(&self.method.ret, &mut self.code);
            ty
        } else {
            self.assignment_conversion(
                value,
                &self.method.ret,
                &self.method.ret,
                Conversion::LambdaReturn,
            )?
        };
        // An unchecked conversion of a lambda result affects the invocation
        // that supplies the target (§18.2.2), even across a block return.
        let ret = &self.method.ret;
        if matches!(ty, Ty::Class(_))
            && !ret.arguments().is_empty()
            && (!ret.reifiable() || infer && ret.has_open_argument())
            && self
                .symbols
                .supertype_arguments(&ty, ret.class_name().at(at)?, at)?
                .is_empty()
        {
            self.control.lambda.unchecked = true;
        } else if infer && ty != Ty::Null {
            let ty = ty.wrapper().map_or(ty, |name| Ty::Class(name.into()));
            self.control.lambda.result = Some(match self.control.lambda.result.take() {
                Some(previous) => self.join_reference(&previous, &ty, at)?,
                None => ty,
            });
        }
        Ok(())
    }
}

fn statement_expression(value: j::Expression<'_>) -> bool {
    matches!(
        value,
        j::Expression::AssignmentExpression(_)
            | j::Expression::MethodInvocationExpression(_)
            | j::Expression::ObjectCreationExpression(_)
            | j::Expression::PostfixExpression(_)
    ) || matches!(value, j::Expression::UnaryExpression(u)
                if u.operator().is_some_and(|t| matches!(K::from_raw(t.kind()), K::PlusPlus | K::MinusMinus)))
}

/// Keep the erased declaration and instantiated types together. The JVM
/// links the former, then adapts the implementation to the latter.
struct Functional {
    descriptor_owner: String,
    bounds: Vec<Vec<Ty>>,
    serializable: bool,
    markers: Vec<String>,
    bridges: Vec<String>,
    throws: Vec<Ty>,
    interface: String,
    method: Member,
    parameters: Vec<Ty>,
    result: Ty,
}

impl Functional {
    fn implementation_descriptor(&self, locals: &[Captured<'_>]) -> String {
        let args: String = locals
            .iter()
            .map(|c| &c.ty)
            .chain(&self.parameters)
            .map(Ty::descriptor)
            .collect();
        format!("({args}){}", self.result.descriptor())
    }

    /// Infer.InferenceStep.THROWS follows lower-bound resolution. A
    /// null-only or abrupt body supplies no bound to the invocation,
    /// but its implementation still needs the instantiated descriptor.
    fn instantiate_lambda_result(
        &mut self,
        context: crate::generics::FunctionalContext<'_>,
        refined: Option<&Ty>,
    ) -> bool {
        if self.result.exception_bound()
            && context.throws_result()
            && context.result.and_then(|i| refined?.arguments().get(i)) == Some(&Ty::Null)
        {
            self.result = Ty::Class("java/lang/RuntimeException".into());
            return true;
        }
        self.instantiate_result(context.result, refined)
    }

    /// `LambdaToMethod.generatedLambdaSig` and `makeMetafactoryIndyCall`
    /// erase the instantiated descriptor, including the boxed result.
    fn instantiate_result(&mut self, slot: Option<usize>, refined: Option<&Ty>) -> bool {
        if let Some(index) = slot
            && let Some(ty) = refined.and_then(|t| t.arguments().get(index))
            && !matches!(ty, Ty::Null | Ty::Void)
        {
            self.result.clone_from(ty);
            return true;
        }
        false
    }

    fn implementation<'s>(
        &self,
        expr: j::LambdaExpression<'s>,
        name: &str,
        recovered: bool,
    ) -> Method<'s> {
        let mut method = Method::new(
            expr.syntax(),
            name,
            access::PRIVATE | access::SYNTHETIC,
            self.result.clone(),
            Implementation::Lambda(expr),
        );
        // Attr.fallbackDescriptorType accepts any exception during
        // recovery. The reported candidate supplies the lambda's types,
        // but an ambiguous invocation has no selected throws clause.
        if recovered {
            method.member.exceptions.push("java/lang/Throwable".into());
            return method;
        }
        method.member.exceptions = self
            .throws
            .iter()
            .filter_map(Ty::class_name)
            .map(str::to_owned)
            .collect();
        method.generic_throws.clone_from(&self.throws);
        method
    }
}

impl Symbols<'_> {
    /// A later parameter may be an ordinary type or another functional
    /// interface. Only the latter can force an input variable to resolve.
    /// Use the instantiated descriptor so inherited methods participate.
    pub(super) fn functional_input(&mut self, target: &Ty, variable: &Ty, at: Node<'_>) -> bool {
        self.functional(target, at)
            .is_ok_and(|sam| sam.parameters.contains(variable))
    }

    fn functional(&mut self, target: &Ty, at: Node<'_>) -> Result<Functional> {
        if let Some(bounds) = self.intersection_bounds(target) {
            let mut grounded = None;
            for (index, bound) in bounds.iter().enumerate() {
                if let Some(ty) = self.ground_functional(bound, at)? {
                    grounded.get_or_insert_with(|| bounds.to_vec())[index] = ty;
                }
            }
            let components = grounded.as_deref().unwrap_or(&bounds);
            self.check_descriptor(components, at)?;
            return self.intersection_functional(components, at);
        }
        let interface = target
            .class_name()
            .ok_or_else(|| error(at, "expected a functional interface"))?;
        let ground = self.ground_functional(target, at)?;
        let target = ground.as_ref().unwrap_or(target);
        self.check_descriptor(std::slice::from_ref(target), at)?;
        let Some(descriptor) = self.functional_method(interface, at)? else {
            return self.intersection_functional(std::slice::from_ref(target), at);
        };
        self.instantiate_functional(target, descriptor, at)
    }

    fn instantiate_functional(
        &mut self,
        target: &Ty,
        (owner, method, serializable): (String, Member, bool),
        at: Node<'_>,
    ) -> Result<Functional> {
        let interface = target.class_name().at(at)?;
        let inherited;
        let declaring = if target.class_name() == Some(&owner) {
            target
        } else {
            inherited = self.supertype(target, &owner, at)?.at(at)?;
            &inherited
        };
        let ty = self.function_type(declaring, &method, at)?;
        if !ty.bounds.is_empty() && j::LambdaExpression::cast(at).is_some() {
            return Err(error(at, "generic method cannot be a lambda target"));
        }
        // Inherited descriptors are merged by intersection_functional.
        // Applying invocation erasure here loses generic method variables.
        let throws = if ty.throws.is_empty() {
            method.exceptions.iter().cloned().map(Ty::Class).collect()
        } else {
            ty.throws
        };
        Ok(Functional {
            descriptor_owner: owner,
            serializable,
            markers: vec![],
            bridges: vec![],
            throws,
            interface: interface.to_string(),
            method,
            bounds: ty.bounds,
            parameters: ty.parameters,
            result: ty.result,
        })
    }

    // JLS §9.9. Ground at the declared interface before projecting to the
    // owner of its abstract method. For Child<T> extends Parent<List<T>>,
    // grounding Child<?> must substitute T inside List as well.
    fn ground_functional(&mut self, target: &Ty, at: Node<'_>) -> Result<Option<Ty>> {
        let Ty::Applied(name, args) = target else {
            return Ok(None);
        };
        if !args
            .iter()
            .any(|t| matches!(t, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)))
        {
            return Ok(None);
        }
        let bounds = self.independent_bounds(name, at)?;
        let mut args = args.clone();
        for (arg, bounds) in args.iter_mut().zip(bounds) {
            if !matches!(arg, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)) {
                continue;
            }
            let upper = !matches!(arg, Ty::Super(_));
            // A substituted lower bound may itself be a captured wildcard,
            // e.g. Function<? super T, R> on Stream<? extends Widget>.
            let mut ground = &*arg;
            while let Ty::Extends(bound) | Ty::Super(bound) = ground {
                ground = bound;
            }
            *arg = ground.clone().read_type();
            if upper {
                let mut extra = Vec::new();
                for bound in bounds {
                    if self.is_subtype(&bound, arg, at)? {
                        *arg = bound;
                    } else if !self.is_subtype(arg, &bound, at)?
                        && self.check_cast(arg, &bound, at).is_ok()
                    {
                        extra.push(bound);
                    }
                }
                if !extra.is_empty() {
                    let Some(owner) = arg.class_name() else {
                        return Err(unsupported(at, "functional intersection type argument"));
                    };
                    // Keep a class first for erasure and the remaining bounds
                    // flat, even if the declaration has many interfaces.
                    if self.get(owner, at)?.access & access::INTERFACE == 0 {
                        extra.insert(0, arg.clone());
                    } else {
                        extra.push(arg.clone());
                    }
                    *arg = self.intersection(extra);
                }
            }
        }
        Ok(Some(Ty::Applied(name.clone(), args)))
    }

    /// `Types.FunctionDescriptor.getType` checks every component after
    /// grounding, including inferred targets without wildcards. As in
    /// `Check.checkExtends`, an unchecked raw conversion is insufficient.
    fn check_descriptor(&mut self, components: &[Ty], at: Node<'_>) -> Result<()> {
        for target in components {
            let Ty::Applied(owner, args) = target else {
                continue;
            };
            // Grounding can violate a dependent bound, e.g. V extends List<T>
            // where V becomes ArrayList<? extends String> and T becomes String.
            let bounds = self.wildcard_bounds(target, owner, at)?;
            for (arg, bounds) in args.iter().zip(bounds) {
                // Open inputs are checked again after invocation inference.
                if matches!(arg, Ty::Variable(..)) && self.read_bounds(arg).is_none() {
                    continue;
                }
                for bound in bounds {
                    if !self.is_subtype(arg, &bound, at)? {
                        return Err(crate::diagnostic::invalid_functional(components, at));
                    }
                }
            }
        }
        Ok(())
    }
}
