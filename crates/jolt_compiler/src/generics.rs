//! Type arguments survive attribution and Signature emission. The operand
//! stack and member references use erased descriptors (JVMS §4.7.9).
use crate::{
    Node, Required, Result,
    declarations::Unit,
    error, item,
    symbols::{Symbols, qualified},
    types::Ty,
    unsupported,
};
use jolt_classfile::Kind;
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::HashMap;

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
            Self::Array(t) => format!("[{}", t.signature()),
            _ => self.descriptor(),
        }
    }

    pub(super) fn class_name(&self) -> Option<&str> {
        match self {
            Self::Class(n) | Self::Applied(n, _) | Self::Variable(_, n) => Some(n),
            _ => None,
        }
    }

    pub(super) fn read_type(self) -> Self {
        match self {
            Self::Extends(upper) => *upper,
            Self::Super(_) | Self::Wildcard => Self::Class("java/lang/Object".into()),
            other => other,
        }
    }

    pub(super) fn arguments(&self) -> &[Self] {
        match self {
            Self::Applied(_, args) => args,
            _ => &[],
        }
    }
}

type Variables<'a> = Vec<(&'a str, Vec<Ty>)>;

// The grammar is self-delimiting. Bound nesting independently of source
// parser depth since signatures may originate in third-party JARs.
struct Signature<'a> {
    rest: &'a str,
    bindings: HashMap<String, Ty>,
}

impl<'a> Signature<'a> {
    fn new(rest: &'a str) -> Self {
        Self {
            rest,
            bindings: HashMap::new(),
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
                names.push((name, bounds));
            }
        }
        Some(names)
    }
    fn read(&mut self, hint: Option<&Ty>, depth: usize) -> Option<Ty> {
        if depth >= 32 {
            return None;
        }
        let (tag, rest) = self.rest.split_at_checked(1)?;
        self.rest = rest;
        let ty = match tag {
            "*" => Ty::Wildcard,
            "+" => Ty::Extends(Box::new(self.read(hint, depth + 1)?)),
            "-" => Ty::Super(Box::new(self.read(hint, depth + 1)?)),
            "T" => {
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
            "L" => {
                let end = self.rest.find([';', '<'])?;
                let name = self.rest[..end].to_owned();
                self.rest = &self.rest[end..];
                if self.eat('<') {
                    let mut args = vec![];
                    while !self.eat('>') {
                        let actual = hint.and_then(|t| t.arguments().get(args.len()));
                        args.push(self.read(actual, depth + 1)?);
                    }
                    if !self.eat(';') {
                        return None;
                    }
                    Ty::Applied(name, args)
                } else {
                    if !self.eat(';') {
                        return None;
                    }
                    Ty::Class(name)
                }
            }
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
        let mut reader = Signature::new(signature);
        let mut substituted = false;
        if let Some(ty) = receiver {
            let arguments = self.supertype_arguments(ty, owner, at)?;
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
    pub target: Option<&'a Ty>,
    pub explicit: &'a [Ty],
    pub diamond: bool,
}

impl Symbols<'_> {
    /// Substitute every argument before checking bounds. In particular,
    /// `T extends Comparable<T>` tests against `Comparable<Actual>`.
    pub(super) fn validate_arguments(&mut self, ty: &Ty, at: Node<'_>) -> Result<()> {
        let Ty::Applied(owner, args) = ty else {
            return Ok(());
        };
        let Some(sig) = self.get(owner, at)?.signature.as_deref() else {
            return Err(error(at, "non-generic class"));
        };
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
        let resolved: Vec<_> = reader
            .declarations()
            .ok_or_else(failed)?
            .into_iter()
            .map(|(_, bounds)| bounds)
            .collect();
        for (bounds, arg) in resolved.into_iter().zip(args) {
            for bound in &bounds {
                let fits = match arg {
                    Ty::Wildcard => true,
                    Ty::Super(t) => self.assignable(t, bound, at)?,
                    Ty::Extends(t) => self.check_cast(t, bound, at).is_ok(),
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
        if let Some(Ty::Applied(target_name, values)) = target {
            let projected = self.supertype_arguments(
                &Ty::Applied(owner.into(), variables.clone()),
                target_name,
                at,
            )?;
            for (formal, actual) in projected.iter().zip(values) {
                if let Some(index) = variables.iter().position(|arg| arg == formal) {
                    args[index] = match actual {
                        Ty::Extends(upper) => *upper.clone(),
                        Ty::Super(_) => Ty::Wildcard,
                        other => other.clone(),
                    };
                }
            }
        }
        Ok(args)
    }

    fn complete_diamond(
        &mut self,
        owner: &str,
        receiver: &[Ty],
        bindings: &HashMap<String, Ty>,
        at: Node<'_>,
    ) -> Result<Ty> {
        let mut args = vec![];
        let sig = self.get(owner, at)?.signature.as_deref().at(at)?;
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
            } else {
                bounds.into_iter().next().at(at)?
            };
            args.push(ty);
        }
        let ty = Ty::Applied(owner.into(), args);
        self.validate_arguments(&ty, at)?;
        Ok(ty)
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
        let mut reader = Signature::new(signature);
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
        for (name, bounds) in variables {
            if let Some(first) = bounds.into_iter().next() {
                reader.bindings.entry(name.to_owned()).or_insert(first);
            }
        }
        let failed = || unsupported(at, "generic parameter type");
        for _ in 0..index {
            reader.read(None, 0).ok_or_else(failed)?;
        }
        reader.read(None, 0).ok_or_else(failed)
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
        if method.member.signature.is_none() || call.spread.is_some() {
            if site.diamond {
                call.ret = self.complete_diamond(owner, site.receiver, &HashMap::new(), at)?;
            }
            return Ok(vec![]);
        }
        let inherited;
        let receiver = if owner != method.owner
            && method.member.access & jolt_classfile::access::STATIC == 0
        {
            inherited = self.supertype_arguments(
                &Ty::Applied(owner.into(), site.receiver.to_vec()),
                &method.owner,
                at,
            )?;
            &inherited[..]
        } else {
            site.receiver
        };
        let boxed: Vec<_> = types
            .iter()
            .zip(&call.params)
            .map(|(ty, param)| {
                if param.kind() == Kind::Ref
                    && let Some(wrapper) = ty.wrapper()
                {
                    Ty::Class(wrapper.into())
                } else {
                    ty.clone()
                }
            })
            .collect();
        let (ty, exceptions) = self.specialize_to(
            &method.owner,
            &method.member,
            Inference { receiver, ..site },
            &boxed,
            at,
        )?;
        if let Some(ty) = ty {
            call.ret = ty;
        }
        Ok(exceptions)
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
                at,
            )?
            .0)
    }

    fn specialize_to(
        &mut self,
        owner: &str,
        member: &Member,
        site: Inference<'_>,
        args: &[Ty],
        at: Node<'_>,
    ) -> Result<(Option<Ty>, Vec<Ty>)> {
        let Some(sig) = member.signature.as_deref() else {
            return Ok((None, Vec::new()));
        };
        let (mut reader, variables) = self.method_signature(owner, sig, site, at)?;
        let mut formal = vec![];
        for arg in args {
            let Some(t) = reader.read(Some(arg), 0) else {
                return Err(unsupported(at, "wildcard method signature"));
            };
            formal.push(t);
        }
        if !reader.eat(')') {
            return Err(error(at, "invalid generic method signature"));
        }
        let has_variables = !variables.is_empty();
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
        let ret = reader
            .read(None, 0)
            .ok_or_else(|| unsupported(at, "wildcard result type"))?;
        for (actual, required) in args.iter().zip(formal) {
            if !self.assignable(actual, &required, at)? {
                return Err(error(at, format!("expected {required}, got {actual}")));
            }
        }
        let ret = ret.read_type();
        let mut exceptions = vec![];
        while reader.eat('^') {
            exceptions.push(
                reader
                    .read(None, 0)
                    .ok_or_else(|| unsupported(at, "generic thrown type"))?,
            );
        }
        if !reader.rest.is_empty() {
            return Err(unsupported(at, "invalid generic method signature"));
        }
        let result = if site.diamond {
            self.complete_diamond(owner, site.receiver, &reader.bindings, at)?
        } else {
            ret
        };
        Ok((Some(result), exceptions))
    }
}

impl Symbols<'_> {
    pub(super) fn resolve_sam(
        &mut self,
        owner: &str,
        member: &Member,
        args: &[Ty],
        at: Node<'_>,
    ) -> Result<(Vec<Ty>, Ty)> {
        if args.is_empty() {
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
            .ok_or_else(|| unsupported(at, "missing functional interface signature"))?;
        let names = Signature::new(class)
            .parameters()
            .ok_or_else(|| unsupported(at, "functional interface bounds"))?;
        for (name, ty) in names.into_iter().zip(args) {
            reader.bindings.insert(name.to_owned(), ty.clone());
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
        if target.class_name() == Some(owner) {
            return Ok(target.arguments().to_vec());
        }
        let mut stack = vec![target.clone()];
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
            // The allocation site has already resolved the anonymous base
            // in its lexical scope. Reading its class signature in isolation
            // would erase free variables such as the T in new Source<T>() {}.
            if let Some(base) = self.anonymous_bases.get(name) {
                stack.push(base.clone());
                continue;
            }
            let c = self.get(name, at)?;
            if let Some(sig) = &c.signature {
                let mut input = Signature::new(sig);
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
                    budget = budget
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
        }
        Ok(vec![])
    }
}

fn parameters(node: Node<'_>) -> Option<jolt_java_syntax::TypeParameterList<'_>> {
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

fn variable<'a>(name: &str, site: Node<'a>) -> Option<j::TypeParameter<'a>> {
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
        // A static method sees its own type parameters only.
        let modifiers = j::MethodDeclaration::cast(current)
            .and_then(j::MethodDeclaration::modifiers)
            .or_else(|| {
                j::FieldDeclaration::cast(current).and_then(j::FieldDeclaration::modifiers)
            });
        if j::ClassDeclaration::cast(current).is_some()
            || j::InterfaceDeclaration::cast(current).is_some()
            || j::RecordDeclaration::cast(current).is_some()
            || j::StaticInitializer::cast(current).is_some()
            || modifiers.is_some_and(|list|list.items().any(|item|matches!(item, j::ModifierElement::Token(t) if t.kind()==j::JavaSyntaxKind::StaticKw.to_raw())))
        {
            break;
        }
        node = current.parent();
    }
    None
}

fn bounds(list: j::TypeBoundList<'_>) -> Result<Vec<j::Type<'_>>> {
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
        let Some(list) = variable(name, at).and_then(j::TypeParameter::bounds) else {
            return Ok(vec![]);
        };
        Ok(match self.ty(unit, bounds(list)?[0])? {
            Ty::Applied(_, args) => args,
            _ => vec![],
        })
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
