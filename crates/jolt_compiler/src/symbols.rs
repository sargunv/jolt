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

//! Resolve source and binary declarations through the same JVM symbols.
mod casts;

use crate::{
    Node, Required, Result,
    declarations::Unit,
    error,
    expression::Receiver,
    feature, item,
    types::{InferenceScope, Ty},
    unsupported,
};
use hashbrown::{HashMap as NameMap, hash_map::EntryRef};
use jolt_classfile::{Kind, access};
use jolt_classpath::{Class, ClassPath, Member};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::{HashMap, HashSet, VecDeque};

/// Workers borrow completed declarations. Only writes need local storage.
/// Member entry and validation publish changes at the end of each phase.
/// Generated names during lowering stay private to the worker.
pub(super) struct Table<'a, T> {
    shared: Option<&'a NameMap<String, T>>,
    local: NameMap<String, T>,
}

impl<T> Table<'_, T> {
    fn new() -> Self {
        Self {
            shared: None,
            local: NameMap::new(),
        }
    }

    fn worker(&self) -> Table<'_, T> {
        debug_assert!(self.shared.is_none());
        Table {
            shared: Some(&self.local),
            local: NameMap::new(),
        }
    }

    pub(super) fn get(&self, name: &str) -> Option<&T> {
        self.local.get(name).or_else(|| self.shared?.get(name))
    }

    pub(super) fn contains_key(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    pub(super) fn insert(&mut self, name: String, value: T) {
        self.local.insert(name, value);
    }
}

impl<T: Clone> Table<'_, T> {
    pub(super) fn get_mut(&mut self, name: &str) -> Option<&mut T> {
        Some(match self.local.entry_ref(name) {
            EntryRef::Occupied(entry) => entry.into_mut(),
            EntryRef::Vacant(entry) => entry.insert(self.shared?.get(name)?.clone()),
        })
    }
}

impl<T> std::ops::Index<&str> for Table<'_, T> {
    type Output = T;
    fn index(&self, name: &str) -> &T {
        self.get(name).expect("entered symbol")
    }
}

pub(super) struct Symbols<'a> {
    /// Readable descriptors for module imports in a named compilation.
    pub readable: Option<&'a crate::modules::Readable>,
    /// Shared by methods compiled recursively for lambdas and anonymous classes.
    pub body_depth: usize,
    pub capture_flow: crate::capture::CaptureFlow,
    pub log: crate::Diagnostics,
    pub type_uses: Vec<(String, jolt_syntax::NodeId)>,
    pub body_type_uses: Option<Vec<(String, jolt_syntax::NodeId)>>,
    // Check.validate reports an invalid type selection in Attr even when
    // MemberEnter could resolve the declaration's type successfully.
    pub pending_type_error: Option<crate::Error>,
    pub pending_bounds: Option<Vec<(jolt_syntax::NodeId, Ty)>>,
    pub headers: Headers,
    pub source: Table<'a, Class>,
    /// Formal types of generic source classes, including the resolved erasure
    /// of dependent bounds such as U extends T where T extends Number.
    pub type_parameters: Table<'a, Vec<Ty>>,
    pub generated: Vec<crate::declarations::Generated>,
    /// `Attr.makeNullCheck` uses the context `TreeMaker` shared with Gen.
    pub maker_position: jolt_syntax::TextSize,
    pub pruned_trees: HashMap<String, crate::constants::Pruned>,
    pub outer_cache: crate::outer_cache::OuterCache,
    pub local_types: crate::local::LocalTypes,
    pub nests: Table<'a, crate::inner::Nest>,
    pub accessors: crate::inner::Accessors,
    /// Local and anonymous classes can use variables from the enclosing class
    /// or method that are absent from their own type parameter list.
    pub local_scopes: HashMap<String, crate::generics::LocalScope>,
    pub captures: crate::generics::Captures,
    next_scope: usize,
    pub method_types: Table<'a, std::sync::Arc<crate::generics::MethodType>>,
    pub path: &'a mut ClassPath,
}

/// Capture conversion applies at the use of a parameterized type.
/// Unchecked conversion is an independent permission for raw types.
#[derive(Clone, Copy)]
struct Subtyping {
    capture: bool,
    unchecked: bool,
}

impl Subtyping {
    const STRICT: Self = Self {
        capture: true,
        unchecked: false,
    };
    const NO_CAPTURE: Self = Self {
        capture: false,
        ..Self::STRICT
    };
    const ASSIGNMENT: Self = Self {
        unchecked: true,
        ..Self::STRICT
    };
}

/// Only populated during supertype resolution. Member types are entered
/// immediately, but looking past them requires the owner's inheritance edges.
#[derive(Default)]
pub(super) struct Headers {
    pub pending: HashMap<String, HeaderState>,
    pub dependency: Option<(HeaderState, Option<String>)>,
}

#[derive(Clone, Copy)]
pub(super) enum HeaderState {
    Waiting(usize),
    Active { index: usize, check: usize },
}

impl Headers {
    fn require(&mut self, owner: &str, selected: Option<&str>, at: Node<'_>) -> Result<()> {
        // A superclass or superinterface depends on its qualifying
        // type too (JLS §8.1.4). Type arguments and bounds do not.
        if let Some(&state) = self.pending.get(owner)
            && (selected.is_some() || matches!(state, HeaderState::Waiting(_)))
        {
            self.dependency = Some((state, selected.map(str::to_owned)));
            return Err(unsupported(at, "too many forward member-type dependencies"));
        }
        Ok(())
    }
}

pub(super) struct Changes {
    log: crate::Diagnostics,
    classes: NameMap<String, Class>,
    nests: NameMap<String, crate::inner::Nest>,
}

impl<'a> Symbols<'a> {
    pub(super) fn new(
        path: &'a mut ClassPath,
        readable: Option<&'a crate::modules::Readable>,
    ) -> Self {
        Self {
            readable,
            body_depth: 0,
            capture_flow: crate::capture::CaptureFlow::default(),
            log: crate::Diagnostics::default(),
            type_uses: Vec::new(),
            body_type_uses: None,
            pending_type_error: None,
            pending_bounds: None,
            headers: Headers::default(),
            path,
            nests: Table::new(),
            accessors: crate::inner::Accessors::default(),
            local_scopes: HashMap::new(),
            local_types: crate::local::LocalTypes::default(),
            captures: crate::generics::Captures::default(),
            next_scope: 0,
            method_types: Table::new(),
            generated: Vec::new(),
            maker_position: jolt_syntax::TextSize::default(),
            pruned_trees: HashMap::new(),
            outer_cache: crate::outer_cache::OuterCache::default(),
            source: Table::new(),
            type_parameters: Table::new(),
        }
    }
}

impl Symbols<'_> {
    /// Inference variables and their substitutions are private to a worker.
    pub(super) fn fresh_scope(&mut self) -> InferenceScope {
        let id = self.next_scope;
        self.next_scope += 1;
        InferenceScope(id)
    }

    pub(super) fn worker<'a>(&'a self, path: &'a mut ClassPath) -> Symbols<'a> {
        Symbols {
            pending_bounds: self.pending_bounds.as_ref().map(|_| Vec::new()),
            nests: self.nests.worker(),
            source: self.source.worker(),
            type_parameters: self.type_parameters.worker(),
            method_types: self.method_types.worker(),
            ..Symbols::new(path, self.readable)
        }
    }

    pub(super) fn changes(self) -> Changes {
        debug_assert!(self.type_parameters.local.is_empty());
        Changes {
            log: self.log,
            classes: self.source.local,
            nests: self.nests.local,
        }
    }

    pub(super) fn apply(&mut self, changes: Changes) {
        self.log.append(changes.log);
        // Replace existing headers without reserving space for new entries.
        for (name, class) in changes.classes {
            self.source.insert(name, class);
        }
        for (name, nest) in changes.nests {
            self.nests.insert(name, nest);
        }
    }

    /// Generated binary names do not enter the source scope of later
    /// top-level classes, even when those classes share the same worker.
    pub(super) fn finish_nest(
        &mut self,
        host: &crate::Declaration<'_>,
        files: &mut Vec<crate::ClassFile>,
    ) {
        let mut generated = std::mem::take(&mut self.generated);
        for file in generated.drain(..) {
            if self.log.has_errors() {
                break;
            }
            match file.write(host, self) {
                Ok(file) => files.push(file),
                Err(err) => self.log.at(host.unit.source, err),
            }
        }
        // InnerClasses can refer to siblings emitted earlier in this nest.
        for name in self.local_types.entries.keys() {
            self.type_parameters.local.remove(name);
            self.source.local.remove(name);
            self.nests.local.remove(name);
            self.local_scopes.remove(name);
        }
        self.generated = generated;
        self.maker_position = jolt_syntax::TextSize::default();
        self.accessors = crate::inner::Accessors::default();
        self.captures = crate::generics::Captures::default();
        self.local_types = crate::local::LocalTypes::default();
    }
}

/// A method call searches either one receiver hierarchy or the visible
/// static methods contributed by the selected set of imports.
#[derive(Clone, Copy)]
pub(super) enum MethodLookup<'a> {
    Type(&'a str),
    /// An intersection has a class superclass even when it erases to an interface.
    Intersection(&'a str),
    Enclosing {
        owner: &'a str,
        caller: &'a str,
    },
    Imported(&'a [Resolved]),
}

/// One lookup per invocation. Candidates retain their declaration order
/// through deferred operand checks, overload selection and diagnostics.
/// Each applicability phase starts with fresh bounds and substitutions.
#[derive(Clone)]
pub(super) struct MethodSearch<'a> {
    pub lookup: MethodLookup<'a>,
    pub name: &'a str,
    pub methods: Vec<Resolved>,
    first_scope: usize,
}

impl MethodSearch<'_> {
    /// Each candidate owns the free variables in its deferred operands.
    /// Only the identity crosses phases, never speculative substitutions.
    pub(super) fn scope(&self, index: usize) -> InferenceScope {
        debug_assert!(index < self.methods.len());
        InferenceScope(self.first_scope + index)
    }
}

impl<'a> MethodLookup<'a> {
    pub(super) fn owner(self, at: Node<'_>) -> Result<&'a str> {
        match self {
            Self::Type(owner) | Self::Intersection(owner) | Self::Enclosing { owner, .. } => {
                Ok(owner)
            }
            Self::Imported(methods) => Ok(&methods.first().at(at)?.owner),
        }
    }

    /// An unqualified invocation inherited by a lexically enclosing
    /// subclass has that subclass's protected access (JLS §6.6.2.1).
    pub(super) fn caller(self, current: &'a str) -> &'a str {
        match self {
            Self::Enclosing { caller, .. } => caller,
            _ => current,
        }
    }
}

#[derive(Clone, Copy)]
enum MemberQuery<'a> {
    Type,
    Field { qualified_from: Option<&'a str> },
}

#[derive(Clone)]
enum Inherited {
    Missing,
    Hidden(String),
    Found(String),
    Ambiguous(String, String),
}

struct Search {
    owner: String,
    parents: std::vec::IntoIter<String>,
    same_package: bool,
    best: Inherited,
}

impl Search {
    fn new(class: &Class, same_package: bool) -> Self {
        Self {
            owner: class.name.clone(),
            parents: class
                .super_name
                .iter()
                .chain(&class.interfaces)
                .filter(|p| *p != "java/lang/Object")
                .cloned()
                .collect::<Vec<_>>()
                .into_iter(),
            same_package,
            best: Inherited::Missing,
        }
    }

    // Resolve.findField accepts an ambiguous result as an existing symbol
    // and flattens it into the diagnostic. Resolve.findInheritedMemberType
    // prefers an earlier successful type to an ambiguous interface.
    fn include(&mut self, next: &Inherited, query: MemberQuery<'_>) {
        use Inherited::{Ambiguous, Found, Hidden, Missing};
        match (&self.best, next) {
            (Missing, _) | (Hidden(_), Found(_) | Ambiguous(..)) => self.best = next.clone(),
            (Found(first), Found(second)) if first != second => {
                self.best = Ambiguous(first.clone(), second.clone());
            }
            (Found(first), Ambiguous(second, _)) if matches!(query, MemberQuery::Field { .. }) => {
                self.best = Ambiguous(first.clone(), second.clone());
            }
            _ => {}
        }
    }
}

fn declared_field<'a>(class: &'a Class, name: &str) -> Option<&'a Member> {
    class
        .fields
        .iter()
        .find(|f| f.name == name && f.access & access::SYNTHETIC == 0)
}

#[derive(Clone)]
pub(super) struct Resolved {
    /// Resolve supplied a declaration only for error recovery in Attr.
    pub recovered: bool,
    pub owner: String,
    pub member: Member,
    pub interface: bool,
}

impl Resolved {
    /// A public member inherited from an inaccessible class must be linked
    /// through its accessible qualifying type (JLS §13.1). Keep the actual
    /// declaring type for access checks and signature substitution until then.
    pub(super) fn qualify(
        &mut self,
        symbols: &mut Symbols<'_>,
        caller: &str,
        qualifier: &str,
        at: Node<'_>,
    ) -> Result<bool> {
        if self.owner != qualifier
            && symbols.visible_class(&self.owner, at)?.is_none_or(|class| {
                package(caller) != package(&self.owner) && class.access & access::PUBLIC == 0
            })
        {
            qualifier.clone_into(&mut self.owner);
            self.interface = symbols.get(qualifier, at)?.access & access::INTERFACE != 0;
            return Ok(true);
        }
        Ok(false)
    }
}

pub(super) fn package(name: &str) -> &str {
    name.rsplit_once('/').map_or("", |(pkg, _)| pkg)
}

pub(super) fn qualified(name: j::NameSyntax<'_>) -> String {
    let mut result = String::new();
    // A qualified type may contain annotations between the dot and the name.
    match name {
        j::NameSyntax::Name(name) => {
            if let Some(token) = name.identifier() {
                result.push_str(&j::lexical_text(token));
            }
        }
        j::NameSyntax::QualifiedName(name) => {
            for segment in name.first_segment().into_iter().chain(
                name.remaining_segments()
                    .into_iter()
                    .flat_map(j::NameSegmentDotList::elements)
                    .filter_map(item),
            ) {
                if let Some(token) = segment.identifier() {
                    if !result.is_empty() {
                        result.push('/');
                    }
                    result.push_str(&j::lexical_text(token));
                }
            }
        }
        j::NameSyntax::Bogus(_) => (),
    }
    result
}

pub(super) fn dimensions(dims: Option<j::ArrayDimensions<'_>>) -> usize {
    dims.map_or(0, |a| a.elements().count())
}

impl Symbols<'_> {
    pub(super) fn lookup(&mut self, name: &str, at: Node<'_>) -> Result<Option<&Class>> {
        if let Some(c) = self.source.get(name) {
            return Ok(Some(c));
        }
        self.path
            .lookup(name)
            .map_err(|e| unsupported(at, format!("reading {name}: {e}")))
    }

    pub(super) fn get(&mut self, name: &str, at: Node<'_>) -> Result<&Class> {
        self.lookup(name, at)?
            .ok_or_else(|| error(at, format!("cannot find class {name}")))
    }

    fn member_owner(&mut self, owner: &str, name: &str, at: Node<'_>) -> Result<Option<&Class>> {
        if self.headers.pending.contains_key(owner)
            && !self.source[owner]
                .member_types
                .iter()
                .any(|(n, _)| n == name)
        {
            self.headers.require(owner, None, at)?;
        }
        self.lookup(owner, at)
    }

    /// Look up member types along each inheritance path, stopping at
    /// the first declaration on each path (JLS §§8.5, 9.5).
    pub(super) fn member_type_name(
        &mut self,
        owner: &str,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        let Some(class) = self.member_owner(owner, name, at)? else {
            return Ok(None);
        };
        if let Some((_, member)) = class.member_types.iter().find(|(n, _)| n == name) {
            return Ok(Some(member.clone()));
        }
        if class.interfaces.is_empty()
            && class
                .super_name
                .as_deref()
                .is_none_or(|n| n == "java/lang/Object")
        {
            return Ok(None);
        }
        // Most unqualified names denote imports or package members. Once
        // headers are complete, the borrowed queue can prove absence without
        // cloning every ancestor. A hit still needs the path-sensitive walk
        // below for hiding, visibility and ambiguity.
        if self.headers.pending.is_empty()
            && !self.hierarchy(owner, at, |c| c.member_types.iter().any(|(n, _)| n == name))?
        {
            return Ok(None);
        }
        match self.inherited_member(owner, name, at, MemberQuery::Type)? {
            Inherited::Missing | Inherited::Hidden(_) => Ok(None),
            Inherited::Found(nested) => Ok(Some(nested)),
            // A single static import can bring in several types. Check
            // existence here and diagnose a conflict only at the use.
            Inherited::Ambiguous(first, _) if j::ImportDeclaration::cast(at).is_some() => {
                Ok(Some(first))
            }
            Inherited::Ambiguous(first, second) => {
                Err(self.ambiguous_type(at, name, &first, &second)?)
            }
        }
    }

    /// Resolve combines one result per direct supertype, superclass first.
    /// Retain those boundaries while memoizing each shared ancestor once.
    /// A declaration, even if inaccessible, hides the rest of its path.
    fn inherited_member(
        &mut self,
        owner: &str,
        name: &str,
        at: Node<'_>,
        query: MemberQuery<'_>,
    ) -> Result<Inherited> {
        let mut pending = vec![Search::new(self.get(owner, at)?, true)];
        let mut seen = HashMap::new();
        seen.insert(owner.to_owned(), Inherited::Missing);
        while let Some(search) = pending.last_mut() {
            if !matches!(search.best, Inherited::Ambiguous(..))
                && let Some(parent) = search.parents.next()
            {
                if let Some(known) = seen.get(&parent) {
                    search.include(known, query);
                    continue;
                }
                let class = match query {
                    MemberQuery::Field { .. } => self.get(&parent, at)?,
                    MemberQuery::Type => self
                        .member_owner(&parent, name, at)?
                        .ok_or_else(|| error(at, format!("cannot find class {parent}")))?,
                };
                // A package-private declaration cannot cross a package
                // boundary and reappear in a more distant subclass.
                let same_package = search.same_package && package(owner) == package(&parent);
                let declared = match query {
                    MemberQuery::Type => class
                        .member_types
                        .iter()
                        .find(|(n, _)| n == name)
                        .map(|(_, nested)| (nested.clone(), None)),
                    MemberQuery::Field { .. } => declared_field(class, name)
                        .map(|field| (parent.clone(), Some(field.access))),
                };
                let Some((symbol, flags)) = declared else {
                    seen.insert(parent, Inherited::Missing);
                    pending.push(Search::new(class, same_package));
                    continue;
                };
                let flags = match flags {
                    Some(flags) => flags,
                    None => self.get(&symbol, at)?.access,
                };
                let mut visible = flags & (access::PUBLIC | access::PROTECTED) != 0
                    || flags & access::PRIVATE == 0 && same_package;
                // JLS §6.6.2.1 restricts the qualifier of a protected field
                // outside its package, except for super.
                if let MemberQuery::Field {
                    qualified_from: Some(caller),
                } = query
                    && visible
                    && flags & access::PUBLIC == 0
                    && package(caller) != package(&parent)
                {
                    visible = flags & access::PROTECTED != 0
                        && self.hierarchy(caller, at, |c| c.name == parent)?
                        && (flags & access::STATIC != 0
                            || self.hierarchy(owner, at, |c| c.name == caller)?);
                }
                let result = if visible {
                    Inherited::Found(symbol)
                } else if matches!(
                    query,
                    MemberQuery::Field {
                        qualified_from: Some(_)
                    }
                ) {
                    // Resolve.findField keeps the first inaccessible declaration
                    // unless another path supplies an accessible field.
                    Inherited::Hidden(symbol)
                } else {
                    Inherited::Missing
                };
                search.include(&result, query);
                seen.insert(parent, result);
                continue;
            }
            let done = pending.pop().at(at)?;
            let Some(parent) = pending.last_mut() else {
                return Ok(done.best);
            };
            parent.include(&done.best, query);
            seen.insert(done.owner, done.best);
        }
        Ok(Inherited::Missing)
    }

    pub(super) fn ambiguous_type(
        &mut self,
        at: Node<'_>,
        name: &str,
        first: &str,
        second: &str,
    ) -> Result<crate::Error> {
        let at = if j::ClassTypeSegmentList::cast(at).is_some() {
            at.parent().unwrap_or(at)
        } else {
            at
        };
        let mut symbol = |binary: &str| -> Result<_> {
            let class = self.get(binary, at)?;
            let access = class.access;
            let record = class.super_name.as_deref() == Some("java/lang/Record");
            let owner = if let Some((owner, _)) = class.member_of.as_ref() {
                let owner = owner.clone();
                crate::diagnostic::symbol::class_name(&owner, at, self)
            } else {
                package(binary).replace('/', ".")
            };
            Ok(crate::diagnostic::AmbiguousSymbol::member_type(
                owner, name, access, record,
            ))
        };
        let mut diagnostic =
            crate::diagnostic::ambiguous(at, name, symbol(first)?, symbol(second)?);
        // A parameterized qualifier starts another segment. Attr reports
        // the dot of the ambiguous selection, before any following suffix.
        if let Some(segments) = j::ClassType::cast(at).and_then(j::ClassType::segments) {
            for part in segments.elements().filter_map(item) {
                let Some(path) = part.name() else { continue };
                if let Some(token) = path.syntax().first_token()
                    && j::lexical_text(token) == name
                {
                    diagnostic.offset = token
                        .prev()
                        .filter(|t| t.kind() == j::JavaSyntaxKind::Dot.to_raw())
                        .unwrap_or(token)
                        .text_range()
                        .start();
                    break;
                }
            }
        }
        Ok(diagnostic)
    }

    // Binary declarations used for linkage can live in an unreadable
    // module, even in a package that also exists in our sources.
    pub(super) fn visible_class(&mut self, name: &str, at: Node<'_>) -> Result<Option<&Class>> {
        if let Some(class) = self.source.get(name) {
            return Ok(Some(class));
        }
        self.path
            .visible_class(name)
            .map_err(|e| unsupported(at, format!("reading {name}: {e}")))
    }

    /// A binary name containing `$` can denote a legal top-level class.
    /// Only the declaration, not the character, distinguishes member types.
    pub(super) fn top_level(&mut self, name: &str, at: Node<'_>) -> Result<Option<&Class>> {
        if self.local_types.get(name).is_some() {
            return Ok(None);
        }
        Ok(self
            .visible_class(name, at)?
            .filter(|c| c.enclosing_class.is_none() && c.access & access::STATIC == 0))
    }

    pub(super) fn resolve(
        &mut self,
        unit: &Unit<'_>,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        self.resolve_from(unit, name, None, at)
    }

    fn resolve_from(
        &mut self,
        unit: &Unit<'_>,
        name: &str,
        mut owner: Option<String>,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        let Some((head, _)) = name.split_once('/') else {
            return self.simple_type(unit, name, at);
        };
        // Once a prefix names a type, select its actual member types. A
        // guessed '$' name misses inherited members and can alias a field
        // with a differently cased class on case-insensitive filesystems.
        if owner.is_none() {
            owner = self.simple_type(unit, head, at)?;
        }
        let mut start = head.len() + 1;
        for end in name
            .match_indices('/')
            .skip(1)
            .map(|(i, _)| i)
            .chain([name.len()])
        {
            let next = if let Some(binary) = &owner {
                if !self.headers.pending.is_empty()
                    && at.parent().and_then(j::TypeList::cast).is_some()
                {
                    self.headers.require(binary, Some(&name[start..end]), at)?;
                }
                let Some(member) = self.member_type_name(binary, &name[start..end], at)? else {
                    return Ok(None);
                };
                member
            } else if self.top_level(&name[..end], at)?.is_some() {
                name[..end].to_owned()
            } else {
                continue;
            };
            self.check_visibility(unit, &next, at)?;
            owner = Some(next);
            start = end + 1;
        }
        Ok(owner)
    }

    pub(super) fn check_type_access(
        &mut self,
        unit: &Unit<'_>,
        candidate: &str,
        at: Node<'_>,
    ) -> Result<()> {
        let Some(class) = self.visible_class(candidate, at)? else {
            return Err(error(
                at,
                format!("package of {candidate} is not visible to this module"),
            ));
        };
        if class.access & access::PUBLIC != 0 {
            return Ok(());
        }
        self.check_visibility(unit, candidate, at)
    }

    // A public member type can be selected through an accessible subclass
    // even if the package of the declaring superclass is not exported.
    fn check_visibility(&mut self, unit: &Unit<'_>, candidate: &str, at: Node<'_>) -> Result<()> {
        let visibility = self.get(candidate, at)?.access;
        if visibility & access::PRIVATE != 0
            && !unit.classes.iter().any(|h| {
                h.outer.is_none()
                    && self.nest_host(candidate) == unit.qualify(h.name)
                    && h.node.text_range().start() <= at.text_range().start()
                    && h.node.text_range().end() >= at.text_range().end()
            })
        {
            return Err(self.type_access_error(candidate, visibility, at));
        }
        if visibility & access::PUBLIC == 0 && package(candidate) != unit.package {
            // Outside the package, access to a protected member type must
            // occur in the body of a subclass of its declaring type (§6.6.2).
            if visibility & access::PROTECTED != 0 {
                for (owner, _) in unit.enclosing_scopes(at) {
                    if self.hierarchy(owner, at, |class| {
                        class
                            .member_types
                            .iter()
                            .any(|(_, member)| member == candidate)
                    })? {
                        return Ok(());
                    }
                }
            }
            return Err(self.type_access_error(candidate, visibility, at));
        }
        Ok(())
    }

    /// Array creation and casts require access to the erased reference
    /// type named by the instruction, including an array's leaf component.
    pub(super) fn check_reference_access(
        &mut self,
        unit: &Unit<'_>,
        mut ty: &Ty,
        at: Node<'_>,
    ) -> Result<()> {
        while let Ty::Array(component) = ty {
            ty = component;
        }
        if let Some(owner) = ty.class_name() {
            self.check_type_access(unit, owner, at)?;
        }
        Ok(())
    }

    pub(super) fn class_literal(
        &mut self,
        unit: &Unit<'_>,
        literal: j::ClassLiteralExpression<'_>,
    ) -> Result<Ty> {
        let at = literal.syntax();
        let node = literal.target().at(at)?.syntax();
        let mut ty = if let Some(ty) = j::Type::cast(node) {
            self.ty(unit, ty)?
        } else {
            let mut name = String::new();
            for token in node.tokens() {
                if token.kind() == j::JavaSyntaxKind::Dot.to_raw() {
                    name.push('/');
                } else {
                    name.push_str(&j::lexical_text(token));
                }
            }
            if let Some(ty) = self.variable_type(unit, &name, node)? {
                ty
            } else {
                let binary = self
                    .resolve(unit, &name, at)?
                    .ok_or_else(|| error(at, format!("cannot resolve type {name}")))?;
                self.record_type_use(&binary, node)?;
                Ty::Class(binary)
            }
        };
        if matches!(ty, Ty::Variable(..)) {
            // Attr.visitSelect rejects the leaf type of T[].class too.
            let mut e = error(at, "type variables have no class literal")
                .with_detail(crate::diagnostic::Detail::TypeVarCantBeDeref);
            e.offset = literal.dot().at(at)?.text_range().start();
            return Err(e);
        }
        if let Some(dims) = literal.dimensions() {
            ty = ty.array(dims.elements().count(), at)?;
        }
        Ok(ty)
    }

    pub(super) fn ty(&mut self, unit: &Unit<'_>, ty: j::Type<'_>) -> Result<Ty> {
        let at = ty.syntax();
        match ty {
            j::Type::VoidType(_) => Ok(Ty::Void),
            j::Type::WildcardType(w) => {
                let Some(bound) = w.bound() else {
                    return Ok(Ty::Wildcard);
                };
                let ty = self.ty(unit, bound)?;
                if ty.kind() != Kind::Ref {
                    return Err(error(at, "wildcard requires a reference bound"));
                }
                Ok(
                    if w.bound_keyword().at(at)?.kind() == j::JavaSyntaxKind::ExtendsKw.to_raw() {
                        Ty::Extends(Box::new(ty))
                    } else {
                        Ty::Super(Box::new(ty))
                    },
                )
            }

            j::Type::PrimitiveType(p) => Ok(match j::lexical_text(p.keyword().at(at)?).as_ref() {
                "int" => Ty::Int,
                "boolean" => Ty::Boolean,
                "byte" => Ty::Byte,
                "short" => Ty::Short,
                "long" => Ty::Long,
                "float" => Ty::Float,
                "double" => Ty::Double,
                "char" => Ty::Char,
                _ => return Err(feature(at)),
            }),
            j::Type::ClassType(c) => match self.class_type(unit, c) {
                // MemberEnter keeps attributing the remaining signature
                // after Resolve reports an inaccessible type. A reference
                // erasure keeps the declaration available for later lookup.
                Err(e)
                    if self.pending_bounds.is_some()
                        && matches!(
                            e.detail.as_deref(),
                            Some(
                                crate::diagnostic::Detail::Receiver(
                                    crate::diagnostic::ReceiverError::Static(..)
                                ) | crate::diagnostic::Detail::TypeVarCantBeDeref
                            )
                        ) =>
                {
                    self.log.at(unit.source, e);
                    Ok(Ty::Class("java/lang/Object".into()))
                }
                result => result,
            },
            j::Type::ArrayType(a) => {
                let component = j::Type::cast(a.element_type().at(at)?.syntax()).at(at)?;
                self.ty(unit, component)?
                    .array(dimensions(a.dimensions()), at)
            }
            _ => Err(feature(at)),
        }
    }

    /// Signature completion needs all source dependencies. During body
    /// attribution retain just the sites that can produce a use warning.
    fn record_type_use(&mut self, binary: &str, at: Node<'_>) -> Result<()> {
        if self.pending_bounds.is_some() {
            if self.source.contains_key(binary) || self.has_type_warning(binary, at)? {
                self.type_uses.push((binary.to_owned(), at.id()));
            }
        } else if self.body_type_uses.is_some()
            && self.has_type_warning(binary, at)?
            && let Some(uses) = &mut self.body_type_uses
        {
            uses.push((binary.to_owned(), at.id()));
        }
        Ok(())
    }

    fn has_type_warning(&mut self, binary: &str, at: Node<'_>) -> Result<bool> {
        let class = self.get(binary, at)?;
        Ok(class.proprietary || class.deprecation.is_some())
    }

    fn class_type(&mut self, unit: &Unit<'_>, c: j::ClassType<'_>) -> Result<Ty> {
        let at = c.syntax();
        // Resolve the package/type prefix once. Each suffix following a
        // parameterized type selects a member on the preceding receiver.
        let segments = c.segments().at(at)?;
        let mut parts = segments.elements().filter_map(item).peekable();
        let mut name = String::new();
        let args = loop {
            let segment = parts.next().at(at)?;
            let first = name.is_empty();
            if !first {
                name.push('/');
            }
            name.push_str(&qualified(segment.name().at(at)?));
            if first && !unit.lexical.annotated.is_empty() {
                crate::annotations::check_prefix_type(self, unit, segment, &name, at)?;
            }
            if segment.type_arguments().is_some() || parts.peek().is_none() {
                break segment.type_arguments();
            }
        };
        // A type variable can qualify a member type (JLS §4.4). Lookup
        // starts at its erasure. X.Inner is not a selection from the
        // parameterized enclosing instance Outer<T>.Inner, even if X
        // extends Outer<T>. Keep the member's own arguments, if any.
        let qualifier = if let Some((head, tail)) = name.split_once('/') {
            let member = tail.split('/').next().at(at)?;
            self.variable_qualifier(unit, head, member, segments.syntax())?
        } else {
            if let Some(ty) = self.variable_type(unit, &name, at)?
                && args.is_none()
            {
                return Ok(ty);
            }
            None
        };
        let from_variable = qualifier.is_some();
        let binary = self
            .resolve_from(unit, &name, qualifier, at)?
            .ok_or_else(|| {
                let e = error(at, format!("cannot resolve type {name}"));
                if name.contains('/') {
                    return e;
                }
                let Some(owner) = unit.source_name(at) else {
                    return e;
                };
                e.with_detail(crate::diagnostic::Detail::MissingClass {
                    name: name.clone(),
                    owner,
                })
            })?;
        self.record_type_use(&binary, at)?;
        let mut ty = if let Some(list) = args {
            self.applied_type(unit, binary, list, at)?
        } else {
            Ty::Class(binary)
        };
        if !from_variable {
            ty = self.select_enclosing(unit, &name, ty, args, None, at)?;
        }
        let mut depth = 1;
        for part in parts {
            let suffix = qualified(part.name().at(at)?);
            let mut names = suffix.split('/').peekable();
            while let Some(name) = names.next() {
                depth += 1;
                if depth > 32 {
                    return Err(unsupported(
                        at,
                        "generic member type nesting exceeds 32 levels",
                    ));
                }
                let binary = self
                    .member_type_name(ty.class_name().at(at)?, name, at)?
                    .ok_or_else(|| error(at, format!("cannot resolve member type {name}")))?;
                self.check_visibility(unit, &binary, at)?;
                let args = part.type_arguments().filter(|_| names.peek().is_none());
                let member = if let Some(list) = args {
                    self.applied_type(unit, binary, list, at)?
                } else {
                    Ty::Class(binary)
                };
                ty = self.select_enclosing(unit, name, member, args, Some(ty), at)?;
            }
        }
        Ok(ty)
    }

    /// Once expression names have been ruled out (§6.5.2), a type
    /// variable shadows an ordinary type even for a constant expression.
    pub(super) fn expression_qualifier(
        &mut self,
        unit: &Unit<'_>,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<Receiver>> {
        let owner = if let Some((first, rest)) = name.split_once('/') {
            self.variable_qualifier(unit, first, rest.split('/').next().at(at)?, at)?
        } else if let Some(Ty::Variable(name, erasure)) = self.variable_type(unit, name, at)? {
            return Ok(Some(Receiver::TypeVariable(name, erasure)));
        } else {
            None
        };
        Ok(self
            .resolve_from(unit, name, owner, at)?
            .map(Receiver::Type))
    }

    fn variable_qualifier(
        &mut self,
        unit: &Unit<'_>,
        name: &str,
        member: &str,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        let Some(Ty::Variable(_, primary)) = self.variable_type(unit, name, at)? else {
            return Ok(None);
        };
        let parameter = crate::generics::variable(name, at).at(at)?;
        // The declaration's own type variables have no members while
        // javac resolves its direct supertypes. Enclosing variables do.
        for ancestor in std::iter::successors(at.parent(), |n| n.parent()) {
            if j::ExtendsClause::cast(ancestor).is_some()
                || j::ImplementsClause::cast(ancestor).is_some()
            {
                if let Some(list) = ancestor.parent().and_then(crate::generics::parameters)
                    && list.parameters()
                        == parameter
                            .syntax()
                            .parent()
                            .and_then(j::TypeParameterSeparatedList::cast)
                {
                    let mut e = error(
                        at,
                        "cannot select a member of this type variable in a supertype",
                    )
                    .with_detail(crate::diagnostic::Detail::TypeVarCantBeDeref);
                    if let Some(j::NameSyntax::QualifiedName(q)) = j::ClassTypeSegmentList::cast(at)
                        .and_then(|parts| parts.elements().find_map(item))
                        .and_then(j::ClassTypeSegmentNode::name)
                        && let Some(dot) = q.first_dot()
                    {
                        e.offset = dot.text_range().start();
                    }
                    return Err(e);
                }
                break;
            }
        }
        let Some(j::TypeBound::IntersectionType(bounds)) =
            crate::generics::declared_bounds(parameter)?.and_then(|(list, _)| list.bounds())
        else {
            return Ok(Some(primary));
        };
        // All intersection components contribute member types. A shared
        // inherited declaration is one member, two different ones conflict.
        let mut owner = primary;
        let mut selected = self.member_type_name(&owner, member, at)?;
        for bound in bounds.remaining_types().at(at)?.elements().filter_map(item) {
            let j::Type::ClassType(bound) = bound else {
                return Err(feature(at));
            };
            let mut path = String::new();
            for segment in bound.segments().at(at)?.elements().filter_map(item) {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(&qualified(segment.name().at(at)?));
            }
            let binary = self.resolve(unit, &path, bound.syntax())?.at(at)?;
            if let Some(next) = self.member_type_name(&binary, member, at)? {
                if let Some(previous) = &selected
                    && *previous != next
                {
                    return Err(self.ambiguous_type(at, member, previous, &next)?);
                }
                owner = binary;
                selected = Some(next);
            }
        }
        Ok(Some(owner))
    }

    /// Check.Validator visits both qualified and applied types during
    /// attribution. A malformed selection still has a known member symbol.
    fn invalid_selection(
        &mut self,
        at: Node<'_>,
        args: Option<j::TypeArgumentList<'_>>,
        message: &str,
        detail: crate::diagnostic::Detail,
    ) -> Result<()> {
        let mut failure = error(at, message).with_detail(detail);
        if let Some(args) = args {
            failure.offset = args.syntax().text_range().start();
        } else if let Some(dot) = j::ClassType::cast(at)
            .and_then(j::ClassType::segments)
            .and_then(|parts| {
                parts
                    .elements()
                    .filter_map(|part| match part {
                        crate::ListElement::Separator(dot) => Some(dot),
                        _ => None,
                    })
                    .last()
            })
        {
            failure.offset = dot.text_range().start();
        }
        if self.pending_bounds.is_none() {
            return Err(failure);
        }
        self.pending_type_error.get_or_insert(failure);
        Ok(())
    }

    fn select_enclosing(
        &mut self,
        unit: &Unit<'_>,
        name: &str,
        ty: Ty,
        args: Option<j::TypeArgumentList<'_>>,
        mut qualifier: Option<Ty>,
        at: Node<'_>,
    ) -> Result<Ty> {
        let member = ty.class_name().at(at)?;
        if !member.contains('$') || self.local_types.get(member).is_some_and(|c| !c.member) {
            return Ok(ty);
        }
        let class = self.get(member, at)?;
        let Some(outer) = class.enclosing_class.clone() else {
            if qualifier.is_some() && !args.is_some_and(crate::annotations::annotated_application) {
                self.invalid_selection(
                    at,
                    None,
                    "static member of a parameterized type",
                    crate::diagnostic::Detail::StaticFromParameterized,
                )?;
            }
            return Ok(ty);
        };
        let raw = args.is_none()
            && class
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'));
        if raw && qualifier.is_some() {
            self.invalid_selection(
                at,
                None,
                "missing inner type arguments",
                crate::diagnostic::Detail::MissingInnerArguments,
            )?;
            return Ok(ty);
        }
        if !raw
            && qualifier.is_none()
            && let Some(outer_ty) = self.local_member_owner(member, &outer, at)
        {
            return Ok(ty.with_owner(outer_ty));
        }
        let generic = self.raw_member(&outer, &[], None, at)?;
        if !generic && qualifier.is_none() {
            return Ok(ty);
        }
        // A simple name may be inherited. Project the lexical receiver onto
        // the actual declaring type, preserving any reordering of arguments.
        if qualifier.is_none()
            && let Some((prefix, _)) = name.rsplit_once('/')
            && !raw
        {
            // A non-generic subclass can supply a fixed instantiation
            // of the outer class even when its member takes no arguments,
            // e.g. Child.Item where Child extends Parent<String>.
            qualifier = self.resolve(unit, prefix, at)?.map(Ty::Class);
        }
        if qualifier.is_none()
            && !name.contains('/')
            && let Some(nested) = unit.nested(self, name, at)?
        {
            qualifier = Some(self.implicit_type(nested.scope));
        }
        if raw {
            return Ok(ty);
        }
        // An inherited member can be declared by a non-generic class
        // that itself has a parameterized owner, e.g. Outer<T>.Base.Item.
        if let Some(receiver) = qualifier
            && let Some(projected) = self.supertype(&receiver, &outer, at)?
            && !matches!(projected, Ty::Class(_))
        {
            return Ok(ty.with_owner(projected));
        }
        // The diamond still supplies type arguments even though
        // inference has not populated them yet (JLS §4.8).
        if generic && args.is_some() {
            self.invalid_selection(
                at,
                args,
                "type arguments on a member of a raw type",
                crate::diagnostic::Detail::RawEnclosingType,
            )?;
        }
        Ok(ty)
    }

    pub(super) fn applied_type(
        &mut self,
        unit: &Unit<'_>,
        owner: String,
        args: j::TypeArgumentList<'_>,
        at: Node<'_>,
    ) -> Result<Ty> {
        let mut types = vec![];
        for arg in args
            .arguments()
            .into_iter()
            .flat_map(j::TypeArgumentSeparatedList::elements)
            .filter_map(item)
        {
            let ty = self.ty(unit, arg.r#type().at(at)?)?;
            if ty.kind() != Kind::Ref {
                return Err(error(at, "reference type required as type argument"));
            }
            types.push(ty);
        }
        let (arity, bounded) = self
            .get(&owner, at)?
            .signature
            .as_deref()
            .and_then(crate::generics::parameter_shape)
            .unwrap_or_default();
        if arity == 0 || (!types.is_empty() && arity != types.len()) {
            return Err(error(
                at,
                format!("wrong number of type arguments for {owner}"),
            ));
        }
        if types.is_empty() {
            if at
                .parent()
                .and_then(j::ObjectCreationExpression::cast)
                .is_none()
            {
                return Err(error(at, "diamond requires a constructor"));
            }
            return Ok(Ty::Class(owner));
        }
        // A receiver must use exactly the declaring class's own variables.
        // Its declaration checks this directly, including intersection bounds
        // that cannot be recovered from the erasure of a single variable.
        if at.parent().and_then(j::ReceiverParameter::cast).is_some()
            || !bounded && (self.pending_bounds.is_none() || !self.source.contains_key(&owner))
        {
            return Ok(Ty::Applied(owner, types));
        }
        let ty = Ty::Applied(owner, types);
        if let Some(checks) = &mut self.pending_bounds {
            checks.push((args.syntax().id(), ty.clone()));
        } else {
            self.validate_source_arguments(unit, &ty, args.syntax(), &mut HashMap::new())?;
        }
        Ok(ty)
    }

    /// Breadth-first traversal with explicit cycle protection, including for
    /// malformed classes on a user-supplied class path.
    pub(super) fn hierarchy(
        &mut self,
        name: &str,
        at: Node<'_>,
        mut visit: impl FnMut(&Class) -> bool,
    ) -> Result<bool> {
        // Most hierarchies fit in a short queue of borrowed names. Hold
        // references only while all the declarations are already loaded.
        // A cold classpath lookup or a wide graph spills the frontier to
        // owned storage. No declaration is visited twice.
        let mut queue = [name; 16];
        let mut end = 1;
        let mut start = 0;
        while start < end {
            let next = queue[start];
            let Some(class) = self.source.get(next).or_else(|| self.path.cached(next)) else {
                break;
            };
            if end + class.interfaces.len() + usize::from(class.super_name.is_some()) > queue.len()
            {
                break;
            }
            if visit(class) {
                return Ok(true);
            }
            for parent in class.super_name.iter().chain(&class.interfaces) {
                if !queue[..end].contains(&parent.as_str()) {
                    queue[end] = parent;
                    end += 1;
                }
            }
            start += 1;
        }
        if start == end {
            return Ok(false);
        }
        let mut pending: VecDeque<_> = queue[start..end].iter().map(|n| (*n).to_owned()).collect();
        let mut seen: HashSet<_> = queue[..start].iter().map(|n| (*n).to_owned()).collect();
        while let Some(next) = pending.pop_front() {
            if seen.contains(&next) {
                continue;
            }
            let class = self.get(&next, at)?;
            if visit(class) {
                return Ok(true);
            }
            pending.extend(class.super_name.iter().chain(&class.interfaces).cloned());
            if !pending.is_empty() {
                seen.insert(next);
            }
        }
        Ok(false)
    }

    /// Check the written arguments first. Only consult declaration
    /// bounds when these do not suffice to prove containment.
    fn contains_argument(&mut self, actual: &Ty, required: &Ty, at: Node<'_>) -> Result<bool> {
        if actual == required {
            return Ok(true);
        }
        match required {
            Ty::Wildcard => Ok(true),
            Ty::Extends(upper) => match actual {
                Ty::Extends(inner) => self.subtype(inner, upper, at, Subtyping::NO_CAPTURE),
                Ty::Wildcard | Ty::Super(_) => Ok(upper.class_name() == Some("java/lang/Object")),
                _ => self.subtype(actual, upper, at, Subtyping::NO_CAPTURE),
            },
            Ty::Super(lower) => match actual {
                Ty::Super(inner) => self.subtype(lower, inner, at, Subtyping::NO_CAPTURE),
                _ => self.subtype(lower, actual, at, Subtyping::NO_CAPTURE),
            },
            _ => Ok(crate::validate::same_parameter(actual, required)),
        }
    }

    pub(super) fn assignable(&mut self, from: &Ty, to: &Ty, at: Node<'_>) -> Result<bool> {
        self.subtype(from, to, at, Subtyping::ASSIGNMENT)
    }

    /// Unchecked conversion from a raw class to a parameterized class is
    /// allowed in an assignment. Wildcard containment requires a genuine
    /// subtype, even for the erased receiver of Object.getClass (§4.5.1).
    pub(super) fn is_subtype(&mut self, from: &Ty, to: &Ty, at: Node<'_>) -> Result<bool> {
        self.subtype(from, to, at, Subtyping::STRICT)
    }

    // Types.containsType compares wildcard limits with isSubtypeNoCapture.
    // A new capture here would change the identity of an argument inside
    // a recursive bound. Intersections propagate the caller's choice.
    fn subtype(&mut self, from: &Ty, to: &Ty, at: Node<'_>, mode: Subtyping) -> Result<bool> {
        if from.widens_to(to) {
            return Ok(true);
        }
        if let Some(bounds) = self.intersection_bounds(to) {
            for bound in bounds.iter() {
                if !self.subtype(from, bound, at, mode)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let no_capture = Subtyping {
            capture: false,
            ..mode
        };
        // Preserve the exact variable in ? super T before widening a
        // captured T to its own upper bound (JLS §5.1.10).
        if let Ty::Variable(name, _) = to
            && self.captures.lower_bound(name) == Some(from)
        {
            return Ok(true);
        }
        if let Some(bounds) = self.read_bounds(from) {
            for bound in bounds.iter() {
                if self.subtype(bound, to, at, no_capture)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if let Ty::Variable(name, _) = to
            && let Some(lower) = self.captures.lower_bound(name).cloned()
        {
            return self.subtype(from, &lower, at, mode);
        }
        match (from, to) {
            (Ty::Null, _) => Ok(to.kind() == Kind::Ref),
            (Ty::Variable(f, from), Ty::Variable(t, to)) if from == to => {
                crate::generics::variable_subtype(f, t, at)
            }
            (_, Ty::Class(t)) if t == "java/lang/Object" => Ok(from.kind() == Kind::Ref),
            (
                Ty::Class(f) | Ty::Applied(f, _) | Ty::Inner(f, _) | Ty::Variable(_, f),
                Ty::Class(t) | Ty::Applied(t, _) | Ty::Inner(t, _),
            ) => {
                if !self.hierarchy(f, at, |c| c.name == *t)? {
                    return Ok(false);
                }
                if let (Ty::Inner(_, a), Ty::Inner(_, b)) = (from, to)
                    && f == t
                    && !self.subtype(&a.owner, &b.owner, at, Subtyping::NO_CAPTURE)?
                {
                    return Ok(false);
                }
                if to.arguments().is_empty() || matches!(from, Ty::Variable(..)) {
                    return Ok(true);
                }
                // A non-generic class may still implement a *specific*
                // parameterized interface. Raw generic uses are unchecked.
                if matches!(from, Ty::Class(_))
                    && self
                        .get(f, at)?
                        .signature
                        .as_deref()
                        .is_some_and(|sig| sig.starts_with('<'))
                {
                    return Ok(mode.unchecked);
                }
                // Capture before substituting in a direct supertype (§4.10.2).
                // If C<T> extends B<List<T>>, C<?> is a B<List<CAP>>, which
                // cannot be used as a B<List<?>> to store arbitrary lists.
                let args = if mode.capture && f != t && from.arguments().iter().any(Ty::is_wildcard)
                {
                    let mut captured = from.clone();
                    self.capture_arguments(std::slice::from_mut(&mut captured), at)?;
                    self.supertype_arguments(&captured, t, at)?
                } else {
                    self.supertype_arguments(from, t, at)?
                };
                if args.is_empty() {
                    return Ok(mode.unchecked);
                }
                if args.len() != to.arguments().len() {
                    return Ok(false);
                }
                self.arguments_contained(from, &args, to, at)
            }
            (Ty::Extends(upper), _) => self.subtype(upper, to, at, mode),
            (_, Ty::Super(lower)) => self.subtype(from, lower, at, mode),
            (Ty::Array(f), Ty::Array(t)) if f.kind() == Kind::Ref => {
                self.subtype(f, t, at, no_capture)
            }
            (Ty::Array(_), Ty::Class(t)) => Ok(matches!(
                t.as_str(),
                "java/lang/Cloneable" | "java/io/Serializable"
            )),
            _ => Ok(false),
        }
    }

    fn arguments_contained(
        &mut self,
        from: &Ty,
        args: &[Ty],
        to: &Ty,
        at: Node<'_>,
    ) -> Result<bool> {
        let mut bounds = None;
        for (index, (actual, required)) in args.iter().zip(to.arguments()).enumerate() {
            if self.contains_argument(actual, required, at)? {
                continue;
            }
            let Ty::Extends(upper) = required else {
                return Ok(false);
            };
            if !matches!(actual, Ty::Wildcard | Ty::Super(_) | Ty::Extends(_)) {
                return Ok(false);
            }
            if bounds.is_none() {
                bounds = Some(self.wildcard_bounds(from, to.class_name().at(at)?, at)?);
            }
            let mut fits = false;
            for bound in bounds
                .as_ref()
                .and_then(|b| b.get(index))
                .into_iter()
                .flatten()
            {
                if self.subtype(bound, upper, at, Subtyping::NO_CAPTURE)? {
                    fits = true;
                    break;
                }
            }
            if !fits {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn accessible(&mut self, caller: &str, r: &Resolved, at: Node<'_>) -> Result<bool> {
        let flags = r.member.access;
        if caller == r.owner || flags & access::PUBLIC != 0 {
            return Ok(true);
        }
        if flags & access::PRIVATE != 0 {
            return Ok(self.nest_host(caller) == self.nest_host(&r.owner));
        }
        if package(caller) == package(&r.owner) {
            return Ok(true);
        }
        if flags & access::PROTECTED != 0 {
            // JLS §6.6.2.2. Outside the package, a protected constructor
            // can be called by super(...) or by an anonymous subclass.
            // Filter ordinary new and constructor references before ranking
            // overloads so an applicable public overload can still win.
            if r.member.name == "<init>" {
                if let Some(creation) = j::ObjectCreationExpression::cast(at) {
                    return Ok(creation.body().is_some());
                }
                if j::MethodReferenceExpression::cast(at).is_some() {
                    return Ok(false);
                }
            }
            return self.hierarchy(caller, at, |c| c.name == r.owner);
        }
        Ok(false)
    }

    /// A type variable inherits the non-private fields of all bounds
    /// (§4.4). The same declaration on two paths still counts once.
    pub(super) fn variable_field(
        &mut self,
        unit: &Unit<'_>,
        caller: &str,
        variable: &crate::types::TypeVar,
        erasure: &str,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<Resolved>> {
        let mut field = self.find_field(erasure, name, at)?;
        for ty in self.secondary_bounds(unit, variable, at)? {
            if let Some(next) = self.find_field(ty.class_name().at(at)?, name, at)?
                && next.member.access & access::PRIVATE == 0
            {
                if let Some(previous) = &field
                    && previous.member.access & access::PRIVATE == 0
                    && previous.owner != next.owner
                {
                    return Err(crate::diagnostic::ambiguous_field(
                        at,
                        name,
                        &previous.owner,
                        &next.owner,
                        self,
                    ));
                }
                field = Some(next);
            }
        }
        if let Some(r) = &field
            && (r.member.access & access::PRIVATE != 0 || !self.accessible(caller, r, at)?)
        {
            return Err(self.member_access_error(r, at));
        }
        Ok(field)
    }

    pub(super) fn field(
        &mut self,
        caller: &str,
        owner: &str,
        name: &str,
        qualified: bool,
        at: Node<'_>,
    ) -> Result<Option<Resolved>> {
        let found = self.inherited_field(owner, name, qualified.then_some(caller), at)?;
        if let Some(r) = &found
            && !self.accessible(caller, r, at)?
        {
            return Err(self.member_access_error(r, at));
        }
        Ok(found)
    }

    /// Static wildcard imports filter out invisible declarations, whereas
    /// ordinary field selection reports an access error at the use site.
    pub(super) fn find_field(
        &mut self,
        owner: &str,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<Resolved>> {
        self.inherited_field(owner, name, None, at)
    }

    fn inherited_field(
        &mut self,
        owner: &str,
        name: &str,
        qualified_from: Option<&str>,
        at: Node<'_>,
    ) -> Result<Option<Resolved>> {
        let resolve = |class: &Class| {
            declared_field(class, name).map(|field| Resolved {
                recovered: false,
                owner: class.name.clone(),
                member: field.clone(),
                interface: class.access & access::INTERFACE != 0,
            })
        };
        if let Some(field) = resolve(self.get(owner, at)?) {
            return Ok(Some(field));
        }
        // The borrowed walk handles the common miss without allocating a
        // graph for every unqualified variable or static import.
        if !self.hierarchy(owner, at, |c| declared_field(c, name).is_some())? {
            return Ok(None);
        }
        match self.inherited_member(owner, name, at, MemberQuery::Field { qualified_from })? {
            Inherited::Missing => Ok(None),
            Inherited::Found(parent) => Ok(resolve(self.get(&parent, at)?)),
            Inherited::Hidden(parent) => {
                let field = resolve(self.get(&parent, at)?).at(at)?;
                Err(self.member_access_error(&field, at))
            }
            Inherited::Ambiguous(first, second) => Err(crate::diagnostic::ambiguous_field(
                at, name, &first, &second, self,
            )),
        }
    }

    pub(super) fn convertible(&mut self, from: &Ty, to: &Ty, at: Node<'_>) -> Result<bool> {
        if self.assignable(from, to, at)? {
            return Ok(true);
        }
        if let Some(primitive) = from.primitive() {
            return Ok(primitive.widens_to(to));
        }
        if to.kind() == Kind::Ref
            && let Some(name) = from.wrapper()
        {
            return self.assignable(&Ty::Class(name.to_string()), to, at);
        }
        Ok(false)
    }

    pub(super) fn applicable(
        &mut self,
        actual: &[Ty],
        formal: &[Ty],
        phase: Phase,
        at: Node<'_>,
    ) -> Result<bool> {
        Ok(self.check_arguments(actual, formal, phase, at)?.is_none())
    }

    /// Resolve.MethodResultInfo.U uses the upper bound for a captured
    /// actual, except when the formal is that very same capture.
    pub(super) fn method_check_upper(&mut self, found: &Ty, required: &Ty) -> Option<Ty> {
        if matches!(found, Ty::Variable(..)) && found != required {
            self.capture_upper(found)
        } else {
            None
        }
    }

    fn check_arguments(
        &mut self,
        actual: &[Ty],
        formal: &[Ty],
        phase: Phase,
        at: Node<'_>,
    ) -> Result<Option<Rejection>> {
        if actual.len() != formal.len() && phase != Phase::Varargs {
            return Ok(Some(Rejection::Arity));
        }
        for (index, (a, f)) in actual.iter().zip(formal).enumerate() {
            let upper = self.method_check_upper(a, f);
            let a = upper.as_ref().unwrap_or(a);
            let ok = if phase == Phase::Strict {
                self.assignable(a, f, at)?
            } else {
                self.convertible(a, f, at)?
            };
            if !ok {
                return Ok(Some(Rejection::Argument(index)));
            }
        }
        Ok((actual.len() != formal.len()).then_some(Rejection::Arity))
    }

    /// Variable arity specificity includes the element type even when
    /// no arguments were packed. Distinct declarations can expand to the
    /// same parameter list and still be ambiguous (JLS §15.12.2.5).
    fn more_specific(
        &mut self,
        owner: &str,
        left: &Call,
        right: &Call,
        at: Node<'_>,
    ) -> Result<bool> {
        if !self.applicable(&left.params, &right.params, Phase::Strict, at)? {
            return Ok(false);
        }
        if left.params == right.params && left.spread.is_none() && right.spread.is_none() {
            let a = &left.method;
            let b = &right.method;
            // For a class receiver the inherited superclass implementation
            // wins over an interface contract (§8.4.8). Breadth-first lookup
            // can encounter a direct interface before a distant superclass.
            if a.interface != b.interface
                && a.member.descriptor == b.member.descriptor
                && (a.member.access | b.member.access) & access::STATIC == 0
                && self.get(owner, at)?.access & access::INTERFACE == 0
            {
                return Ok(!a.interface);
            }
            // Distinct overloads on one class can acquire identical parameter
            // types on substitution. If only one implementation is concrete
            // it is the most specific method (§15.12.2.5).
            if a.owner == b.owner
                && crate::validate::key(&a.member) != crate::validate::key(&b.member)
            {
                return Ok(a.member.access & access::ABSTRACT == 0
                    && b.member.access & access::ABSTRACT != 0);
            }
            // Override-equivalent abstract and default methods can have
            // covariant returns, independent of the order of the parents.
            if (a.member.access | b.member.access) & access::ABSTRACT != 0 {
                if left.ret != right.ret {
                    return self.assignable(&left.ret, &right.ret, at);
                }
                // A parameterized result is a subtype of its erasure.
                // Prefer it among unrelated abstract contracts, but never
                // through a declaration that overrides it with a raw result.
                let parameterized = |m: &Member| {
                    m.signature
                        .as_deref()
                        .and_then(|s| s.split_once(')'))
                        .is_some_and(|(_, result)| result.contains('<'))
                };
                if a.owner != b.owner && !parameterized(&a.member) && parameterized(&b.member) {
                    return self.hierarchy(&a.owner, at, |class| class.name == b.owner);
                }
            }
        }
        if let (Some((_, a)), Some((_, b))) = (&left.spread, &right.spread) {
            return Ok(self.assignable(a, b, at)?
                && (a != b
                    || left.params != right.params
                    || crate::validate::key(&left.method.member)
                        == crate::validate::key(&right.method.member)));
        }
        Ok(true)
    }

    pub(super) fn method(
        &mut self,
        caller: &str,
        owner: &str,
        name: &str,
        args: &[Ty],
        at: Node<'_>,
    ) -> Result<Call> {
        self.overload(
            caller,
            MethodLookup::Type(owner),
            name,
            Invocation {
                args,
                explicit: &[],
                enclosing: None,
                receiver: &[],
                source: None,
                diamond: false,
                first: Phase::Strict,
            },
            at,
        )
    }

    pub(super) fn method_visible_on(owner: &str, class: &Class, m: &Member) -> bool {
        m.access & access::BRIDGE == 0
            && (class.name == owner
                || m.access & access::PRIVATE == 0
                    && (class.access & access::INTERFACE == 0 || m.access & access::STATIC == 0))
    }

    pub(super) fn candidates(
        &mut self,
        lookup: MethodLookup<'_>,
        name: &str,
        at: Node<'_>,
    ) -> Result<Vec<Resolved>> {
        let owner = match lookup {
            MethodLookup::Type(owner)
            | MethodLookup::Intersection(owner)
            | MethodLookup::Enclosing { owner, .. } => owner,
            MethodLookup::Imported(methods) => return Ok(methods.to_vec()),
        };
        let mut candidates = Vec::new();
        let mut interface = false;
        self.hierarchy(owner, at, |class| {
            if class.name == owner {
                interface = class.access & access::INTERFACE != 0;
            }
            for m in &class.methods {
                if m.name == name
                    && Self::method_visible_on(owner, class, m)
                    && (!interface
                        || class.name != "java/lang/Object"
                        || m.access & access::PUBLIC != 0)
                {
                    candidates.push(Resolved {
                        recovered: false,
                        owner: class.name.clone(),
                        member: m.clone(),
                        interface: class.access & access::INTERFACE != 0,
                    });
                }
            }
            name == "<init>"
        })?;
        // A fixed-arity override hides the inherited variable-arity
        // declaration even in the final applicability phase (§15.12.2.4).
        for index in 0..candidates.len() {
            let inherited = &candidates[index];
            if inherited.member.access & access::VARARGS == 0 || inherited.owner == owner {
                continue;
            }
            for candidate in &candidates {
                if candidate.member.access & access::VARARGS == 0
                    && crate::validate::key(&candidate.member)
                        == crate::validate::key(&inherited.member)
                    && (candidate.owner == owner
                        || self.hierarchy(&candidate.owner, at, |c| c.name == inherited.owner)?)
                {
                    candidates[index].member.access &= !access::VARARGS;
                    break;
                }
            }
        }
        Ok(candidates)
    }

    /// Erased applicability alone can leave a more specific but
    /// impossible generic overload in contention. Test argument bounds
    /// without a result target before the specificity tournament (§15.12.2).
    fn applicable_overload(
        &mut self,
        owner: &str,
        call: &Call,
        invocation: Invocation<'_>,
        phase: Phase,
        overloaded: bool,
        at: Node<'_>,
    ) -> Result<Option<Rejection>> {
        if let Some(mismatch) = self.check_arguments(invocation.args, &call.params, phase, at)? {
            return Ok(Some(mismatch));
        }
        if !overloaded
            || (invocation.args.is_empty() && invocation.explicit.is_empty())
            || !call
                .method
                .member
                .signature
                .as_deref()
                .is_some_and(|s| invocation.diamond || s.starts_with('<'))
        {
            return Ok(None);
        }
        let site = crate::generics::Inference {
            receiver: invocation.receiver,
            explicit: invocation.explicit,
            enclosing: invocation.enclosing,
            diamond: invocation.diamond,
            ..Default::default()
        };
        match self.specialize_call(owner, &mut call.clone(), site, invocation.args, at) {
            Ok(_) => Ok(None),
            Err(d) if d.kind == crate::DiagnosticKind::Error => {
                Ok(Some(Rejection::Specialization(Box::new(d))))
            }
            Err(d) => Err(d),
        }
    }

    fn overload_choices(
        &mut self,
        caller: &str,
        MethodSearch {
            lookup,
            name,
            methods: candidates,
            first_scope,
        }: MethodSearch<'_>,
        invocation: Invocation<'_>,
        at: Node<'_>,
    ) -> Result<Vec<MethodCandidate>> {
        let owner = lookup.owner(at)?;
        let overloaded = candidates.len() > 1;
        let receiver = invocation.receiver;
        let mut choices = vec![];
        for (index, candidate) in candidates.into_iter().enumerate() {
            let accessible = self.accessible(lookup.caller(caller), &candidate, at)?;
            let (mut params, ret) =
                self.source_parameters(owner, name, &candidate.member.descriptor, at)?;
            // A type variable may satisfy the erased parameter only via
            // a secondary bound. Check the substituted source formal even
            // for a unique candidate in that case.
            let rejection = if !invocation.explicit.is_empty()
                && candidate
                    .member
                    .signature
                    .as_deref()
                    .is_some_and(|sig| sig.starts_with('<'))
            {
                self.explicit_parameters(
                    owner,
                    crate::generics::Inference {
                        receiver,
                        enclosing: invocation.enclosing,
                        explicit: invocation.explicit,
                        diamond: invocation.diamond,
                        ..Default::default()
                    },
                    &candidate,
                    &mut params,
                    at,
                )?
            } else {
                if !params.is_empty()
                    && candidate.member.signature.is_some()
                    && (overloaded || receiver.iter().any(|t| matches!(t, Ty::Variable(..))))
                {
                    self.closed_parameters(owner, receiver, &candidate, &mut params, at)?;
                }
                None
            };
            let choice = Call {
                deferred_scope: InferenceScope(first_scope + index),
                mixed_dispatch: false,
                unchecked: false,
                method: candidate,
                params,
                ret,
                spread: None,
            };
            choices.push(MethodCandidate {
                accessible,
                call: choice,
                rejection,
            });
        }
        Ok(choices)
    }

    pub(super) fn overload(
        &mut self,
        caller: &str,
        lookup: MethodLookup<'_>,
        name: &str,
        invocation: Invocation<'_>,
        at: Node<'_>,
    ) -> Result<Call> {
        let search = self.search(lookup, name, at)?;
        self.resolve_overload(caller, search, invocation, at)
    }

    /// Potential compatibility can leave a unique declaration before any
    /// poly operand has a target. An expanded tail admits every larger arity.
    pub(super) fn unique_arity(
        &mut self,
        search: &MethodSearch<'_>,
        arity: usize,
        at: Node<'_>,
    ) -> Result<Option<usize>> {
        if search.methods.len() == 1 {
            return Ok(Some(0));
        }
        let mut unique = None;
        for (index, method) in search.methods.iter().enumerate() {
            let (params, _) =
                self.source_parameters(&method.owner, search.name, &method.member.descriptor, at)?;
            if params.len() == arity
                || method.member.access & access::VARARGS != 0 && arity + 1 >= params.len()
            {
                if unique.is_some() {
                    return Ok(None);
                }
                unique = Some(index);
            }
        }
        Ok(unique)
    }

    pub(super) fn search<'a>(
        &mut self,
        lookup: MethodLookup<'a>,
        name: &'a str,
        at: Node<'_>,
    ) -> Result<MethodSearch<'a>> {
        let methods = self.candidates(lookup, name, at)?;
        let first_scope = self.next_scope;
        self.next_scope += methods.len();
        Ok(MethodSearch {
            lookup,
            name,
            methods,
            first_scope,
        })
    }

    pub(super) fn resolve_overload(
        &mut self,
        caller: &str,
        search: MethodSearch<'_>,
        invocation: Invocation<'_>,
        at: Node<'_>,
    ) -> Result<Call> {
        let lookup = search.lookup;
        let name = search.name;
        let owner = lookup.owner(at)?;
        let overloaded = search.methods.len() > 1;
        // Resolve.findDiamond quantifies the class variables alongside
        // each constructor's own variables. The assignment target only
        // constrains the selected invocation (JLS §18.5.1–2).
        let free;
        let mut invocation = invocation;
        if invocation.diamond && overloaded && !invocation.args.is_empty() {
            if invocation.receiver.is_empty() {
                // A raw constructor reference has no receiver slots yet.
                free = self.diamond_arguments(owner, None, at)?;
                invocation.receiver = &free;
            } else if invocation.receiver.iter().any(|arg| *arg != Ty::Wildcard) {
                free = vec![Ty::Wildcard; invocation.receiver.len()];
                invocation.receiver = &free;
            }
        }
        let args = invocation.args;
        let mut choices = self.overload_choices(caller, search, invocation, at)?;
        if !overloaded
            && choices
                .first()
                .is_some_and(|c| c.accessible && c.rejection.is_none() && c.call.params == args)
        {
            return Ok(choices.swap_remove(0).call);
        }
        for phase in [Phase::Strict, Phase::Loose, Phase::Varargs] {
            if phase < invocation.first {
                continue;
            }
            let mut competing = Vec::new();
            for (index, candidate) in choices.iter_mut().enumerate() {
                // Wrong explicit arguments exclude a declaration in every phase.
                if matches!(candidate.rejection, Some(Rejection::TypeArguments(_))) {
                    continue;
                }
                if phase == Phase::Varargs && !candidate.call.expand(args.len()) {
                    continue;
                }
                candidate.rejection = self.applicable_overload(
                    owner,
                    &candidate.call,
                    invocation,
                    phase,
                    overloaded,
                    at,
                )?;
                if candidate.rejection.is_none() {
                    // Resolve.selectBest checks applicability first. A hidden
                    // declaration can explain a failure, but cannot compete.
                    if !candidate.accessible {
                        candidate.rejection = Some(Rejection::Access);
                        continue;
                    }
                    if !overloaded {
                        return Ok(choices.swap_remove(index).call);
                    }
                    competing.push(index);
                }
            }
            if competing.is_empty() {
                continue;
            }
            if competing.len() > 1 && !invocation.explicit.is_empty() {
                for &i in &competing {
                    self.declaration_parameters(owner, &mut choices[i].call, at)?;
                }
            }
            return self.select_method(lookup, choices, competing, invocation.source, at);
        }
        self.failed_overload(owner, name, &choices, invocation, at)
    }

    fn failed_overload(
        &mut self,
        owner: &str,
        name: &str,
        choices: &[MethodCandidate],
        invocation: Invocation<'_>,
        at: Node<'_>,
    ) -> Result<Call> {
        if choices.is_empty() && invocation.source.is_some() && name != "<init>" {
            return Err(crate::diagnostic::missing_method(
                at, owner, name, invocation, self,
            )?);
        }
        if let [candidate] = choices
            && matches!(candidate.rejection, Some(Rejection::Access))
        {
            return Err(self.member_access_error(&candidate.call.method, at));
        }
        if !choices.is_empty()
            && invocation.source.is_some()
            && let Some(failure) = crate::diagnostic::applicability::rejected(
                at,
                owner,
                rejected_methods(
                    (0..choices.len()).collect(),
                    |i| &choices[i].call.method,
                    at,
                    self,
                )?
                .into_iter()
                .map(|i| &choices[i]),
                invocation,
                self,
            )?
        {
            return Err(failure);
        }
        Err(crate::diagnostic::invocation(
            at,
            format!(
                "no applicable method {}.{name}({})",
                owner.replace('/', "."),
                crate::diagnostic::arguments(invocation.args)
            ),
        ))
    }

    // Explicit arguments determine applicability. Resolve.signatureMoreSpecific
    // compares the declaration signatures with the same varargs expansion.
    fn declaration_parameters(
        &mut self,
        owner: &str,
        choice: &mut Call,
        at: Node<'_>,
    ) -> Result<()> {
        let member = &choice.method.member;
        if member
            .signature
            .as_deref()
            .is_some_and(|sig| sig.starts_with('<'))
        {
            let count = choice.params.len();
            choice.params = self
                .source_parameters(owner, &member.name, &member.descriptor, at)?
                .0;
            if choice.spread.is_some() {
                choice.expand(count);
            }
        }
        Ok(())
    }

    fn select_method(
        &mut self,
        lookup: MethodLookup<'_>,
        mut choices: Vec<MethodCandidate>,
        mut competing: Vec<usize>,
        source: Option<&crate::Source>,
        at: Node<'_>,
    ) -> Result<Call> {
        let owner = lookup.owner(at)?;
        let imported = matches!(lookup, MethodLookup::Imported(_));
        // Resolve.findMethod searches Object only if interface lookup failed.
        // A compound type searches its superclass first and keeps concrete
        // implementations of override-equivalent interface methods.
        let method = |i: usize| &choices[i].call.method;
        if competing.len() > 1
            && !imported
            && let Some(&object) = competing
                .iter()
                .find(|&&i| method(i).owner == "java/lang/Object")
        {
            if matches!(lookup, MethodLookup::Intersection(_)) {
                let key = crate::validate::key(&method(object).member);
                competing.retain(|&i| {
                    !method(i).interface || crate::validate::key(&method(i).member) != key
                });
            } else if competing.iter().any(|&i| method(i).interface)
                && self.get(owner, at)?.access & access::INTERFACE != 0
            {
                competing.retain(|&i| method(i).interface);
            }
        }
        let mixed_dispatch = competing.iter().any(|&i| {
            (choices[i].call.method.member.access ^ choices[competing[0]].call.method.member.access)
                & access::STATIC
                != 0
        });
        resolution_order(&mut competing, |i| &choices[i].call.method);
        let selected = most_specific(&competing, at, |i, j| {
            let (a, b) = (&choices[i].call, &choices[j].call);
            let left = self.more_specific(owner, a, b, at)?;
            let right = self.more_specific(owner, b, a, at)?;
            // Override-equivalent declarations can denote the same
            // inherited method. Imports from distinct owners cannot.
            Ok(if left && right && !imported {
                j.cmp(&i)
            } else {
                left.cmp(&right)
            })
        })?;
        let best = match selected {
            Selection::Unique(i) => i,
            Selection::Ambiguous(i, j) => {
                let error = crate::diagnostic::ambiguous_method(
                    at,
                    &choices[i].call.method,
                    &choices[j].call.method,
                    self,
                );
                let Some(source) = source else {
                    return Err(error);
                };
                // AmbiguityError.access returns the first reported
                // method so Attr can continue checking the invocation.
                self.log.at(source, error);
                choices[i].call.method.recovered = true;
                i
            }
        };
        let mut selected = choices.swap_remove(best).call;
        selected.mixed_dispatch = mixed_dispatch;
        Ok(selected)
    }
}

/// Resolve.InapplicableSymbolsError.MostSpecificMap removes overridden
/// declarations. Keep unrelated inherited methods even with equal arity.
/// Prepending each detail reverses the resolution order of declaring scopes.
pub(super) fn rejected_methods<'a>(
    mut indices: Vec<usize>,
    declaration: impl Fn(usize) -> &'a Resolved,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> Result<Vec<usize>> {
    resolution_order(&mut indices, &declaration);
    let mut kept: Vec<usize> = Vec::new();
    let mut remaining = 65_536_usize;
    'candidate: for index in indices {
        let method = declaration(index);
        let mut i = 0;
        while i < kept.len() {
            remaining = remaining
                .checked_sub(1)
                .ok_or_else(|| crate::unsupported(at, "too many override comparisons"))?;
            let old = declaration(kept[i]);
            if method.owner != old.owner
                && (method.member.access | old.member.access) & access::STATIC == 0
                && crate::validate::key(&method.member) == crate::validate::key(&old.member)
            {
                if symbols.hierarchy(&old.owner, at, |c| c.name == method.owner)? {
                    continue 'candidate;
                }
                if symbols.hierarchy(&method.owner, at, |c| c.name == old.owner)? {
                    kept.remove(i);
                    continue;
                }
            }
            i += 1;
        }
        kept.push(index);
    }
    kept.reverse();
    Ok(kept)
}

/// A javac scope chains members in reverse declaration order. The
/// hierarchy walk and import scopes supply the order between owners.
pub(super) fn resolution_order<'a>(indices: &mut [usize], method: impl Fn(usize) -> &'a Resolved) {
    for scope in indices.chunk_by_mut(|a, b| method(*a).owner == method(*b).owner) {
        scope.reverse();
    }
}

/// The last attempted phase supplies the diagnostic for this declaration.
/// An inapplicable method never reaches instruction selection.
pub(super) struct MethodCandidate {
    accessible: bool,
    pub call: Call,
    pub rejection: Option<Rejection>,
}

pub(super) enum TypeArgumentError {
    Count(usize),
    Bound(Ty, Ty),
}

pub(super) enum Rejection {
    Access,
    TypeArguments(Box<TypeArgumentError>),
    Arity,
    Argument(usize),
    Specialization(Box<crate::Error>),
}

pub(super) enum Selection {
    Unique(usize),
    Ambiguous(usize, usize),
}

/// `Resolve.mostSpecific` retains a set of incomparable methods. A new
/// candidate replaces it only when preferred to every member. Otherwise
/// the original pair still determines the diagnostic. The normal path
/// compares one pair per candidate. Bound comparisons on ambiguous input.
pub(super) fn most_specific(
    indices: &[usize],
    at: Node<'_>,
    mut compare: impl FnMut(usize, usize) -> Result<std::cmp::Ordering>,
) -> Result<Selection> {
    let (&first, rest) = indices.split_first().at(at)?;
    let mut best = first;
    let mut rivals = Vec::new();
    let mut remaining = 65_536_usize;
    for &next in rest {
        let mut better = true;
        let mut worse = true;
        for &other in std::iter::once(&best).chain(&rivals) {
            remaining = remaining
                .checked_sub(1)
                .ok_or_else(|| unsupported(at, "too many overload comparisons"))?;
            let preference = compare(next, other)?;
            better &= preference.is_gt();
            worse &= preference.is_lt();
            if !better && !worse {
                break;
            }
        }
        if better {
            best = next;
            rivals.clear();
        } else if !worse {
            rivals.push(next);
        }
    }
    Ok(if let Some(&second) = rivals.first() {
        Selection::Ambiguous(second, best)
    } else {
        Selection::Unique(best)
    })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Phase {
    Strict,
    Loose,
    Varargs,
}

/// Actual types after argument attribution. A mixed poly conditional may
/// already require loose invocation before overload selection.
#[derive(Clone, Copy)]
pub(super) struct Invocation<'a> {
    pub args: &'a [Ty],
    pub explicit: &'a [Ty],
    pub enclosing: Option<&'a Ty>,
    pub receiver: &'a [Ty],
    pub diamond: bool,
    /// Only attribution can report a failed resolution and continue
    /// against its recovery symbol. Probes must return the failure.
    pub source: Option<&'a crate::Source>,
    pub first: Phase,
}

#[derive(Clone)]
pub(super) struct Call {
    pub deferred_scope: InferenceScope,
    /// Both static and instance methods were applicable in the winning
    /// phase. A type-qualified method reference needs both searches.
    pub mixed_dispatch: bool,
    pub unchecked: bool,
    pub method: Resolved,
    pub params: Vec<Ty>,
    pub ret: Ty,
    pub spread: Option<(usize, Ty)>,
}

impl Call {
    fn expand(&mut self, count: usize) -> bool {
        if self.method.member.access & access::VARARGS == 0 {
            return false;
        }
        let Some(Ty::Array(component)) = self.params.pop() else {
            return false;
        };
        self.spread = Some((self.params.len(), (*component).clone()));
        // Check available fixed arguments before reporting too few actuals.
        self.params.resize(count.max(self.params.len()), *component);
        true
    }
}
