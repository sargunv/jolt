//! Linkage checks that need the complete set of source declarations.
use crate::{
    Node, Result,
    declarations::Declaration,
    error,
    symbols::{Symbols, package, qualified},
    types::Ty,
};
use jolt_classfile::{Class, Code, Invoke, Kind, access as a};
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::{HashMap, HashSet};

pub(super) fn key(method: &Member) -> (&str, &str) {
    (
        &method.name,
        method
            .descriptor
            .split_once(')')
            .map_or(&method.descriptor, |(args, _)| args),
    )
}

fn has_override(node: Node<'_>) -> bool {
    j::MethodDeclaration::cast(node)
        .and_then(j::MethodDeclaration::modifiers)
        .into_iter()
        .flat_map(j::ModifierList::items)
        .any(|item| {
            let j::ModifierElement::Annotation(ann) = item else {
                return false;
            };
            ann.name()
                .is_some_and(|n| matches!(qualified(n).as_str(), "Override" | "java/lang/Override"))
        })
}

fn visibility(flags: u16) -> u8 {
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

/// The inherited method as seen from the source class and the erased
/// descriptor used by callers compiled against its declaring class.
struct Inherited {
    owner: String,
    interface: bool,
    member: Member,
    specialized: Option<(Vec<Ty>, Ty)>,
}

impl Inherited {
    /// Reflection must be able to reach a public implementation even
    /// when its declaring superclass is package-private.
    fn visibility_bridge(&self, symbols: &mut Symbols<'_>, at: Node<'_>) -> Result<Option<Bridge>> {
        let m = &self.member;
        if m.access & (a::PUBLIC | a::ABSTRACT | a::FINAL | a::STATIC | a::BRIDGE) != a::PUBLIC
            || symbols.get(&self.owner, at)?.access & a::PUBLIC != 0
        {
            return Ok(None);
        }
        Ok(Some(self.forward(m, at)?))
    }

    fn forward(&self, contract: &Member, at: Node<'_>) -> Result<Bridge> {
        let m = &self.member;
        let (params, result) = Ty::method(&contract.descriptor, at)?;
        Ok(Bridge {
            name: m.name.clone(),
            target: m.descriptor.clone(),
            erased: contract.descriptor.clone(),
            params: params.into_iter().map(|ty| (ty, None)).collect(),
            result: result.kind(),
            super_owner: Some(self.owner.clone()),
            access: a::PUBLIC,
            exceptions: contract.exceptions.clone(),
        })
    }

    fn check_result(
        &self,
        m: &crate::declarations::Method<'_>,
        symbols: &mut Symbols<'_>,
        bridges: &mut Vec<Bridge>,
    ) -> Result<()> {
        let inherited = &self.member;
        if inherited.descriptor != m.member.descriptor || self.specialized.is_some() {
            let (params, erased_result) = Ty::method(&inherited.descriptor, m.node)?;
            let expected = self
                .specialized
                .as_ref()
                .map_or(&erased_result, |(_, result)| result);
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
                bridges.push(Bridge {
                    super_owner: None,
                    exceptions: inherited.exceptions.clone(),
                    name: m.member.name.clone(),
                    erased: inherited.descriptor.clone(),
                    target: m.member.descriptor.clone(),
                    params: params
                        .into_iter()
                        .zip(&m.params)
                        .map(|(ty, (_, target, _))| {
                            let cast = (ty.descriptor() != target.descriptor()).then(|| {
                                let desc = target.descriptor();
                                desc.strip_prefix('L')
                                    .and_then(|s| s.strip_suffix(';'))
                                    .unwrap_or(&desc)
                                    .to_owned()
                            });
                            (ty, cast)
                        })
                        .collect(),
                    result: erased_result.kind(),
                    access: m.member.access & (a::PUBLIC | a::PROTECTED),
                });
            }
        }
        Ok(())
    }

    fn matches(&self, method: &crate::declarations::Method<'_>) -> bool {
        if self.member.name != method.member.name || self.member.access & a::BRIDGE != 0 {
            return false;
        }
        let Some((params, _)) = &self.specialized else {
            return key(&self.member) == key(&method.member);
        };
        params.len() == method.params.len()
            && params.iter().zip(&method.params).all(|(a, (_, b, _))| {
                a == b || (b.signature() == b.descriptor() && a.descriptor() == b.descriptor())
            })
    }
}

/// Class declarations take precedence over defaults. For interfaces, a
/// declaration hides only those from its own ancestors (JLS §8.4.8.4).
fn check_inherited(
    group: &[&Inherited],
    concrete: bool,
    superclass: &str,
    bridges: &mut Vec<Bridge>,
    symbols: &mut Symbols<'_>,
    at: Node<'_>,
) -> Result<()> {
    let class = group.iter().copied().find(|m| !m.interface);
    let missing = || {
        error(
            at,
            format!(
                "missing implementation of {}{}",
                group[0].member.name, group[0].member.descriptor
            ),
        )
    };
    if let Some(implementation) = class {
        if concrete && implementation.member.access & a::ABSTRACT != 0 {
            return Err(missing());
        }
        for intf in group.iter().filter(|m| m.interface) {
            if !compatible_parameters(implementation, intf) {
                return Err(error(at, "inherited methods clash after erasure"));
            }
            check_override(&intf.member, &implementation.member, symbols, at)?;
            if !return_subtype(implementation, intf, symbols, at)? {
                return Err(error(at, "incompatible inherited return type"));
            }
            // A newly implemented interface can introduce a wider return
            // descriptor even when the source class declares no methods.
            if implementation.member.descriptor != intf.member.descriptor
                && implementation.member.access & a::ABSTRACT == 0
                && !symbols.hierarchy(superclass, at, |c| c.name == intf.owner)?
                && !group
                    .iter()
                    .any(|m| !m.interface && m.member.descriptor == intf.member.descriptor)
                && !bridges
                    .iter()
                    .any(|b| b.name == intf.member.name && b.erased == intf.member.descriptor)
            {
                bridges.push(implementation.forward(&intf.member, at)?);
            }
        }
        return Ok(());
    }
    let mut remaining = Vec::new();
    'candidate: for &m in group {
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
        if remaining.iter().any(|m| m.member.access & a::ABSTRACT == 0) {
            return Err(error(at, "conflicting inherited interface methods"));
        }
        let mut compatible = false;
        'subtype: for &method in &remaining {
            for &other in &remaining {
                if !compatible_parameters(method, other)
                    || !return_subtype(method, other, symbols, at)?
                {
                    continue 'subtype;
                }
            }
            compatible = true;
            break;
        }
        if !compatible {
            return Err(error(at, "incompatible inherited return types"));
        }
    }
    if concrete && remaining.iter().any(|m| m.member.access & a::ABSTRACT != 0) {
        return Err(missing());
    }
    Ok(())
}

/// The erased descriptor alone cannot distinguish `List<String>` from
/// `List<Integer>`. Raw subsignatures remain valid for migration (JLS §8.4.2).
fn compatible_parameters(child: &Inherited, parent: &Inherited) -> bool {
    match (&child.specialized, &parent.specialized) {
        (Some((a, _)), Some((b, _))) => a == b || a.iter().all(|t| t.signature() == t.descriptor()),
        (Some((a, _)), None) => a.iter().all(|t| t.signature() == t.descriptor()),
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

impl Declaration<'_> {
    fn inherited(&self, symbols: &mut Symbols<'_>) -> Result<Vec<Inherited>> {
        let at = self.header.node;
        let class = &symbols.source[&self.name];
        let mut queue = class.interfaces.clone();
        let interfaces = !queue.is_empty();
        queue.push(self.parent.clone());
        let mut seen = HashSet::new();
        let mut inherited = Vec::new();
        while let Some(name) = queue.pop() {
            if name == self.name {
                return Err(error(
                    at,
                    format!("cyclic inheritance involving {}", self.name),
                ));
            }
            if !seen.insert(name.clone()) {
                continue;
            }
            let parent = symbols.get(&name, at)?;
            queue.extend(parent.interfaces.iter().cloned());
            queue.extend(parent.super_name.iter().cloned());
            for m in &parent.methods {
                if m.name.starts_with('<')
                    || m.access & a::PRIVATE != 0
                    || (parent.access & a::INTERFACE != 0
                        && m.access & (a::BRIDGE | a::STATIC) != 0)
                    || (visibility(m.access) == 1 && package(&name) != self.unit.package)
                {
                    continue;
                }
                if m.access & a::ABSTRACT != 0
                    || name != "java/lang/Object"
                    || interfaces
                    || self
                        .methods
                        .iter()
                        .any(|method| method.member.name == m.name)
                {
                    inherited.push((name.clone(), parent.access & a::INTERFACE != 0, m.clone()));
                }
            }
        }
        let mut arguments = HashMap::new();
        let current = Ty::Applied(self.name.clone(), symbols.implicit_arguments(&self.name));
        inherited
            .into_iter()
            .map(|(owner, interface, member)| {
                let mut specialized = None;
                if member
                    .signature
                    .as_ref()
                    .is_some_and(|sig| sig.starts_with('('))
                    && (symbols.source.contains_key(&owner)
                        || self.methods.iter().any(|m| m.member.name == member.name))
                {
                    let args = match arguments.entry(owner.clone()) {
                        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                        std::collections::hash_map::Entry::Vacant(e) => {
                            let args = symbols.supertype_arguments(&current, e.key(), at)?;
                            e.insert(args)
                        }
                    };
                    specialized = Some(symbols.member_signature(&owner, &member, args, at)?);
                }
                Ok(Inherited {
                    owner,
                    interface,
                    member,
                    specialized,
                })
            })
            .collect()
    }

    /// A substitution can collapse two different erased overloads in
    /// one declaring class into a single inherited signature (JLS §8.4.8.4).
    fn check_specializations(
        parents: &[Inherited],
        symbols: &mut Symbols<'_>,
        at: Node<'_>,
    ) -> Result<()> {
        use std::borrow::Cow;
        if !parents
            .iter()
            .any(|p| !p.interface && p.specialized.is_some())
        {
            return Ok(());
        }
        let mut instantiated = HashMap::new();
        for parent in parents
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
            let Some(other) = instantiated.insert((&parent.owner, name, params), parent) else {
                continue;
            };
            if (name, desc) == key(&other.member) {
                continue;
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

    pub(super) fn validate(&mut self, symbols: &mut Symbols<'_>) -> Result<()> {
        let at = self.header.node;
        let class = &symbols.source[&self.name];
        let concrete = class.access & a::ABSTRACT == 0;
        if !class.methods.iter().any(|m| m.name == "<clinit>")
            && self.finals.iter().any(|(_, s)| *s)
        {
            return Err(error(at, "uninitialized static final field"));
        }
        if symbols.type_parameters.contains_key(&self.name)
            && symbols.hierarchy(&self.parent, at, |c| c.name == "java/lang/Throwable")?
        {
            return Err(error(at, "a generic class cannot extend Throwable"));
        }
        let parents = self.inherited(symbols)?;
        Self::check_specializations(&parents, symbols, at)?;
        self.check_overrides(&parents, concrete, symbols)?;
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

    fn check_overrides(
        &mut self,
        parents: &[Inherited],
        concrete: bool,
        symbols: &mut Symbols<'_>,
    ) -> Result<()> {
        let at = self.header.node;
        let diamond = self.anonymous.as_ref().is_some_and(|a| a.diamond);
        let mut implemented = HashSet::new();
        for m in &self.methods {
            if m.member.name.starts_with('<') {
                continue;
            }
            let mut overrides = false;
            for parent in parents
                .iter()
                .filter(|p| p.member.name == m.member.name && p.member.access & a::BRIDGE == 0)
            {
                let inherited = &parent.member;
                if !parent.matches(m) {
                    if key(inherited) == key(&m.member) {
                        return Err(error(
                            m.node,
                            "method clashes with an inherited method after erasure",
                        ));
                    }
                    continue;
                }
                if m.member
                    .signature
                    .as_deref()
                    .is_some_and(|sig| sig.starts_with('<'))
                    && !inherited
                        .signature
                        .as_deref()
                        .is_some_and(|sig| sig.starts_with('<'))
                {
                    return Err(error(
                        m.node,
                        "generic method cannot override a non-generic method",
                    ));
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
                    && (self
                        .methods
                        .iter()
                        .any(|other| key(&other.member) == key(inherited))
                        || parents.iter().any(|p| {
                            key(&p.member) == key(inherited) && !p.matches(m) && !p.interface
                        }))
                {
                    return Err(error(
                        m.node,
                        "override clashes with another method after erasure",
                    ));
                }
                parent.check_result(m, symbols, &mut self.bridges)?;
                overrides = true;
            }
            // Anonymous diamond treats every non-private method as if
            // it carried @Override (JLS §15.9.5).
            if (!overrides || m.member.access & a::STATIC != 0)
                && (has_override(m.node) || (diamond && m.member.access & a::PRIVATE == 0))
            {
                return Err(error(m.node, "method does not override a supertype method"));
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
                unresolved.entry(key(method)).or_default().push(inherited);
            }
        }
        for group in unresolved.values() {
            check_inherited(
                group,
                concrete,
                &self.parent,
                &mut self.bridges,
                symbols,
                at,
            )?;
            if self.header.flags & a::PUBLIC != 0
                && self.header.flags & a::INTERFACE == 0
                && let Some(inherited) = group.iter().find(|m| !m.interface)
                && let Some(bridge) = inherited.visibility_bridge(symbols, at)?
            {
                self.bridges.push(bridge);
            }
        }
        Ok(())
    }

    pub(super) fn validate_constructors(&self) -> Result<()> {
        let edges: HashMap<_, _> = self
            .methods
            .iter()
            .filter_map(|m| {
                Some((
                    m.member.descriptor.as_str(),
                    (m.delegates_to.get()?.as_str(), m.node),
                ))
            })
            .collect();
        let mut visited = HashSet::new();
        for &start in edges.keys() {
            let mut chain = HashSet::new();
            let mut next = start;
            while let Some(&(target, site)) = edges.get(next) {
                if visited.contains(next) {
                    break;
                }
                if !chain.insert(next) {
                    return Err(error(site, "recursive constructor invocation"));
                }
                next = target;
            }
            visited.extend(chain);
        }
        Ok(())
    }
}

/// JVM dispatch includes the return descriptor. A caller compiled against a
/// supertype must still find the narrowing override (JLS §13.1).
pub(super) struct Bridge {
    name: String,
    erased: String,
    target: String,
    super_owner: Option<String>,
    exceptions: Vec<String>,
    params: Vec<(Ty, Option<String>)>,
    result: Kind,
    access: u16,
}

impl Bridge {
    pub(super) fn emit(&self, owner: &str, flags: u16, out: &mut Class) {
        let mut code = Code::new();
        code.load(Kind::Ref, 0);
        let mut slot = 1;
        for (param, cast) in &self.params {
            code.load(param.kind(), slot);
            if let Some(name) = cast {
                code.checkcast(name);
            }
            slot += 1 + u16::from(param.wide());
        }
        let dispatch = if self.super_owner.is_some() {
            Invoke::Special
        } else if flags & a::INTERFACE == 0 {
            Invoke::Virtual
        } else {
            Invoke::Interface
        };
        code.invoke(
            dispatch,
            self.super_owner.as_deref().unwrap_or(owner),
            &self.name,
            &self.target,
        );
        code.return_value(self.result);
        out.method_with_metadata(
            self.access | a::BRIDGE | a::SYNTHETIC,
            &self.name,
            &self.erased,
            Some(code),
            &self.exceptions,
            &jolt_classfile::MethodMetadata::default(),
        );
    }
}
