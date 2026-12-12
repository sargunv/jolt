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

mod lub;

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

    pub(super) fn arguments(&self) -> &[Self] {
        match self {
            Self::Applied(_, args) => args,
            Self::Inner(_, inner) => &inner.arguments,
            _ => &[],
        }
    }

    /// Open unresolved Object slots with their formal variable, or
    /// fill those same slots with the inferred types.
    pub(super) fn substitute_functional(
        &mut self,
        formal: &Self,
        bindings: Option<&HashMap<String, Self>>,
    ) {
        match (self, formal) {
            (slot @ Self::Class(_), Self::Variable(name, _))
                if slot.class_name() == Some("java/lang/Object") =>
            {
                if let Some(bound) = bindings.map_or(Some(formal), |b| b.get(name)) {
                    slot.clone_from(bound);
                }
            }
            (Self::Array(t), Self::Array(f)) | (Self::Super(t), Self::Super(f)) => {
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

    /// An unconstrained variable in a covariant result may still be
    /// inferred from the operand, e.g. Stream<? extends R> in flatMap.
    pub(super) fn has_open_argument(&self) -> bool {
        self.arguments()
            .iter()
            .any(|arg| matches!(arg, Ty::Extends(t) if t.class_name()==Some("java/lang/Object")))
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

/// A wildcard capture is fresh at each use (§5.1.10). An intersection
/// has the same identity wherever its ordered bounds recur. Both
/// erase to one class or interface at the bytecode boundary.
#[derive(Default)]
pub(super) struct Captures {
    next: usize,
    pub lower_bounds: HashMap<String, Ty>,
    intersections: HashMap<String, Arc<[Ty]>>,
    wildcard_bounds: HashMap<String, Arc<[Ty]>>,
    names: HashMap<Arc<[Ty]>, String>,
}

impl Captures {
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
            (ReadMode::Constraints { lower, .. }, "+", arg) => {
                if let Some(arg) = arg
                    && let Some((name, _)) =
                        self.rest.strip_prefix('T').and_then(|s| s.split_once(';'))
                {
                    lower.push((name.into(), arg.clone().read_type()));
                }
                None
            }
            (ReadMode::Constraints { upper, .. }, "-", Some(arg)) if self.rest.starts_with('T') => {
                let (name, _) = self.rest[1..].split_once(';')?;
                upper.push((name.into(), arg.clone()));
                None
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
            "T" if self.mode == ReadMode::Closed => {
                let (name, rest) = self.rest.split_once(';')?;
                self.rest = rest;
                self.bindings.get(name)?.clone()
            }
            "T" => {
                if let ReadMode::Ground { dependent } = &mut self.mode {
                    *dependent = true;
                }
                let (var, rest) = self.rest.split_once(';')?;
                self.rest = rest;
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
                self.bindings
                    .get(var)
                    .cloned()
                    .unwrap_or_else(|| Ty::Class("java/lang/Object".into()))
            }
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

    /// Overload selection sees the class's actual type arguments before
    /// erasure (§15.12.2). Method variables still need inference and are
    /// handled when specializing the chosen method.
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
        base: Option<Ty>,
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
        let base = base.filter(|ty| !ty.arguments().is_empty());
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

    /// JLS §4.8. Instance members selected on a raw declaring type have
    /// their erased types, even when the member has its own type parameters.
    pub(super) fn raw_receiver(&mut self, owner: &str, args: &[Ty], at: Node<'_>) -> Result<bool> {
        Ok(args.is_empty()
            && self
                .get(owner, at)?
                .signature
                .as_deref()
                .is_some_and(|sig| sig.starts_with('<')))
    }

    /// Substitute arguments of the declaring class, including through a
    /// non-generic subclass. The member descriptor remains erased for linkage.
    pub(super) fn field_type(
        &mut self,
        field: &crate::symbols::Resolved,
        receiver: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<Ty> {
        let member = &field.member;
        self.member_type(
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
        let Some(signature) = signature else {
            return Ty::parse(descriptor, at);
        };
        let mut reader = self.member_reader(owner, signature);
        let mut substituted = false;
        if let Some(ty) = receiver {
            if ty.class_name() == Some(owner) {
                self.bind_enclosing(&mut reader, ty.enclosing_type(), at)?;
                substituted = ty.enclosing_type().is_some();
            }
            let arguments = self.supertype_arguments(ty, owner, at)?;
            if self.raw_receiver(owner, &arguments, at)? {
                return Ty::parse(descriptor, at);
            }
            if !arguments.is_empty() {
                let sig = self.get(owner, at)?.signature.as_deref().at(at)?;
                let names = Signature::new(sig).parameters().at(at)?;
                for (name, value) in names.into_iter().zip(arguments) {
                    reader.bindings.insert(name.into(), value);
                }
                substituted = true;
            }
        } else if let Some(name) = signature
            .strip_prefix('T')
            .and_then(|s| s.strip_suffix(';'))
            && variable(name, at).is_some()
            && let Ty::Class(bound) = Ty::parse(descriptor, at)?
        {
            return Ok(Ty::Variable(name.into(), bound));
        }
        if let Some(ty) = reader.read(None, 0)
            && reader.rest.is_empty()
            && (substituted || ty.descriptor() == descriptor)
        {
            return Ok(ty);
        }
        Ty::parse(descriptor, at)
    }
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
    pub diamond: bool,
    pub functional: bool,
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

    pub(super) fn functional_bounds(&mut self, owner: &str, at: Node<'_>) -> Result<Vec<Vec<Ty>>> {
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
        for (bounds, arg) in resolved.into_iter().zip(args) {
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
                    return Err(error(
                        at,
                        format!("type argument {arg} violates bound {bound}"),
                    ));
                }
            }
        }
        Ok(())
    }

    /// An implicit receiver inside `C<T>` is `C<T>`, even when a member is
    /// declared by a differently named generic ancestor.
    pub(super) fn implicit_arguments(&self, owner: &str) -> Vec<Ty> {
        self.type_parameters.get(owner).cloned().unwrap_or_default()
    }

    /// Map target constraints onto the allocated class's type parameters.
    /// A target can name an interface with reordered or fewer parameters.
    /// Unconstrained positions remain available to the constructor arguments.
    pub(super) fn diamond_arguments(
        &mut self,
        owner: &str,
        target: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<Vec<Ty>> {
        let sig = self.get(owner, at)?.signature.as_deref().at(at)?;
        let variables: Vec<_> = Signature::new(sig)
            .parameters()
            .at(at)?
            .into_iter()
            .map(|name| Ty::Variable(name.into(), "java/lang/Object".into()))
            .collect();
        let mut args = vec![Ty::Wildcard; variables.len()];
        if let Some(target) = target
            && let Some(target_name) = target.class_name()
            && !target.arguments().is_empty()
        {
            let values = target.arguments();
            let projected = self.supertype_arguments(
                &Ty::Applied(owner.into(), variables.clone()),
                target_name,
                at,
            )?;
            for (formal, actual) in projected.iter().zip(values) {
                if let Some(index) = variables.iter().position(|arg| arg == formal) {
                    args[index] = match actual {
                        Ty::Extends(upper) if matches!(&**upper, Ty::Class(n) if n == "java/lang/Object") => {
                            Ty::Wildcard
                        }
                        Ty::Extends(upper) => *upper.clone(),
                        Ty::Super(_) => Ty::Wildcard,
                        other => other.clone(),
                    };
                }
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
        let mut intersections = vec![];
        for ((name, bounds), constraint) in Signature::new(sig)
            .declarations()
            .at(at)?
            .into_iter()
            .zip(receiver)
        {
            let ty = if *constraint != Ty::Wildcard {
                constraint.clone()
            } else if let Some(actual) = bindings.get(name) {
                actual.clone()
            } else if bounds.len() > 1 && bounds.iter().all(|b| b.class_name().is_some()) {
                intersections.push((args.len(), bounds));
                Ty::Wildcard
            } else {
                bounds.into_iter().next().at(at)?
            };
            args.push(ty);
        }
        for (index, bounds) in intersections {
            args[index] = self.intersection(bounds);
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
                if !site.diamond || *ty != Ty::Wildcard {
                    reader.bindings.insert(name.to_owned(), ty.clone());
                }
            }
        }
        let failed = || unsupported(at, "generic method signature");
        let mut variables = reader.declarations().ok_or_else(failed)?;
        for (_, bounds) in &mut variables {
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
            if variables.len() != site.explicit.len() {
                return Err(error(at, "wrong number of method type arguments"));
            }
            for ((name, _), ty) in variables.iter().zip(site.explicit) {
                reader.bindings.insert((*name).to_owned(), ty.clone());
            }
        } else if !variables.is_empty()
            && let Some(target) = site.target
            && target.kind() == Kind::Ref
            // A preceding argument only supplies a lower bound. Keep
            // Object available when a functional operand also contributes
            // a result, e.g. <T> T copy(T src, Supplier<T> allocator).
            && (site.functional || !matches!(target, Ty::Class(name) if name == "java/lang/Object"))
        {
            // Traverse the self-delimiting parameters independently. A nested
            // generic argument needs its target before its own attribution.
            let mut output = Signature::new(reader.rest);
            while !output.eat(')') {
                output.read(None, 0).ok_or_else(failed)?;
            }
            output.read(Some(target), 0).ok_or_else(failed)?;
            for (name, bounds) in &variables {
                if let Some(value) = output.bindings.remove(*name) {
                    let mut valid = true;
                    for upper in bounds {
                        valid &= self.assignable(&value, upper, at)?;
                    }
                    if valid {
                        reader.bindings.insert((*name).to_owned(), value);
                    }
                }
            }
        }
        Ok((reader, variables))
    }

    pub(super) fn parameter_target(
        &mut self,
        owner: &str,
        sig: &str,
        index: usize,
        site: Inference<'_>,
        at: Node<'_>,
    ) -> Result<Ty> {
        let (mut reader, variables) = self.method_signature(owner, sig, site, at)?;
        // Expanded varargs may provide more operands than declared parameters.
        let prior = &site.prior[..site.prior.len().min(index)];
        if !prior.is_empty() && site.explicit.is_empty() && !variables.is_empty() {
            self.constrain_arguments(&mut reader, &variables, prior, at)?;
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
        for (name, bounds) in variables {
            let bounds_len = bounds.len();
            if site.functional && bounds_len > 1 && reader.rest.starts_with(&format!("T{name};")) {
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
                // A poly argument may still supply checked exception
                // constraints (JLS §18.2.5). Keep this upper bound open.
                let bound = if bounds_len == 1
                    && matches!(
                        first.class_name(),
                        Some("java/lang/Exception" | "java/lang/Throwable")
                    ) {
                    let variable = format!("T{name};");
                    let parameters = inputs.split_once(')').at(at)?.0;
                    if parameters.matches(&variable).take(2).count() > 1 {
                        // Correlated operands need a single binding. Keep
                        // the shared bound until all of them are checked.
                        first
                    } else if site.functional {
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
        reader.read(None, 0).ok_or_else(failed)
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

    /// A reference can constrain a nested argument such as T in
    /// `IntFunction<T[]>` or `Supplier<List<T>>`. Keep concrete constraints
    /// from the invocation target and from previous operands.
    pub(super) fn open_functional_parameter(sig: &str, index: usize, target: &Ty) -> Option<Ty> {
        let Ty::Applied(name, args) = target else {
            return None;
        };
        if !args.iter().any(|arg| {
            matches!(arg, Ty::Array(_) | Ty::Applied(..) | Ty::Super(_))
                || arg.class_name() == Some("java/lang/Object")
        }) {
            return None;
        }
        let mut reader = Signature::new(sig);
        for (var, bounds) in reader.declarations()? {
            if let [Ty::Class(bound)] = bounds.as_slice()
                && bound == "java/lang/Object"
            {
                reader
                    .bindings
                    .insert(var.into(), Ty::Variable(var.into(), bound.clone()));
            }
        }
        if !reader.eat('(') {
            return None;
        }
        for _ in 0..index {
            reader.read(None, 0)?;
        }
        let Ty::Applied(owner, formals) = reader.read(None, 0)? else {
            return None;
        };
        if owner != *name {
            return None;
        }
        let mut open = target.clone();
        open.substitute_functional(&Ty::Applied(owner, formals), None);
        (open != *target).then_some(open)
    }

    /// Return a standalone type only when every result variable can
    /// be resolved without using a functional target.
    pub(super) fn reference_result(
        &mut self,
        receiver: Option<&Ty>,
        candidate: &crate::symbols::Resolved,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let Some((params, output)) = candidate
            .member
            .signature
            .as_deref()
            .and_then(|s| s.split_once(')'))
        else {
            return Ok(None);
        };
        let mut reader = Signature::new(output);
        reader.mode = ReadMode::Closed;
        if !params.starts_with('<')
            && let Some(receiver) = receiver
        {
            let args = self.supertype_arguments(receiver, &candidate.owner, at)?;
            if let Some(sig) = &self.get(&candidate.owner, at)?.signature {
                for (name, arg) in Signature::new(sig)
                    .parameters()
                    .at(at)?
                    .into_iter()
                    .zip(args)
                {
                    reader.bindings.insert(name.into(), arg);
                }
            }
        }
        Ok(reader.read(None, 0))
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
            && site
                .receiver
                .iter()
                .any(|arg| matches!(arg, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)))
        {
            captured = site.receiver.to_vec();
            self.capture_parameters(owner, &mut captured, at)?;
            &captured[..]
        } else {
            site.receiver
        };
        let inherited;
        let receiver = if owner != method.owner
            && method.member.access & jolt_classfile::access::STATIC == 0
        {
            inherited = self.supertype_arguments(
                &Ty::Applied(owner.into(), receiver.to_vec()),
                &method.owner,
                at,
            )?;
            &inherited[..]
        } else {
            receiver
        };
        let mut boxed = Self::boxed_arguments(types, &call.params);
        if site.diamond
            || method
                .member
                .signature
                .as_deref()
                .is_some_and(|s| s.starts_with('<'))
        {
            self.capture_arguments(&mut boxed, at)?;
        }
        let (ty, exceptions) = self.specialize_to(
            &method.owner,
            &method.member,
            Inference { receiver, ..site },
            &boxed,
            &mut call.spread,
            at,
        )?;
        if let Some(ty) = ty {
            call.ret = ty;
        }
        Ok(exceptions)
    }

    /// JLS §5.1.10: each captured wildcard in an argument has its own
    /// identity. Two Class<?> values need not describe the same class.
    /// Capture only the top level, never the contents of nested arguments.
    pub(super) fn capture_arguments(&mut self, args: &mut [Ty], at: Node<'_>) -> Result<()> {
        for arg in args {
            if let Ty::Applied(owner, arguments) = arg
                && arguments
                    .iter()
                    .any(|a| matches!(a, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)))
            {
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
        let params: Vec<_> = Self::argument_bounds(sig, args, at)?
            .into_iter()
            .map(|(_, bounds)| bounds)
            .collect();
        for (argument, mut bounds) in args.iter_mut().zip(params) {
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
                    if upper.class_name().is_none()
                        || !matches!(upper, Ty::Class(_))
                            && bounds
                                .iter()
                                .all(|b| b.class_name() == Some("java/lang/Object"))
                    {
                        continue;
                    }
                    bounds.retain(|b| b.class_name() != Some("java/lang/Object") && b != upper);
                    bounds.insert(0, upper.clone());
                }
                _ => continue,
            }
            let erasure = bounds
                .first()
                .and_then(Ty::class_name)
                .unwrap_or("java/lang/Object")
                .to_owned();
            let name = self.captures.fresh();
            if bounds.len() > 1 && bounds.iter().all(|b| b.class_name().is_some()) {
                self.captures
                    .wildcard_bounds
                    .insert(name.clone(), bounds.into());
            }
            if let Ty::Super(lower) = argument {
                self.captures
                    .lower_bounds
                    .insert(name.clone(), *lower.clone());
            }
            *argument = Ty::Variable(name, erasure);
        }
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
                &mut None,
                at,
            )?
            .0)
    }

    // Class<T> fixes T by equality and Class<? super T> can narrow
    // its upper bound. Class<? extends T> contributes only a lower bound,
    // which must not replace an already compatible result target.
    fn constrain_arguments(
        &mut self,
        reader: &mut Signature<'_>,
        variables: &Variables<'_>,
        args: &[Ty],
        at: Node<'_>,
    ) -> Result<()> {
        if !reader.rest.split_once(')').is_some_and(|(params, _)| {
            params.contains('<') || (args.len() > 1 && params.matches('T').nth(1).is_some())
        }) {
            return Ok(());
        }
        let mut input = Signature::new(reader.rest);
        input.mode = ReadMode::Constraints {
            upper: Vec::new(),
            lower: Vec::new(),
        };
        let mut direct = Vec::new();
        for arg in args {
            let mut formal = input.rest;
            let mut actual = arg;
            while let (Some(component), Ty::Array(element)) = (formal.strip_prefix('['), actual) {
                formal = component;
                actual = element;
            }
            if let Some((name, _)) = formal.strip_prefix('T').and_then(|s| s.split_once(';'))
                && *actual != Ty::Null
                && actual.kind() == Kind::Ref
            {
                direct.push((name, actual));
            }
            // A non-generic class (including an anonymous one) may fix the
            // arguments of an inherited interface. A generic subclass may
            // even reorder them. Infer from the matching supertype (§18.2.3).
            let projected;
            let hint = if input.rest.starts_with('L') && arg.class_name().is_some() {
                let formal = Signature::new(input.rest).read(None, 0).at(at)?;
                if !formal.arguments().is_empty() && formal.class_name() != arg.class_name() {
                    let owner = formal.class_name().at(at)?;
                    projected =
                        Ty::Applied(owner.into(), self.supertype_arguments(arg, owner, at)?);
                    Some(&projected)
                } else {
                    Some(arg)
                }
            } else {
                None
            };
            input.read(hint, 0).at(at)?;
        }
        // Equality fixes T first. Otherwise all lower bounds must
        // fit T simultaneously, before applying '? super T' constraints.
        if let ReadMode::Constraints { upper, lower } = input.mode {
            let mut inferred = HashMap::new();
            for (name, arg) in direct
                .into_iter()
                .chain(lower.iter().map(|(n, t)| (n.as_str(), t)))
            {
                if reader.bindings.contains_key(name) || input.bindings.contains_key(name) {
                    continue;
                }
                let ty = if let Some(previous) = inferred.remove(name) {
                    self.join_reference(&previous, arg, at)?
                } else {
                    arg.clone()
                };
                inferred.insert(name, ty);
            }
            input
                .bindings
                .extend(inferred.into_iter().map(|(n, t)| (n.to_owned(), t)));
            let mut candidates = HashMap::new();
            for (name, ty) in upper {
                if input.bindings.contains_key(&name) {
                    continue;
                }
                // A compatible result target already satisfies this upper
                // bound. Replacing it with a capture loses invariant types
                // such as Comparator<Object> in comparing(String::valueOf).
                if let Some(target) = reader.bindings.get(&name)
                    && self.assignable(target, &ty, at)?
                {
                    continue;
                }
                let ty = if let Some(previous) = candidates.remove(&name) {
                    self.common_upper(previous, ty, at)?
                } else {
                    ty
                };
                candidates.insert(name, ty);
            }
            input.bindings.extend(candidates);
        }
        for (name, _) in variables {
            if let Some(actual) = input.bindings.remove(*name) {
                if let Some(target) = reader.bindings.get(*name)
                    && !self.assignable(&actual, target, at)?
                {
                    continue;
                }
                reader.bindings.insert((*name).into(), actual);
            }
        }
        Ok(())
    }

    // Two captures of ? super String are distinct. String itself is
    // admissible under both, even when one also accepts CharSequence.
    fn common_upper(&mut self, left: Ty, right: Ty, at: Node<'_>) -> Result<Ty> {
        if self.assignable(&left, &right, at)? {
            return Ok(left);
        }
        if self.assignable(&right, &left, at)? {
            return Ok(right);
        }
        for (capture, other) in [(&left, &right), (&right, &left)] {
            if let Ty::Variable(name, _) = capture
                && let Some(lower) = self.captures.lower_bounds.get(name).cloned()
                && self.assignable(&lower, other, at)?
            {
                return Ok(lower);
            }
        }
        // The argument check will report the incompatible constraint.
        Ok(left)
    }

    fn require_argument(&mut self, actual: &Ty, required: &Ty, at: Node<'_>) -> Result<()> {
        // The erased overload may already have required loose invocation
        // conversion, e.g. List.get(Integer) unboxes its index (JLS §5.3).
        if !self.convertible(actual, required, at)? {
            return Err(error(at, format!("expected {required}, got {actual}")));
        }
        Ok(())
    }

    /// Propagate direct dependencies before defaulting unbound method
    /// variables to erasures (JLS §18.3). For `E extends List<T>`, knowing
    /// `E = ArrayList<String>` also determines `T = String`. Follow each
    /// variable once, keeping the final substituted bound check separate.
    fn incorporate_bounds(
        &mut self,
        reader: &mut Signature<'_>,
        variables: &Variables<'_>,
        sig: &str,
        at: Node<'_>,
    ) -> Result<()> {
        if variables.len() < 2
            || reader.bindings.is_empty()
            || variables
                .iter()
                .all(|(n, _)| reader.bindings.contains_key(*n))
        {
            return Ok(());
        }
        let mut open = HashMap::new();
        let mut queue = Vec::new();
        let mut source = Signature::new(sig);
        for (index, &(name, _)) in variables.iter().enumerate() {
            if reader.bindings.contains_key(name) {
                queue.push(index);
            } else {
                open.insert(name, index);
                source.bindings.insert(
                    name.into(),
                    Ty::Variable(name.into(), "java/lang/Object".into()),
                );
            }
        }
        if queue.is_empty() {
            return Ok(());
        }
        let declarations = source.declarations().at(at)?;
        let mut budget = 4096_usize;
        while let Some(index) = queue.pop() {
            if open.is_empty() {
                break;
            }
            let (name, bounds) = &declarations[index];
            let actual = reader.bindings[*name].clone();
            for bound in bounds {
                // S <: T <: A<T> implies S <: A<T>. The matching
                // supertype supplies T, which need not be S itself.
                let mut lower = None;
                if let Ty::Variable(key, _) = bound
                    && let Some(&next) = open.get(key.as_str())
                {
                    for upper in &declarations[next].1 {
                        if let Some(slot) = upper.arguments().iter().position(|t| t == bound) {
                            lower = self
                                .supertype_arguments(&actual, upper.class_name().at(at)?, at)?
                                .into_iter()
                                .nth(slot);
                            break;
                        }
                    }
                }
                let mut bind = |formal: &Ty, value: &Ty| -> Result<()> {
                    if let Ty::Variable(key, _) = formal
                        && !matches!(value, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_))
                        && let Some(next) = open.remove(key.as_str())
                    {
                        budget = budget.checked_sub(value.signature().len()).ok_or_else(|| {
                            unsupported(at, "generic bound substitution too large")
                        })?;
                        reader.bindings.insert(key.clone(), value.clone());
                        queue.push(next);
                    }
                    Ok(())
                };
                if let Ty::Variable(..) = bound {
                    bind(bound, lower.as_ref().unwrap_or(&actual))?;
                } else if !bound.arguments().is_empty() {
                    let projected =
                        self.supertype_arguments(&actual, bound.class_name().at(at)?, at)?;
                    for (formal, value) in bound.arguments().iter().zip(&projected) {
                        bind(formal, value)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn check_method_bounds<'m>(
        &mut self,
        reader: &mut Signature<'m>,
        variables: Variables<'m>,
        sig: &'m str,
        target: Option<&Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let has_variables = !variables.is_empty();
        // Primitive targets constrain a free result variable through its
        // wrapper. Arguments take precedence, since unboxing may widen.
        if let Some(wrapper) = target.and_then(Ty::wrapper)
            && let Some((name, _)) = reader
                .rest
                .strip_prefix('T')
                .and_then(|s| s.split_once(';'))
            && variables.iter().any(|(n, _)| *n == name)
        {
            reader
                .bindings
                .entry(name.into())
                .or_insert_with(|| Ty::Class(wrapper.into()));
        }
        self.incorporate_bounds(reader, &variables, sig, at)?;
        for (name, bounds) in variables {
            if reader.bindings.contains_key(name) {
                continue;
            }
            if reader.rest.contains(&format!("^T{name};"))
                && bounds.iter().all(|t| {
                    matches!(
                        t.class_name(),
                        Some("java/lang/Object" | "java/lang/Throwable" | "java/lang/Exception")
                    )
                })
            {
                // JLS §18.4 selects RuntimeException for an otherwise
                // unconstrained throws variable with these upper bounds.
                reader.bindings.insert(
                    name.to_owned(),
                    Ty::Class("java/lang/RuntimeException".into()),
                );
            } else if bounds.len() > 1 && bounds.iter().all(|b| b.class_name().is_some()) {
                reader
                    .bindings
                    .insert(name.to_owned(), self.intersection(bounds));
            } else if let Some(first) = bounds.into_iter().next() {
                reader.bindings.insert(name.to_owned(), first);
            }
        }
        if has_variables {
            // Final argument bindings resolve recursive and dependent bounds
            // that could only be approximated during target inference.
            let result = std::mem::replace(&mut reader.rest, sig);
            for (name, bounds) in reader
                .declarations()
                .ok_or_else(|| unsupported(at, "method bounds"))?
            {
                if let Some(actual) = reader.bindings.get(name) {
                    for bound in bounds {
                        if !self.assignable(actual, &bound, at)? {
                            return Err(error(
                                at,
                                format!("type argument {actual} violates bound {bound}"),
                            ));
                        }
                    }
                }
            }
            reader.rest = result;
        }
        Ok(())
    }

    fn specialize_to(
        &mut self,
        owner: &str,
        member: &Member,
        site: Inference<'_>,
        args: &[Ty],
        spread: &mut Option<(usize, Ty)>,
        at: Node<'_>,
    ) -> Result<(Option<Ty>, Vec<Ty>)> {
        let Some(sig) = member.signature.as_deref() else {
            return Ok((None, Vec::new()));
        };
        if member.access & jolt_classfile::access::STATIC == 0
            && self.raw_receiver(owner, site.receiver, at)?
        {
            return Ok((None, Vec::new()));
        }
        let (mut reader, variables) = self.method_signature(owner, sig, site, at)?;
        let fixed = spread.as_ref().map_or(args.len(), |(n, _)| *n);
        let (fixed_args, tail) = args.split_at(fixed);
        if site.explicit.is_empty() && !variables.is_empty() {
            self.constrain_arguments(&mut reader, &variables, fixed_args, at)?;
        }
        for arg in fixed_args {
            let required = reader
                .read(Some(arg), 0)
                .ok_or_else(|| unsupported(at, "wildcard method signature"))?;
            self.require_argument(arg, &required, at)?;
        }
        if let Some((_, component)) = spread {
            // At the signature boundary a spread call has a single array
            // parameter, including when no trailing arguments were supplied.
            let first = tail.iter().find(|arg| **arg != Ty::Null);
            let element = first
                .filter(|t| tail.iter().all(|v| v == *t || *v == Ty::Null))
                .unwrap_or(component);
            let hint = Ty::Array(Box::new(element.clone()));
            let Some(Ty::Array(required)) = reader.read(Some(&hint), 0) else {
                return Err(error(at, "invalid generic variable-arity parameter"));
            };
            for arg in tail {
                self.require_argument(arg, &required, at)?;
            }
            *component = required.read_type();
        }
        if !reader.eat(')') {
            return Err(error(at, "invalid generic method signature"));
        }
        self.check_method_bounds(&mut reader, variables, sig, site.target, at)?;
        let ret = reader
            .read(None, 0)
            .ok_or_else(|| unsupported(at, "wildcard result type"))?;
        let ret = match ret {
            Ty::Wildcard | Ty::Super(_) => {
                let (_, descriptor) = member.descriptor.split_once(')').at(at)?;
                Ty::parse(descriptor, at)?
            }
            other => other.read_type(),
        };
        let exceptions = Self::read_exceptions(&mut reader, member, at)?;
        let result = if site.diamond {
            self.complete_diamond(owner, site.receiver, &reader.bindings, at)?
        } else {
            ret
        };
        Ok((Some(result), exceptions))
    }
}

impl Symbols<'_> {
    /// An expression lambda contributes its boxed result to invocation
    /// inference when the functional return variable has no tighter bound
    /// yet. The erased implementation still returns Object (JLS §18.2.1).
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
        let Some((_, ret)) = method.signature.as_deref().and_then(|s| s.split_once(")T")) else {
            return Ok(None);
        };
        let Some((var, _)) = ret.split_once(';') else {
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
            .and_then(|s| Signature::new(s).parameters())
            .and_then(|names| names.iter().position(|&name| name == var))
        else {
            return Ok(None);
        };
        if !matches!(args.get(index), Some(Ty::Extends(bound)) if bound.class_name() == Some("java/lang/Object") || bound.has_open_argument())
        {
            return Ok(None);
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
                && matches!(args.get(i), Some(Ty::Extends(bound)) if matches!(bound.class_name(), Some("java/lang/Throwable" | "java/lang/Exception")))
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
            let args = self.supertype_arguments(receiver, owner, at)?;
            if !self.raw_receiver(owner, &args, at)? {
                let site = Inference {
                    receiver: &args,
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
            && !self.raw_receiver(owner, receiver, at)?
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
        owner: &str,
        member: &Member,
        args: &[Ty],
        at: Node<'_>,
    ) -> Result<(Vec<Ty>, Ty)> {
        if self.raw_receiver(owner, args, at)? {
            return Ty::method(&member.descriptor, at);
        }
        let Some(sig) = member.signature.as_deref() else {
            return Ty::method(&member.descriptor, at);
        };
        let mut reader = Signature::new(sig);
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
        if reader.rest.starts_with('<') && j::MethodReferenceExpression::cast(at).is_some() {
            // A method reference can implement a generic SAM. Fresh names
            // keep its parameters distinct from variables of the same name
            // in the enclosing scope or the referenced declaration.
            reader.mode = ReadMode::Closed;
            for (name, bounds) in reader
                .declarations()
                .ok_or_else(|| unsupported(at, "dependent functional method bounds"))?
            {
                let [Ty::Class(upper)] = bounds.as_slice() else {
                    return Err(unsupported(at, "compound functional method bound"));
                };
                reader.bindings.insert(
                    name.into(),
                    Ty::Variable(format!("#sam:{name}"), upper.clone()),
                );
            }
            if reader.rest.contains("^T") {
                return Err(unsupported(at, "generic functional throw type"));
            }
        }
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
        Ok((params, ret))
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
        let mut stack = if let Some(bounds) = self.read_bounds(target) {
            bounds.to_vec()
        } else if target.class_name() == Some(owner) {
            return Ok(target.arguments().to_vec());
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
                return Ok(ty.arguments().to_vec());
            }
            if !seen.insert(name.to_string()) {
                continue;
            }
            self.direct_supertypes(&ty, &mut stack, &mut budget, at)?;
        }
        Ok(vec![])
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
        let c = self.get(name, at)?;
        // Raw types inherit the erasures of their direct supertypes.
        // Keep a non-generic subclass's specific type arguments intact.
        if let Some(sig) = &c.signature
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
                let t = input
                    .read(None, 0)
                    .ok_or_else(|| unsupported(at, "generic supertype signature"))?;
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
        let names = Signature::new(signature).parameters().ok_or_else(failed)?;
        let mut reader = self.member_reader(receiver.class_name().at(at)?, signature);
        self.bind_enclosing(&mut reader, Some(receiver), at)?;
        for (index, name) in names.into_iter().enumerate() {
            reader.bindings.insert(
                name.into(),
                Ty::Variable(format!("#{index}"), "java/lang/Object".into()),
            );
        }
        let mut normalized = String::new();
        for (_, bounds) in reader.declarations().ok_or_else(failed)? {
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

/// The enter pass needs arity before all referenced classes are in scope.
/// Resolve bounds only during declaration, when every source name is known.
pub(super) fn prefix(
    node: Node<'_>,
    mut context: Option<(&mut Symbols<'_>, &Unit<'_>)>,
    mut receiver: Option<&mut Vec<Ty>>,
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
        let name = j::lexical_text(
            parameter
                .name()
                .ok_or_else(|| error(node, "missing type parameter name"))?,
        );
        if !seen.insert(name.clone()) {
            return Err(error(node, "duplicate type parameter"));
        }
        signature.push_str(&name);
        signature.push(':');
        let mut erasure = None;
        if let Some((symbols, unit)) = &mut context
            && let Some(list) = parameter.bounds()
        {
            let mut owners = std::collections::HashSet::new();
            let mut type_variable = false;
            for (index, bound) in bounds(list)?.into_iter().enumerate() {
                let bound = symbols.ty(unit, bound)?;
                let owner = bound
                    .class_name()
                    .ok_or_else(|| error(node, "invalid type parameter bound"))?;
                if index == 0 && receiver.is_some() {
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
        if let Some(variables) = &mut receiver {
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
        || j::EnumDeclaration::cast(current).is_some()
        || j::RecordDeclaration::cast(current).is_some()
        || j::StaticInitializer::cast(current).is_some()
        || modifiers.is_some_and(|list| list.items().any(|item| {
            matches!(item, j::ModifierElement::Token(t) if t.kind() == j::JavaSyntaxKind::StaticKw.to_raw())
        }))
}

pub(super) fn variable<'a>(name: &str, site: Node<'a>) -> Option<j::TypeParameter<'a>> {
    let mut node = site.parent();
    while let Some(current) = node {
        if let Some(list) = parameters(current)
            && let Some(parameter) = list
                .parameters()
                .into_iter()
                .flat_map(j::TypeParameterSeparatedList::elements)
                .filter_map(crate::item)
                .find(|p| p.name().is_some_and(|t| j::lexical_text(t) == name))
        {
            return Some(parameter);
        }
        if static_boundary(current) {
            break;
        }
        node = current.parent();
    }
    None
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

impl Symbols<'_> {
    /// Read the first bound without descending into any arguments. This
    /// terminates on self-referential types such as `T extends Comparable<T>`.
    pub(super) fn variable_type(
        &mut self,
        unit: &Unit<'_>,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let Some(mut parameter) = variable(name, at) else {
            return Ok(None);
        };
        // A class member shadows a type parameter introduced outside its
        // body, but a method's own type parameter shadows that member.
        if let Some(nested) = unit.nested(self, name, at)?
            && parameter.syntax().text_range().start() < nested.body.start()
        {
            return Ok(None);
        }
        if at
            .parent()
            .and_then(j::ObjectCreationExpression::cast)
            .is_some()
        {
            return Err(error(at, "cannot instantiate a type variable"));
        }
        let mut seen = std::collections::HashSet::new();
        let erasure = loop {
            let Some(list) = parameter.bounds() else {
                break "java/lang/Object".into();
            };
            if !seen.insert(parameter) {
                return Err(error(at, "cyclic type parameter bound"));
            }
            let owner = first_bound_name(list)?;
            if let Some(next) = variable(&owner, parameter.syntax()) {
                parameter = next;
            } else {
                break self
                    .resolve(unit, &owner, at)?
                    .ok_or_else(|| error(at, format!("cannot resolve type {owner}")))?;
            }
        };
        Ok(Some(Ty::Variable(name.to_owned(), erasure)))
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
        let Some(list) = variable(name, at).and_then(j::TypeParameter::bounds) else {
            return Ok(vec![]);
        };
        Ok(match self.ty(unit, bounds(list)?[0])? {
            Ty::Applied(_, args) => args,
            _ => vec![],
        })
    }

    /// Type variables erase to their first bound. A method available only
    /// through a secondary bound needs that interface as the receiver.
    pub(super) fn secondary_method_bound(
        &mut self,
        unit: &Unit<'_>,
        variable_name: &str,
        erasure: &str,
        method: &str,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let secondary = if let Some(bounds) = self.captures.read_bounds(variable_name) {
            bounds[1..].to_vec()
        } else {
            let Some(list) = variable(variable_name, at).and_then(j::TypeParameter::bounds) else {
                return Ok(None);
            };
            let Some(j::TypeBound::IntersectionType(intersection)) = list.bounds() else {
                return Ok(None);
            };
            intersection
                .remaining_types()
                .at(at)?
                .elements()
                .filter_map(item)
                .map(|bound| self.ty(unit, bound))
                .collect::<Result<Vec<_>>>()?
        };
        let declares = |class: &jolt_classpath::Class| {
            class.methods.iter().any(|m| {
                m.name == method
                    && m.access & (jolt_classfile::access::PRIVATE | jolt_classfile::access::STATIC)
                        == 0
            })
        };
        if self.hierarchy(erasure, at, declares)? {
            return Ok(None);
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
        Ok(receiver)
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
