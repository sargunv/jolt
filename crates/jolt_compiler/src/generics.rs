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

//! Type arguments survive attribution and Signature emission. The operand
//! stack and member references use erased descriptors (JVMS §4.7.9).
use crate::{
    Node, Required, Result,
    declarations::Unit,
    error, item,
    symbols::{Symbols, qualified},
    types::{InnerType, Ty},
    unsupported,
};
use jolt_classfile::Kind;
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::{collections::HashMap, sync::Arc};

mod functional;
mod inference;
mod lub;
mod projection;

pub(super) use functional::{FunctionalContext, FunctionalTargets};

/// A compound bound has a class superclass even if the first bound
/// used for erasure is an interface.
pub(super) enum MethodBound {
    Single,
    Primary,
    Secondary(Ty),
}

impl Ty {
    pub(super) fn signature(&self) -> String {
        match self {
            Self::Wildcard => "*".into(),
            Self::Extends(bound) => format!("+{}", bound.signature()),
            Self::Super(bound) => format!("-{}", bound.signature()),
            Self::Variable(name, _) => format!("T{name};"),
            Self::Applied(name, args) => {
                let args: String = args.iter().map(Self::signature).collect();
                format!("L{name}<{args}>;")
            }
            Self::Inner(name, inner) => {
                let mut sig = inner.owner.signature();
                sig.pop(); // The suffix precedes the final ';' (JVMS §4.7.9.1).
                sig.push('.');
                sig.push_str(inner.simple_name(name));
                if !inner.arguments.is_empty() {
                    sig.push('<');
                    sig.extend(inner.arguments.iter().map(Self::signature));
                    sig.push('>');
                }
                sig.push(';');
                sig
            }
            Self::Array(t) => format!("[{}", t.signature()),
            _ => self.descriptor(),
        }
    }

    pub(super) fn class_name(&self) -> Option<&str> {
        match self {
            Self::Class(n) | Self::Applied(n, _) | Self::Inner(n, _) | Self::Variable(_, n) => {
                Some(n)
            }
            _ => None,
        }
    }

    pub(super) fn read_type(mut self) -> Self {
        // Substituting ? extends U for T in ? extends T stacks captures.
        while let Self::Extends(upper) = self {
            self = *upper;
        }
        match self {
            Self::Super(_) | Self::Wildcard => Self::Class("java/lang/Object".into()),
            other => other,
        }
    }

    pub(super) fn is_wildcard(&self) -> bool {
        matches!(self, Self::Wildcard | Self::Extends(_) | Self::Super(_))
    }

    pub(super) fn arguments(&self) -> &[Self] {
        match self {
            Self::Applied(_, args) => args,
            Self::Inner(_, inner) => &inner.arguments,
            _ => &[],
        }
    }

    /// Open slots still at their declared bound with the formal variable, or
    /// fill those same slots with the inferred types.
    pub(super) fn substitute_functional(
        &mut self,
        formal: &Self,
        bindings: Option<&HashMap<String, Self>>,
    ) {
        match (self, formal) {
            (slot, Self::Variable(name, bound)) => {
                // A producer's provisional ? extends bound becomes invariant
                // when another functional argument fixes the result variable.
                let current = match &*slot {
                    Self::Extends(t) if bindings.is_some() => t.as_ref(),
                    other => other,
                };
                if matches!(current, Self::Class(n) if n == bound)
                    && let Some(input) = bindings.map_or(Some(formal), |b| b.get(name))
                {
                    slot.clone_from(input);
                }
            }
            (Self::Array(t), Self::Array(f))
            | (Self::Super(t), Self::Super(f))
            | (Self::Extends(t), Self::Extends(f)) => {
                t.substitute_functional(f, bindings);
            }
            (Self::Applied(n, actual), Self::Applied(m, formals)) if n == m => {
                for (arg, formal) in actual.iter_mut().zip(formals) {
                    arg.substitute_functional(formal, bindings);
                }
            }
            _ => (),
        }
    }

    pub(super) fn any_variable(&self, test: impl Fn(&str) -> bool + Copy) -> bool {
        match self {
            Self::Variable(name, _) => test(name),
            Self::Array(ty) | Self::Extends(ty) | Self::Super(ty) => ty.any_variable(test),
            _ => {
                self.arguments().iter().any(|ty| ty.any_variable(test))
                    || self
                        .enclosing_type()
                        .is_some_and(|ty| ty.any_variable(test))
            }
        }
    }

    pub(super) fn shares_variable(&self, inputs: &[Ty]) -> bool {
        self.any_variable(|name| inputs.iter().any(|ty| ty.any_variable(|var| var == name)))
    }

    /// An unconstrained variable in a covariant result may still be
    /// inferred from the operand, e.g. Stream<? extends R> in flatMap.
    pub(super) fn has_open_argument(&self) -> bool {
        self.arguments()
            .iter()
            .any(|arg| matches!(arg, Ty::Extends(t) if matches!(t.as_ref(), Ty::Class(n) if n == "java/lang/Object")))
    }

    /// A thrown type variable can be constrained by the result of a
    /// supplier. The functional descriptor is grounded before lowering
    /// and still carries the variable's upper bound at this point.
    pub(super) fn exception_bound(&self) -> bool {
        matches!(
            self.class_name(),
            Some("java/lang/Throwable" | "java/lang/Exception")
        )
    }

    pub(super) fn infer_lambda_result(&self, target: &Ty) -> bool {
        self.class_name() == Some("java/lang/Object")
            || self.has_open_argument()
            || matches!(self, Ty::Class(_)) && target.arguments().iter().any(|arg| {
                matches!(arg, Ty::Extends(bound) if **bound == *self || self.exception_bound())
            })
    }

    pub(super) fn enclosing_type(&self) -> Option<&Self> {
        match self {
            Self::Inner(_, inner) => Some(&inner.owner),
            _ => None,
        }
    }

    pub(super) fn with_owner(self, owner: Self) -> Self {
        let (name, arguments) = match self {
            Self::Class(name) => (name, Vec::new()),
            Self::Applied(name, args) => (name, args),
            _ => return self,
        };
        Self::Inner(name, Box::new(InnerType { owner, arguments }))
    }
}

type Variables<'a> = Vec<(&'a str, Vec<Ty>)>;

/// Function type after adapting the declaring interface's arguments.
pub(super) struct FunctionType {
    pub bounds: Vec<Vec<Ty>>,
    pub throws: Vec<Ty>,
    pub parameters: Vec<Ty>,
    pub result: Ty,
}

/// A wildcard capture is fresh at each use (§5.1.10). An intersection
/// has the same identity wherever its ordered bounds recur. Both
/// erase to one class or interface at the bytecode boundary.
#[derive(Default)]
pub(super) struct Captures {
    next: usize,
    wildcards: HashMap<String, Ty>,
    intersections: HashMap<String, Arc<[Ty]>>,
    wildcard_bounds: HashMap<String, Arc<[Ty]>>,
    names: HashMap<Arc<[Ty]>, String>,
}

impl Captures {
    pub(super) fn wildcard(&self, name: &str) -> Option<&Ty> {
        self.wildcards.get(name)
    }

    pub(super) fn lower_bound(&self, name: &str) -> Option<&Ty> {
        match self.wildcard(name)? {
            Ty::Super(lower) => Some(lower),
            _ => None,
        }
    }

    // An unknown subtype of A & B can be read as either bound. It cannot
    // be assigned an arbitrary value that happens to implement both.
    fn read_bounds(&self, name: &str) -> Option<&Arc<[Ty]>> {
        self.intersections
            .get(name)
            .or_else(|| self.wildcard_bounds.get(name))
    }

    fn fresh(&mut self) -> String {
        let name = format!("capture#{}", self.next);
        self.next += 1;
        name
    }
}

impl Symbols<'_> {
    /// A function descriptor's variables are local to a single reference.
    /// Expose their parameterized upper bounds during overload resolution
    /// without replacing X with its bound (which would break X -> X).
    pub(super) fn with_sam_bounds<T>(
        &mut self,
        bounds: &[Vec<Ty>],
        check: impl FnOnce(&mut Self) -> T,
    ) -> T {
        if bounds.is_empty() {
            return check(self);
        }
        let variables = bounds
            .iter()
            .enumerate()
            .filter(|(_, list)| {
                list.len() > 1 || list.first().is_some_and(|b| !b.arguments().is_empty())
            })
            .map(|(i, list)| (format!("#sam:{i}"), Arc::from(list.as_slice())));
        self.with_bounds(variables, check)
    }

    /// Arguments and the result target can satisfy constraints through a
    /// secondary bound. Keep each variable's identity while checking the
    /// invocation and substituting its recursive bounds.
    pub(super) fn with_argument_bounds<'a, T>(
        &mut self,
        unit: &Unit<'_>,
        args: impl IntoIterator<Item = &'a Ty>,
        at: Node<'_>,
        check: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let mut variables = Vec::new();
        // A constraint can expose variables nested in an argument, e.g.
        // passing Future<C> and Callback<AutoCloseable> to a method with
        // parameters Future<T>, Callback<? super T> when C has that bound.
        let mut args = args.into_iter();
        let mut nested = Vec::new();
        loop {
            let indirect = !nested.is_empty();
            let Some(arg) = nested.pop().or_else(|| args.next()) else {
                break;
            };
            let Ty::Variable(name, _) = arg else {
                match arg {
                    Ty::Array(t) | Ty::Extends(t) | Ty::Super(t) => nested.push(t.as_ref()),
                    Ty::Applied(_, args) => nested.extend(args),
                    Ty::Inner(_, inner) => {
                        nested.push(&inner.owner);
                        nested.extend(&inner.arguments);
                    }
                    _ => {}
                }
                continue;
            };
            if name.contains('#') || self.captures.read_bounds(name).is_some() {
                continue;
            }
            if variables.iter().any(|(key, _)| key == name) {
                continue;
            }
            let Some(parameter) = variable(name, at) else {
                continue;
            };
            let Some((list, _)) = declared_bounds(parameter)? else {
                continue;
            };
            // Member lookup on a direct argument needs its parameterized
            // first bound. For nested arguments only install intersection
            // bounds, keeping recursive arguments like Enum<K> invariant.
            if let Some(j::TypeBound::ClassType(c)) = list.bounds()
                && (indirect
                    || !c
                        .segments()
                        .at(at)?
                        .elements()
                        .filter_map(item)
                        .any(|segment| segment.type_arguments().is_some()))
            {
                continue;
            }
            let mut types = bounds(list)?
                .into_iter()
                .map(|t| self.ty(unit, t))
                .collect::<Result<Vec<_>>>()?;
            // U extends T must still widen to T itself, even when T's
            // other bounds supply the constraint being checked.
            if let Some(direct) = parameter.bounds().filter(|&direct| direct != list) {
                types.insert(0, self.ty(unit, bounds(direct)?[0])?);
            }
            variables.push((name.clone(), Arc::from(types)));
        }
        self.with_bounds(variables, check)
    }

    fn with_bounds<T>(
        &mut self,
        variables: impl IntoIterator<Item = (String, Arc<[Ty]>)>,
        check: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let mut installed = Vec::new();
        for (name, bounds) in variables {
            let prior = self.captures.wildcard_bounds.insert(name.clone(), bounds);
            installed.push((name, prior));
        }
        let result = check(self);
        for (name, prior) in installed {
            if let Some(old) = prior {
                self.captures.wildcard_bounds.insert(name, old);
            } else {
                self.captures.wildcard_bounds.remove(&name);
            }
        }
        result
    }

    /// Intern nonempty, ordered class and interface bounds. The first
    /// bound determines the erasure (JLS §4.6).
    pub(super) fn intersection(&mut self, mut bounds: Vec<Ty>) -> Ty {
        if bounds.len() == 1 {
            return bounds.remove(0);
        }
        let erasure = bounds[0]
            .class_name()
            .expect("named intersection bound")
            .to_owned();
        let name = if let Some(name) = self.captures.names.get(bounds.as_slice()) {
            name.clone()
        } else {
            let name = self.captures.fresh();
            let bounds: Arc<[Ty]> = bounds.into();
            self.captures
                .names
                .insert(Arc::clone(&bounds), name.clone());
            self.captures.intersections.insert(name.clone(), bounds);
            name
        };
        Ty::Variable(name, erasure)
    }

    pub(super) fn read_bounds(&self, ty: &Ty) -> Option<Arc<[Ty]>> {
        let Ty::Variable(name, _) = ty else {
            return None;
        };
        self.captures.read_bounds(name).cloned()
    }

    pub(super) fn intersection_bounds(&self, ty: &Ty) -> Option<Arc<[Ty]>> {
        let Ty::Variable(name, _) = ty else {
            return None;
        };
        self.captures.intersections.get(name).cloned()
    }
}

pub(super) struct LocalScope {
    base: Option<Ty>,
    variables: HashMap<String, Ty>,
}

// The grammar is self-delimiting. Bound nesting independently of source
// parser depth since signatures may originate in third-party JARs.
struct Signature<'a> {
    rest: &'a str,
    bindings: HashMap<String, Ty>,
    mode: ReadMode,
}

#[derive(PartialEq, Eq)]
enum ReadMode {
    Infer,
    // An unresolved T in ? extends T must not become a reifiable
    // ? extends Object during unchecked conversion checks.
    Preserve,
    // A wildcard target contributes an inequality. Resolve an exact
    // occurrence of the same variable first (JLS §18.2.3).
    Target(Vec<(String, Ty)>),
    // A target such as Predicate<? super K> contributes K <: T. Keep
    // it separate from equality until the operands have been attributed.
    ResultLower(Vec<(String, Ty)>),
    References {
        names: std::collections::HashSet<String>,
        dependent: bool,
    },
    Constraints {
        upper: Vec<(String, Ty)>,
        lower: Vec<(String, Ty)>,
    },
    Closed,
    Ground {
        dependent: bool,
    },
}

impl<'a> Signature<'a> {
    fn new(rest: &'a str) -> Self {
        Self {
            rest,
            bindings: HashMap::new(),
            mode: ReadMode::Infer,
        }
    }
    fn eat(&mut self, c: char) -> bool {
        if let Some(rest) = self.rest.strip_prefix(c) {
            self.rest = rest;
            true
        } else {
            false
        }
    }
    fn parameters(&mut self) -> Option<Vec<&'a str>> {
        Some(
            self.declarations()?
                .into_iter()
                .map(|(name, _)| name)
                .collect(),
        )
    }

    fn bind_explicit(
        &mut self,
        variables: &Variables<'_>,
        actuals: &[Ty],
    ) -> std::result::Result<(), usize> {
        if variables.len() != actuals.len() {
            return Err(variables.len());
        }
        for ((name, _), ty) in variables.iter().zip(actuals) {
            self.bindings.insert((*name).to_owned(), ty.clone());
        }
        Ok(())
    }

    fn inputs(&mut self, mode: ReadMode) -> Option<Vec<Ty>> {
        self.mode = mode;
        let mut inputs = Vec::new();
        while !self.eat(')') {
            inputs.push(self.read(None, 0)?);
        }
        Some(inputs)
    }

    /// The interface parameter returned directly by a SAM, e.g. slot
    /// one in Function<A, R>. A method variable may shadow that name.
    fn result_slot(mut self, method: &Member) -> Option<usize> {
        let sig = method.signature.as_deref()?.strip_prefix('(')?;
        let (inputs, result) = sig.split_once(")T")?;
        let (variable, _) = result.split_once(';')?;
        // An implicitly typed lambda cannot use its body to infer
        // its own parameter type during applicability (§15.12.2.2).
        if inputs.contains(&format!("T{variable};")) {
            return None;
        }
        self.parameters()?.iter().position(|&name| name == variable)
    }

    /// Bind all method variables before reading any bounds. JLS §8.4.4
    /// compares them by position, including recursive and forward references.
    fn positional_parameters(&mut self, at: Node<'_>) -> Result<Variables<'a>> {
        let failed = || unsupported(at, "generic method bounds");
        let names = Self::new(self.rest).parameters().ok_or_else(failed)?;
        for (index, name) in names.into_iter().enumerate() {
            self.bindings.insert(
                name.into(),
                Ty::Variable(format!("#sam:{index}"), "java/lang/Object".into()),
            );
        }
        self.declarations().ok_or_else(failed)
    }

    /// The class file descriptor needs each variable's actual erasure.
    /// Keep the ordered declaration for lookup even though specificity
    /// compares bound sets. Follow aliases with a fixed depth limit.
    fn functional_bounds(&mut self, at: Node<'_>) -> Result<Vec<Vec<Ty>>> {
        self.mode = ReadMode::Closed;
        let variables = self.positional_parameters(at)?;
        for (index, (name, bounds)) in variables.iter().enumerate() {
            let mut first = bounds.first().at(at)?;
            let mut depth = 0;
            while let Ty::Variable(var, _) = first
                && let Some(parent) = var.strip_prefix("#sam:")
            {
                if depth == 64 {
                    return Err(unsupported(at, "functional bound chain exceeds 64"));
                }
                depth += 1;
                first = variables
                    .get(parent.parse::<usize>().ok().at(at)?)
                    .and_then(|(_, b)| b.first())
                    .at(at)?;
            }
            let erasure = first
                .class_name()
                .ok_or_else(|| unsupported(at, "functional bound erasure"))?;
            self.bindings.insert(
                (*name).into(),
                Ty::Variable(format!("#sam:{index}"), erasure.into()),
            );
        }
        Ok(variables.into_iter().map(|(_, bounds)| bounds).collect())
    }

    // The first bound determines erasure. Keep the additional nominal bounds
    // too, so a method variable cannot be bound to an unrelated class.
    fn declarations(&mut self) -> Option<Variables<'a>> {
        let mut names = vec![];
        if self.eat('<') {
            while !self.eat('>') {
                let (name, rest) = self.rest.split_once(':')?;
                self.rest = rest;
                let mut bounds = Vec::new();
                if !self.rest.starts_with(':') {
                    bounds.push(self.read(None, 0)?);
                }
                while self.eat(':') {
                    bounds.push(self.read(None, 0)?);
                }
                // A bound mentioning another formal cannot determine the
                // ground argument. Check it after all wildcards are gone.
                if self.mode == (ReadMode::Ground { dependent: true }) {
                    bounds.clear();
                    self.mode = ReadMode::Ground { dependent: false };
                }
                // Only a dependent bound can be recursive. An independent
                // intersection already has its final identity.
                if let ReadMode::References { dependent, .. } = &mut self.mode
                    && !std::mem::take(dependent)
                {
                    bounds.clear();
                }
                names.push((name, bounds));
            }
        }
        Some(names)
    }
    /// Each suffix in `LOuter<TT;>.Inner<TU;>;` has its own arguments.
    /// Limit the number of suffixes as well as type argument nesting.
    fn class_type(&mut self, hint: Option<&Ty>, mut depth: usize) -> Option<Ty> {
        let mut outer: Option<Ty> = None;
        loop {
            let end = self.rest.find([';', '<', '.'])?;
            if end == 0 || depth >= 32 {
                return None;
            }
            let segment = &self.rest[..end];
            self.rest = &self.rest[end..];
            let name = if let Some(parent) = &outer {
                format!("{}${segment}", parent.class_name()?)
            } else {
                segment.to_owned()
            };
            let ty = if self.eat('<') {
                let matching = match hint {
                    Some(Ty::Inner(_, inner)) if inner.owner.class_name() == Some(&name) => {
                        Some(&inner.owner)
                    }
                    Some(Ty::Super(lower))
                        if matches!(self.mode, ReadMode::Target(_))
                            && lower.class_name() == Some(&name) =>
                    {
                        Some(lower.as_ref())
                    }
                    Some(Ty::Extends(upper)) if upper.class_name() == Some(&name) => {
                        Some(upper.as_ref())
                    }
                    _ => hint,
                };
                let mut args = vec![];
                while !self.eat('>') {
                    let actual = matching.and_then(|t| t.arguments().get(args.len()));
                    args.push(self.read(actual, depth + 1)?);
                }
                Ty::Applied(name, args)
            } else {
                Ty::Class(name)
            };
            let ty = if let Some(owner) = outer {
                ty.with_owner(owner)
            } else {
                ty
            };
            if self.eat(';') {
                return Some(ty);
            }
            if !self.eat('.') {
                return None;
            }
            outer = Some(ty);
            depth += 1;
        }
    }

    fn read(&mut self, hint: Option<&Ty>, depth: usize) -> Option<Ty> {
        if depth >= 32 {
            return None;
        }
        let (tag, rest) = self.rest.split_at_checked(1)?;
        self.rest = rest;
        let hint = match (&mut self.mode, tag, hint) {
            // An upper bound of Object adds no constraint. In particular,
            // the still-open E in new ArrayList<>(List.of("x")) gives
            // the inner call a provisional Collection<? extends Object>.
            (ReadMode::Target(_), "T", Some(Ty::Extends(bound))) if matches!(bound.as_ref(), Ty::Class(name) if name == "java/lang/Object") => {
                None
            }
            (ReadMode::Target(ranges), "T", Some(Ty::Super(_) | Ty::Extends(_))) => {
                let (name, _) = self.rest.split_once(';')?;
                ranges.push((name.into(), hint?.clone()));
                None
            }
            (ReadMode::Constraints { lower, .. }, "+", arg) if self.rest.starts_with('T') => {
                if let Some(arg) = arg
                    && *arg != Ty::Null
                    && let Some((name, _)) =
                        self.rest.strip_prefix('T').and_then(|s| s.split_once(';'))
                {
                    lower.push((name.into(), arg.clone().read_type()));
                }
                None
            }
            (ReadMode::Constraints { upper, .. }, "-", Some(mut arg)) => {
                // Types.containsType compares lower bounds without capture.
                // In an array component, ? super S <= ? super T gives
                // T <: S. A capture variable retains its own identity.
                while let Ty::Super(bound) = arg {
                    arg = bound;
                }
                if matches!(arg, Ty::Null | Ty::Wildcard | Ty::Extends(_)) {
                    None
                } else if let Some((name, _)) =
                    self.rest.strip_prefix('T').and_then(|s| s.split_once(';'))
                {
                    upper.push((name.into(), arg.clone()));
                    None
                } else {
                    Some(arg)
                }
            }
            _ => hint,
        };
        let ty = match tag {
            "*" => Ty::Wildcard,
            "+" => Ty::Extends(Box::new(self.read(hint, depth + 1)?)),
            "-" => {
                let lower = self.read(hint, depth + 1)?;
                Ty::Super(match lower {
                    Ty::Extends(upper) => upper,
                    other => Box::new(other),
                })
            }
            "T" => self.read_variable(hint, depth)?,
            "L" => self.class_type(hint, depth)?,
            "[" => Ty::Array(Box::new(self.read(
                if let Some(Ty::Array(t)) = hint {
                    Some(t)
                } else {
                    None
                },
                depth + 1,
            )?)),
            "B" => Ty::Byte,
            "C" => Ty::Char,
            "D" => Ty::Double,
            "F" => Ty::Float,
            "I" => Ty::Int,
            "J" => Ty::Long,
            "S" => Ty::Short,
            "Z" => Ty::Boolean,
            "V" => Ty::Void,
            _ => return None,
        };
        Some(ty)
    }

    fn read_variable(&mut self, hint: Option<&Ty>, depth: usize) -> Option<Ty> {
        if let ReadMode::Ground { dependent } = &mut self.mode {
            *dependent = true;
        }
        let (var, rest) = self.rest.split_once(';')?;
        self.rest = rest;
        if matches!(self.mode, ReadMode::Preserve | ReadMode::Closed) {
            return self.bindings.get(var).cloned().or_else(|| {
                (self.mode == ReadMode::Preserve)
                    .then(|| Ty::Variable(var.into(), "java/lang/Object".into()))
            });
        }
        if let ReadMode::References { names, dependent } = &mut self.mode {
            *dependent = true;
            names.insert(var.to_owned());
        }
        // An abrupt or null-only lambda leaves its SAM result
        // open. Match the slot for this argument without binding
        // the variable used by the result and throws clauses.
        if depth > 0 && hint == Some(&Ty::Null) {
            return Some(Ty::Null);
        }
        if let Some(argument) = hint
            && argument.kind() == Kind::Ref
            && *argument != Ty::Null
        {
            let argument = match argument {
                Ty::Extends(bound) | Ty::Super(bound) => bound.as_ref(),
                other => other,
            };
            if *argument != Ty::Wildcard {
                self.bindings
                    .entry(var.to_owned())
                    .or_insert_with(|| argument.clone());
            }
        }
        Some(
            self.bindings
                .get(var)
                .cloned()
                .unwrap_or_else(|| Ty::Class("java/lang/Object".into())),
        )
    }
}

impl Symbols<'_> {
    /// Loose invocation conversion gives a reference formal the wrapper
    /// of a primitive operand during both target selection and checking.
    pub(super) fn boxed_arguments(types: &[Ty], params: &[Ty]) -> Vec<Ty> {
        types
            .iter()
            .zip(params)
            .map(|(ty, param)| {
                if param.kind() == Kind::Ref
                    && let Some(wrapper) = ty.wrapper()
                {
                    Ty::Class(wrapper.into())
                } else {
                    ty.clone()
                }
            })
            .collect()
    }

    /// Resolve.rawInstantiate starts with the method as a member of its
    /// receiver. A raw member uses the erased descriptor instead (§4.8).
    fn invocation_reader<'m>(
        &mut self,
        owner: &str,
        candidate: &'m crate::symbols::Resolved,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Option<(Signature<'m>, Variables<'m>)>> {
        let Some(sig) = candidate.member.signature.as_deref() else {
            return Ok(None);
        };
        let inherited;
        let static_method = candidate.member.access & jolt_classfile::access::STATIC != 0;
        let site = if !static_method && owner != candidate.owner {
            inherited = self
                .supertype(&site.receiver_type(owner), &candidate.owner, at)?
                .at(at)?;
            Inference {
                receiver: inherited.arguments(),
                enclosing: inherited.enclosing_type(),
                ..site
            }
        } else {
            site
        };
        if !static_method
            && !site.diamond
            && self.raw_member(&candidate.owner, site.receiver, site.enclosing, at)?
        {
            return Ok(None);
        }
        self.method_signature(
            &candidate.owner,
            sig,
            Inference {
                receiver: site.receiver,
                enclosing: site.enclosing,
                diamond: site.diamond,
                ..Inference::default()
            },
            at,
        )
        .map(Some)
    }

    /// Check applicability after substituting explicit arguments (§15.12.2.2).
    pub(super) fn explicit_parameters(
        &mut self,
        owner: &str,
        site: Inference<'_>,
        candidate: &crate::symbols::Resolved,
        params: &mut [Ty],
        at: Node<'_>,
    ) -> Result<Option<crate::symbols::Rejection>> {
        use crate::symbols::{Rejection, TypeArgumentError};
        // Resolve.rawInstantiate checks type arguments only if the member
        // type at this site is still polymorphic. A raw receiver erases it.
        let Some((mut reader, variables)) = self.invocation_reader(owner, candidate, site, at)?
        else {
            return Ok(None);
        };
        if variables.is_empty() {
            return Ok(None);
        }
        if let Err(count) = reader.bind_explicit(&variables, site.explicit) {
            return Ok(Some(Rejection::TypeArguments(Box::new(
                TypeArgumentError::Count(count),
            ))));
        }
        let sig = candidate.member.signature.as_deref().at(at)?;
        if let Some((actual, bound)) = self.unsatisfied_bound(&mut reader, sig, at)? {
            return Ok(Some(Rejection::TypeArguments(Box::new(
                TypeArgumentError::Bound(actual, bound),
            ))));
        }
        if let Some(mut formals) = reader.inputs(ReadMode::Closed)
            && formals.len() == params.len()
        {
            params.swap_with_slice(&mut formals);
        }
        Ok(None)
    }

    /// Overload selection sees the class's actual type arguments before
    /// erasure (§15.12.2). Unbound method variables need inference.
    pub(super) fn closed_parameters(
        &mut self,
        owner: &str,
        receiver: &[Ty],
        candidate: &crate::symbols::Resolved,
        params: &mut [Ty],
        at: Node<'_>,
    ) -> Result<()> {
        let Some(inputs) = candidate
            .member
            .signature
            .as_deref()
            .and_then(|s| s.strip_prefix('('))
            .and_then(|s| s.split_once(')'))
            .map(|(params, _)| params)
        else {
            return Ok(());
        };
        let mut input = Signature::new(inputs);
        input.mode = ReadMode::Closed;
        if inputs.contains('T') && candidate.member.access & jolt_classfile::access::STATIC == 0 {
            let inherited;
            let args = if candidate.owner == owner {
                receiver
            } else {
                inherited = self.supertype_arguments(
                    &Ty::Applied(owner.to_owned(), receiver.to_vec()),
                    &candidate.owner,
                    at,
                )?;
                &inherited
            };
            if !args.is_empty()
                && let Some(sig) = &self.get(&candidate.owner, at)?.signature
            {
                let names = Signature::new(sig).parameters().at(at)?;
                for (name, arg) in names.into_iter().zip(args) {
                    if !matches!(arg, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)) {
                        input.bindings.insert(name.to_owned(), arg.clone());
                    }
                }
            }
        }
        for param in params {
            let Some(formal) = input.read(None, 0) else {
                break;
            };
            *param = formal;
        }
        Ok(())
    }
}

/// Most declared parameters have the sole bound Object. Recognize these
/// without allocating a type per parameter or deferring any bound checks.
pub(super) fn parameter_shape(signature: &str) -> Option<(usize, bool)> {
    let mut input = Signature::new(signature);
    if !input.eat('<') {
        return Some((0, false));
    }
    let mut count = 0;
    while !input.eat('>') {
        let (_, rest) = input.rest.split_once(':')?;
        let Some(rest) = rest
            .strip_prefix("Ljava/lang/Object;")
            .filter(|s| !s.starts_with(':'))
        else {
            return Some((Signature::new(signature).declarations()?.len(), true));
        };
        input.rest = rest;
        count += 1;
    }
    Some((count, false))
}

impl Symbols<'_> {
    /// Local and anonymous declarations can name type variables from
    /// the enclosing method. Retain those bindings for signature readers.
    pub(super) fn enter_local_scope(
        &mut self,
        unit: &Unit<'_>,
        owner: &str,
        base: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let mut variables = HashMap::new();
        for node in std::iter::successors(at.parent(), |n| n.parent()) {
            for parameter in parameters(node)
                .and_then(j::TypeParameterList::parameters)
                .into_iter()
                .flat_map(j::TypeParameterSeparatedList::elements)
                .filter_map(item)
            {
                let name = j::lexical_text(parameter.name().at(at)?);
                if !variables.contains_key(name.as_ref())
                    && let Some(ty) = self.variable_type(unit, &name, at)?
                {
                    variables.insert(name.into_owned(), ty);
                }
            }
            if static_boundary(node) {
                break;
            }
        }
        let base = base.filter(|ty| !ty.arguments().is_empty()).cloned();
        if !variables.is_empty() || base.is_some() {
            self.local_scopes
                .insert(owner.into(), LocalScope { base, variables });
        }
        Ok(())
    }

    fn member_reader<'s>(&self, owner: &str, signature: &'s str) -> Signature<'s> {
        let mut reader = Signature::new(signature);
        if let Some(scope) = self.local_scopes.get(owner) {
            reader.bindings.clone_from(&scope.variables);
        }
        reader
    }

    /// Reconstruct the declaring type from its own class signature even
    /// for binary dependencies. These variables stand for the declaration's
    /// formals, independent of substitutions in the current subclass.
    pub(super) fn generic_declaration(&mut self, name: &str, at: Node<'_>) -> Result<Ty> {
        let sig = self.get(name, at)?.signature.as_deref().at(at)?;
        let args = Signature::new(sig)
            .parameters()
            .at(at)?
            .into_iter()
            .map(|var| Ty::Variable(var.into(), "java/lang/Object".into()))
            .collect();
        Ok(Ty::Applied(name.into(), args))
    }

    /// Does this class declare type parameters omitted by the receiver?
    pub(super) fn raw_receiver(&mut self, owner: &str, args: &[Ty], at: Node<'_>) -> Result<bool> {
        Ok(args.is_empty()
            && self
                .get(owner, at)?
                .signature
                .as_deref()
                .is_some_and(|sig| sig.starts_with('<')))
    }

    /// JLS §4.8. An inner member of a raw type is itself raw, even when
    /// the member declares no parameters. A parameterized owner is retained
    /// on `Ty::Inner`. An erased receiver needs the declaration's owner chain.
    pub(super) fn raw_member(
        &mut self,
        owner: &str,
        args: &[Ty],
        enclosing: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<bool> {
        if !args.is_empty() || enclosing.is_some() || !owner.contains('$') {
            return self.raw_receiver(owner, args, at);
        }
        let mut name = std::borrow::Cow::Borrowed(owner);
        for _ in 0..64 {
            if self.raw_receiver(&name, &[], at)? {
                return Ok(true);
            }
            // A local class can capture an instance without being a member.
            if self.local_types.get(&name).is_some_and(|c| !c.member) {
                return Ok(false);
            }
            let Some(outer) = &self.get(&name, at)?.enclosing_class else {
                return Ok(false);
            };
            name = std::borrow::Cow::Owned(outer.clone());
        }
        Err(unsupported(at, "enclosing type chain exceeds 64"))
    }

    /// Substitute arguments of the declaring class, including through a
    /// non-generic subclass. The member descriptor remains erased for linkage.
    pub(super) fn field_type(
        &mut self,
        unit: &Unit<'_>,
        field: &crate::symbols::Resolved,
        receiver: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<(Ty, bool)> {
        let member = &field.member;
        // Read a field through its parameterized bound before substituting
        // the member's signature. Erasure alone loses e.g. Holder<String>.
        // Attr.selectSym follows a captured variable to its upper bound
        // before capturing the site for a subsequent field selection.
        let upper = receiver.and_then(|ty| self.capture_upper(ty));
        let receiver = upper.as_ref().or(receiver);
        let bounds = receiver.and_then(|ty| self.read_bounds(ty));
        let declared = if bounds.is_none()
            && member.signature.is_some()
            && let Some(Ty::Variable(name, _)) = receiver
        {
            self.source_bound(unit, name, at)?
        } else {
            None
        };
        let receiver = bounds
            .as_deref()
            .and_then(|b| b.first())
            .or(declared.as_ref())
            .or(receiver);
        let mut captured;
        let receiver = if let Some(ty) = receiver
            && member.signature.is_some()
            && std::iter::successors(Some(ty), |t| t.enclosing_type())
                .any(|t| t.arguments().iter().any(Ty::is_wildcard))
        {
            captured = ty.clone();
            self.capture_arguments(std::slice::from_mut(&mut captured), at)?;
            Some(&captured)
        } else {
            receiver
        };
        self.member_with_erasure(
            &field.owner,
            &member.descriptor,
            member.signature.as_deref(),
            receiver,
            at,
        )
    }

    /// Fields and record components use the same descriptor and signature grammar.
    pub(super) fn member_type(
        &mut self,
        owner: &str,
        descriptor: &str,
        signature: Option<&str>,
        receiver: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<Ty> {
        Ok(self
            .member_with_erasure(owner, descriptor, signature, receiver, at)?
            .0)
    }

    /// A write through a raw receiver warns only if erasure changes
    /// the declared field type. Reads use the same type without a warning.
    fn member_with_erasure(
        &mut self,
        owner: &str,
        descriptor: &str,
        signature: Option<&str>,
        receiver: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<(Ty, bool)> {
        let Some(signature) = signature else {
            return Ok((Ty::parse(descriptor, at)?, false));
        };
        let mut reader = self.member_reader(owner, signature);
        let mut substituted = false;
        if let Some(ty) = receiver {
            // An inherited field can refer to variables of an enclosing
            // instance of the declaring class (Outer<T>.Cursor.current).
            let projected;
            let declaring = if ty.class_name() == Some(owner) && self.read_bounds(ty).is_none() {
                ty
            } else {
                projected = self.supertype(ty, owner, at)?;
                let Some(ref declaring) = projected else {
                    return Ok((Ty::parse(descriptor, at)?, false));
                };
                declaring
            };
            self.bind_enclosing(&mut reader, declaring.enclosing_type(), at)?;
            substituted = declaring.enclosing_type().is_some();
            let arguments = declaring.arguments();
            if self.raw_member(owner, arguments, declaring.enclosing_type(), at)? {
                return Ok((Ty::parse(descriptor, at)?, signature != descriptor));
            }
            if !arguments.is_empty() {
                let sig = self.get(owner, at)?.signature.as_deref().at(at)?;
                let names = Signature::new(sig).parameters().at(at)?;
                for (name, value) in names.into_iter().zip(arguments) {
                    reader.bindings.insert(name.into(), value.clone());
                }
                substituted = true;
            }
        } else if let Some(name) = signature
            .strip_prefix('T')
            .and_then(|s| s.strip_suffix(';'))
            && variable(name, at).is_some()
            && let Ty::Class(bound) = Ty::parse(descriptor, at)?
        {
            return Ok((Ty::Variable(name.into(), bound), false));
        }
        if let Some(ty) = reader.read(None, 0)
            && reader.rest.is_empty()
            && (substituted || ty.descriptor() == descriptor)
        {
            return Ok((ty, false));
        }
        Ok((Ty::parse(descriptor, at)?, false))
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum FunctionalOperand {
    #[default]
    None,
    Lambda,
    Reference,
}

/// Receiver substitution and result constraints at a poly invocation.
#[derive(Clone, Copy, Default)]
pub(super) struct Inference<'a> {
    pub receiver: &'a [Ty],
    pub enclosing: Option<&'a Ty>,
    pub target: Option<&'a Ty>,
    pub explicit: &'a [Ty],
    /// Already attributed operands constrain the target of a later poly expression.
    pub prior: &'a [Ty],
    /// Parameterized operands known before lowering the first argument.
    /// Null supplies no constraint for an unknown expression.
    pub hints: &'a [Ty],
    pub diamond: bool,
    /// The operand being targeted is itself a poly constructor call.
    pub nested_diamond: bool,
    pub functional: FunctionalOperand,
    pub unchecked: bool,
}

impl Inference<'_> {
    pub(super) fn receiver_type(self, owner: &str) -> Ty {
        let ty = Ty::Applied(owner.into(), self.receiver.to_vec());
        if let Some(outer) = self.enclosing {
            ty.with_owner(outer.clone())
        } else {
            ty
        }
    }
}

impl Symbols<'_> {
    /// Re-read the bounds with all class variables substituted, including
    /// recursive bounds such as `T extends Comparable<T>`.
    fn argument_bounds<'a>(sig: &'a str, args: &[Ty], at: Node<'_>) -> Result<Variables<'a>> {
        let failed = || unsupported(at, "generic class bounds");
        let mut reader = Signature::new(sig);
        for (name, arg) in Signature::new(sig)
            .parameters()
            .ok_or_else(failed)?
            .into_iter()
            .zip(args)
        {
            reader.bindings.insert(name.into(), arg.clone());
        }
        reader.declarations().ok_or_else(failed)
    }

    /// An unbounded or lower-bounded wildcard still has every upper bound
    /// from its declaration (JLS §5.1.10). Project the formal names first
    /// to locate each wildcard after inheritance reorders the parameters.
    pub(super) fn wildcard_bounds(
        &mut self,
        from: &Ty,
        target: &str,
        at: Node<'_>,
    ) -> Result<Vec<Vec<Ty>>> {
        let name = from.class_name().at(at)?;
        if from.arguments().is_empty() {
            return Ok(vec![]);
        }
        let Some(sig) = self.get(name, at)?.signature.as_deref() else {
            return Ok(vec![]);
        };
        let vars = Self::argument_bounds(sig, from.arguments(), at)?;
        if name == target {
            return Ok(vars.into_iter().map(|(_, bounds)| bounds).collect());
        }
        let mut bounds = HashMap::new();
        let parameters = vars
            .into_iter()
            .map(|(key, upper)| {
                bounds.insert(key.to_owned(), upper);
                Ty::Variable(key.into(), "java/lang/Object".into())
            })
            .collect();
        let formal = Ty::Applied(name.to_owned(), parameters);
        let projected = self.supertype_arguments(&formal, target, at)?;
        Ok(projected
            .into_iter()
            .map(|ty| match ty {
                Ty::Variable(key, _) => bounds.get(&key).cloned().unwrap_or_default(),
                _ => vec![],
            })
            .collect())
    }

    pub(super) fn independent_bounds(&mut self, owner: &str, at: Node<'_>) -> Result<Vec<Vec<Ty>>> {
        let mut sig = Signature::new(self.get(owner, at)?.signature.as_deref().at(at)?);
        sig.mode = ReadMode::Ground { dependent: false };
        Ok(sig
            .declarations()
            .at(at)?
            .into_iter()
            .map(|(_, bounds)| bounds)
            .collect())
    }

    /// Deferred checks run at the original use so a method variable shadows
    /// the class variable of the same name. Resolve each lexical bound once
    /// per declaration. Its own type arguments already have pending checks,
    /// including recursive occurrences such as `U extends Ordered<U>`.
    pub(super) fn validate_source_arguments(
        &mut self,
        unit: &Unit<'_>,
        ty: &Ty,
        at: Node<'_>,
        declared: &mut HashMap<jolt_syntax::NodeId, Vec<Ty>>,
    ) -> Result<()> {
        for arg in ty.arguments() {
            if let Ty::Variable(name, _) = arg
                && let Some(list) = variable(name, at).and_then(j::TypeParameter::bounds)
                && let std::collections::hash_map::Entry::Vacant(slot) =
                    declared.entry(list.syntax().id())
            {
                let syntax = bounds(list)?;
                self.pending_bounds = Some(Vec::new());
                let resolved = syntax
                    .into_iter()
                    .map(|t| self.ty(unit, t))
                    .collect::<Result<Vec<_>>>();
                self.pending_bounds = None;
                slot.insert(resolved?);
            }
        }
        self.check_type_arguments(ty, declared, at)
    }

    pub(super) fn validate_arguments(&mut self, ty: &Ty, at: Node<'_>) -> Result<()> {
        self.check_type_arguments(ty, &HashMap::new(), at)
    }

    fn check_type_arguments(
        &mut self,
        ty: &Ty,
        declared: &HashMap<jolt_syntax::NodeId, Vec<Ty>>,
        at: Node<'_>,
    ) -> Result<()> {
        let Ty::Applied(owner, args) = ty else {
            return Ok(());
        };
        let Some(sig) = self.get(owner, at)?.signature.as_deref() else {
            return Err(error(at, "non-generic class"));
        };
        let resolved: Vec<_> = Self::argument_bounds(sig, args, at)?
            .into_iter()
            .map(|(_, bounds)| bounds)
            .collect();
        let aliases = if resolved.iter().zip(args).any(|(b, a)| {
            matches!(a, Ty::Extends(_))
                && matches!(
                    b.first(),
                    Some(Ty::Extends(_) | Ty::Wildcard | Ty::Super(_))
                )
        }) {
            let mut aliases = resolved.clone();
            Self::expand_aliases(sig, args, &mut aliases, at)?;
            Some(aliases)
        } else {
            None
        };
        for (index, (bounds, arg)) in resolved.into_iter().zip(args).enumerate() {
            let upper = if let Ty::Variable(name, _) = arg
                && !declared.is_empty()
            {
                variable(name, at)
                    .and_then(j::TypeParameter::bounds)
                    .and_then(|list| declared.get(&list.syntax().id()))
            } else {
                None
            };
            for bound in &bounds {
                let fits = match (arg, upper, bound) {
                    (Ty::Wildcard, _, _) => true,
                    (Ty::Super(t), _, _) => self.assignable(t, bound, at)?,
                    (Ty::Extends(t), _, Ty::Extends(_) | Ty::Wildcard | Ty::Super(_)) => {
                        self.capture_fits(t, &aliases.as_ref().at(at)?[index], at)?
                    }
                    (Ty::Extends(t), _, _) => self.check_cast(t, bound, at).is_ok(),
                    (_, Some(upper), Ty::Class(_) | Ty::Applied(..) | Ty::Inner(..)) => {
                        let mut fits = false;
                        for ty in upper {
                            if self.assignable(ty, bound, at)? {
                                fits = true;
                                break;
                            }
                        }
                        fits
                    }
                    _ => self.assignable(arg, bound, at)?,
                };
                if !fits {
                    let site = j::TypeArgumentList::cast(at)
                        .and_then(j::TypeArgumentList::arguments)
                        .and_then(|list| list.elements().nth(index))
                        .and_then(item)
                        .map_or(at, AstNode::syntax);
                    let failure =
                        error(site, format!("type argument {arg} violates bound {bound}"));
                    let names = self
                        .get(owner, at)?
                        .signature
                        .as_deref()
                        .and_then(|signature| Signature::new(signature).parameters());
                    let Some(parameter) = names.as_ref().and_then(|names| names.get(index)) else {
                        return Err(failure);
                    };
                    return Err(
                        failure.with_detail(crate::diagnostic::Detail::NotWithinBounds {
                            argument: arg.to_string(),
                            parameter: (*parameter).into(),
                        }),
                    );
                }
            }
        }
        Ok(())
    }

    // A wildcard bounded by a capture cannot replace that capture's
    // class bound with a stricter class. An interface may add a compatible
    // obligation to the intersection.
    fn capture_fits(&mut self, ty: &Ty, bounds: &[Ty], at: Node<'_>) -> Result<bool> {
        let Some(name) = ty.class_name() else {
            return Ok(false);
        };
        let mut fits = self.get(name, at)?.access & jolt_classfile::access::INTERFACE != 0;
        for bound in bounds {
            if self.check_cast(ty, bound, at).is_err() {
                return Ok(false);
            }
            fits |= self.assignable(bound, ty, at)?;
        }
        Ok(fits)
    }

    /// An implicit receiver inside `C<T>` is `C<T>`, even when a member is
    /// declared by a differently named generic ancestor.
    pub(super) fn implicit_arguments(&self, owner: &str) -> Vec<Ty> {
        self.type_parameters.get(owner).cloned().unwrap_or_default()
    }

    /// Project an expected supertype back onto the type variables of a
    /// constructor or record pattern. Parameters may be reordered or absent.
    pub(super) fn projected_arguments(
        &mut self,
        owner: &str,
        target: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        let declaration = self.generic_declaration(owner, at)?;
        let variables = declaration.arguments();
        let mut args = vec![Ty::Wildcard; variables.len()];
        if let Some(target) = target
            && let Some(name) = target.class_name()
            && !target.arguments().is_empty()
        {
            let projected = self.supertype_arguments(&declaration, name, at)?;
            // An inherited argument can contain the variable below
            // another type constructor, e.g. Range<T> extends Box<List<T>>.
            // Follow equal constructors only. Every pair is visited once.
            let mut pending: Vec<_> = projected.iter().zip(target.arguments()).collect();
            while let Some((formal, actual)) = pending.pop() {
                if let Some(index) = variables.iter().position(|arg| arg == formal) {
                    args[index] = actual.clone();
                } else if !formal.arguments().is_empty()
                    && formal.class_name() == actual.class_name()
                {
                    pending.extend(formal.arguments().iter().zip(actual.arguments()));
                } else if let (Ty::Array(f), Ty::Array(a)) = (formal, actual) {
                    pending.push((f, a));
                }
            }
        }
        Ok(args)
    }

    pub(super) fn diamond_arguments(
        &mut self,
        owner: &str,
        target: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        let mut args = self.projected_arguments(owner, target, at)?;
        for arg in &mut args {
            if let Ty::Extends(upper) = arg
                && matches!(&**upper, Ty::Class(n) if n == "java/lang/Object")
            {
                *arg = Ty::Wildcard;
            }
        }
        Ok(args)
    }

    pub(super) fn complete_diamond(
        &mut self,
        owner: &str,
        receiver: &[Ty],
        bindings: &HashMap<String, Ty>,
        at: Node<'_>,
    ) -> Result<Ty> {
        let mut args = vec![];
        let sig = self.get(owner, at)?.signature.as_deref().at(at)?;
        let mut free = Vec::new();
        for ((name, bounds), constraint) in Signature::new(sig)
            .declarations()
            .at(at)?
            .into_iter()
            .zip(receiver)
        {
            let ty = if let Ty::Super(lower) | Ty::Extends(lower) = constraint {
                bindings.get(name).unwrap_or(lower).clone()
            } else if *constraint != Ty::Wildcard {
                constraint.clone()
            } else if let Some(actual) = bindings.get(name) {
                actual.clone()
            } else {
                if bounds.len() > 1 || bounds.iter().any(|bound| !bound.arguments().is_empty()) {
                    free.push(args.len());
                }
                bounds.into_iter().next().at(at)?
            };
            args.push(ty);
        }
        if !free.is_empty() {
            let mut input = Signature::new(sig);
            let names = input.parameters().at(at)?;
            let mut substitutions: HashMap<String, Ty> = names
                .iter()
                .zip(&args)
                .map(|(n, t)| ((*n).to_owned(), t.clone()))
                .collect();
            let slots = free
                .iter()
                .map(|&i| names[i].to_owned())
                .collect::<Vec<_>>();
            let sig = sig.to_owned();
            self.close_parameterized_bounds(&sig, &mut substitutions, &slots, at)?;
            for (i, name) in free.into_iter().zip(slots) {
                args[i] = substitutions.remove(&name).at(at)?;
            }
        }
        let ty = Ty::Applied(owner.into(), args);
        self.validate_arguments(&ty, at)?;
        Ok(ty)
    }

    /// Source-only edges end at a static boundary. Keep non-generic
    /// intermediates in signatures such as `Outer<T>.Middle.Leaf<U>`.
    pub(super) fn implicit_owner(&self, name: &str) -> Option<Ty> {
        if self
            .local_types
            .get(name)
            .is_some_and(|c| !c.member && !c.simple.is_empty())
        {
            return None;
        }
        let outer = self.source.get(name)?.enclosing_class.as_ref()?;
        let ty = self.implicit_type(outer);
        (!matches!(ty, Ty::Class(_))).then_some(ty)
    }

    pub(super) fn implicit_type(&self, name: &str) -> Ty {
        let ty = match self.type_parameters.get(name) {
            Some(args) if !args.is_empty() => Ty::Applied(name.into(), args.clone()),
            _ => Ty::Class(name.into()),
        };
        if let Some(outer) = self.implicit_owner(name) {
            ty.with_owner(outer)
        } else {
            ty
        }
    }

    fn bind_enclosing(
        &mut self,
        reader: &mut Signature<'_>,
        outer: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        for outer in std::iter::successors(outer, |t| t.enclosing_type()) {
            if outer.arguments().is_empty() {
                continue;
            }
            let sig = self
                .get(outer.class_name().at(at)?, at)?
                .signature
                .as_deref()
                .at(at)?;
            let names = Signature::new(sig).parameters().at(at)?;
            for (name, arg) in names.into_iter().zip(outer.arguments()) {
                // Walk outward so the nearest variable wins on shadowing.
                reader
                    .bindings
                    .entry(name.into())
                    .or_insert_with(|| arg.clone());
            }
        }
        Ok(())
    }

    /// Read a method in its declaring class's context. Only the method's own
    /// variables are inferred from the target. Receiver arguments are fixed.
    fn method_signature<'m>(
        &mut self,
        owner: &str,
        signature: &'m str,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<(Signature<'m>, Variables<'m>)> {
        let mut reader = self.member_reader(owner, signature);
        if site.enclosing.is_some() && self.get(owner, at)?.enclosing_class.is_some() {
            self.bind_enclosing(&mut reader, site.enclosing, at)?;
        }
        if site.receiver.is_empty() {
            for ty in self.implicit_arguments(owner) {
                if let Ty::Variable(name, _) = &ty
                    && variable(name, at).is_some()
                {
                    reader.bindings.insert(name.clone(), ty);
                }
            }
        } else if let Some(class) = &self.get(owner, at)?.signature {
            let names = Signature::new(class)
                .parameters()
                .ok_or_else(|| unsupported(at, "generic bounds"))?;
            for (name, ty) in names.into_iter().zip(site.receiver) {
                if !site.diamond || !matches!(ty, Ty::Wildcard | Ty::Super(_) | Ty::Extends(_)) {
                    reader.bindings.insert(name.to_owned(), ty.clone());
                }
            }
        }
        let failed = || unsupported(at, "generic method signature");
        let mut variables = reader.declarations().ok_or_else(failed)?;
        for (_, bounds) in &mut variables {
            // A receiver binding substituted into <U extends T> is
            // already a proper type. Erasing it loses lambda input types.
            if bounds.len() == 1
                && !bounds[0].arguments().is_empty()
                && reader.bindings.values().any(|t| t == &bounds[0])
            {
                continue;
            }
            // An intersection can itself become the target type. Erasing
            // Consumer<String> here would turn its input into Object.
            if bounds.len() > 1 {
                continue;
            }
            for bound in bounds {
                if let Ty::Applied(name, _) = bound {
                    *bound = Ty::Class(std::mem::take(name));
                }
            }
        }
        if !reader.eat('(') {
            return Err(failed());
        }
        // Method type variables shadow any with the same name on the class.
        for (name, _) in &variables {
            reader.bindings.remove(*name);
        }
        if !site.explicit.is_empty() && !variables.is_empty() {
            reader
                .bind_explicit(&variables, site.explicit)
                .map_err(|_| error(at, "wrong number of method type arguments"))?;
        } else if !variables.is_empty()
            && let Some(target) = site.target
            && target.kind() == Kind::Ref
            // A preceding argument only supplies a lower bound. Keep
            // Object available when a functional operand also contributes
            // a result, e.g. <T> T copy(T src, Supplier<T> allocator).
            && (site.functional != FunctionalOperand::None || !matches!(target, Ty::Class(name) if name == "java/lang/Object"))
        {
            self.constrain_result(&mut reader, &variables, target, at)?;
        }
        Ok((reader, variables))
    }

    fn constrain_result(
        &mut self,
        reader: &mut Signature<'_>,
        variables: &Variables<'_>,
        target: &Ty,
        at: Node<'_>,
    ) -> Result<()> {
        let failed = || unsupported(at, "generic method signature");
        // Traverse the self-delimiting parameters independently. A nested
        // generic argument needs its target before its own attribution.
        let mut output = Signature::new(reader.rest);
        while !output.eat(')') {
            output.read(None, 0).ok_or_else(failed)?;
        }
        output.mode = ReadMode::Target(Vec::new());
        output.read(Some(target), 0).ok_or_else(failed)?;
        if let ReadMode::Target(ranges) = output.mode {
            let mut lower = Vec::new();
            for (name, bound) in ranges {
                match bound {
                    Ty::Super(t) if !output.bindings.contains_key(&name) => {
                        if let Some((_, bounds)) = variables.iter().find(|(n, _)| *n == name)
                            && let [upper] = bounds.as_slice()
                            && !self.assignable(&t, upper, at)?
                        {
                            continue;
                        }
                        lower.push((name, *t));
                    }
                    Ty::Extends(t) => {
                        output.bindings.entry(name).or_insert(*t);
                    }
                    _ => (),
                }
            }
            if !lower.is_empty() {
                reader.mode = ReadMode::ResultLower(lower);
            }
        }
        for (name, bounds) in variables {
            if let Some(value) = output.bindings.remove(*name) {
                // A direct R <: Object adds no constraint (§18.2.3).
                // Leave an independent producer free to infer R from
                // its result. List<Object> instead requires R = Object.
                if matches!(target, Ty::Class(n) if n == "java/lang/Object")
                    && let Some((inputs, result)) = reader.rest.split_once(")T")
                    && result
                        .strip_prefix(*name)
                        .is_some_and(|s| s.starts_with(';'))
                    && inputs.matches(&format!("T{name};")).nth(1).is_none()
                {
                    continue;
                }
                // A target for E is only an upper bound. Leave a throws
                // variable open for more precise argument constraints.
                if self.defaults_to_runtime(reader.rest, name, bounds, Some(&value), at)?
                    && reader.rest.split_once(')').is_some_and(|(_, result)| {
                        result
                            .strip_prefix('T')
                            .and_then(|ty| ty.split_once(';'))
                            .is_some_and(|(var, _)| var == *name)
                    })
                {
                    continue;
                }
                // A target List<?> supplies no element constraint on
                // a result T extends List<T>. Its wildcard must not
                // replace the recursive variable itself.
                if !value.arguments().is_empty()
                    && value.arguments().iter().all(|t| *t == Ty::Wildcard)
                    && bounds.first().and_then(Ty::class_name) == value.class_name()
                {
                    continue;
                }
                // An intersection may contain the variable being
                // inferred (e.g. R extends A & Comparable<? super R>).
                // Its provisional Object substitution cannot constrain
                // a source variable. Check the fully substituted bounds
                // after attributing the arguments (§18.5.2).
                let deferred =
                    bounds.len() > 1 && matches!(&value, Ty::Variable(n, _) if !n.contains('#'));
                let mut valid = true;
                if !deferred {
                    for upper in bounds {
                        valid &= self.assignable(&value, upper, at)?;
                    }
                }
                if valid {
                    reader.bindings.insert((*name).to_owned(), value);
                }
            }
        }
        Ok(())
    }

    /// Read a declaration for method diagnostics. Preserve both class and
    /// method variables, independent of inference at the invocation.
    pub(super) fn diagnostic_parameters(sig: &str) -> Option<(Vec<&str>, Vec<Ty>)> {
        let mut reader = Signature::new(sig);
        reader.mode = ReadMode::Preserve;
        let names = reader.parameters()?;
        if !reader.eat('(') {
            return None;
        }
        Some((names, reader.inputs(ReadMode::Preserve)?))
    }

    /// A failed invocation shows the receiver's class arguments but keeps
    /// method variables in declaration form, even with explicit arguments.
    pub(super) fn diagnostic_member_parameters(
        &mut self,
        owner: &str,
        site: Inference<'_>,
        method: &crate::symbols::Resolved,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        if let Some((mut reader, _)) = self.invocation_reader(owner, method, site, at)? {
            reader.inputs(ReadMode::Preserve).at(at)
        } else {
            Ok(self
                .source_parameters(owner, &method.member.name, &method.member.descriptor, at)?
                .0)
        }
    }

    /// Invariant type arguments in later parameters can supply equality
    /// constraints before the first poly expression has a type. A direct
    /// T or ? extends T contributes a lower bound and cannot pin T alone.
    pub(super) fn invariant_parameters(sig: &str) -> Option<Vec<Ty>> {
        let mut input = Signature::new(sig);
        for (name, bounds) in input.declarations()? {
            let owner = bounds.first()?.class_name()?;
            input
                .bindings
                .insert(name.into(), Ty::Variable(name.into(), owner.into()));
        }
        if !input.eat('(') || !input.rest.starts_with('L') {
            return None;
        }
        let first = input.read(None, 0)?;
        if !first
            .arguments()
            .iter()
            .any(|a| matches!(a, Ty::Variable(..)))
        {
            return None;
        }
        let mut parameters = Vec::new();
        while !input.eat(')') {
            parameters.push(input.read(None, 0)?);
        }
        Some(parameters)
    }

    pub(super) fn parameter_target(
        &mut self,
        owner: &str,
        sig: &str,
        index: usize,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<(Ty, Option<usize>)> {
        let (mut reader, variables) = self.method_signature(owner, sig, site, at)?;
        // Expanded varargs may provide more operands than declared parameters.
        let prior = &site.prior[..site.prior.len().min(index)];
        let known = if site.hints.is_empty() {
            prior
        } else {
            site.hints
        };
        // In a poly call such as negate(in(values)), a lower bound on
        // negate's result is still a lower bound on its nested operand.
        // Don't force in(values) to choose the bound as an exact type.
        if known.is_empty()
            && matches!(reader.mode, ReadMode::ResultLower(_))
            && let Some(target) = site.target
            && reader
                .rest
                .split_once(')')
                .is_some_and(|(parameters, result)| parameters == result)
            && reader
                .rest
                .strip_prefix('L')
                .and_then(|s| s.split_once('<'))
                .is_some_and(|(owner, _)| target.class_name() == Some(owner))
        {
            return Ok((target.clone(), None));
        }
        if (!known.is_empty() || matches!(reader.mode, ReadMode::ResultLower(_)))
            && site.explicit.is_empty()
            && !variables.is_empty()
        {
            let context = if site.nested_diamond {
                inference::ArgumentContext::NestedDiamond
            } else {
                inference::ArgumentContext::Invocation
            };
            self.constrain_arguments(&mut reader, &variables, known.iter(), sig, context, at)?;
        }
        // As in final invocation inference, read the actual operands after
        // collecting constraints. A lower bound from ? extends T supplies
        // T only if equality and the target have left it unresolved.
        let failed = || unsupported(at, "generic parameter type");
        let inputs = reader.rest;
        for i in 0..index {
            reader.read(prior.get(i), 0).ok_or_else(failed)?;
        }
        self.incorporate_bounds(&mut reader, &variables, sig, at)?;
        // For U extends T, a later operand that constrains T supplies
        // an upper bound for the earlier Consumer<U>. Substitute once,
        // after equality constraints, without guessing a lower bound.
        let variables = if !site.hints.is_empty() && variables.len() > 1 {
            let parameters = std::mem::replace(&mut reader.rest, sig);
            let resolved = reader.declarations().ok_or_else(failed)?;
            reader.rest = parameters;
            resolved
        } else {
            variables
        };
        let result = self.open_result(owner, sig, &reader, &variables, site, at)?;
        if !variables.is_empty() {
            reader.nested_upper(site);
        }
        for (name, bounds) in variables {
            let bounds_len = bounds.len();
            if bounds_len > 1 {
                if bounds.iter().any(|bound| bound.class_name().is_none()) {
                    return Err(unsupported(at, "unnamed functional intersection bound"));
                }
                reader
                    .bindings
                    .entry(name.to_owned())
                    .or_insert_with(|| self.intersection(bounds));
                continue;
            }
            if let Some(first) = bounds.into_iter().next() {
                // A functional argument can supply result and checked
                // exception constraints (JLS §§18.2.1 and 18.2.5).
                let bound = if site.nested_diamond && first.class_name() == Some("java/lang/Object")
                {
                    Ty::Wildcard
                } else if first.exception_bound() {
                    let variable = format!("T{name};");
                    let parameters = inputs.split_once(')').at(at)?.0;
                    if parameters.matches(&variable).take(2).count() > 1 {
                        // Correlated operands need a single binding. Keep
                        // the shared bound until all of them are checked.
                        first
                    } else if site.functional != FunctionalOperand::None {
                        Ty::Extends(Box::new(first))
                    } else if sig.contains(&format!("^{variable}")) {
                        Ty::Class("java/lang/RuntimeException".into())
                    } else {
                        first
                    }
                } else {
                    first
                };
                reader.bindings.entry(name.to_owned()).or_insert(bound);
            }
        }
        let mut target = reader.read(None, 0).ok_or_else(failed)?;
        if let (Some(result), Ty::Applied(_, args)) = (result, &mut target)
            && let Some(slot) = args.get_mut(result.index)
        {
            *slot = result.provisional;
            return Ok((target, result.instantiate.then_some(result.index)));
        }
        Ok((target, None))
    }

    /// Diamond makes the class's unbound variables available for
    /// inference across a constructor's functional operands (JLS §15.9.3).
    pub(super) fn functional_signature(
        &mut self,
        owner: &str,
        signature: Option<String>,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        let Some(sig) = signature.filter(|_| site.explicit.is_empty()) else {
            return Ok(None);
        };
        if sig.starts_with('<') {
            return Ok(Some(sig));
        }
        if !site.diamond || !site.receiver.contains(&Ty::Wildcard) {
            return Ok(None);
        }
        let class = self.get(owner, at)?.signature.as_deref().at(at)?;
        let mut reader = Signature::new(class);
        reader.parameters().at(at)?;
        let formals = class.strip_suffix(reader.rest).at(at)?;
        Ok(Some(format!("{formals}{sig}")))
    }

    /// Reopen the same T in an ordinary parameter and a functional one,
    /// including nested slots such as `IntFunction<T[]>`. Keep concrete
    /// constraints from the invocation target and previous operands.
    pub(super) fn open_functional_parameter(sig: &str, index: usize, target: &Ty) -> Option<Ty> {
        if !matches!(target, Ty::Class(_) | Ty::Applied(..) | Ty::Array(_)) {
            return None;
        }
        let mut open = target.clone();
        open.substitute_functional(&Self::functional_formal(sig, index)?, None);
        (open != *target).then_some(open)
    }

    /// Preserve inference variables even when another argument has supplied
    /// a lower bound. An exact method reference can impose an upper bound.
    pub(super) fn functional_formal(sig: &str, index: usize) -> Option<Ty> {
        let mut reader = Signature::new(sig);
        for (var, bounds) in reader.declarations()? {
            if let [Ty::Class(bound) | Ty::Applied(bound, _)] = bounds.as_slice() {
                reader.bindings.insert(
                    var.into(),
                    Ty::Variable(format!("#inv:{var}"), bound.clone()),
                );
            }
        }
        if !reader.eat('(') {
            return None;
        }
        for _ in 0..index {
            reader.read(None, 0)?;
        }
        reader.read(None, 0)
    }

    /// Read types fixed by the receiver and explicit method arguments.
    /// Even an inexact reference may have a standalone result independent
    /// of its method variables, e.g. `<I> Map<?, Integer> read()`.
    pub(super) fn reference_signature(
        &mut self,
        receiver: &Ty,
        candidate: &crate::symbols::Resolved,
        explicit: &[Ty],
        at: Node<'_>,
    ) -> Result<Option<(Vec<Ty>, Ty)>> {
        let Some(signature) = candidate.member.signature.as_deref() else {
            return Ok(None);
        };
        if signature.starts_with('<') && explicit.is_empty() {
            let mut reader = Signature::new(signature.split_once(')').at(at)?.1);
            reader.mode = ReadMode::Closed;
            let Some(result) = reader.read(None, 0) else {
                return Ok(None);
            };
            let (params, _) = self.source_parameters(
                &candidate.owner,
                &candidate.member.name,
                &candidate.member.descriptor,
                at,
            )?;
            return Ok(Some((params, result)));
        }
        let args = if candidate.member.access & jolt_classfile::access::STATIC == 0 {
            self.supertype_arguments(receiver, &candidate.owner, at)?
        } else {
            vec![]
        };
        let (mut reader, _) = self.method_signature(
            &candidate.owner,
            signature,
            Inference {
                receiver: &args,
                enclosing: receiver.enclosing_type(),
                explicit,
                ..Inference::default()
            },
            at,
        )?;
        let Some(inputs) = reader.inputs(ReadMode::Closed) else {
            return Ok(None);
        };
        Ok(reader.read(None, 0).map(|result| (inputs, result)))
    }

    /// Specialize the source-level result and thrown types after overload
    /// selection. The selected JVM descriptor still drives argument lowering.
    pub(super) fn specialize_call(
        &mut self,
        owner: &str,
        call: &mut crate::symbols::Call,
        site: Inference<'_>,
        types: &[Ty],
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        let method = &call.method;
        if method.member.signature.is_none() {
            if site.diamond {
                call.ret = self.complete_diamond(owner, site.receiver, &HashMap::new(), at)?;
            }
            return Ok(vec![]);
        }
        let mut captured;
        let receiver = if !site.diamond
            && method.member.access & jolt_classfile::access::STATIC == 0
            && site.receiver.iter().any(Ty::is_wildcard)
        {
            captured = site.receiver.to_vec();
            self.capture_parameters(owner, &mut captured, at)?;
            &captured[..]
        } else {
            site.receiver
        };
        let inherited;
        let (receiver, enclosing) = if owner != method.owner
            && method.member.access & jolt_classfile::access::STATIC == 0
        {
            let ty = Inference { receiver, ..site }.receiver_type(owner);
            inherited = self.supertype(&ty, &method.owner, at)?.at(at)?;
            (inherited.arguments(), inherited.enclosing_type())
        } else {
            (receiver, site.enclosing)
        };
        let mut boxed = Self::boxed_arguments(types, &call.params);
        if site.diamond
            || method
                .member
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
        {
            // A captured subtype of List<?> supplies a fresh element
            // variable to a formal List<E>. A direct formal T instead
            // receives the original capture, with its identity intact.
            if let Some(sig) = method.member.signature.as_deref()
                && boxed.iter().any(|t| self.read_bounds(t).is_some())
            {
                self.project_captures(sig, &mut boxed, at)?;
            }
            self.capture_arguments(&mut boxed, at)?;
        }
        let (ty, exceptions, unchecked) = self.specialize_to(
            &method.owner,
            &method.member,
            Inference {
                receiver,
                enclosing,
                ..site
            },
            &boxed,
            inference::Parameters {
                types: &mut call.params,
                spread: &mut call.spread,
            },
            at,
        )?;
        if let Some(ty) = ty {
            call.ret = ty;
        }
        call.unchecked = unchecked;
        Ok(exceptions)
    }

    fn project_captures(&self, sig: &str, arguments: &mut [Ty], at: Node<'_>) -> Result<()> {
        let mut reader = Signature::new(sig.split_once('(').at(at)?.1);
        for ty in arguments {
            if reader.rest.starts_with(')') {
                break;
            }
            let formal = reader.read(None, 0).at(at)?;
            if !formal.arguments().is_empty()
                && let Some(bounds) = self.read_bounds(ty)
                && let Some(upper) = bounds
                    .iter()
                    .find(|b| b.class_name() == formal.class_name())
                && !upper.arguments().is_empty()
            {
                ty.clone_from(upper);
            }
        }
        Ok(())
    }

    /// JLS §5.1.10: each captured wildcard in an argument has its own
    /// identity. Two Class<?> values need not describe the same class.
    /// Capture only the top level, never the contents of nested arguments.
    pub(super) fn capture_arguments(&mut self, args: &mut [Ty], at: Node<'_>) -> Result<()> {
        for arg in args {
            // Types.capture visits enclosing instances before the member
            // class. Wildcards nested inside an argument remain untouched.
            let (owner, arguments) = match arg {
                Ty::Applied(owner, arguments) => (owner, arguments),
                Ty::Inner(owner, inner) => {
                    self.capture_arguments(std::slice::from_mut(&mut inner.owner), at)?;
                    (owner, &mut inner.arguments)
                }
                _ => continue,
            };
            if arguments.iter().any(Ty::is_wildcard) {
                self.capture_parameters(owner, arguments, at)?;
            }
        }
        Ok(())
    }

    pub(super) fn capture_parameters(
        &mut self,
        owner: &str,
        args: &mut [Ty],
        at: Node<'_>,
    ) -> Result<()> {
        let sig = self.get(owner, at)?.signature.as_deref().at(at)?;
        let mut params: Vec<_> = Self::argument_bounds(sig, args, at)?
            .into_iter()
            .map(|(_, bounds)| bounds)
            .collect();
        // With <W extends A & B, T extends W>, capturing both slots
        // must give T the bounds of W. Resolve direct aliases before
        // replacing the wildcards, including forward dependencies.
        if params.iter().any(|b| {
            matches!(
                b.first(),
                Some(Ty::Wildcard | Ty::Extends(_) | Ty::Super(_))
            )
        }) {
            Self::expand_aliases(sig, args, &mut params, at)?;
        }
        let mut projected = vec![];
        for (i, (argument, mut bounds)) in args.iter_mut().zip(params).enumerate() {
            let substitute = bounds.iter().any(|b| !b.arguments().is_empty());
            // ? extends U has upper bound glb(U, declared bounds). Retain
            // the extra interfaces without making the capture writable.
            match argument {
                Ty::Wildcard | Ty::Super(_) => {}
                Ty::Extends(upper) => {
                    // Substitution can produce ? extends (? extends U).
                    let mut upper = upper.as_ref();
                    while let Ty::Extends(inner) = upper {
                        upper = inner;
                    }
                    if upper.class_name().is_none() {
                        continue;
                    }
                    bounds.push(upper.clone());
                }
                _ => continue,
            }
            if bounds.len() > 1 {
                self.order_capture_bounds(&mut bounds, at)?;
            }
            // Types.capture substitutes the bound itself when the lower and
            // upper limits coincide. There is no unknown type in that slot.
            if let Ty::Super(lower) = argument
                && bounds.as_slice() == std::slice::from_ref(lower.as_ref())
            {
                *argument = *lower.clone();
                continue;
            }
            let erasure = bounds
                .first()
                .and_then(Ty::class_name)
                .unwrap_or("java/lang/Object")
                .to_owned();
            let name = self.captures.fresh();
            // A capture of ? extends T must still widen to T itself.
            // T's erasure alone does not prove this relationship.
            if substitute {
                projected.push((i, name.clone()));
            } else if !matches!(bounds.as_slice(), [Ty::Class(_)])
                && !bounds.is_empty()
                && bounds.iter().all(|b| b.class_name().is_some())
            {
                self.captures
                    .wildcard_bounds
                    .insert(name.clone(), bounds.into());
            }
            let wildcard = std::mem::replace(argument, Ty::Variable(name.clone(), erasure));
            self.captures.wildcards.insert(name, wildcard);
        }
        // In X extends Comparable<X>, the bound is Comparable<CAP>,
        // not Comparable<?>. Re-read it once all captures have identities.
        if !projected.is_empty() {
            let sig = self.get(owner, at)?.signature.as_deref().at(at)?;
            let mut declarations: Vec<_> = Self::argument_bounds(sig, args, at)?
                .into_iter()
                .map(|(_, bounds)| bounds)
                .collect();
            for (i, name) in projected {
                let mut bounds = std::mem::take(&mut declarations[i]);
                if let Some(Ty::Extends(upper)) = self.captures.wildcard(&name) {
                    bounds.push(upper.as_ref().clone());
                }
                if bounds.len() > 1 {
                    self.order_capture_bounds(&mut bounds, at)?;
                }
                self.captures.wildcard_bounds.insert(name, bounds.into());
            }
        }
        Ok(())
    }

    fn expand_aliases(sig: &str, args: &[Ty], params: &mut [Vec<Ty>], at: Node<'_>) -> Result<()> {
        let mut aliases = Signature::new(sig);
        let mut slots = HashMap::new();
        for (index, name) in Signature::new(sig)
            .parameters()
            .at(at)?
            .into_iter()
            .enumerate()
        {
            slots.insert(name, index);
            aliases.bindings.insert(
                name.into(),
                Ty::Variable(name.into(), "java/lang/Object".into()),
            );
        }
        let declarations = aliases.declarations().at(at)?;
        for i in 0..params.len() {
            if !matches!(
                params[i].first(),
                Some(Ty::Wildcard | Ty::Extends(_) | Ty::Super(_))
            ) {
                continue;
            }
            let mut extra = vec![];
            let mut parent = i;
            while let [Ty::Variable(name, _)] = declarations[parent].1.as_slice() {
                if extra.len() >= 64 {
                    return Err(unsupported(at, "type argument bound chain exceeds 64"));
                }
                parent = *slots.get(name.as_str()).at(at)?;
                extra.push(match args.get(parent).at(at)? {
                    Ty::Extends(ty) => Some(*ty.clone()),
                    _ => None,
                });
                if !matches!(
                    params[parent].first(),
                    Some(Ty::Wildcard | Ty::Extends(_) | Ty::Super(_))
                ) {
                    break;
                }
            }
            let mut inherited = params[parent].clone();
            inherited.extend(extra.into_iter().flatten());
            params[i] = inherited;
        }
        Ok(())
    }

    /// Put the most specific class first for erasure and field lookup.
    /// Secondary bounds can only supply interface methods.
    fn order_capture_bounds(&mut self, bounds: &mut Vec<Ty>, at: Node<'_>) -> Result<()> {
        bounds.retain(|b| !matches!(b, Ty::Class(n) if n == "java/lang/Object"));
        if bounds.is_empty() {
            bounds.push(Ty::Class("java/lang/Object".into()));
            return Ok(());
        }
        for i in 1..bounds.len() {
            let Some(name) = bounds[i].class_name() else {
                continue;
            };
            if self.get(name, at)?.access & jolt_classfile::access::INTERFACE == 0
                && (matches!(bounds[i], Ty::Variable(..))
                    || !self.assignable(&bounds[0], &bounds[i], at)?)
            {
                bounds.swap(0, i);
            }
        }
        bounds.dedup();
        Ok(())
    }

    pub(super) fn specialize(
        &mut self,
        owner: &str,
        member: &Member,
        receiver: &[Ty],
        args: &[Ty],
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        Ok(self
            .specialize_to(
                owner,
                member,
                Inference {
                    receiver,
                    ..Inference::default()
                },
                args,
                inference::Parameters {
                    types: &mut [],
                    spread: &mut None,
                },
                at,
            )?
            .0)
    }
}

impl Symbols<'_> {
    /// A lambda contributes its boxed result to invocation inference
    /// when the functional return variable is open (JLS §18.2.1).
    /// This refines the argument without changing the erased descriptor.
    pub(super) fn refine_lambda_result(
        &mut self,
        target: &Ty,
        method: &Member,
        result: Ty,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let Ty::Applied(owner, args) = target else {
            return Ok(None);
        };
        let class = self.get(owner, at)?;
        if !class
            .methods
            .iter()
            .any(|m| m.name == method.name && m.descriptor == method.descriptor)
        {
            return Ok(None);
        }
        let Some(index) = class
            .signature
            .as_deref()
            .and_then(|s| Signature::new(s).result_slot(method))
        else {
            return Ok(None);
        };
        let Some(Ty::Extends(bound)) = args.get(index) else {
            return Ok(None);
        };
        // A covariant parameter such as Supplier<? extends X> adds
        // another wildcard around the provisional bound of X.
        let mut bound = bound.as_ref();
        while let Ty::Extends(inner) = bound {
            bound = inner;
        }
        if !bound.infer_lambda_result(target) {
            return Ok(None);
        }
        // For a nested return like CompletionStage<U>, the expression may
        // supply a subtype with a different type parameter list. Capture
        // its wildcards once and infer U from the corresponding supertype.
        let mut result = result;
        if bound.has_open_argument() && result != Ty::Null {
            self.capture_arguments(std::slice::from_mut(&mut result), at)?;
            if let Some(expected) = bound.class_name()
                && result.class_name() != Some(expected)
                && let Some(projected) = self.supertype(&result, expected, at)?
            {
                result = projected;
            }
        }
        let mut refined = args.clone();
        refined[index] = result;
        Ok(Some(Ty::Applied(owner.clone(), refined)))
    }

    /// Match a directly declared SAM's thrown type variable to the
    /// application slot left open at the invocation site.
    pub(super) fn lambda_throws_slot(
        &mut self,
        target: &Ty,
        method: &Member,
        at: Node<'_>,
    ) -> Result<Option<(usize, usize)>> {
        let Ty::Applied(owner, args) = target else {
            return Ok(None);
        };
        let Some(sig) = method.signature.as_deref().filter(|s| s.contains("^T")) else {
            return Ok(None);
        };
        let class = self.get(owner, at)?;
        if !class
            .methods
            .iter()
            .any(|m| m.name == method.name && m.descriptor == method.descriptor)
        {
            return Ok(None);
        }
        let Some(names) = class
            .signature
            .as_deref()
            .and_then(|s| Signature::new(s).parameters())
        else {
            return Ok(None);
        };
        let mut slot = None;
        for (index, exception) in sig.split('^').skip(1).enumerate() {
            if let Some(name) = exception
                .strip_prefix('T')
                .and_then(|t| t.strip_suffix(';'))
                && let Some(i) = names.iter().position(|&var| var == name)
                && matches!(args.get(i), Some(Ty::Extends(bound)) if bound.exception_bound())
                && slot.replace((i, index)).is_some()
            {
                // Multiple open variables require joint constraint solving.
                return Ok(None);
            }
        }
        Ok(slot)
    }

    fn read_exceptions(
        reader: &mut Signature<'_>,
        member: &Member,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        let mut exceptions = vec![];
        while reader.eat('^') {
            // A captured throws variable is bounded by its declaration.
            // The Exceptions attribute gives that erasure in signature order.
            let thrown = reader
                .read(None, 0)
                .ok_or_else(|| unsupported(at, "generic thrown type"))?;
            exceptions.push(match thrown {
                Ty::Wildcard | Ty::Super(_) => {
                    Ty::Class(member.exceptions.get(exceptions.len()).at(at)?.clone())
                }
                other => other.read_type(),
            });
        }
        if !reader.rest.is_empty() {
            return Err(unsupported(at, "invalid generic method signature"));
        }
        Ok(exceptions)
    }

    /// Substitute the receiver in an inherited throws clause. The caller
    /// already handles invocation-specific method type inference.
    pub(super) fn member_exceptions(
        &mut self,
        receiver: &Ty,
        owner: &str,
        member: &Member,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        if let Some(sig) = member.signature.as_deref()
            && !sig.starts_with('<')
            && sig.contains('^')
        {
            let declaring = self.supertype(receiver, owner, at)?.at(at)?;
            let args = declaring.arguments();
            let enclosing = declaring.enclosing_type();
            if !self.raw_member(owner, args, enclosing, at)? {
                let site = Inference {
                    receiver: args,
                    enclosing,
                    ..Inference::default()
                };
                let (mut reader, _) = self.method_signature(owner, sig, site, at)?;
                while !reader.eat(')') {
                    reader.read(None, 0).at(at)?;
                }
                reader.read(None, 0).at(at)?;
                return Self::read_exceptions(&mut reader, member, at);
            }
        }
        Ok(member.exceptions.iter().cloned().map(Ty::Class).collect())
    }

    /// The anonymous constructor forwards the superclass's parameters
    /// after class substitution (JLS §15.9.5.1). Its own type variables
    /// erase to their bounds, regardless of the invocation's inferred types.
    pub(super) fn anonymous_signature(
        &mut self,
        owner: &str,
        member: &Member,
        base: &Ty,
        at: Node<'_>,
    ) -> Result<(Vec<Ty>, Vec<Ty>)> {
        let receiver = base.arguments();
        let declared = || member.exceptions.iter().cloned().map(Ty::Class).collect();
        if let Some(sig) = member.signature.as_deref()
            && !self.raw_member(owner, receiver, base.enclosing_type(), at)?
        {
            let site = Inference {
                receiver,
                enclosing: base.enclosing_type(),
                ..Inference::default()
            };
            let (mut reader, variables) = self.method_signature(owner, sig, site, at)?;
            for (name, bounds) in variables {
                reader
                    .bindings
                    .insert(name.into(), bounds.into_iter().next().at(at)?);
            }
            let mut params = vec![];
            while !reader.eat(')') {
                params.push(reader.read(None, 0).at(at)?);
            }
            reader.read(None, 0).at(at)?;
            let thrown = if reader.rest.is_empty() {
                declared()
            } else {
                Self::read_exceptions(&mut reader, member, at)?
            };
            return Ok((params, thrown));
        }
        Ok((
            self.source_parameters(owner, "<init>", &member.descriptor, at)?
                .0,
            declared(),
        ))
    }

    pub(super) fn member_signature(
        &mut self,
        declaring: &Ty,
        member: &Member,
        at: Node<'_>,
    ) -> Result<(Vec<Ty>, Ty)> {
        let ty = self.function_type(declaring, member, at)?;
        Ok((ty.parameters, ty.result))
    }

    /// Specialize a member in its declaring type, including the arguments
    /// of enclosing instances. `Outer<T>.Cursor` may itself declare no variables.
    pub(super) fn function_type(
        &mut self,
        declaring: &Ty,
        member: &Member,
        at: Node<'_>,
    ) -> Result<FunctionType> {
        let owner = declaring.class_name().at(at)?;
        let args = declaring.arguments();
        let signature = if member.access & jolt_classfile::access::STATIC == 0
            && self.raw_member(owner, args, declaring.enclosing_type(), at)?
        {
            None
        } else {
            member.signature.as_deref()
        };
        let Some(sig) = signature else {
            let (parameters, result) = Ty::method(&member.descriptor, at)?;
            return Ok(FunctionType {
                bounds: vec![],
                throws: vec![],
                parameters,
                result,
            });
        };
        let mut reader = self.member_reader(owner, sig);
        self.bind_enclosing(&mut reader, declaring.enclosing_type(), at)?;
        let class = self
            .get(owner, at)?
            .signature
            .as_deref()
            .unwrap_or_default();
        let names = Signature::new(class)
            .parameters()
            .ok_or_else(|| unsupported(at, "class type parameter bounds"))?;
        for (name, ty) in names.into_iter().zip(args) {
            reader.bindings.insert(name.to_owned(), ty.clone());
        }
        let bounds = if reader.rest.starts_with('<') {
            reader.functional_bounds(at)?
        } else {
            vec![]
        };
        if !reader.eat('(') {
            return Err(unsupported(at, "generic functional method"));
        }
        let mut params = vec![];
        while !reader.eat(')') {
            params.push(
                reader
                    .read(None, 0)
                    .ok_or_else(|| unsupported(at, "functional method parameter"))?,
            );
        }
        let ret = reader
            .read(None, 0)
            .ok_or_else(|| unsupported(at, "functional method result"))?;
        // Types.mergeAbstracts aligns generic methods by position. Read
        // throws in the same binding environment as the parameters so
        // <E> ... (E e) throws E shares one variable across both uses.
        let throws = Self::read_exceptions(&mut reader, member, at)?;
        Ok(FunctionType {
            bounds,
            throws,
            parameters: params,
            result: ret,
        })
    }
}

impl Symbols<'_> {
    /// Follow generic superclass and superinterface edges with the actual
    /// arguments bound at each step. A legal class can inherit a particular
    /// generic interface only once with a single set of arguments.
    pub(super) fn supertype_arguments(
        &mut self,
        target: &Ty,
        owner: &str,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        if self.read_bounds(target).is_none() && target.class_name() == Some(owner) {
            return Ok(target.arguments().to_vec());
        }
        Ok(match self.supertype(target, owner, at)? {
            Some(Ty::Applied(_, args)) => args,
            Some(Ty::Inner(_, inner)) => inner.arguments,
            _ => vec![],
        })
    }

    /// Keep the owner chain for tests involving parameterized member types.
    pub(super) fn supertype(
        &mut self,
        target: &Ty,
        owner: &str,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let mut stack = if let Some(bounds) = self.read_bounds(target) {
            bounds.to_vec()
        } else {
            vec![target.clone()]
        };
        let mut seen = std::collections::HashSet::new();
        let mut budget = 4096_usize;
        while let Some(ty) = stack.pop() {
            let Some(name) = ty.class_name() else {
                continue;
            };
            if name == owner {
                return Ok(Some(ty));
            }
            if !seen.insert(name.to_string()) {
                continue;
            }
            self.direct_supertypes(&ty, &mut stack, &mut budget, at)?;
        }
        Ok(None)
    }

    /// Append the direct edges of a parameterized class or interface in
    /// class-file order. The caller owns a substitution budget for the walk.
    pub(super) fn direct_supertypes(
        &mut self,
        ty: &Ty,
        stack: &mut Vec<Ty>,
        budget: &mut usize,
        at: Node<'_>,
    ) -> Result<()> {
        let name = ty.class_name().at(at)?;
        // The allocation site has already resolved the anonymous base
        // in its lexical scope. Reading its class signature in isolation
        // would erase free variables such as the T in new Source<T>() {}.
        if let Some(base) = self
            .local_scopes
            .get(name)
            .and_then(|scope| scope.base.as_ref())
        {
            stack.push(base.clone());
            return Ok(());
        }
        // A member's supertype can name variables declared only by
        // its enclosing class, e.g. Outer<T>.Cursor implements Iterator<T>.
        let mut input = self.member_reader(name, "");
        self.bind_enclosing(&mut input, ty.enclosing_type(), at)?;
        let lexical_super = self.nests.get(name).is_some_and(|nest| nest.lexical_super);
        // Only a generic signature on a non-static member can require
        // looking up an erased enclosing class. Most edges need no walk.
        let raw_inner =
            if name.contains('$') && ty.arguments().is_empty() && ty.enclosing_type().is_none() {
                let class = self.get(name, at)?;
                class.enclosing_class.is_some()
                    && class.signature.is_some()
                    && self.raw_member(name, &[], None, at)?
            } else {
                false
            };
        let c = self.get(name, at)?;
        // Raw types inherit the erasures of their direct supertypes.
        // Keep a non-generic subclass's specific type arguments intact.
        if !raw_inner
            && let Some(sig) = &c.signature
            && !(ty.arguments().is_empty() && sig.starts_with('<'))
        {
            input.rest = sig;
            let vars = input
                .parameters()
                .ok_or_else(|| unsupported(at, "generic supertype bounds"))?;
            for (key, value) in vars.into_iter().zip(ty.arguments()) {
                input.bindings.insert(key.to_owned(), value.clone());
            }
            while !input.rest.is_empty() {
                let mut t = input
                    .read(None, 0)
                    .ok_or_else(|| unsupported(at, "generic supertype signature"))?;
                // A signature spells type variables by name. Shadowed names
                // in a nested class must not replace the lexical arguments
                // that qualify its unqualified inner superclass.
                if lexical_super
                    && let Ty::Inner(_, inner) = &mut t
                    && let Some(outer) =
                        std::iter::successors(ty.enclosing_type(), |o| o.enclosing_type())
                            .find(|o| o.class_name() == inner.owner.class_name())
                {
                    inner.owner.clone_from(outer);
                }
                // Substitution can duplicate an argument on each edge.
                *budget = budget
                    .checked_sub(t.signature().len())
                    .ok_or_else(|| unsupported(at, "generic hierarchy too large"))?;
                stack.push(t);
            }
        } else {
            stack.extend(
                c.super_name
                    .iter()
                    .chain(&c.interfaces)
                    .cloned()
                    .map(Ty::Class),
            );
        }
        Ok(())
    }

    /// Normalize a generic method signature for subsignature checks (§8.4.2).
    /// Names of method variables and intersection order are immaterial. Return
    /// and thrown types do not participate in overload identity.
    pub(super) fn method_key(
        &mut self,
        receiver: &Ty,
        signature: &str,
        at: Node<'_>,
    ) -> Result<String> {
        let failed = || unsupported(at, "generic method signature");
        let mut reader = self.member_reader(receiver.class_name().at(at)?, signature);
        self.bind_enclosing(&mut reader, Some(receiver), at)?;
        let mut normalized = String::new();
        for (_, bounds) in reader.positional_parameters(at)? {
            let mut parts: Vec<_> = bounds.iter().map(Ty::signature).collect();
            parts.sort_unstable();
            normalized.push(':');
            normalized.extend(parts);
        }
        if !reader.eat('(') {
            return Err(failed());
        }
        normalized.push('(');
        while !reader.eat(')') {
            normalized.push_str(&reader.read(None, 0).ok_or_else(failed)?.signature());
        }
        Ok(normalized)
    }
}

pub(super) fn parameters(node: Node<'_>) -> Option<jolt_java_syntax::TypeParameterList<'_>> {
    j::ClassDeclaration::cast(node)
        .and_then(j::ClassDeclaration::type_parameters)
        .or_else(|| {
            j::InterfaceDeclaration::cast(node).and_then(j::InterfaceDeclaration::type_parameters)
        })
        .or_else(|| {
            j::RecordDeclaration::cast(node).and_then(j::RecordDeclaration::type_parameters)
        })
        .or_else(|| {
            j::MethodDeclaration::cast(node).and_then(j::MethodDeclaration::type_parameters)
        })
        .or_else(|| {
            j::ConstructorDeclaration::cast(node)
                .and_then(j::ConstructorDeclaration::type_parameters)
        })
}

pub(super) enum Phase<'a> {
    Enter,
    Class(&'a mut Vec<Ty>),
    Method,
}

/// The enter pass needs arity before all referenced classes are in scope.
/// Resolve bounds only during declaration, when every source name is known.
pub(super) fn prefix(
    node: Node<'_>,
    decl: &crate::Declaration<'_>,
    symbols: &mut Symbols<'_>,
    mut phase: Phase<'_>,
) -> Result<String> {
    let Some(params) = parameters(node) else {
        return Ok(String::new());
    };
    let mut seen = std::collections::HashSet::new();
    let mut signature = String::from("<");
    for parameter in params
        .parameters()
        .into_iter()
        .flat_map(j::TypeParameterSeparatedList::elements)
        .filter_map(crate::item)
    {
        let token = parameter.name().at(node)?;
        let name = j::lexical_text(token);
        if !seen.insert(name.clone()) {
            if !matches!(phase, Phase::Class(_)) {
                let issue = decl.duplicate_parameter(node, token, "type.variable", symbols);
                symbols.log.at(decl.unit.source, issue);
            }
            continue;
        }
        signature.push_str(&name);
        signature.push(':');
        let mut erasure = None;
        if !matches!(phase, Phase::Enter)
            && let Some(list) = parameter.bounds()
        {
            let mut owners = std::collections::HashSet::new();
            let mut type_variable = false;
            for (index, bound) in bounds(list)?.into_iter().enumerate() {
                let bound = symbols.ty(decl.unit, bound)?;
                let owner = bound
                    .class_name()
                    .ok_or_else(|| error(node, "invalid type parameter bound"))?;
                if index == 0 && matches!(phase, Phase::Class(_)) {
                    erasure = Some(owner.to_owned());
                }
                if !owners.insert(owner.to_owned()) {
                    return Err(error(node, "duplicate bound"));
                }
                let interface =
                    symbols.get(owner, node)?.access & jolt_classfile::access::INTERFACE != 0;
                if index > 0 && (!interface || type_variable || matches!(bound, Ty::Variable(..))) {
                    return Err(error(node, "invalid intersection bound"));
                }
                type_variable = matches!(bound, Ty::Variable(..));
                if interface && !type_variable {
                    signature.push(':');
                }
                signature.push_str(&bound.signature());
            }
        } else {
            signature.push_str("Ljava/lang/Object;");
        }
        if let Phase::Class(variables) = &mut phase {
            variables.push(Ty::Variable(
                name.into_owned(),
                erasure.unwrap_or_else(|| "java/lang/Object".into()),
            ));
        }
    }
    signature.push('>');
    Ok(signature)
}

/// Static scopes end the visibility of enclosing type parameters.
pub(super) fn static_boundary(current: Node<'_>) -> bool {
    let field = j::FieldDeclaration::cast(current);
    let class = j::ClassDeclaration::cast(current);
    // Every interface field and member class is implicitly static.
    if (field.is_some() || class.is_some())
        && current
            .parent()
            .is_none_or(|p| j::LocalClassOrInterfaceDeclaration::cast(p).is_none())
        && std::iter::successors(current.parent(), |n| n.parent())
            .find(|n| {
                j::ClassDeclaration::cast(*n).is_some()
                    || j::InterfaceDeclaration::cast(*n).is_some()
                    || j::RecordDeclaration::cast(*n).is_some()
                    || j::EnumDeclaration::cast(*n).is_some()
            })
            .is_some_and(|n| j::InterfaceDeclaration::cast(n).is_some())
    {
        return true;
    }
    let modifiers = j::MethodDeclaration::cast(current)
        .and_then(j::MethodDeclaration::modifiers)
        .or_else(|| field.and_then(j::FieldDeclaration::modifiers))
        .or_else(|| class.and_then(j::ClassDeclaration::modifiers));
    j::InterfaceDeclaration::cast(current).is_some()
        || j::AnnotationInterfaceDeclaration::cast(current).is_some()
        || j::EnumDeclaration::cast(current).is_some()
        || j::RecordDeclaration::cast(current).is_some()
        || j::StaticInitializer::cast(current).is_some()
        || modifiers.is_some_and(|list| list.items().any(|item| {
            matches!(item, j::ModifierElement::Token(t) if t.kind() == j::JavaSyntaxKind::StaticKw.to_raw())
        }))
}

/// `Resolve.findTypeVar` searches past static declarations. An inaccessible
/// type variable still shadows a same-named top-level class or import.
fn find_variable<'a>(name: &str, site: Node<'a>) -> Option<(j::TypeParameter<'a>, bool)> {
    let mut static_only = false;
    for current in std::iter::successors(site.parent(), |n| n.parent()) {
        if let Some(list) = parameters(current)
            && let Some(parameter) = list
                .parameters()
                .into_iter()
                .flat_map(j::TypeParameterSeparatedList::elements)
                .filter_map(crate::item)
                .find(|p| p.name().is_some_and(|t| j::lexical_text(t) == name))
        {
            return Some((parameter, static_only));
        }
        // A static declaration can still refer to its own parameters.
        static_only = static_only || static_boundary(current);
    }
    None
}

pub(super) fn variable<'a>(name: &str, site: Node<'a>) -> Option<j::TypeParameter<'a>> {
    find_variable(name, site)
        .and_then(|(parameter, static_only)| (!static_only).then_some(parameter))
}

pub(super) fn bounds(list: j::TypeBoundList<'_>) -> Result<Vec<j::Type<'_>>> {
    let at = list.syntax();
    match list.bounds().at(at)? {
        j::TypeBound::ClassType(c) => Ok(vec![j::Type::ClassType(c)]),
        j::TypeBound::IntersectionType(i) => {
            let mut result = vec![i.first_type().at(at)?];
            result.extend(i.remaining_types().at(at)?.elements().filter_map(item));
            Ok(result)
        }
        j::TypeBound::Bogus(_) => Err(error(at, "invalid bound")),
    }
}

fn first_bound_name(list: j::TypeBoundList<'_>) -> Result<String> {
    let at = list.syntax();
    let j::Type::ClassType(c) = bounds(list)?[0] else {
        return Err(error(at, "invalid bound"));
    };
    let mut owner = String::new();
    for segment in c.segments().at(at)?.elements().filter_map(item) {
        if !owner.is_empty() {
            owner.push('/');
        }
        owner.push_str(&qualified(segment.name().at(at)?));
    }
    Ok(owner)
}

/// E extends T permits passing an E to a T parameter. The erasure alone
/// cannot distinguish that case from unrelated variables sharing a bound.
pub(super) fn variable_subtype(from: &str, to: &str, at: Node<'_>) -> Result<bool> {
    // Constructor chaining is attributed at the constructor declaration.
    let site = parameters(at).map_or(at, AstNode::syntax);
    let (Some(mut source), Some(target)) = (variable(from, site), variable(to, site)) else {
        return Ok(false);
    };
    // Each step searches a lexical scope. Bound the number of searches
    // even when a source declares an unusually long chain of variables.
    for _ in 0..64 {
        let Some(bounds) = source.bounds() else {
            return Ok(false);
        };
        let Some(parent) = variable(&first_bound_name(bounds)?, source.syntax()) else {
            return Ok(false);
        };
        if parent == target {
            return Ok(true);
        }
        source = parent;
    }
    Err(unsupported(at, "type parameter bound chain exceeds 64"))
}

/// Follow dependent bounds (`U extends T`) without descending into the
/// type arguments of a recursive bound such as `T extends Comparable<T>`.
pub(super) fn declared_bounds(
    mut parameter: j::TypeParameter<'_>,
) -> Result<Option<(j::TypeBoundList<'_>, String)>> {
    let mut seen = std::collections::HashSet::new();
    while let Some(list) = parameter.bounds() {
        let owner = first_bound_name(list)?;
        let Some(next) = variable(&owner, parameter.syntax()) else {
            return Ok(Some((list, owner)));
        };
        if !seen.insert(parameter) {
            return Err(error(parameter.syntax(), "cyclic type parameter bound"));
        }
        parameter = next;
    }
    Ok(None)
}

impl Symbols<'_> {
    pub(super) fn variable_type(
        &mut self,
        unit: &Unit<'_>,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let Some((parameter, static_only)) = find_variable(name, at) else {
            return Ok(None);
        };
        // Resolve.findType gives immediate members precedence over the
        // class's own parameter. Inherited members only shadow parameters
        // declared in an outer scope. Method parameters win in either case.
        if let Some(nested) = unit.nested(self, name, at)?
            && parameter.syntax().text_range().start() < nested.body.start()
        {
            let immediate = self
                .get(&nested.binary, at)?
                .member_of
                .as_ref()
                .is_some_and(|(owner, _)| owner == nested.scope);
            let own_parameter = std::iter::successors(at.parent(), |n| n.parent())
                .find(|n| {
                    n.text_range().start() < nested.body.start() && unit.declared_name(*n).is_some()
                })
                .and_then(parameters)
                .and_then(j::TypeParameterList::parameters)
                .is_some_and(|list| Some(list.syntax()) == parameter.syntax().parent());
            if immediate || !own_parameter {
                return Ok(None);
            }
        }
        if static_only {
            if self.local_type_name(name, at)?.is_some() {
                return Ok(None);
            }
            return Err(crate::diagnostic::static_reference(
                at,
                "type.variable",
                name.into(),
            ));
        }
        if at
            .parent()
            .and_then(j::ObjectCreationExpression::cast)
            .is_some()
        {
            return Err(error(at, "cannot instantiate a type variable"));
        }
        let erasure = if let Some((list, owner)) = declared_bounds(parameter)? {
            let bound = list.bounds().at(at)?.syntax();
            let Some(erasure) = self.resolve(unit, &owner, bound)? else {
                if matches!(find_variable(&owner, bound), Some((_, true))) {
                    return Err(crate::diagnostic::static_reference(
                        bound,
                        "type.variable",
                        owner,
                    ));
                }
                return Err(error(bound, format!("cannot resolve type {owner}")));
            };
            erasure
        } else {
            "java/lang/Object".into()
        };
        Ok(Some(Ty::Variable(name.to_owned(), erasure)))
    }

    fn source_bound(&mut self, unit: &Unit<'_>, name: &str, at: Node<'_>) -> Result<Option<Ty>> {
        let Some(parameter) = variable(name, at) else {
            return Ok(None);
        };
        let Some((list, _)) = declared_bounds(parameter)? else {
            return Ok(None);
        };
        Ok(Some(self.ty(unit, bounds(list)?[0])?))
    }

    pub(super) fn bound_arguments(
        &mut self,
        unit: &Unit<'_>,
        name: &str,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        if let Some(bounds) = self.captures.read_bounds(name) {
            return Ok(bounds[0].arguments().to_vec());
        }
        Ok(match self.source_bound(unit, name, at)? {
            Some(Ty::Applied(_, args)) => args,
            Some(Ty::Inner(_, inner)) => inner.arguments,
            _ => Vec::new(),
        })
    }

    pub(super) fn secondary_bounds(
        &mut self,
        unit: &Unit<'_>,
        variable_name: &str,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        if let Some(bounds) = self.captures.read_bounds(variable_name) {
            return Ok(bounds[1..].to_vec());
        }
        let Some(parameter) = variable(variable_name, at) else {
            return Ok(Vec::new());
        };
        let Some(j::TypeBound::IntersectionType(intersection)) =
            declared_bounds(parameter)?.and_then(|(list, _)| list.bounds())
        else {
            return Ok(Vec::new());
        };
        intersection
            .remaining_types()
            .at(at)?
            .elements()
            .filter_map(item)
            .map(|bound| self.ty(unit, bound))
            .collect()
    }

    /// Type variables erase to their first bound. A method available only
    /// through a secondary bound needs that interface as the receiver.
    pub(super) fn method_bound(
        &mut self,
        unit: &Unit<'_>,
        variable_name: &str,
        erasure: &str,
        method: &str,
        at: Node<'_>,
    ) -> Result<MethodBound> {
        let secondary = self.secondary_bounds(unit, variable_name, at)?;
        if secondary.is_empty() {
            return Ok(MethodBound::Single);
        }
        let declares = |class: &jolt_classpath::Class| {
            class.methods.iter().any(|m| {
                m.name == method
                    && m.access & (jolt_classfile::access::PRIVATE | jolt_classfile::access::STATIC)
                        == 0
            })
        };
        if self.hierarchy(erasure, at, declares)? {
            return Ok(MethodBound::Primary);
        }
        let mut receiver = None;
        for ty in secondary {
            if !self.hierarchy(ty.class_name().at(at)?, at, declares)? {
                continue;
            }
            if let Some(previous) = &receiver {
                if self.assignable(previous, &ty, at)? {
                    continue;
                }
                if !self.assignable(&ty, previous, at)? {
                    receiver = Some(self.intersection_receiver(previous, &ty, method, at)?);
                    continue;
                }
            }
            receiver = Some(ty);
        }
        Ok(receiver.map_or(MethodBound::Primary, MethodBound::Secondary))
    }

    pub(super) fn invocation_types(
        &mut self,
        unit: &Unit<'_>,
        list: Option<j::TypeArgumentList<'_>>,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        let mut args = vec![];
        for arg in list
            .and_then(j::TypeArgumentList::arguments)
            .into_iter()
            .flat_map(j::TypeArgumentSeparatedList::elements)
            .filter_map(item)
        {
            let ty = self.ty(unit, arg.r#type().at(at)?)?;
            if ty.kind() != Kind::Ref || matches!(ty, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_))
            {
                return Err(error(
                    at,
                    "expected a reference type as method type argument",
                ));
            }
            args.push(ty);
        }
        Ok(args)
    }
}
