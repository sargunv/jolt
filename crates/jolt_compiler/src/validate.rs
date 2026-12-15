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

//! Linkage checks that need the complete set of source declarations.
use crate::{
    Node, Required, Result,
    declarations::Declaration,
    error, generics, item,
    symbols::{Symbols, package, qualified},
    types::Ty,
};
use jolt_classfile::{Class, Code, Invoke, Kind, MethodMetadata, access as a};
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    sync::Arc,
};

pub(super) fn key(method: &Member) -> (&str, &str) {
    (
        &method.name,
        method
            .descriptor
            .split_once(')')
            .map_or(&method.descriptor, |(args, _)| args),
    )
}

fn override_annotation(node: Node<'_>) -> Option<Node<'_>> {
    j::MethodDeclaration::cast(node)
        .and_then(j::MethodDeclaration::modifiers)
        .into_iter()
        .flat_map(j::ModifierList::items)
        .find_map(|item| {
            let j::ModifierElement::Annotation(ann) = item else {
                return None;
            };
            ann.name()
                .is_some_and(|n| matches!(qualified(n).as_str(), "Override" | "java/lang/Override"))
                .then(|| ann.syntax())
        })
}

pub(super) fn visibility(flags: u16) -> u8 {
    if flags & a::PUBLIC != 0 {
        3
    } else if flags & a::PROTECTED != 0 {
        2
    } else {
        u8::from(flags & a::PRIVATE == 0)
    }
}

fn check_override(
    parent: &Member,
    child: &Member,
    symbols: &mut Symbols<'_>,
    at: Node<'_>,
) -> Result<()> {
    if parent.access & a::FINAL != 0 {
        return Err(error(at, "cannot override a final method"));
    }
    if (parent.access ^ child.access) & a::STATIC != 0 {
        return Err(error(
            at,
            "static and instance methods cannot override one another",
        ));
    }
    if visibility(child.access) < visibility(parent.access) {
        return Err(error(at, "override reduces method visibility"));
    }
    for exception in &child.exceptions {
        let mut allowed = false;
        for base in parent
            .exceptions
            .iter()
            .map(String::as_str)
            .chain(["java/lang/Error", "java/lang/RuntimeException"])
        {
            if symbols.hierarchy(exception, at, |class| class.name == base)? {
                allowed = true;
                break;
            }
        }
        if !allowed {
            return Err(error(at, format!("override cannot throw {exception}")));
        }
    }
    Ok(())
}

/// A package-private abstract method is invisible outside its package but
/// still prevents instantiation (§8.1.1.1). An intervening class in that
/// package may have overridden it, even with a wider abstract declaration
/// whose implementation is checked by the ordinary inheritance rules.
fn check_hidden_abstract(
    class: &Declaration<'_>,
    owner: &str,
    method: &Member,
    seen: &HashMap<String, Ty>,
    symbols: &mut Symbols<'_>,
    at: Node<'_>,
) -> Result<()> {
    // Only nearer superclasses have been visited at this point.
    for name in seen.keys() {
        if name == owner || package(name) != package(owner) {
            continue;
        }
        let class = symbols.get(name, at)?;
        if class.access & a::INTERFACE != 0 {
            continue;
        }
        let candidate =
            |m: &Member| m.name == method.name && m.access & (a::PRIVATE | a::STATIC) == 0;
        let mut overloads = class.methods.iter().filter(|m| candidate(m)).peekable();
        if overloads.peek().is_none() {
            continue;
        }
        if overloads.any(|m| key(m) == key(method)) {
            return Ok(());
        }
        if method.signature.is_some() {
            // Substitute in the intermediate declaration, not the final
            // subclass, where an unrelated overload might also match.
            let receiver = symbols.implicit_type(name);
            let parent = symbols.supertype(&receiver, owner, at)?.at(at)?;
            let (params, _) = symbols.member_signature(&parent, method, at)?;
            let mut descriptor = String::from("(");
            descriptor.extend(params.iter().map(Ty::descriptor));
            if symbols
                .get(name, at)?
                .methods
                .iter()
                .any(|m| candidate(m) && key(m).1 == descriptor)
            {
                return Ok(());
            }
        }
    }
    let (params, _) = symbols.member_signature(&seen[owner], method, at)?;
    Err(missing_implementation(class, owner, method, &params))
}

fn missing_implementation(
    class: &Declaration<'_>,
    owner: &str,
    method: &Member,
    params: &[Ty],
) -> crate::Error {
    let at = class.header.node;
    let name = crate::diagnostic::append_parameters(method.name.clone(), method, params.iter());
    let display = class
        .unit
        .source_name(at)
        .unwrap_or_else(|| class.name.replace('/', "."));
    missing_method(class, display, name, owner.replace('/', "."))
}

fn missing_method(
    class: &Declaration<'_>,
    display: String,
    name: String,
    owner: String,
) -> crate::Error {
    let at = class.header.node;
    let mut failure = error(at, format!("missing implementation of {name}")).with_detail(
        crate::diagnostic::Detail::MissingImplementation {
            class: display,
            method: name,
            owner,
        },
    );
    if let Some(keyword) = j::ClassDeclaration::cast(at)
        .and_then(j::ClassDeclaration::class_keyword)
        .or_else(|| j::RecordDeclaration::cast(at)?.record_keyword())
        .or_else(|| j::EnumDeclaration::cast(at)?.enum_keyword())
        .or_else(|| {
            j::ObjectCreationExpression::cast(at)?
                .body()?
                .syntax()
                .first_token()
        })
    {
        failure.offset = keyword.text_range().start();
    }
    failure
}

/// The inherited method as seen from the source class and the erased
/// descriptor used by callers compiled against its declaring class.
struct Inherited {
    owner: String,
    index: usize,
    interface: bool,
    exposed: bool,
    member: Member,
    specialized: Option<(Vec<Ty>, Ty)>,
    generic_key: Option<String>,
}

impl Inherited {
    /// Java groups methods by their parameter types after substitution.
    /// The VM still links against each declaration's erased descriptor.
    fn dispatch_key(&self) -> (&str, Cow<'_, str>) {
        let (name, erased) = key(&self.member);
        if let Some((params, _)) = &self.specialized
            && !params.is_empty()
        {
            let mut descriptor = String::from("(");
            descriptor.extend(params.iter().map(Ty::descriptor));
            return (name, Cow::Owned(descriptor));
        }
        (name, Cow::Borrowed(erased))
    }

    fn check_contract(
        &self,
        contract: &Self,
        symbols: &mut Symbols<'_>,
        at: Node<'_>,
    ) -> Result<()> {
        check_override(&contract.member, &self.member, symbols, at).map_err(|mut failure| {
            if let Some(name) = j::ClassDeclaration::cast(at).and_then(j::ClassDeclaration::name) {
                failure.offset = name.text_range().start();
            }
            failure
        })?;
        if !return_subtype(self, contract, symbols, at)? {
            return Err(error(
                at,
                format!(
                    "incompatible inherited return type for {}",
                    self.member.name
                ),
            ));
        }
        Ok(())
    }

    /// Reflection must be able to reach a public implementation even
    /// when its declaring superclass is package-private.
    fn visibility_bridge(&self, symbols: &mut Symbols<'_>, at: Node<'_>) -> Result<Option<Bridge>> {
        let m = &self.member;
        if m.access & (a::PUBLIC | a::ABSTRACT | a::FINAL | a::STATIC | a::BRIDGE) != a::PUBLIC
            || self.exposed
        {
            return Ok(None);
        }
        Ok(Some(self.forward(m, symbols, at)?))
    }

    fn forward(
        &self,
        contract: &Member,
        symbols: &mut Symbols<'_>,
        at: Node<'_>,
    ) -> Result<Bridge> {
        Bridge::new(
            contract,
            &self.member,
            Some(self.owner.clone()),
            symbols,
            at,
        )
    }

    /// An abstract superclass can inherit both declarations without
    /// implementing the interface. Only a subclass that fixes T to String
    /// makes `accept(String)` implement an inherited `Consumer<T>.accept(T)`.
    fn inherits_dispatch(
        &self,
        contract: &Self,
        superclass: &str,
        symbols: &mut Symbols<'_>,
        at: Node<'_>,
    ) -> Result<bool> {
        if !symbols.hierarchy(superclass, at, |c| c.name == contract.owner)? {
            return Ok(false);
        }
        if symbols.get(superclass, at)?.access & a::ABSTRACT == 0
            || !symbols.raw_receiver(superclass, &[], at)?
        {
            return Ok(true);
        }
        let parent = symbols.generic_declaration(superclass, at)?;
        let mut parameters = |m: &Self| -> Result<Vec<Ty>> {
            if m.specialized.is_none() {
                return Ok(Ty::method(&m.member.descriptor, at)?.0);
            }
            let ty = symbols.supertype(&parent, &m.owner, at)?.at(at)?;
            Ok(symbols.member_signature(&ty, &m.member, at)?.0)
        };
        Ok(same_parameters(&parameters(self)?, &parameters(contract)?))
    }

    fn check_result(
        &self,
        m: &crate::declarations::Method<'_>,
        symbols: &mut Symbols<'_>,
        bridges: &mut Vec<Bridge>,
    ) -> Result<()> {
        let inherited = &self.member;
        if inherited.descriptor != m.member.descriptor || self.specialized.is_some() {
            let erased_result;
            let expected = if let Some((_, result)) = &self.specialized {
                result
            } else {
                erased_result = Ty::method(&inherited.descriptor, m.node)?.1;
                &erased_result
            };
            if m.ret != *expected
                && (expected.kind() != Kind::Ref
                    || !symbols.assignable(&m.ret, expected, m.node)?)
            {
                return Err(error(m.node, "incompatible override return type"));
            }
            if inherited.descriptor != m.member.descriptor
                && m.member.access & a::STATIC == 0
                && !bridges
                    .iter()
                    .any(|b| b.name == m.member.name && b.erased == inherited.descriptor)
            {
                bridges.push(Bridge::new(inherited, &m.member, None, symbols, m.node)?);
            }
        }
        Ok(())
    }

    /// Check.isDeprecatedOverrideIgnorable. The superclass chain is
    /// visited nearest first. If it implements an interface contract,
    /// check that contract again only for an explicitly listed interface.
    fn override_lint(
        &self,
        method: &crate::declarations::Method<'_>,
        class: &str,
        class_implementation: bool,
        symbols: &mut Symbols<'_>,
    ) -> Result<Option<crate::diagnostic::lint::Override>> {
        if (method.member.access | self.member.access) & (a::SYNTHETIC | a::STATIC) != 0 {
            return Ok(None);
        }
        let deprecated = (self.member.deprecation.is_some()
            || symbols.source.contains_key(&self.owner))
            && (!class_implementation
                || self.interface && symbols.source[class].interfaces.contains(&self.owner));
        let unchecked = self.unchecked_result(method, class, symbols)?;
        Ok(
            (deprecated || unchecked).then(|| crate::diagnostic::lint::Override {
                site: method.node.id(),
                owner: self.owner.clone(),
                index: self.index,
                deprecated,
                unchecked,
            }),
        )
    }

    /// Types.returnTypeSubstitutable. A migration override may satisfy
    /// only the erasure of the generic result (JLS §8.4.5).
    fn unchecked_result(
        &self,
        method: &crate::declarations::Method<'_>,
        class: &str,
        symbols: &mut Symbols<'_>,
    ) -> Result<bool> {
        if let Some((_, expected)) = &self.specialized {
            return symbols.unchecked_conversion(&method.ret, expected, method.node);
        }
        if self.generic_key.is_none()
            || method.generic_key.is_some()
            || method.ret.kind() != Kind::Ref
        {
            return Ok(false);
        }
        // A non-generic declaration has no corresponding type variables.
        // Compare it to the generic result before erasing those variables.
        let ty = symbols.implicit_type(class);
        let receiver = symbols
            .supertype(&ty, &self.owner, method.node)?
            .at(method.node)?;
        symbols.unchecked_generic_override(&receiver, &self.member, &method.ret, method.node)
    }

    fn matches(&self, method: &crate::declarations::Method<'_>) -> bool {
        // A reordering of interface bounds changes the JVM erasure
        // without changing the generic method signature (JLS §8.4.4).
        if let Some(child) = method.generic_key.as_deref() {
            return self.generic_key.as_deref() == Some(child);
        }
        // Types.isSubSignature (JLS §8.4.2) allows migration by erasing the
        // entire inherited signature. A mix of exact and raw parameters
        // cannot override, nor can a parameterized child replace a raw one.
        let Some((params, _)) = &self.specialized else {
            return key(&self.member) == key(&method.member)
                && method.params.iter().all(|(_, ty, _)| erased_parameter(ty));
        };
        let mut pairs = params.iter().zip(&method.params);
        params.len() == method.params.len()
            && (pairs.clone().all(|(a, (_, b, _))| same_parameter(a, b))
                || pairs.all(|(a, (_, b, _))| a.erasure().as_ref() == b))
    }

    /// For a non-generic implementation of a generic method, substitute
    /// the receiver before erasing method variables. In `Parent<String>`,
    /// `Parent<T>.<V>f(T, V)` erases to `f(String, Object)` at the subclass.
    fn subsignature(
        &self,
        class: &str,
        method: &crate::declarations::Method<'_>,
        symbols: &mut Symbols<'_>,
    ) -> Result<bool> {
        if self.member.name != method.member.name || self.member.access & a::BRIDGE != 0 {
            return Ok(false);
        }
        if self.generic_key.is_none() || method.generic_key.is_some() || method.params.is_empty() {
            return Ok(self.matches(method));
        }
        let site = symbols.implicit_type(class);
        let receiver = symbols
            .supertype(&site, &self.owner, method.node)?
            .at(method.node)?;
        let (params, _) = symbols.member_signature(&receiver, &self.member, method.node)?;
        Ok(params.len() == method.params.len()
            && params
                .iter()
                .zip(&method.params)
                .all(|(a, (_, b, _))| a.erasure().as_ref() == b))
    }

    /// Check.checkOverrideClashes reports parameters as seen by the subclass.
    /// Check.checkHideClashes reports the two declared method symbols.
    fn clash(
        &self,
        class: &str,
        method: &crate::declarations::Method<'_>,
        symbols: &mut Symbols<'_>,
    ) -> crate::Error {
        use crate::{
            diagnostic::{Detail, symbol},
            unique::Clash,
        };

        let at = method.node;
        let issue = if method.member.access & a::STATIC != 0 {
            let (name, owner) = symbol::source_member_symbol(class, &method.member, at, symbols);
            let (inherited, parent) = symbol::member_symbol(&self.owner, &self.member, at, symbols);
            Clash::NoHide(name, owner, inherited, parent)
        } else {
            let receiver = symbols.implicit_type(class);
            let params = symbols
                .diagnostic_member_parameters(
                    class,
                    generics::Inference {
                        receiver: receiver.arguments(),
                        enclosing: receiver.enclosing_type(),
                        ..Default::default()
                    },
                    &crate::symbols::Resolved {
                        recovered: false,
                        owner: self.owner.clone(),
                        member: self.member.clone(),
                        interface: self.interface,
                    },
                    at,
                )
                .unwrap_or_default();
            let mut printer = symbol::TypePrinter::default();
            let mut render = |ty: &Ty| {
                printer
                    .ty(ty, at, symbols)
                    .unwrap_or_else(|_| ty.to_string())
            };
            let child = method
                .params
                .iter()
                .map(|(_, ty, _)| render(ty))
                .collect::<Vec<_>>()
                .join(",");
            let parent = params.iter().map(render).collect::<Vec<_>>().join(",");
            Clash::NoOverride(
                method.member.name.clone(),
                child,
                symbol::class_name(class, at, symbols),
                parent,
                symbol::class_name(&self.owner, at, symbols),
            )
        };
        let mut failure = error(at, "method clashes with an inherited method after erasure")
            .with_detail(Detail::Clash(issue));
        if let Some(name) = j::MethodDeclaration::cast(at).and_then(j::MethodDeclaration::name) {
            failure.offset = name.text_range().start();
        }
        failure
    }
}

fn class_implementation<'a>(group: &[&'a Inherited]) -> Option<&'a Inherited> {
    // A visibility bridge has an erased descriptor and no generic
    // signature. Its target still defines the source-level contract.
    let nearest = group
        .iter()
        .copied()
        .filter(|m| !m.interface)
        .min_by_key(|m| m.member.access & a::BRIDGE)?;
    // A binary bridge may delegate to an abstract covariant override.
    // Prefer the source declarations in the nearest class, then choose
    // a concrete overload when substitution makes two signatures equal.
    group
        .iter()
        .copied()
        .filter(|m| m.owner == nearest.owner)
        .min_by_key(|m| {
            (
                m.member.access & a::BRIDGE != 0,
                m.member.access & a::ABSTRACT != 0,
            )
        })
        .filter(|m| m.member.access & a::ABSTRACT == 0)
}

/// Class declarations take precedence over defaults. For interfaces, a
/// declaration hides only those from its own ancestors (JLS §8.4.8.4).
/// Returns the abstract declarations that still require an implementation.
fn check_inherited<'a>(
    group: &[&'a Inherited],
    superclass: &str,
    bridges: &mut Vec<Bridge>,
    symbols: &mut Symbols<'_>,
    at: Node<'_>,
) -> Result<Vec<&'a Inherited>> {
    let implementation = class_implementation(group);
    // Only an inherited concrete method implements the interface. An
    // abstract superclass method contributes to the inherited function
    // type and suppresses competing defaults (JLS §8.4.8.4).
    if let Some(implementation) = implementation {
        for contract in group.iter().filter(|m| {
            m.owner == implementation.owner
                && m.member.access & a::ABSTRACT != 0
                && m.member.descriptor != implementation.member.descriptor
        }) {
            implementation.check_contract(contract, symbols, at)?;
            if implementation.owner == superclass {
                bridges.push(implementation.forward(&contract.member, symbols, at)?);
            }
        }
        let mut inherited = HashSet::new();
        for intf in group.iter().filter(|m| m.interface) {
            if !compatible_parameters(implementation, intf) {
                return Err(error(
                    at,
                    format!(
                        "inherited methods named {} clash after erasure",
                        implementation.member.name
                    ),
                ));
            }
            implementation.check_contract(intf, symbols, at)?;
            if implementation.member.descriptor != intf.member.descriptor
                && implementation.inherits_dispatch(intf, superclass, symbols, at)?
            {
                inherited.insert(&intf.member.descriptor);
            }
        }
        // A bridge supplied by the superclass serves every interface
        // with the same erased descriptor, including redeclarations in
        // a subinterface implemented here for the first time.
        for intf in group.iter().filter(|m| m.interface) {
            if implementation.member.descriptor != intf.member.descriptor
                && !inherited.contains(&intf.member.descriptor)
                && !group
                    .iter()
                    .any(|m| !m.interface && m.member.descriptor == intf.member.descriptor)
                && !bridges
                    .iter()
                    .any(|b| b.name == intf.member.name && b.erased == intf.member.descriptor)
            {
                bridges.push(implementation.forward(&intf.member, symbols, at)?);
            }
        }
        return Ok(vec![]);
    }
    let mut remaining = Vec::new();
    'candidate: for &m in group {
        if m.member.access & a::BRIDGE != 0 {
            continue;
        }
        for &other in group {
            if m.owner != other.owner
                && symbols.hierarchy(&other.owner, at, |c| c.name == m.owner)?
            {
                continue 'candidate;
            }
        }
        remaining.push(m);
    }
    if remaining.len() > 1 {
        if group.iter().all(|m| m.interface)
            && remaining.iter().any(|m| m.member.access & a::ABSTRACT == 0)
        {
            return Err(error(at, "conflicting inherited interface methods"));
        }
        let mut subsignature = false;
        'subtype: for &method in &remaining {
            if !remaining
                .iter()
                .all(|other| compatible_parameters(method, other))
            {
                continue;
            }
            subsignature = true;
            for &other in &remaining {
                if !return_subtype(method, other, symbols, at)? {
                    continue 'subtype;
                }
            }
            remaining.retain(|m| m.member.access & a::ABSTRACT != 0);
            return Ok(remaining);
        }
        if !subsignature {
            return Err(error(
                at,
                format!(
                    "inherited methods named {} clash after erasure",
                    remaining[0].member.name
                ),
            ));
        }
        return Err(error(at, "incompatible inherited return types"));
    }
    remaining.retain(|m| m.member.access & a::ABSTRACT != 0);
    Ok(remaining)
}

/// JLS §4.5.1. Keep the written wildcard in class-file signatures,
/// but compare an unbounded wildcard as `? extends Object` in parameter types.
pub(super) fn same_parameter(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Wildcard, Ty::Extends(t)) | (Ty::Extends(t), Ty::Wildcard) => {
            matches!(t.as_ref(), Ty::Class(name) if name == "java/lang/Object")
        }
        (Ty::Applied(x, left), Ty::Applied(y, right)) => x == y && same_parameters(left, right),
        (Ty::Inner(x, left), Ty::Inner(y, right)) => {
            x == y
                && same_parameter(&left.owner, &right.owner)
                && same_parameters(&left.arguments, &right.arguments)
        }
        (Ty::Array(x), Ty::Array(y))
        | (Ty::Extends(x), Ty::Extends(y))
        | (Ty::Super(x), Ty::Super(y)) => same_parameter(x, y),
        _ => a == b,
    }
}

pub(super) fn same_parameters(a: &[Ty], b: &[Ty]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_parameter(x, y))
}

fn erased_parameter(mut ty: &Ty) -> bool {
    while let Ty::Array(component) = ty {
        ty = component;
    }
    ty.kind() != Kind::Ref || matches!(ty, Ty::Class(_))
}

pub(super) fn erased_parameters(params: &[Ty]) -> bool {
    params.iter().all(erased_parameter)
}

/// The erased descriptor alone cannot distinguish `List<String>` from
/// `List<Integer>`. Raw subsignatures remain valid for migration (JLS §8.4.2).
fn compatible_parameters(child: &Inherited, parent: &Inherited) -> bool {
    if let Some(key) = &child.generic_key {
        return parent.generic_key.as_ref() == Some(key);
    }
    match (&child.specialized, &parent.specialized) {
        (Some((a, _)), Some((b, _))) => same_parameters(a, b) || erased_parameters(a),
        (Some((a, _)), None) => erased_parameters(a),
        _ => true,
    }
}

fn return_subtype(
    child: &Inherited,
    parent: &Inherited,
    symbols: &mut Symbols<'_>,
    at: Node<'_>,
) -> Result<bool> {
    if child.specialized.is_none()
        && parent.specialized.is_none()
        && child.member.descriptor == parent.member.descriptor
    {
        return Ok(true);
    }
    let result = |method: &Inherited| -> Result<Ty> {
        if let Some((_, ty)) = &method.specialized {
            Ok(ty.clone())
        } else {
            Ok(Ty::method(&method.member.descriptor, at)?.1)
        }
    };
    let (a, b) = (result(child)?, result(parent)?);
    // An override with a raw subsignature may return the erasure of
    // the parameterized declaration's result (JLS §8.4.5).
    if !compatible_parameters(parent, child) && a.signature() == b.descriptor() {
        return Ok(true);
    }
    Ok(a == b
        || (a.kind() == Kind::Ref && b.kind() == Kind::Ref && symbols.assignable(&a, &b, at)?))
}

impl Symbols<'_> {
    /// Two unrelated bounds can inherit the same declaration. Prefer
    /// the one that overrides it, e.g. by supplying a default method.
    pub(super) fn intersection_receiver(
        &mut self,
        left: &Ty,
        right: &Ty,
        name: &str,
        at: Node<'_>,
    ) -> Result<Ty> {
        let parents =
            Declaration::inherited(None, self, vec![left.clone(), right.clone()], false, at)?;
        let mut group = parents.iter().filter(|m| m.member.name == name);
        let mut best = group.next().at(at)?;
        for candidate in group {
            if best.dispatch_key() != candidate.dispatch_key() {
                return Err(crate::unsupported(
                    at,
                    "overload across intersection bounds",
                ));
            }
            if self.hierarchy(&candidate.owner, at, |c| c.name == best.owner)?
                || !return_subtype(best, candidate, self, at)?
            {
                best = candidate;
            }
        }
        Ok(
            if self.hierarchy(left.class_name().at(at)?, at, |c| c.name == best.owner)? {
                left.clone()
            } else {
                right.clone()
            },
        )
    }

    /// Resolve two independent upper bounds of a free result variable
    /// (§§18.3.1, 18.4). Class bounds must be comparable. Two paths to a
    /// generic interface must agree on its arguments. Unlike a source cast,
    /// this need not have a non-null inhabitant.
    pub(super) fn result_intersection(
        &mut self,
        target: &Ty,
        declared: &Ty,
        at: Node<'_>,
    ) -> Result<Ty> {
        if self.assignable(declared, target, at)? {
            return Ok(declared.clone());
        }
        if self.get(target.class_name().at(at)?, at)?.access & a::INTERFACE == 0
            && self.get(declared.class_name().at(at)?, at)?.access & a::INTERFACE == 0
        {
            return Err(error(
                at,
                format!("incompatible upper bounds {target} and {declared}"),
            ));
        }
        // Invocation lowering must cast the erased result to its target.
        let bounds = vec![target.clone(), declared.clone()];
        Declaration::inherited(None, self, bounds.clone(), false, at)?;
        Ok(self.intersection(bounds))
    }

    /// JLS §§4.9 and 9.8. Group methods by substituted source parameters.
    /// For a lambda, retain every erased descriptor of the abstract contract
    /// so callers through any superinterface can invoke the implementation.
    pub(super) fn intersection_contracts(
        &mut self,
        roots: Vec<Ty>,
        functional: bool,
        at: Node<'_>,
    ) -> Result<Vec<(String, Member)>> {
        let parents = Declaration::inherited(None, self, roots, functional, at)?;
        let mut groups = std::collections::BTreeMap::<_, Vec<_>>::new();
        for parent in &parents {
            groups
                .entry(parent.dispatch_key())
                .or_default()
                .push(parent);
        }
        let mut contracts = vec![];
        for group in groups.values() {
            if !functional && group.len() == 1 {
                continue;
            }
            let methods = check_inherited(group, "java/lang/Object", &mut vec![], self, at)?;
            if functional && !methods.is_empty() {
                if !contracts.is_empty() {
                    return Err(error(
                        at,
                        "multiple abstract methods in functional interface",
                    ));
                }
                contracts.extend(
                    methods
                        .into_iter()
                        .map(|m| (m.owner.clone(), m.member.clone())),
                );
            }
        }
        Ok(contracts)
    }
}

impl Declaration<'_> {
    fn extends_enclosing(&self, symbols: &Symbols<'_>) -> bool {
        std::iter::successors(symbols.nests.get(&self.name), |nest| {
            symbols.nests.get(&nest.owner)
        })
        .any(|nest| nest.owner == self.parent)
    }

    /// Walk instantiated supertypes once. A diamond must agree on the
    /// instantiation of each common ancestor, even a marker interface.
    fn inherited(
        declaration: Option<&Self>,
        symbols: &mut Symbols<'_>,
        mut queue: Vec<Ty>,
        functional: bool,
        at: Node<'_>,
    ) -> Result<Vec<Inherited>> {
        // A subclass nested in its superclass can need a bridge for
        // Object.clone even if it declares no methods of its own.
        let mut retain_object = declaration.is_none_or(|d| {
            !symbols.source[&d.name].interfaces.is_empty() || d.extends_enclosing(symbols)
        });
        let mut exposed = false;
        let mut seen = HashMap::new();
        let mut inherited = Vec::new();
        let mut budget = 4096_usize;
        // Types.membersClosure prepends each interface's scope. When
        // several abstracts tie, mergeAbstracts takes the first in this
        // order, which determines the erased SAM and its bridges. Walk
        // right to left at every level, before deduplicating diamonds.
        if !functional {
            queue.reverse();
        }
        while let Some(ty) = queue.pop() {
            let name = ty.class_name().at(at)?.to_owned();
            if declaration.is_some_and(|d| name == d.name) {
                return Err(error(at, format!("cyclic inheritance involving {name}")));
            }
            if let Some(previous) = seen.get(&name) {
                if !same_parameter(previous, &ty) {
                    return Err(error(
                        at,
                        format!("cannot inherit both {previous} and {ty}"),
                    ));
                }
                continue;
            }
            let start = queue.len();
            symbols.direct_supertypes(&ty, &mut queue, &mut budget, at)?;
            if !functional {
                queue[start..].reverse();
            }
            seen.insert(name.clone(), ty);
            let parent = symbols.get(&name, at)?;
            // A superclass can introduce an interface whose abstract
            // methods are implemented by Object, e.g. Collection.equals.
            retain_object |= !parent.interfaces.is_empty();
            // The superclass chain is visited nearest first. A public
            // ancestor already exposes more distant public implementations
            // through its own visibility bridges.
            exposed |= parent.access & (a::PUBLIC | a::INTERFACE) == a::PUBLIC;
            let mut hidden = Vec::new();
            for (index, m) in parent.methods.iter().enumerate() {
                if m.name.starts_with('<')
                    || m.access & a::PRIVATE != 0
                    // Interfaces inherit only public Object methods (§9.2).
                    // In particular, Object.clone() is protected.
                    || (declaration.is_none_or(|d| d.header.flags & a::INTERFACE != 0)
                        && name == "java/lang/Object" && m.access & a::PUBLIC == 0)
                    || (parent.access & a::INTERFACE != 0
                        && m.access & (a::BRIDGE | a::STATIC) != 0)
                {
                    continue;
                }
                if visibility(m.access) == 1
                    && declaration.is_none_or(|d| package(&name) != d.unit.package)
                {
                    if m.access & a::ABSTRACT != 0
                        && declaration.is_some_and(|d| d.header.flags & a::ABSTRACT == 0)
                    {
                        hidden.push(m.clone());
                    }
                    continue;
                }
                if m.access & a::ABSTRACT != 0
                    || name != "java/lang/Object"
                    || retain_object
                    || declaration.is_some_and(|d| {
                        d.methods.iter().any(|method| method.member.name == m.name)
                    })
                {
                    inherited.push((
                        name.clone(),
                        index,
                        parent.access & a::INTERFACE != 0,
                        exposed,
                        m.clone(),
                    ));
                }
            }
            for method in hidden {
                check_hidden_abstract(declaration.at(at)?, &name, &method, &seen, symbols, at)?;
            }
        }
        inherited
            .into_iter()
            .map(|(owner, index, interface, exposed, member)| {
                let mut specialized = None;
                let mut generic_key = None;
                if let Some(sig) = &member.signature {
                    if sig.starts_with('(') {
                        specialized = Some(symbols.member_signature(&seen[&owner], &member, at)?);
                    } else if sig.starts_with('<')
                        && !symbols.raw_receiver(&owner, seen[&owner].arguments(), at)?
                    {
                        generic_key = Some(symbols.method_key(&seen[&owner], sig, at)?);
                    }
                }
                Ok(Inherited {
                    owner,
                    index,
                    interface,
                    exposed,
                    member,
                    specialized,
                    generic_key,
                })
            })
            .collect()
    }

    /// A type variable with multiple bounds inherits the methods of the
    /// intersection as if declared by a single abstract type (JLS §4.4).
    fn check_bounds(&self, node: Node<'_>, symbols: &mut Symbols<'_>) -> Result<()> {
        for parameter in generics::parameters(node)
            .and_then(j::TypeParameterList::parameters)
            .into_iter()
            .flat_map(j::TypeParameterSeparatedList::elements)
            .filter_map(item)
        {
            let Some(list) = parameter.bounds() else {
                continue;
            };
            if !matches!(list.bounds(), Some(j::TypeBound::IntersectionType(_))) {
                continue;
            }
            let at = parameter.syntax();
            let mut roots = generics::bounds(list)?
                .into_iter()
                .map(|bound| symbols.ty(self.unit, bound))
                .collect::<Result<Vec<_>>>()?;
            symbols.capture_arguments(&mut roots, at)?;
            symbols.intersection_contracts(roots, false, at)?;
        }
        Ok(())
    }

    /// Substitution may collapse distinct overloads into a single inherited
    /// signature (JLS §8.4.8.4). A declared override resolves the conflict.
    fn check_specializations(
        &self,
        parents: &[Inherited],
        symbols: &mut Symbols<'_>,
        at: Node<'_>,
    ) -> Result<()> {
        if !parents
            .iter()
            .any(|p| !p.interface && p.specialized.is_some())
        {
            return Ok(());
        }
        let mut instantiated = HashMap::new();
        'parents: for parent in parents
            .iter()
            .filter(|p| !p.interface && p.member.access & a::BRIDGE == 0)
        {
            let (name, desc) = key(&parent.member);
            let params = if let Some((params, _)) = &parent.specialized {
                let mut signature = String::from("(");
                signature.extend(params.iter().map(Ty::signature));
                Cow::Owned(signature)
            } else {
                Cow::Borrowed(desc)
            };
            let Some(other) = instantiated.insert((name, params), parent) else {
                continue;
            };
            if (name, desc) == key(&other.member) {
                continue;
            }
            for m in &self.methods {
                if parent.subsignature(&self.name, m, symbols)?
                    && other.subsignature(&self.name, m, symbols)?
                {
                    continue 'parents;
                }
            }
            if parent.owner != other.owner {
                // The nearer declaration may already have overridden this
                // method before substitution in the current class.
                let declaring = if !symbols.source.contains_key(&other.owner)
                    && symbols.raw_receiver(&other.owner, &[], at)?
                {
                    symbols.generic_declaration(&other.owner, at)?
                } else {
                    symbols.implicit_type(&other.owner)
                };
                let ty = symbols.supertype(&declaring, &parent.owner, at)?.at(at)?;
                if parent
                    .member
                    .signature
                    .as_ref()
                    .is_some_and(|s| s.starts_with('('))
                {
                    let (params, _) = symbols.member_signature(&ty, &parent.member, at)?;
                    let (overriding, _) =
                        symbols.member_signature(&declaring, &other.member, at)?;
                    if same_parameters(&overriding, &params)
                        || (erased_parameters(&overriding)
                            && overriding
                                .iter()
                                .map(Ty::descriptor)
                                .eq(params.iter().map(Ty::descriptor)))
                    {
                        continue;
                    }
                }
            }
            let compatible = match (
                parent.member.access & a::ABSTRACT != 0,
                other.member.access & a::ABSTRACT != 0,
            ) {
                (false, false) => false,
                (false, true) => return_subtype(parent, other, symbols, at)?,
                (true, false) => return_subtype(other, parent, symbols, at)?,
                (true, true) => {
                    return_subtype(other, parent, symbols, at)?
                        || return_subtype(parent, other, symbols, at)?
                }
            };
            if !compatible {
                return Err(error(
                    at,
                    "inherited overloads have the same signature after substitution",
                ));
            }
        }
        Ok(())
    }

    /// Types.firstUnimplementedAbstract starts with the class's own
    /// scope, in reverse entry order, before visiting its supertypes.
    pub(super) fn check_abstract_members(&self, symbols: &mut Symbols<'_>) {
        if self.header.flags & a::ABSTRACT != 0 {
            return;
        }
        let Some(method) = self
            .methods
            .iter()
            .rev()
            .find(|m| m.member.access & (a::ABSTRACT | a::PRIVATE) == a::ABSTRACT)
        else {
            return;
        };
        let (name, owner) = crate::diagnostic::symbol::member_symbol(
            &self.name,
            &method.member,
            self.header.node,
            symbols,
        );
        let error = missing_method(self, owner.clone(), name, owner);
        symbols.log.at(self.unit.source, error);
    }

    pub(super) fn validate(&mut self, symbols: &mut Symbols<'_>) -> Result<()> {
        let at = self.header.node;
        let class = &symbols.source[&self.name];
        let concrete = class.access & a::ABSTRACT == 0;
        // Only the implicit superclasses of enum and record declarations
        // may name these two platform types (JLS §8.1.4).
        if self.parent == crate::enums::ENUM && class.access & a::ENUM == 0 {
            return Err(error(at, "only an enum can extend java.lang.Enum"));
        }
        if self.parent == crate::records::RECORD && class.record_components.is_none() {
            return Err(error(at, "only a record can extend java.lang.Record"));
        }
        if (symbols.type_parameters.contains_key(&self.name)
            || symbols.implicit_owner(&self.name).is_some())
            && symbols.hierarchy(&self.parent, at, |c| c.name == "java/lang/Throwable")?
        {
            return Err(error(at, "a generic class cannot extend Throwable"));
        }
        self.check_bounds(at, symbols)?;
        let receiver = symbols.implicit_type(&self.name);
        let mut roots = vec![];
        symbols.direct_supertypes(&receiver, &mut roots, &mut 4096, at)?;
        let parents = Self::inherited(Some(self), symbols, roots, false, at)?;
        self.check_specializations(&parents, symbols, at)?;
        self.check_overrides(&parents, concrete, symbols)?;
        self.order_bridges(symbols, &parents);
        for m in &self.methods {
            for exception in &m.member.exceptions {
                if !symbols.assignable(
                    &Ty::Class(exception.clone()),
                    &Ty::Class("java/lang/Throwable".into()),
                    m.node,
                )? {
                    return Err(error(m.node, "throws requires a Throwable type"));
                }
            }
        }
        Ok(())
    }

    fn bridge_clash(
        &self,
        inherited: &Member,
        method: &crate::declarations::Method<'_>,
        parents: &[Inherited],
        symbols: &mut Symbols<'_>,
    ) -> Result<bool> {
        if self
            .methods
            .iter()
            .any(|other| key(&other.member) == key(inherited))
        {
            return Ok(true);
        }
        for parent in parents {
            // A binary superclass may already forward the erased signature
            // via a compiler-generated bridge.
            if !parent.interface
                && parent.member.access & a::BRIDGE == 0
                && key(&parent.member) == key(inherited)
                && !parent.subsignature(&self.name, method, symbols)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn check_overrides(
        &mut self,
        parents: &[Inherited],
        concrete: bool,
        symbols: &mut Symbols<'_>,
    ) -> Result<()> {
        let diamond = self.anonymous.as_ref().is_some_and(|a| a.diamond);
        let mut implemented = HashSet::new();
        for m in &self.methods {
            if m.member.name.starts_with('<') {
                continue;
            }
            if m.generic_key.is_some() {
                self.check_bounds(m.node, symbols)?;
            }
            let mut overrides = false;
            let mut class_implementation = false;
            for parent in parents
                .iter()
                .filter(|p| p.member.name == m.member.name && p.member.access & a::BRIDGE == 0)
            {
                let inherited = &parent.member;
                if !parent.subsignature(&self.name, m, symbols)? {
                    if key(inherited) == key(&m.member) {
                        let clash = parent.clash(&self.name, m, symbols);
                        self.attr_errors.push(clash);
                    }
                    continue;
                }
                check_override(inherited, &m.member, symbols, m.node)?;
                // A direct declaration, even an abstract one, supersedes
                // the corresponding inherited declarations (JLS §9.4.1).
                if m.member.access & a::STATIC == 0
                    && (!concrete || m.member.access & a::ABSTRACT == 0)
                {
                    implemented.insert(key(inherited));
                }
                if inherited.descriptor != m.member.descriptor
                    && inherited.access & a::STATIC == 0
                    && key(inherited) != key(&m.member)
                    && self.bridge_clash(inherited, m, parents, symbols)?
                {
                    return Err(error(
                        m.node,
                        "override clashes with another method after erasure",
                    ));
                }
                parent.check_result(m, symbols, &mut self.bridges)?;
                if let Some(lint) =
                    parent.override_lint(m, &self.name, class_implementation, symbols)?
                {
                    self.override_lints.push(lint);
                }
                class_implementation |= !parent.interface;
                overrides = true;
            }
            // Anonymous diamond treats every non-private method as if
            // it carried @Override (JLS §15.9.5).
            if (!overrides || m.member.access & a::STATIC != 0)
                // An explicitly declared record accessor may carry @Override
                // without a supertype declaring it (JLS §9.6.4.4).
                && !(m.member.descriptor.starts_with("()")
                    && symbols.source[&self.name].record_components.as_ref().is_some_and(|components| {
                        components.iter().any(|c| c.name == m.member.name)
                    }))
            {
                if let Some(annotation) = override_annotation(m.node) {
                    let issue = crate::unique::Clash::Override {
                        order: crate::diagnostic::lint::use_position(m.node),
                        is_static: m.member.access & a::STATIC != 0,
                    };
                    self.attr_errors.push(
                        error(annotation, "method does not override a supertype method")
                            .with_detail(crate::diagnostic::Detail::Clash(issue)),
                    );
                } else if diamond && m.member.access & a::PRIVATE == 0 {
                    return Err(error(m.node, "method does not override a supertype method"));
                }
            }
            if m.member.access & (a::ABSTRACT | a::STATIC) == 0 {
                implemented.insert(key(&m.member));
            }
        }
        let mut unresolved: std::collections::BTreeMap<_, Vec<&Inherited>> =
            std::collections::BTreeMap::new();
        for inherited in parents {
            let method = &inherited.member;
            if !implemented.contains(&key(method)) {
                unresolved
                    .entry(inherited.dispatch_key())
                    .or_default()
                    .push(inherited);
            }
        }
        for group in unresolved.values() {
            self.check_inherited_group(group, parents, concrete, symbols)?;
        }
        Ok(())
    }

    fn check_inherited_group(
        &mut self,
        group: &[&Inherited],
        parents: &[Inherited],
        concrete: bool,
        symbols: &mut Symbols<'_>,
    ) -> Result<()> {
        let at = self.header.node;
        if !check_inherited(group, &self.parent, &mut self.bridges, symbols, at)?.is_empty()
            && concrete
        {
            self.require_implementation(group, parents, symbols)?;
        }
        // A class nested in its own superclass is lowered before the
        // enclosing class's bridges. Like javac, give it direct forwarders
        // for the erased contracts of the enclosing override (§13.1).
        if group.len() > 1
            && let Some(implementation) = group.iter().find(|m| !m.interface)
            && implementation.owner == self.parent
            && implementation.member.access & a::STATIC == 0
            && self.extends_enclosing(symbols)
        {
            for contract in group {
                let m = &contract.member;
                if contract.owner != self.parent
                    && m.access & (a::STATIC | a::BRIDGE) == 0
                    && m.descriptor != implementation.member.descriptor
                    && !self
                        .bridges
                        .iter()
                        .any(|b| b.name == m.name && b.erased == m.descriptor)
                {
                    self.bridges.push(implementation.forward(m, symbols, at)?);
                }
            }
        }
        if self.header.source_flags & a::PUBLIC != 0
            && self.header.flags & a::INTERFACE == 0
            && let Some(inherited) = group.iter().find(|m| !m.interface)
            && let Some(bridge) = inherited.visibility_bridge(symbols, at)?
        {
            self.bridges.push(bridge);
        }
        Ok(())
    }

    /// A raw superclass inherits erased contracts (§4.8), but still
    /// supplies the bridges generated by its generic declaration. Recover
    /// that declaration's substitution before reporting a missing method.
    /// The superclass can appear later in this batch and have no code yet.
    fn inherits_raw_bridge(
        &mut self,
        group: &[&Inherited],
        parents: &[Inherited],
        symbols: &mut Symbols<'_>,
    ) -> Result<bool> {
        let at = self.header.node;
        let [contract] = group else { return Ok(false) };
        if !contract.interface || contract.member.signature.is_none() {
            return Ok(false);
        }
        let receiver = symbols.implicit_type(&self.name);
        let inherited = symbols.supertype_arguments(&receiver, &self.parent, at)?;
        if !symbols.raw_receiver(&self.parent, &inherited, at)? {
            return Ok(false);
        }
        let parent = symbols.implicit_type(&self.parent);
        let Some(ty) = symbols.supertype(&parent, &contract.owner, at)? else {
            return Ok(false);
        };
        if ty.arguments().is_empty() {
            return Ok(false);
        }
        let (params, _) = symbols.member_signature(&ty, &contract.member, at)?;
        let mut descriptor = String::from("(");
        descriptor.extend(params.iter().map(Ty::descriptor));
        let Some(implementation) = parents.iter().find(|m| {
            m.owner == self.parent
                && key(&m.member) == (&contract.member.name, &descriptor)
                && m.member.access & (a::STATIC | a::ABSTRACT | a::PUBLIC) == a::PUBLIC
        }) else {
            return Ok(false);
        };
        if self.extends_enclosing(symbols) {
            self.bridges
                .push(implementation.forward(&contract.member, symbols, at)?);
        }
        Ok(true)
    }

    fn require_implementation(
        &mut self,
        group: &[&Inherited],
        parents: &[Inherited],
        symbols: &mut Symbols<'_>,
    ) -> Result<()> {
        if self.inherits_raw_bridge(group, parents, symbols)? {
            return Ok(());
        }
        let method = &group[0].member;
        let at = self.header.node;
        // Each constant of a sealed enum can implement the contract
        // separately. Its anonymous class is validated at the allocation.
        let class = symbols.source.get_mut(&self.name).at(at)?;
        if self.header.flags & a::ENUM == 0 || class.permitted_subclasses.is_empty() {
            let erased;
            let params = if let Some((params, _)) = &group[0].specialized {
                params
            } else {
                erased = Ty::method(&method.descriptor, at)?.0;
                &erased
            };
            return Err(missing_implementation(
                self,
                &group[0].owner,
                method,
                params,
            ));
        }
        self.header.flags |= a::ABSTRACT;
        class.access |= a::ABSTRACT;
        Ok(())
    }

    /// Check.checkCyclicConstructors walks callers in declaration order.
    /// TreeInfo.diagnosticPositionFor locates the first call to the symbol
    /// where the walk re-enters the current chain.
    pub(super) fn validate_constructors(&self, symbols: &mut Symbols<'_>) {
        let mut edges = HashMap::new();
        let mut first_call = HashMap::new();
        let mut callers = Vec::new();
        for method in &self.methods {
            if let Some((target, position)) = method.delegates_to.get() {
                let caller = method.member.descriptor.as_str();
                callers.push(caller);
                edges.insert(caller, target.as_str());
                first_call.entry(target.as_str()).or_insert(*position);
            }
        }
        for mut next in callers {
            let mut chain = HashSet::new();
            while let Some(target) = edges.remove(next) {
                chain.insert(next);
                next = target;
            }
            if chain.contains(next) {
                let mut failure = error(self.header.node, "recursive constructor invocation")
                    .with_detail(crate::diagnostic::Detail::RecursiveConstructor);
                failure.offset = first_call[next];
                symbols.log.at(self.unit.source, failure);
            }
        }
    }
}

/// JVM dispatch includes the return descriptor. A caller compiled against a
/// supertype must still find the narrowing override (JLS §13.1).
pub(super) struct Bridge {
    metadata: Option<Arc<MethodMetadata>>,
    name: String,
    erased: String,
    target: String,
    super_owner: Option<String>,
    exceptions: Vec<String>,
    params: Vec<(Ty, Option<String>)>,
    result: Kind,
    result_cast: Option<String>,
    access: u16,
}

/// A bridge copies declaration, parameter and type annotations from the
/// implementation, even if that method belongs to a different source unit.
/// Resolve only bridge targets, once per implementation, after constant
/// evaluation and before workers lower the declaring classes independently.
pub(super) fn bridge_metadata(
    classes: &mut [Declaration<'_>],
    enclosing: Option<&Declaration<'_>>,
    symbols: &mut Symbols<'_>,
) -> std::result::Result<(), crate::Diagnostic> {
    let mut targets = HashMap::new();
    for (i, class) in classes.iter().enumerate() {
        for (j, bridge) in class.bridges.iter().enumerate() {
            let owner = bridge.super_owner.as_ref().unwrap_or(&class.name);
            targets
                .entry(owner)
                .or_insert_with(HashMap::new)
                .entry((&bridge.name, &bridge.target))
                .or_insert_with(Vec::new)
                .push((i, j));
        }
    }
    let mut resolved = Vec::new();
    // An anonymous or local class extending its enclosing class is
    // entered during lowering. Its enclosing bridges have been resolved.
    if let Some(owner) = enclosing
        && let Some(mut methods) = targets.remove(&owner.name)
    {
        for bridge in &owner.bridges {
            if bridge.super_owner.is_none()
                && let Some(metadata) = &bridge.metadata
                && let Some(bridges) = methods.remove(&(&bridge.name, &bridge.target))
            {
                resolved.push((bridges, Arc::clone(metadata)));
            }
        }
    }
    for class in classes.iter() {
        if targets.is_empty() {
            break;
        }
        let Some(mut methods) = targets.remove(&class.name) else {
            continue;
        };
        let mut record = None;
        for method in &class.methods {
            let m = &method.member;
            let Some(bridges) = methods.remove(&(&m.name, &m.descriptor)) else {
                continue;
            };
            let mut metadata = MethodMetadata::default();
            if matches!(method.body, crate::declarations::Implementation::Record) {
                let attrs = match &mut record {
                    Some(attrs) => attrs,
                    None => record.insert(
                        crate::annotations::prepare(class, symbols)
                            .map_err(|e| class.unit.source.diagnostic(e))?,
                    ),
                };
                attrs.record_method(class.unit, method, &mut metadata);
            } else if class.unit.lexical.annotated.contains(&method.node.id()) {
                let attrs = crate::annotations::method(class, method, symbols)
                    .map_err(|e| class.unit.source.diagnostic(e))?;
                metadata.annotations = attrs.annotations;
                metadata.parameters = attrs.parameters;
            } else if !method.params.iter().any(|(_, _, is_final)| *is_final) {
                continue;
            }
            // The Deprecated attribute and Signature belong to the source
            // declaration. The @Deprecated annotation itself is copied.
            metadata.annotations.deprecated = false;
            metadata.method_parameters = method
                .params
                .iter()
                .map(|(_, _, is_final)| (None, a::SYNTHETIC | if *is_final { a::FINAL } else { 0 }))
                .collect();
            resolved.push((bridges, Arc::new(metadata)));
        }
    }
    for (bridges, metadata) in resolved {
        for (i, j) in bridges {
            classes[i].bridges[j].metadata = Some(Arc::clone(&metadata));
        }
    }
    Ok(())
}

impl Declaration<'_> {
    /// TransTypes.addBridges visits each superclass and its interfaces
    /// before moving up the superclass chain, then the direct interfaces.
    /// Scope iteration is in reverse declaration order. A shared ancestor
    /// can only supply a bridge on the first path that reaches it.
    fn order_bridges(&mut self, symbols: &Symbols<'_>, parents: &[Inherited]) {
        if self.bridges.is_empty() {
            return;
        }
        // Even a single bridge can have multiple contracts with different
        // throws clauses. Only then does traversal order affect it.
        if let [bridge] = self.bridges.as_slice()
            && !parents.iter().any(|p| {
                p.member.name == bridge.name
                    && p.member.descriptor == bridge.erased
                    && p.member.exceptions != bridge.exceptions
            })
        {
            return;
        }
        let mut positions = vec![usize::MAX; self.bridges.len()];
        let mut pending: HashMap<_, _> = self
            .bridges
            .iter_mut()
            .zip(&mut positions)
            .map(|(b, position)| {
                // A visibility bridge belongs to the declaring superclass.
                // An interface can repeat its signature earlier in the walk.
                let owner = b.super_owner.as_ref().filter(|_| b.erased == b.target);
                (
                    (b.name.as_str(), b.erased.as_str()),
                    (owner, position, &mut b.exceptions),
                )
            })
            .collect();
        let mut next = 0;
        let mut seen = HashSet::new();
        let mut stack: Vec<_> = symbols.source[&self.name].interfaces.iter().rev().collect();
        stack.push(&self.parent);
        while let Some(name) = stack.pop() {
            if !seen.insert(name) {
                continue;
            }
            // inherited() has already resolved these declarations.
            let Some(class) = symbols
                .source
                .get(name)
                .or_else(|| symbols.path.cached(name))
            else {
                continue;
            };
            for m in class.methods.iter().rev() {
                if m.access & (a::PRIVATE | a::STATIC | a::SYNTHETIC) != 0
                    || (visibility(m.access) == 1 && package(name) != self.unit.package)
                {
                    continue;
                }
                let key = (m.name.as_str(), m.descriptor.as_str());
                let Some((owner, position, exceptions)) = pending.get_mut(&key) else {
                    continue;
                };
                if owner.is_some_and(|o| o != name) || **position != usize::MAX {
                    continue;
                }
                **position = next;
                exceptions.clone_from(&m.exceptions);
                next += 1;
            }
            if next == pending.len() {
                break;
            }
            if class.access & a::INTERFACE == 0 {
                stack.extend(&class.super_name);
            }
            stack.extend(class.interfaces.iter().rev());
        }
        // Keep any unmatched synthetic contracts in validation order.
        for pos in &mut positions {
            if *pos == usize::MAX {
                *pos = next;
                next += 1;
            }
        }
        for i in 0..positions.len() {
            while positions[i] != i {
                let j = positions[i];
                positions.swap(i, j);
                self.bridges.swap(i, j);
            }
        }
    }

    pub(super) fn emit_bridges(&self, out: &mut Class) {
        if self.bridges.is_empty() {
            return;
        }
        // Gen starts the method at the class declaration, including its
        // modifiers. For anonymous declarations this is the opening brace.
        let header = self.header;
        let at = if header.name.is_empty() {
            header.members.parent().unwrap_or(header.node)
        } else {
            header.node
        };
        let lines = &self.unit.lexical.lines;
        let line = u16::try_from(lines.line_col(at.text_range().start()).line + 1).ok();
        for bridge in &self.bridges {
            bridge.emit(self, line, out);
        }
    }
}

impl Bridge {
    // TransTypes.addBridge coerces both ends using erased descriptors.
    // A covariant result (String returned as CharSequence) needs no cast.
    // A specialized inherited result (Object returned as String) does.
    fn new(
        contract: &Member,
        implementation: &Member,
        super_owner: Option<String>,
        symbols: &mut Symbols<'_>,
        at: Node<'_>,
    ) -> Result<Self> {
        let (params, result) = Ty::method(&contract.descriptor, at)?;
        let (targets, actual) = Ty::method(&implementation.descriptor, at)?;
        let mut cast = |from: &Ty, to: &Ty| -> Result<Option<String>> {
            if to.kind() != Kind::Ref || symbols.assignable(from, to, at)? {
                return Ok(None);
            }
            Ok(Some(
                to.class_name()
                    .map_or_else(|| to.descriptor(), str::to_owned),
            ))
        };
        let params = params
            .into_iter()
            .zip(targets)
            .map(|(ty, target)| {
                let check = cast(&ty, &target)?;
                Ok((ty, check))
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            metadata: None,
            name: implementation.name.clone(),
            target: implementation.descriptor.clone(),
            erased: contract.descriptor.clone(),
            params,
            result: result.kind(),
            result_cast: cast(&actual, &result)?,
            super_owner,
            access: implementation.access & (a::PUBLIC | a::PROTECTED),
            exceptions: contract.exceptions.clone(),
        })
    }

    fn emit(&self, class: &Declaration<'_>, line: Option<u16>, out: &mut Class) {
        let mut code = Code::new();
        if let Some(line) = line {
            code.line(line);
        }
        code.load(Kind::Ref, 0);
        let mut slot = 1;
        for (param, cast) in &self.params {
            code.load(param.kind(), slot);
            if let Some(name) = cast {
                code.checkcast(name);
            }
            slot += 1 + u16::from(param.wide());
        }
        // Gen.binaryQualifier uses the direct superclass for super.impl(),
        // except for methods declared by Object (JLS §13.1).
        let (dispatch, owner) = match self.super_owner.as_deref() {
            Some(owner @ "java/lang/Object") => (Invoke::Special, owner),
            Some(_) => (Invoke::Special, class.parent.as_str()),
            None if class.header.flags & a::INTERFACE != 0 => {
                (Invoke::Interface, class.name.as_str())
            }
            None => (Invoke::Virtual, class.name.as_str()),
        };
        code.invoke(dispatch, owner, &self.name, &self.target);
        if let Some(name) = &self.result_cast {
            code.checkcast(name);
        }
        code.return_value(self.result);
        let metadata = self
            .metadata
            .as_deref()
            .cloned()
            .unwrap_or_else(|| MethodMetadata {
                method_parameters: vec![(None, a::SYNTHETIC); self.params.len()],
                ..MethodMetadata::default()
            });
        out.method_with_metadata(
            self.access | a::BRIDGE | a::SYNTHETIC,
            &self.name,
            &self.erased,
            Some(code),
            &self.exceptions,
            metadata,
        );
    }
}
