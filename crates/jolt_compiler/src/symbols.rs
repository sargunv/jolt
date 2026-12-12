//! Resolve source and binary declarations through the same JVM symbols.
use crate::{
    Node, Required, Result, declarations::Unit, error, feature, item, types::Ty, unsupported,
};
use jolt_classfile::{Kind, access};
use jolt_classpath::{Class, ClassPath, Member};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::{HashMap, HashSet, VecDeque};

pub(super) struct Symbols<'a> {
    /// Shared by methods compiled recursively for lambdas and anonymous classes.
    pub body_depth: usize,
    pub pending_bounds: Option<Vec<(jolt_syntax::TextSize, Ty)>>,
    pub source: HashMap<String, Class>,
    /// Formal types of generic source classes, including the resolved erasure
    /// of dependent bounds such as U extends T where T extends Number.
    pub type_parameters: HashMap<String, Vec<Ty>>,
    pub generated: Vec<crate::ClassFile>,
    pub nests: HashMap<String, String>,
    /// Anonymous classes can use type variables from the enclosing class
    /// or method that are absent from their own type parameter list.
    pub anonymous_bases: HashMap<String, Ty>,
    pub path: &'a mut ClassPath,
}

pub(super) struct Resolved {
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
            && package(caller) != package(&self.owner)
            && symbols.get(&self.owner, at)?.access & access::PUBLIC == 0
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
    for token in name.syntax().tokens() {
        if token.kind() == j::JavaSyntaxKind::Dot.to_raw() {
            result.push('/');
        } else {
            result.push_str(&j::lexical_text(token));
        }
    }
    result
}

pub(super) fn dimensions(dims: Option<j::ArrayDimensions<'_>>) -> usize {
    dims.map_or(0, |a| a.elements().count())
}

impl Symbols<'_> {
    fn lookup(&mut self, name: &str, at: Node<'_>) -> Result<Option<&Class>> {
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

    pub(super) fn resolve(
        &mut self,
        unit: &Unit<'_>,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        let mut candidate = if name.contains('/') {
            name.to_owned()
        } else if let Some(nested) = unit.nested(name, at) {
            return Ok(Some(nested));
        } else if let Some(full) = unit.imports.get(name) {
            full.clone()
        } else {
            let local = unit.qualify(name);
            if self.lookup(&local, at)?.is_some() {
                return Ok(Some(local));
            }
            let mut found = None;
            for pkg in &unit.wildcards {
                let full = format!("{pkg}/{name}");
                if let Some(class) = self.lookup(&full, at)?
                    && class.access & access::PUBLIC != 0
                {
                    if found.as_ref().is_some_and(|old| old != &full) {
                        return Err(error(at, format!("ambiguous type {name}")));
                    }
                    found = Some(full);
                }
            }
            return Ok(found);
        };
        // Canonical member type names use dots, binary names use '$'.
        if self.lookup(&candidate, at)?.is_none() {
            let Some((first, tail)) = candidate.split_once('/') else {
                return Ok(None);
            };
            let owner = unit
                .imports
                .get(first)
                .cloned()
                .unwrap_or_else(|| unit.qualify(first));
            if self.lookup(&owner, at)?.is_some() {
                candidate = format!("{owner}${}", tail.replace('/', "$"));
            } else {
                while let Some(index) = candidate.rfind('/') {
                    candidate.replace_range(index..=index, "$");
                    if self.lookup(&candidate, at)?.is_some() {
                        break;
                    }
                }
            }
        }
        let Some(c) = self.lookup(&candidate, at)? else {
            return Ok(None);
        };
        if c.access & access::PUBLIC == 0 && package(&candidate) != unit.package {
            return Err(error(at, format!("inaccessible class {candidate}")));
        }
        Ok(Some(candidate))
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
            Ty::Class(
                self.resolve(unit, &name, at)?
                    .ok_or_else(|| error(at, format!("cannot resolve type {name}")))?,
            )
        };
        if matches!(ty, Ty::Variable(..)) {
            return Err(error(at, "type variables have no class literal"));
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
            j::Type::ClassType(c) => {
                let mut name = String::new();
                let mut args = None;
                for segment in c.segments().at(at)?.elements().filter_map(item) {
                    if args.is_some() {
                        return Err(unsupported(at, "generic enclosing type"));
                    }
                    args = segment.type_arguments();
                    if !name.is_empty() {
                        name.push('/');
                    }
                    name.push_str(&qualified(segment.name().at(at)?));
                }
                if args.is_none()
                    && let Some(ty) = self.variable_type(unit, &name, at)?
                {
                    return Ok(ty);
                }
                let owner = self
                    .resolve(unit, &name, at)?
                    .ok_or_else(|| error(at, format!("cannot resolve type {name}")))?;
                let Some(args) = args else {
                    return Ok(Ty::Class(owner));
                };
                self.applied_type(unit, owner, args, at)
            }
            j::Type::ArrayType(a) => {
                let component = j::Type::cast(a.element_type().at(at)?.syntax()).at(at)?;
                self.ty(unit, component)?
                    .array(dimensions(a.dimensions()), at)
            }
            _ => Err(feature(at)),
        }
    }

    fn applied_type(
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
        if !bounded && (self.pending_bounds.is_none() || !self.source.contains_key(&owner)) {
            return Ok(Ty::Applied(owner, types));
        }
        let ty = Ty::Applied(owner, types);
        if let Some(checks) = &mut self.pending_bounds {
            checks.push((at.text_range().start(), ty.clone()));
        } else {
            self.validate_arguments(&ty, at)?;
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
        let mut queue = VecDeque::from([name.to_owned()]);
        let mut seen = HashSet::new();
        while let Some(next) = queue.pop_front() {
            if !seen.insert(next.clone()) {
                continue;
            }
            let c = self.get(&next, at)?;
            if visit(c) {
                return Ok(true);
            }
            queue.extend(c.super_name.iter().chain(&c.interfaces).cloned());
        }
        Ok(false)
    }

    pub(super) fn assignable(&mut self, from: &Ty, to: &Ty, at: Node<'_>) -> Result<bool> {
        if from.widens_to(to) {
            return Ok(true);
        }
        match (from, to) {
            (Ty::Null, _) => Ok(to.kind() == Kind::Ref),
            (_, Ty::Class(t)) if t == "java/lang/Object" => Ok(from.kind() == Kind::Ref),
            (
                Ty::Class(f) | Ty::Applied(f, _) | Ty::Variable(_, f),
                Ty::Class(t) | Ty::Applied(t, _),
            ) => {
                if !self.hierarchy(f, at, |c| c.name == *t)? {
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
                    return Ok(true);
                }
                let args = self.supertype_arguments(from, t, at)?;
                if args.is_empty() {
                    return Ok(true);
                }
                if args.len() != to.arguments().len() {
                    return Ok(false);
                }
                for (actual, required) in args.iter().zip(to.arguments()) {
                    if actual == required {
                        continue;
                    }
                    let fits = match required {
                        Ty::Wildcard => true,
                        Ty::Extends(upper) => self.assignable(actual, upper, at)?,
                        Ty::Super(lower) => self.assignable(lower, actual, at)?,
                        _ => false,
                    };
                    if !fits {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            (Ty::Extends(upper), _) => self.assignable(upper, to, at),
            (_, Ty::Super(lower)) => self.assignable(from, lower, at),
            (Ty::Array(f), Ty::Array(t)) if f.kind() == Kind::Ref => self.assignable(f, t, at),
            (Ty::Array(_), Ty::Class(t)) => Ok(matches!(
                t.as_str(),
                "java/lang/Cloneable" | "java/io/Serializable"
            )),
            _ => Ok(false),
        }
    }

    /// Reference casts, instanceof and reference equality require types
    /// that can share an instance (JLS §§5.5, 15.20.2 and 15.21.3).
    pub(super) fn check_cast(&mut self, from: &Ty, to: &Ty, at: Node<'_>) -> Result<()> {
        if from.kind() == Kind::Ref && to.kind() == Kind::Ref {
            if self.assignable(from, to, at)? || self.assignable(to, from, at)? {
                return Ok(());
            }
            match (from, to) {
                (Ty::Array(x), Ty::Array(y)) => return self.check_cast(x, y, at),
                (Ty::Variable(_, bound), _) => {
                    return self.check_cast(&Ty::Class(bound.clone()), to, at);
                }
                (_, Ty::Variable(_, bound)) => {
                    return self.check_cast(from, &Ty::Class(bound.clone()), at);
                }
                _ => (),
            }
            if let (Some(a), Some(b)) = (from.class_name(), to.class_name()) {
                let flags = self.get(a, at)?.access | self.get(b, at)?.access;
                if a == b
                    && from.arguments().iter().zip(to.arguments()).all(|(x, y)| {
                        x == y
                            || matches!(
                                x,
                                Ty::Variable(..) | Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)
                            )
                            || matches!(
                                y,
                                Ty::Variable(..) | Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)
                            )
                    })
                {
                    return Ok(());
                }
                if flags & access::INTERFACE != 0
                    && flags & access::FINAL == 0
                    && a != b
                    && crate::sealed::can_overlap(self, a, b, at)?
                {
                    return Ok(());
                }
            }
        }
        Err(error(at, format!("incompatible types {from} and {to}")))
    }

    fn accessible(&mut self, caller: &str, r: &Resolved, at: Node<'_>) -> Result<bool> {
        let flags = r.member.access;
        if caller == r.owner || flags & access::PUBLIC != 0 {
            return Ok(true);
        }
        if flags & access::PRIVATE != 0 {
            return Ok(self.nests.get(caller).map_or(caller, String::as_str)
                == self
                    .nests
                    .get(&r.owner)
                    .map_or(r.owner.as_str(), String::as_str));
        }
        if package(caller) == package(&r.owner) {
            return Ok(true);
        }
        if flags & access::PROTECTED != 0 {
            return self.hierarchy(caller, at, |c| c.name == r.owner);
        }
        Ok(false)
    }

    pub(super) fn field(
        &mut self,
        caller: &str,
        owner: &str,
        name: &str,
        at: Node<'_>,
    ) -> Result<Option<Resolved>> {
        let mut found = None;
        let mut queue = vec![owner.to_owned()];
        let mut seen = HashSet::new();
        while let Some(current) = queue.pop() {
            if !seen.insert(current.clone()) {
                continue;
            }
            let class = self.get(&current, at)?;
            if let Some(f) = class.fields.iter().find(|f| f.name == name) {
                if found.is_some() {
                    return Err(error(at, format!("ambiguous field {name}")));
                }
                found = Some(Resolved {
                    owner: current,
                    member: f.clone(),
                    interface: class.access & access::INTERFACE != 0,
                });
                // A declaration hides every field on this path only.
                continue;
            }
            queue.extend(class.interfaces.iter().chain(&class.super_name).cloned());
        }
        if let Some(r) = &found
            && !self.accessible(caller, r, at)?
        {
            return Err(error(at, format!("inaccessible field {name}")));
        }
        Ok(found)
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

    fn applicable(
        &mut self,
        actual: &[Ty],
        formal: &[Ty],
        phase: Phase,
        at: Node<'_>,
    ) -> Result<bool> {
        if actual.len() != formal.len() {
            return Ok(false);
        }
        for (a, f) in actual.iter().zip(formal) {
            let ok = if phase == Phase::Strict {
                self.assignable(a, f, at)?
            } else {
                self.convertible(a, f, at)?
            };
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// A poly argument gets context only when feasible signatures of this
    /// arity agree. Ordinary overloaded calls can still resolve after lowering.
    pub(super) fn argument_target(
        &mut self,
        owner: &str,
        name: &str,
        arity: usize,
        index: usize,
        site: crate::generics::Inference<'_>,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let mut descriptors = vec![];
        self.hierarchy(owner, at, |c| {
            descriptors.extend(
                c.methods
                    .iter()
                    .filter(|m| m.name == name && m.access & access::BRIDGE == 0)
                    .map(|m| (c.name.clone(), m.descriptor.clone(), m.signature.clone())),
            );
            name == "<init>"
        })?;
        let mut target = None;
        for (declaring, descriptor, signature) in descriptors {
            let (params, _) = Ty::method(&descriptor, at)?;
            if params.len() != arity {
                continue;
            }
            let Some(param) = params.get(index) else {
                continue;
            };
            if param.kind() != Kind::Ref {
                continue;
            }
            let param = if let Some(sig) = signature {
                let inherited;
                let receiver = if owner == declaring {
                    site.receiver
                } else {
                    inherited = self.supertype_arguments(
                        &Ty::Applied(owner.into(), site.receiver.to_vec()),
                        &declaring,
                        at,
                    )?;
                    &inherited[..]
                };
                self.parameter_target(
                    &declaring,
                    &sig,
                    index,
                    crate::generics::Inference { receiver, ..site },
                    at,
                )?
            } else {
                param.clone()
            };
            if target.as_ref().is_some_and(|t| *t != param) {
                return Ok(None);
            }
            target = Some(param);
        }
        Ok(target)
    }

    pub(super) fn method(
        &mut self,
        caller: &str,
        owner: &str,
        name: &str,
        args: &[Ty],
        at: Node<'_>,
    ) -> Result<Call> {
        let mut candidates = Vec::new();
        self.hierarchy(owner, at, |class| {
            for m in &class.methods {
                if class.name != owner
                    && class.access & access::INTERFACE != 0
                    && m.access & access::STATIC != 0
                {
                    continue;
                }
                if m.name == name && m.access & access::BRIDGE == 0 {
                    candidates.push(Resolved {
                        owner: class.name.clone(),
                        member: m.clone(),
                        interface: class.access & access::INTERFACE != 0,
                    });
                }
            }
            name == "<init>"
        })?;
        let mut choices = vec![];
        for candidate in candidates {
            if !self.accessible(caller, &candidate, at)? {
                continue;
            }
            let (params, ret) = Ty::method(&candidate.member.descriptor, at)?;
            if params == args {
                return Ok(Call {
                    method: candidate,
                    params,
                    ret,
                    spread: None,
                });
            }
            choices.push(Call {
                method: candidate,
                params,
                ret,
                spread: None,
            });
        }
        for phase in [Phase::Strict, Phase::Loose, Phase::Varargs] {
            let mut best = None;
            for (index, choice) in choices.iter_mut().enumerate() {
                if phase == Phase::Varargs && !choice.expand(args.len()) {
                    continue;
                }
                if self.applicable(args, &choice.params, phase, at)? {
                    best = Some(index);
                    break;
                }
            }
            let Some(mut best) = best else {
                continue;
            };
            let mut competing = vec![];
            for index in best + 1..choices.len() {
                if phase == Phase::Varargs && !choices[index].expand(args.len()) {
                    continue;
                }
                let params = &choices[index].params;
                if !self.applicable(args, params, phase, at)? {
                    continue;
                }
                competing.push(index);
                if self.applicable(params, &choices[best].params, Phase::Strict, at)?
                    && *params != choices[best].params
                {
                    best = index;
                }
            }
            for index in competing {
                if !self.applicable(
                    &choices[best].params,
                    &choices[index].params,
                    Phase::Strict,
                    at,
                )? {
                    return Err(error(at, format!("ambiguous call to {owner}.{name}")));
                }
            }
            return Ok(choices.swap_remove(best));
        }
        Err(error(
            at,
            format!(
                "no applicable method {}.{name}({})",
                owner.replace('/', "."),
                crate::diagnostic::arguments(args)
            ),
        ))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Strict,
    Loose,
    Varargs,
}

pub(super) struct Call {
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
        if self.params.len() > count {
            return false;
        }
        self.spread = Some((self.params.len(), (*component).clone()));
        self.params.resize(count, *component);
        true
    }
}
