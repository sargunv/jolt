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

//! Anonymous classes (JLS §15.9.5). Attribution happens at the allocation
//! site, where the target type and the values in lexical scope are known.
use crate::{
    Required, Result,
    body::Body,
    declarations::{Declaration, Finals, Header, Implementation, Method},
    error,
    generics::Inference,
    symbols::Symbols,
    types::Ty,
};
use jolt_classfile::{Code, Invoke, Kind, Op, access as a};
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, TextRange, TextSize};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

/// An unqualified invocation has a `NameExpression` in the syntax tree,
/// but its identifier belongs to the method namespace (JLS §6.5).
fn value_reference(node: crate::Node<'_>) -> bool {
    j::NameExpression::cast(node).is_some()
        && node
            .parent()
            .and_then(j::UnqualifiedMethodInvocation::cast)
            .is_none()
}

struct SuperCall {
    arguments: Code,
    qualifier: Option<(Ty, Code)>,
}

pub(super) struct Enclosing {
    pub owner: String,
    pub parent: Member,
    pub diamond: bool,
    pub finals: Finals,
}

#[derive(Clone)]
pub(super) struct Capture {
    pub binding: crate::capture::Binding,
    pub assigned: crate::body::Assignment,
    pub name: String,
    /// A value forwarded to another constructor may be shadowed here.
    pub lexical: bool,
    pub field: String,
    pub ty: Ty,
    pub origin: jolt_syntax::NodeId,
    pub constant: Option<jolt_classpath::Constant>,
}

#[derive(Default)]
pub(super) struct Sites {
    anonymous: HashMap<jolt_syntax::NodeId, usize>,
    last_anonymous: usize,
    pub local: HashMap<jolt_syntax::NodeId, usize>,
}

impl Declaration<'_> {
    pub(super) fn lexical_capture(&self, name: &str) -> Option<usize> {
        self.captures
            .iter()
            .position(|c| c.lexical && c.name == name)
    }

    pub(super) fn check_capture_fields(&self, fields: &[Member]) -> Result<()> {
        for c in &self.captures {
            if c.constant.is_none()
                && self.field_sites.contains_key(c.field.as_str())
                && fields
                    .iter()
                    .any(|f| f.name == c.field && f.descriptor == c.ty.descriptor())
            {
                return Err(error(
                    self.header.node,
                    format!("field {} conflicts with captured local", c.field),
                ));
            }
        }
        Ok(())
    }

    /// Number bodies in source order even though initializers lower with
    /// their constructor or `<clinit>`. Nested types have a separate sequence.
    pub(super) fn sites(&self, symbols: &Symbols<'_>) -> &Sites {
        self.sites.get_or_init(|| {
            let mut sites = Sites::default();
            let mut counts = HashMap::new();
            // Check.localClassName uses one increasing sequence per
            // enclosing class and simple name (empty for anonymous classes).
            // Each skipped index belongs to a source declaration, so each
            // occupied binary name is checked at most once per sequence.
            let mut candidate = String::new();
            let mut next = |last: &mut usize, simple: &str| loop {
                *last += 1;
                candidate.clear();
                write!(candidate, "{}${last}{simple}", self.name).unwrap();
                if !symbols.source.contains_key(&candidate) {
                    break *last;
                }
            };
            let root = j::EnumDeclaration::cast(self.header.node)
                .and_then(j::EnumDeclaration::body)
                .map_or(self.header.members, AstNode::syntax);
            let mut stack = vec![root];
            while let Some(node) = stack.pop() {
                if let Some(local) = j::LocalClassOrInterfaceDeclaration::cast(node) {
                    if let Some(decl) = local.declaration()
                        && let Some(name) = self.unit.declared_name(decl.syntax())
                    {
                        let index = next(counts.entry(name).or_insert(0), name);
                        sites.local.insert(decl.syntax().id(), index);
                    }
                } else if j::ClassBody::cast(node).is_some() {
                    if node.parent().is_some_and(|p| {
                        j::ObjectCreationExpression::cast(p).is_some()
                            || j::EnumConstant::cast(p).is_some()
                    }) {
                        let index = next(&mut sites.last_anonymous, "");
                        sites.anonymous.insert(node.id(), index);
                    }
                } else if let Some(o) = j::ObjectCreationExpression::cast(node)
                    && let Some(body) = o.body()
                    && !crate::expression::uses_diamond(o)
                {
                    // With an explicit base, javac enters the class before
                    // attributing diamond arguments that need a target type.
                    // Other arguments and the qualifier precede its body.
                    let start = stack.len();
                    let mut deferred = Vec::new();
                    for expr in o.arguments().and_then(j::ArgumentList::arguments)
                        .into_iter().flat_map(j::ExpressionList::elements).filter_map(crate::item)
                    {
                        if matches!(expr, j::Expression::ObjectCreationExpression(c) if crate::expression::uses_diamond(c)) {
                            deferred.push(expr.syntax());
                        } else {
                            stack.push(expr.syntax());
                        }
                    }
                    stack.push(body.syntax());
                    stack.extend(deferred);
                    stack[start..].reverse();
                    stack.extend(o.qualifier().map(AstNode::syntax));
                } else if node == root
                    || (j::EnumBody::cast(node).is_none()
                        && j::InterfaceBody::cast(node).is_none()
                        && j::RecordBody::cast(node).is_none())
                {
                    stack.extend(
                        node.children()
                            .rev()
                            .filter_map(jolt_syntax::SyntaxElement::as_node),
                    );
                }
            }
            sites
        })
    }

    pub(super) fn last_anonymous_index(&self, symbols: &Symbols<'_>) -> usize {
        self.sites(symbols).last_anonymous
    }

    pub(super) fn anonymous_name(&self, body: j::ClassBody<'_>, symbols: &Symbols<'_>) -> String {
        let index = self.sites(symbols).anonymous[&body.syntax().id()];
        format!("{}${index}", self.name)
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn anonymous(
        &mut self,
        expr: j::ObjectCreationExpression<'s>,
        body: j::ClassBody<'s>,
        allocated: &Ty,
        site: Inference<'_>,
        qualifier: Option<(Ty, Code)>,
    ) -> Result<Ty> {
        let at = expr.syntax();
        let parent = allocated.class_name().at(at)?;
        let flags = self.check_anonymous_base(allocated, qualifier.is_some(), at)?;
        let interface = flags & a::INTERFACE != 0;
        let diamond = site.diamond;
        if interface && !site.explicit.is_empty() {
            return Err(error(at, "interface has no constructor type parameters"));
        }
        let owner = if interface {
            "java/lang/Object"
        } else {
            parent
        };
        let (method, arguments, inferred) = self.arguments(
            crate::symbols::MethodLookup::Type(owner),
            "<init>",
            expr.arguments(),
            Inference {
                diamond: diamond && !interface,
                ..site
            },
            at,
        )?;
        let base = if diamond {
            let inferred = if interface {
                self.symbols
                    .complete_diamond(parent, site.receiver, &HashMap::new(), at)?
            } else if let Some(outer) = allocated.enclosing_type() {
                inferred.with_owner(outer.clone())
            } else {
                inferred
            };
            self.check_denotable(&inferred, at)?;
            inferred
        } else {
            allocated.clone()
        };
        let name = self.class.anonymous_name(body, self.symbols);
        // The creation expression has the anonymous class's own type.
        // Its declared members are selectable, its parent's private ones
        // are not inherited (JLS §15.9.1).
        // Diamond in an invocation context participates in inference as
        // the parameterized base (JLS §18.5.2). A standalone expression
        // or explicit class arguments keep the anonymous type.
        let ty = if diamond
            && std::iter::successors(at.parent(), |n| n.parent())
                .find(|&n| j::ParenthesizedExpression::cast(n).is_none())
                .is_some_and(|n| n.kind() == j::JavaSyntaxKind::ExpressionList.to_raw())
        {
            base.clone()
        } else {
            Ty::Class(name.clone())
        };
        let call = SuperCall {
            arguments,
            qualifier,
        };
        if self.initializing == Some(false)
            && let Some(existing) = self.symbols.local_types.get(&name)
            && existing.site == at.id()
        {
            // A field or initializer block is lowered once per constructor.
            // Keep the class unique but evaluate the allocation afresh.
            let captures = existing.captures.clone();
            let descriptor = self.symbols.source[&name]
                .methods
                .iter()
                .find(|m| m.name == "<init>")
                .at(at)?
                .descriptor
                .clone();
            if let Some(reads) = self.symbols.local_types.final_reads.get(&at.id()) {
                for (field, site) in reads {
                    self.finals.read(field, at.node(*site))?;
                }
            }
            self.allocate_anonymous(&name, &descriptor, call, &captures, at)?;
            return Ok(ty);
        }
        // Generic method signatures can refer to the surrounding method's
        // variables. Bind them before entering any anonymous members.
        self.symbols
            .enter_local_scope(self.class.unit, &name, Some(&base), at)?;
        let (mut classes, class) = self.enter_anonymous(at, body, &name, &base, flags)?;
        let decl = &mut classes[0];
        let ctor =
            self.anonymous_constructor(&base, decl, &class, diamond, method.member, &call)?;
        self.allocate_anonymous(
            &decl.name,
            &ctor.member.descriptor,
            call,
            &decl.captures,
            at,
        )?;
        self.finish_anonymous(classes, class, ctor)?;
        Ok(ty)
    }

    fn check_anonymous_base(
        &mut self,
        allocated: &Ty,
        qualified: bool,
        at: crate::Node<'_>,
    ) -> Result<u16> {
        let parent = allocated.class_name().at(at)?;
        let early = self.early_receiver();
        let supertype = self.symbols.get(parent, at)?;
        if !supertype.permitted_subclasses.is_empty() {
            return Err(error(at, "anonymous class cannot extend a sealed type"));
        }
        let flags = supertype.access;
        // An anonymous subclass still needs the same implicit qualifier
        // as a direct new-expression. It cannot bypass the uninitialized
        // receiver by using another enclosing subtype further out.
        if early
            && !qualified
            && let Some(outer) = supertype.enclosing_class.clone()
            && self
                .symbols
                .local_types
                .get(parent)
                .is_none_or(|c| c.member)
            && self
                .symbols
                .hierarchy(&self.class.name, at, |c| c.name == outer)?
        {
            return Err(crate::diagnostic::ReceiverError::Early("this".into()).at(at));
        }
        if flags & a::FINAL != 0 {
            return Err(error(at, "cannot extend final class"));
        }
        if allocated.enclosing_type().is_some_and(|outer| {
            outer
                .arguments()
                .iter()
                .any(|ty| matches!(ty, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)))
        }) {
            return Err(error(
                at,
                "anonymous superclass cannot capture its enclosing type",
            ));
        }
        if let Some(outer) = allocated.enclosing_type() {
            self.check_denotable(outer, at)?;
        }
        Ok(flags)
    }

    /// An anonymous class records its inferred base and enclosing type in
    /// a classfile signature. Captures and intersections cannot be named
    /// in a type argument there (JLS §15.9.3).
    fn check_denotable(&mut self, base: &Ty, at: crate::Node<'_>) -> Result<()> {
        let mut pending = vec![base];
        while let Some(ty) = pending.pop() {
            match ty {
                Ty::Variable(name, _) if name.starts_with("capture#") => {
                    return Err(error(
                        at,
                        "cannot express captured type in anonymous superclass",
                    ));
                }
                Ty::Array(t) | Ty::Extends(t) | Ty::Super(t) => pending.push(t),
                _ => {
                    self.symbols
                        .check_reference_access(self.class.unit, ty, at)?;
                    pending.extend(ty.arguments());
                    pending.extend(ty.enclosing_type());
                }
            }
        }
        Ok(())
    }

    fn allocate_anonymous(
        &mut self,
        name: &str,
        descriptor: &str,
        call: SuperCall,
        captures: &[Capture],
        at: crate::Node<'_>,
    ) -> Result<()> {
        self.code.new_object(name);
        self.code.emit(Op::Dup);
        if self.symbols.source[name].enclosing_class.is_some() {
            self.code.load(Kind::Ref, u16::from(self.before_super));
        }
        if let Some((_, code)) = call.qualifier {
            self.code.append(code);
        }
        self.code.append(call.arguments);
        for c in captures.iter().filter(|c| c.constant.is_none()) {
            self.pass_capture(c, at)?;
        }
        self.code
            .invoke(Invoke::Special, name, "<init>", descriptor);
        Ok(())
    }

    pub(super) fn enter_anonymous(
        &mut self,
        at: crate::Node<'s>,
        body: j::ClassBody<'s>,
        name: &str,
        base: &Ty,
        flags: u16,
    ) -> Result<(Vec<Declaration<'s>>, jolt_classpath::Class)> {
        let parent = base.class_name().at(at)?;
        let members = body.members().at(at)?;
        let header = Header {
            node: at,
            sealing: crate::sealed::Sealing::Ordinary,
            name: "",
            flags: a::SUPER
                | if flags & a::ENUM != 0 {
                    a::ENUM | a::FINAL
                } else {
                    0
                },
            source_flags: 0,
            parent: None,
            outer: None,
            interfaces: None,
            members: members.syntax(),
        };
        let headers = self
            .class
            .unit
            .anonymous_headers(header, &mut self.symbols.log)?;
        let mut classes = self.enter_local_family(&headers, None, name)?;
        let decl = &mut classes[0];
        let mut class = self.symbols.source[&decl.name].clone();
        if flags & a::INTERFACE != 0 {
            class.interfaces.push(parent.to_owned());
            if !base.arguments().is_empty() {
                class.signature = Some(format!("Ljava/lang/Object;{}", base.signature()));
            }
        } else {
            parent.clone_into(&mut decl.parent);
            class.super_name = Some(parent.to_owned());
            if !base.arguments().is_empty() || base.enclosing_type().is_some() {
                class.signature = Some(base.signature());
            }
        }
        decl.members(&mut class, self.symbols)?;
        Ok((classes, class))
    }

    pub(super) fn finish_anonymous(
        &mut self,
        mut classes: Vec<Declaration<'s>>,
        mut class: jolt_classpath::Class,
        ctor: Method<'s>,
    ) -> Result<()> {
        let decl = &mut classes[0];
        // The implicit constructor precedes declared methods, including
        // overrides in a constant-specific enum body.
        decl.methods.insert(0, ctor);
        decl.declare_static_initializer();
        class.methods = decl.methods.iter().map(|m| m.member.clone()).collect();
        self.symbols.source.insert(decl.name.clone(), class);
        self.symbols.local_types.register_captures(decl)?;
        self.finish_local_family(&mut classes)
    }

    fn anonymous_constructor(
        &mut self,
        base: &Ty,
        decl: &mut Declaration<'s>,
        class: &jolt_classpath::Class,
        diamond: bool,
        parent: Member,
        call: &SuperCall,
    ) -> Result<Method<'s>> {
        let at = decl.header.node;
        let owner = &self.class.name;
        let mut ctor = Method::new(at, "<init>", 0, Ty::Void, Implementation::Anonymous);
        let mut descriptor = String::from("(");
        if let Some(outer) = &class.enclosing_class {
            descriptor.push('L');
            descriptor.push_str(outer);
            descriptor.push(';');
            self.symbols
                .prepare_inner(&decl.name, outer, &class.fields, &mut []);
        }
        if let Some((ty, _)) = &call.qualifier {
            descriptor.push_str(&ty.descriptor());
        }
        let (params, thrown) = self
            .symbols
            .anonymous_signature(&decl.parent, &parent, base, at)?;
        // JLS §15.9.5.1. An anonymous constructor declares only the
        // checked exceptions it can throw, and preserves variable arity.
        ctor.member.access |= parent.access & a::VARARGS;
        for exception in thrown {
            if !self.unchecked(&exception, at)? {
                ctor.member
                    .exceptions
                    .push(exception.class_name().at(at)?.to_owned());
            }
        }
        // The forwarding constructor can narrow reference types. Its
        // invokespecial must still link to the erased superclass descriptor.
        for param in params {
            descriptor.push_str(&param.descriptor());
        }
        let captures = self.capture_values(decl, base.class_name().at(at)?)?;
        for c in captures.iter().filter(|c| c.constant.is_none()) {
            descriptor.push_str(&c.ty.descriptor());
        }
        descriptor.push_str(")V");
        ctor.member.descriptor = descriptor;
        // Explicit interface implementations expose source constructor
        // arity in the generic signature, excluding captured locals.
        if !diamond && !class.interfaces.is_empty() && captures.iter().any(|c| c.constant.is_none())
        {
            ctor.member.signature = Some("()V".into());
        }
        decl.captures = captures;
        decl.check_capture_fields(&class.fields)?;
        decl.anonymous = Some(Enclosing {
            owner: owner.clone(),
            parent,
            diamond,
            finals: self.finals.clone(),
        });
        Ok(ctor)
    }

    pub(super) fn enclosing_method(&self, at: crate::Node<'_>) -> Option<(String, String)> {
        // Lambda implementation methods are synthetic. EnclosingMethod
        // names the source method or constructor that encloses the lambda.
        let method = if self.initializing.is_some() {
            None
        } else if matches!(self.method.body, Implementation::Lambda(_)) {
            let node = std::iter::successors(at.parent(), |n| n.parent()).find(|&n| {
                j::MethodDeclaration::cast(n).is_some()
                    || j::ConstructorDeclaration::cast(n).is_some()
                    || j::CompactConstructorDeclaration::cast(n).is_some()
            });
            self.class.methods.iter().find(|m| Some(m.node) == node)
        } else {
            Some(self.method)
        };
        method.map(|m| (m.member.name.clone(), m.member.descriptor.clone()))
    }

    pub(super) fn capture_values(
        &mut self,
        decl: &Declaration<'s>,
        base: &str,
    ) -> Result<Vec<Capture>> {
        let body = decl.header.members;
        let mut direct = Vec::new();
        let mut names: HashSet<_> = self.locals.iter().map(|l| l.name).collect();
        names.extend(
            self.class
                .captures
                .iter()
                .filter(|c| c.lexical)
                .map(|c| c.name.as_str()),
        );
        for name in decl.field_sites.keys() {
            names.remove(name);
        }
        // Constructor arguments and fields follow first use, which need
        // not coincide with the declaration order of the enclosing locals.
        for (name, site) in free_references(self.class.unit, body) {
            if names.is_empty() {
                break;
            }
            if !names.remove(name) {
                continue;
            }
            // Inherited fields shadow enclosing locals (JLS §6.4.1).
            if let Some(field) = self.symbols.find_field(base, name, site)?
                && field.member.access & a::PRIVATE == 0
                && (field.member.access & (a::PUBLIC | a::PROTECTED) != 0
                    || crate::symbols::package(&field.owner) == self.class.unit.package)
            {
                continue;
            }
            if let Some(local) = self.locals.iter_mut().find(|l| l.name == name) {
                if let Err(mut failure) = local.check_inferred() {
                    // TreeInfo.positionFor falls back to the enclosing class
                    // when the variable belongs to an outer declaration.
                    if let Some(owner) = std::iter::successors(site.parent(), |n| n.parent())
                        .find_map(j::ClassBody::cast)
                    {
                        failure.offset = owner.syntax().text_range().start();
                    }
                    return Err(failure);
                }
                direct.push((
                    site.text_range().start(),
                    Capture {
                        binding: local.binding(&mut self.symbols.capture_flow),
                        assigned: local.assigned,
                        name: local.name.into(),
                        lexical: true,
                        field: format!("val${}", local.name),
                        ty: local.ty.clone(),
                        origin: self.class.header.node.id(),
                        constant: local.constant.clone(),
                    },
                ));
            } else if let Some(index) = self.class.lexical_capture(name) {
                if self.is_static() {
                    self.symbols
                        .local_types
                        .entries
                        .get_mut(&decl.name)
                        .at(site)?
                        .inaccessible
                        .insert(name.into());
                    continue;
                }
                direct.push((
                    site.text_range().start(),
                    self.class.captures[index].clone(),
                ));
            }
        }
        // Both traversals follow source order. Merge only when a local
        // constructor actually requires additional values.
        let mut merged = CaptureOrder::default();
        let mut direct = direct.into_iter().peekable();
        self.forward_captures(body, Some(base), |site, capture| {
            while let Some((_, value)) = direct.next_if(|(at, _)| *at < site) {
                merged.insert(value);
            }
            let mut inherited = capture.clone();
            inherited.lexical = false;
            merged.insert(inherited);
        })?;
        if merged.values.is_empty() {
            return Ok(direct.map(|(_, value)| value).collect());
        }
        for (_, value) in direct {
            merged.insert(value);
        }
        Ok(merged.finish())
    }

    pub(super) fn forward_captures<'a>(
        &'a self,
        body: crate::Node<'_>,
        base: Option<&str>,
        mut visit: impl FnMut(TextSize, &'a Capture),
    ) -> Result<()> {
        if !self.symbols.local_types.has_bindings() {
            return Ok(());
        }
        // A constructor or subclass nested in this body may need an
        // enclosing value even without a direct reference to its name.
        let mut forwarded = HashSet::new();
        let mut forward = |site, owner: &str, arguments: bool| {
            let Some(parent) = self.symbols.local_types.get(owner) else {
                return;
            };
            if !forwarded.insert(parent.site) {
                return;
            }
            // LambdaToMethod sees constructor arguments after Lower.
            // While lowering a class itself, FreeVarCollector walks
            // the superclass's free variables in the opposite order.
            if arguments {
                for capture in &*parent.captures {
                    visit(site, capture);
                }
            } else {
                for capture in parent.captures.iter().rev() {
                    visit(site, capture);
                }
            }
        };
        if let Some(base) = base {
            forward(body.text_range().start(), base, false);
        }
        for (ty, position, arguments) in body
            .descendants()
            .filter_map(|element| capture_site(element, base.is_none()))
        {
            // A simple constructor reference has an expression receiver.
            // An explicit class type may also carry type arguments.
            let token = if let Some(name) = j::NameExpression::cast(ty) {
                name.identifier().at(ty)?
            } else if let Some(segment) = j::ClassType::cast(ty)
                .and_then(j::ClassType::segments)
                .and_then(|s| s.elements().find_map(crate::item))
                && let Some(j::NameSyntax::Name(name)) = segment.name()
            {
                name.identifier().at(ty)?
            } else {
                continue;
            };
            if let Some(owner) = self
                .symbols
                .local_types
                .resolve(self.class.unit.text(token), ty)
            {
                forward(position, owner, arguments);
            }
        }
        Ok(())
    }
}

/// `FreeVarCollector` visits a class type before its arguments. A lambda
/// sees the lowered tree, with free variables appended to the arguments,
/// so match its closing parenthesis after any nested constructor calls.
fn capture_site(
    element: jolt_syntax::SyntaxElement<'_>,
    lambda: bool,
) -> Option<(crate::Node<'_>, TextSize, bool)> {
    if lambda && element.kind() == j::JavaSyntaxKind::RParen.to_raw() {
        let args = j::ArgumentList::cast(element.as_token()?.parent())?;
        let expr = j::ObjectCreationExpression::cast(args.syntax().parent()?)?;
        return Some((
            expr.r#type()?.syntax(),
            args.syntax().text_range().end(),
            expr.body().is_none(),
        ));
    }
    let node = element.as_node()?;
    let ty = if let Some(reference) = j::MethodReferenceExpression::cast(node)
        && reference.target()?.kind() == j::JavaSyntaxKind::NewKw.to_raw()
    {
        reference.receiver()?.syntax()
    } else {
        j::ClassType::cast(node)?;
        let parent = node.parent()?;
        if lambda || j::ObjectCreationExpression::cast(parent).is_none() {
            j::ExtendsClause::cast(parent.parent()?)?;
        }
        node
    };
    Some((ty, node.text_range().start(), lambda))
}

#[derive(Default)]
struct CaptureOrder {
    values: Vec<Capture>,
    seen: HashMap<(jolt_syntax::NodeId, String), usize>,
}

impl CaptureOrder {
    fn insert(&mut self, capture: Capture) {
        let index = self
            .seen
            .entry((capture.origin, capture.name.clone()))
            .or_insert(self.values.len());
        if *index != self.values.len() {
            self.values[*index].lexical |= capture.lexical;
            return;
        }
        self.values.push(capture);
    }

    /// Lower.freevarDefs names proxies in reverse order of first use,
    /// then prepends each definition to recover constructor argument order.
    /// Start from the lexical name even when forwarding a renamed proxy.
    fn finish(mut self) -> Vec<Capture> {
        let mut fields = HashMap::new();
        for capture in self
            .values
            .iter_mut()
            .rev()
            .filter(|c| c.constant.is_none())
        {
            // Reuse the storage of any forwarded proxy. Only a
            // collision needs a new string.
            capture.field.truncate("val$".len() + capture.name.len());
            while let Some(next) = fields.get_mut(capture.field.as_str()) {
                *next += 1;
                let field = format!("{}${next}", capture.field);
                if !fields.contains_key(field.as_str()) {
                    capture.field = field;
                    break;
                }
            }
            fields.insert(capture.field.as_str(), 0usize);
        }
        self.values
    }
}

/// Lexical free references in source order. Class fields are in scope
/// throughout their body, including methods written before the field. All
/// other shadows start at the declaration or on a matching control edge.
pub(super) fn free_references<'s>(
    unit: &crate::declarations::Unit<'s>,
    body: crate::Node<'s>,
) -> impl Iterator<Item = (&'s str, crate::Node<'s>)> {
    let hidden = |ranges: &[Option<TextRange>; 3], site: TextRange| {
        ranges
            .iter()
            .flatten()
            .any(|r| r.start() <= site.start() && site.end() <= r.end())
    };
    let mut shadows = HashMap::new();
    body.descendants().filter_map(move |element| {
        if let Some(list) = element.as_node().and_then(j::ClassBodyMemberList::cast) {
            let range = list.syntax().text_range();
            for field in list
                .items()
                .filter_map(|m| j::FieldDeclaration::cast(m.syntax()))
            {
                for var in field.declarators()?.elements().filter_map(crate::item) {
                    let name = unit.text(var.name()?);
                    let ranges = shadows.entry(name).or_default();
                    if !hidden(ranges, range) {
                        *ranges = [Some(range), None, None];
                    }
                }
            }
        }
        let t = element.as_token()?;
        if t.kind() != j::JavaSyntaxKind::Identifier.to_raw() {
            return None;
        }
        let name = unit.text(t);
        if shadows
            .get(name)
            .is_some_and(|ranges| hidden(ranges, t.text_range()))
        {
            return None;
        }
        let parent = t.parent();
        if value_reference(parent) {
            return Some((name, parent));
        }
        if j::TypePattern::cast(parent).is_some() {
            shadows.insert(name, pattern_scopes(parent));
        } else if let Some(scope) = shadow_scope(parent) {
            shadows.insert(name, [Some(scope), None, None]);
        }
        None
    })
}

/// A pattern shadows an enclosing variable on its matching edge (§6.3).
/// Its short-circuit operands and its branch can be disjoint, as in
/// `if (!(x instanceof String s) || s.isEmpty()) ... else use(s)`.
fn pattern_scopes(pattern: crate::Node<'_>) -> [Option<TextRange>; 3] {
    use j::JavaSyntaxKind as K;
    let mut parents = std::iter::successors(pattern.parent(), |n| n.parent());
    let Some(mut child) = parents.find(|n| {
        matches!(
            K::from_raw(n.kind()),
            K::InstanceofExpression | K::CasePattern
        )
    }) else {
        return [None; 3];
    };
    if j::CasePattern::cast(child).is_some() {
        let arm = parents.find(|n| {
            matches!(
                K::from_raw(n.kind()),
                K::SwitchRule | K::SwitchBlockStatementGroup
            )
        });
        return [arm.map(crate::Node::text_range), None, None];
    }
    let mut positive = true;
    let mut guard = None;
    let mut branch = None;
    let mut following = None;
    for parent in parents {
        match K::from_raw(parent.kind()) {
            K::ParenthesizedExpression => (),
            K::UnaryExpression
                if j::UnaryExpression::cast(parent)
                    .and_then(j::UnaryExpression::operator)
                    .is_some_and(|op| j::lexical_text(op) == "!") =>
            {
                positive = !positive;
            }
            K::BinaryExpression => {
                let Some(op) =
                    j::BinaryExpression::cast(parent).and_then(j::BinaryExpression::operator)
                else {
                    break;
                };
                if j::lexical_text(op) != if positive { "&&" } else { "||" } {
                    break;
                }
                guard = Some(parent.text_range());
            }
            K::IfStatement => {
                let Some(condition) = j::IfStatement::cast(parent) else {
                    break;
                };
                let (matching, other) = if positive {
                    (condition.then_branch(), condition.else_branch())
                } else {
                    (condition.else_branch(), condition.then_branch())
                };
                branch = matching.map(|b| b.syntax().text_range());
                // After a guard exits, only the matching edge reaches
                // subsequent statements in this block (§6.3.2.2).
                if other.is_some_and(guard_exits)
                    && let Some(statement) = parent.parent().and_then(j::BlockStatement::cast)
                    && let Some(list) = statement
                        .syntax()
                        .parent()
                        .and_then(j::BlockStatementList::cast)
                {
                    following = Some(TextRange::new(
                        parent.text_range().end(),
                        list.syntax().text_range().end(),
                    ));
                }
                break;
            }
            K::ConditionalExpression => {
                branch = j::ConditionalExpression::cast(parent)
                    .filter(|c| c.condition().is_some_and(|e| e.syntax().id() == child.id()))
                    .and_then(|c| {
                        if positive {
                            c.then_expression()
                        } else {
                            c.else_expression()
                        }
                    })
                    .map(|b| b.syntax().text_range());
                break;
            }
            K::WhileStatement | K::BasicForStatement if positive => {
                branch = Some(parent.text_range());
                break;
            }
            _ => break,
        }
        child = parent;
    }
    [guard, branch, following]
}

fn guard_exits(statement: j::Statement<'_>) -> bool {
    use j::Statement as S;
    let last = match statement {
        S::Block(block) => block
            .statements()
            .and_then(|list| list.syntax().children().next_back())
            .and_then(jolt_syntax::SyntaxElement::as_node)
            .and_then(j::BlockStatement::cast)
            .and_then(j::BlockStatement::item)
            .and_then(|item| S::cast(item.syntax())),
        _ => Some(statement),
    };
    matches!(
        last,
        Some(
            S::ReturnStatement(_)
                | S::ThrowStatement(_)
                | S::BreakStatement(_)
                | S::ContinueStatement(_)
                | S::YieldStatement(_)
        )
    )
}

/// A declaration inside an anonymous class can shadow a local at the
/// creation site. Its scope ends at the enclosing block or parameter body.
fn shadow_scope(node: crate::Node<'_>) -> Option<TextRange> {
    use j::JavaSyntaxKind as K;
    let scope = match K::from_raw(node.kind()) {
        K::FormalParameter => K::MethodDeclaration,
        K::LambdaParameter => K::LambdaExpression,
        K::CatchParameter => K::CatchClause,
        K::ResourceVariableDeclaration => {
            // A resource covers later resources and the try body, but
            // neither catch nor finally (§6.3).
            let body = std::iter::successors(node.parent(), |n| n.parent())
                .find_map(j::TryWithResourcesStatement::cast)?
                .body()?;
            return Some(TextRange::new(
                node.text_range().start(),
                body.syntax().text_range().end(),
            ));
        }
        K::EnhancedForVariable => {
            // The sequence expression still sees the outer variable.
            return Some(
                j::EnhancedForStatement::cast(node.parent()?)?
                    .body()?
                    .syntax()
                    .text_range(),
            );
        }
        K::VariableDeclarator => K::Block,
        _ => return None,
    };
    std::iter::successors(node.parent(), |n| n.parent())
        .find(|n| {
            n.kind() == scope.to_raw()
                || scope == K::MethodDeclaration && n.kind() == K::ConstructorDeclaration.to_raw()
                || scope == K::Block && n.kind() == K::BasicForStatement.to_raw()
        })
        .map(crate::Node::text_range)
}

fn qualified(at: crate::Node<'_>) -> bool {
    j::ObjectCreationExpression::cast(at)
        .and_then(j::ObjectCreationExpression::qualifier)
        .is_some()
}

pub(super) fn constructor(b: &mut Body<'_, '_, '_>) -> Result<()> {
    let at = b.method.node;
    let info = b.class.anonymous.as_ref().at(at)?;
    // A qualified superclass receives a dedicated constructor parameter.
    // An unqualified inner superclass uses the lexical enclosing instance.
    let qualified = qualified(at);
    let (params, _) = if qualified {
        Ty::method(&info.parent.descriptor, at)?
    } else {
        b.symbols
            .source_parameters(&b.class.parent, "<init>", &info.parent.descriptor, at)?
    };
    let start = b.next_slot;
    for p in &params {
        b.temp(p, at)?;
    }
    b.reserve_captures()?;
    b.initialize_captures();
    b.before_super = true;
    b.code.load(Kind::Ref, 0);
    if !qualified {
        b.implicit_outer(&b.class.parent, true, at)?;
    }
    let mut slot = start;
    for p in &params {
        b.code.load(p.kind(), slot);
        if slot == start && qualified {
            crate::inner::check_qualifier(&mut b.code, None);
        }
        slot += 1 + u16::from(p.wide());
    }
    b.pass_captures(&b.class.parent, at)?;
    b.code.invoke(
        Invoke::Special,
        &b.class.parent,
        "<init>",
        &info.parent.descriptor,
    );
    b.before_super = false;
    b.initialize(false)
}
