//! Target-typed lambda conversion, JLS §§9.8 and 15.27. A private synthetic
//! method takes captures followed by the functional interface parameters.
//! The JVM links captures with `LambdaMetafactory` at the `invokedynamic` site.

mod overload;
mod reference;

use std::collections::{HashMap, HashSet};

use jolt_classfile::{Bootstrap, BootstrapArg, Class, Code, TypeAnnotation, access};
use jolt_classpath::Member;
use jolt_java_syntax::{self as j, JavaSyntaxKind as K};
use jolt_syntax::AstNode;

use crate::{
    Node, Required, Result,
    body::Body,
    declarations::{Implementation, Method},
    error,
    expression::invocation,
    item,
    symbols::{Symbols, dimensions},
    types::Ty,
    unsupported,
};

#[derive(Default)]
pub(super) struct Lambdas {
    methods: Vec<(Member, Code, Vec<TypeAnnotation>)>,
    next: usize,
    reserved: HashSet<usize>,
    depth: usize,
}

impl Lambdas {
    pub(super) fn write(self, out: &mut Class) {
        for (method, code, types) in self.methods {
            out.method_with_metadata(
                method.access,
                &method.name,
                &method.descriptor,
                Some(code),
                &method.exceptions,
                &jolt_classfile::MethodMetadata {
                    annotations: jolt_classfile::Annotations {
                        types,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
        }
    }

    fn name(&mut self, methods: &[Method<'_>]) -> String {
        if self.next == 0 {
            self.reserved.extend(
                methods
                    .iter()
                    .filter_map(|m| m.member.name.strip_prefix("lambda$")?.parse::<usize>().ok()),
            );
        }
        while self.reserved.contains(&self.next) {
            self.next += 1;
        }
        let name = format!("lambda${}", self.next);
        self.next += 1;
        name
    }
}

impl Symbols<'_> {
    pub(super) fn functional_method(
        &mut self,
        interface: &str,
        at: Node<'_>,
    ) -> Result<(String, Member, bool)> {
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
        let mut serializable = false;
        self.hierarchy(interface, at, |class| {
            serializable |= class.name == "java/io/Serializable";
            for method in &class.methods {
                if method.access & (access::STATIC | access::PRIVATE | access::BRIDGE) == 0
                    && seen.insert(key(method))
                    && method.access & access::ABSTRACT != 0
                {
                    candidates.push((class.name.clone(), method.clone()));
                }
            }
            false
        })?;
        if candidates.len() != 1 {
            return Err(invalid());
        }
        let (owner, method) = candidates.pop().at(at)?;
        Ok((owner, method, serializable))
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn lambda(
        &mut self,
        expr: j::LambdaExpression<'s>,
        target: &Ty,
    ) -> Result<Option<Ty>> {
        let at = expr.syntax();
        // Each nested body needs its own capture walk over the references
        // below it. Bound both the number of visits and Rust stack usage.
        if self.lambdas.depth >= 32 {
            return Err(unsupported(at, "lambda nesting exceeds 32"));
        }
        let sam = self.symbols.functional(target, at)?;
        let name = self.lambdas.name(&self.class.methods);
        let mut method = Method::new(
            at,
            &name,
            access::PRIVATE | access::SYNTHETIC,
            sam.result.clone(),
            Implementation::Lambda(expr),
        );
        method.member.exceptions = sam
            .throws
            .iter()
            .filter_map(Ty::class_name)
            .map(str::to_owned)
            .collect();
        method.generic_throws.clone_from(&sam.throws);
        let captures = self.captures(expr, &mut method)?;
        let annotations = self.lambda_parameters(expr, &sam.parameters, &mut method)?;
        let args: String = method
            .params
            .iter()
            .map(|(_, ty, _)| ty.descriptor())
            .collect();
        method.member.descriptor = format!("({args}){}", method.ret.descriptor());

        self.lambdas.depth += 1;
        let body = Body::compile(
            self.class,
            &method,
            self.symbols,
            self.lambdas,
            self.initializing,
            Some(self.captured_finals.unwrap_or(&self.finals)),
        );
        self.lambdas.depth -= 1;
        let (code, inferred) = body?;
        let code = code.at(at)?;
        let mut refinement = if let Some(result) = inferred.result {
            self.symbols
                .refine_lambda_result(target, &sam.method, result, at)?
        } else {
            None
        };
        self.refine_throws(target, &sam, &inferred.thrown, &mut refinement, at)?;
        let is_interface = self.symbols.source[&self.class.name].access & access::INTERFACE != 0;
        let kind = invocation(method.member.access, is_interface);
        sam.bind(
            &mut self.code,
            &captures,
            BootstrapArg::Method {
                kind,
                owner: self.class.name.clone(),
                name,
                descriptor: method.member.descriptor.clone(),
            },
        );
        self.lambdas
            .methods
            .push((method.member, code, annotations));
        Ok(refinement)
    }

    /// JLS §§18.2.5 and 18.4. Concrete throws clauses cover their own
    /// exceptions. Remaining checked exceptions constrain the open variable.
    fn refine_throws(
        &mut self,
        target: &Ty,
        sam: &Functional,
        thrown: &[Ty],
        refinement: &mut Option<Ty>,
        at: Node<'_>,
    ) -> Result<()> {
        let Some((slot, variable)) = self.symbols.lambda_throws_slot(target, &sam.method, at)?
        else {
            return Ok(());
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
        }
        Ok(())
    }

    // Traverse lexical references in source order, including those needed
    // by nested lambdas. A field after a dot is never a local reference.
    fn captures(
        &mut self,
        expr: j::LambdaExpression<'s>,
        method: &mut Method<'s>,
    ) -> Result<String> {
        let mut by_name: HashMap<_, _> = self
            .locals
            .iter()
            .enumerate()
            .map(|(i, l)| (l.name, Some(i)))
            .collect();
        let mut captured = Vec::new();
        let mut receiver = false;
        for token in expr.syntax().tokens() {
            let parent = token.parent();
            let kind = K::from_raw(parent.kind());
            if matches!(
                kind,
                K::ThisExpression
                    | K::SuperExpression
                    | K::UnqualifiedMethodInvocation
                    | K::ObjectCreationExpression
            ) || kind == K::MethodReferenceExpression && token.kind() == K::NewKw.to_raw()
                || kind == K::ClassDeclaration
                    && parent
                        .parent()
                        .is_some_and(|p| p.kind() == K::LocalClassOrInterfaceDeclaration.to_raw())
                || kind == K::NameExpression
                    && parent
                        .parent()
                        .is_some_and(|p| p.kind() == K::UnqualifiedMethodInvocation.to_raw())
            {
                receiver = true;
                continue;
            }
            if token.kind() != K::Identifier.to_raw() {
                continue;
            }
            let name = self.class.unit.text(token);
            if let Some(index) = by_name.get_mut(name) {
                if matches!(
                    kind,
                    K::VariableDeclarator
                        | K::CatchParameter
                        | K::EnhancedForVariable
                        | K::LambdaParameter
                ) {
                    return Err(error(parent, format!("lambda redeclares {name}")));
                }
                if kind == K::NameExpression
                    && let Some(i) = index.take()
                {
                    captured.push((i, token));
                }
            } else if kind == K::NameExpression
                && !self.is_static()
                && (self.class.captures.iter().any(|c| c.name == name)
                    || self
                        .symbols
                        .simple_field(self.class.unit, &self.class.name, name, parent)?
                        .is_some_and(|f| f.member.access & access::STATIC == 0))
            {
                receiver = true;
            }
        }
        let mut descriptor = String::new();
        if receiver && !self.is_static() {
            self.load_this(expr.syntax())?;
            descriptor = format!("L{};", self.class.name);
        } else {
            method.member.access |= access::STATIC;
        }
        for (index, token) in captured {
            let local = &mut self.locals[index];
            if !local.assigned.is_assigned() {
                return Err(error(
                    token.parent(),
                    format!("{} might not be initialized", local.name),
                ));
            }
            if local.reassigned {
                return Err(error(
                    token.parent(),
                    format!("{} is not effectively final", local.name),
                ));
            }
            // Any subsequent write to this local also invalidates the capture.
            local.is_final = true;
            self.code.load(local.ty.kind(), local.slot);
            descriptor.push_str(&local.ty.descriptor());
            method.params.push((token, local.ty.clone(), true));
        }
        Ok(descriptor)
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
            let param = params
                .next()
                .ok_or_else(|| error(at, "too few lambda parameters"))?;
            let node = param.syntax();
            let name = param.name().at(node)?;
            if name.kind() == K::UnderscoreKw.to_raw() {
                return Err(unsupported(node, "unnamed lambda parameter"));
            }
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
                    return Err(error(node, "incompatible lambda parameter type"));
                }
            } else if dimensions(param.dimensions()) != 0 {
                return Err(error(node, "unexpected lambda parameter dimensions"));
            }
            method.params.push((name, ty.clone(), is_final));
        }
        if params.next().is_some() {
            return Err(error(at, "too many lambda parameters"));
        }
        Ok(annotations)
    }

    pub(super) fn lambda_body(
        &mut self,
        expr: j::LambdaExpression<'s>,
    ) -> Result<(bool, Option<Ty>)> {
        let body = expr.body().at(expr.syntax())?;
        if let j::LambdaBodySyntax::Block(block) = body {
            return Ok((self.block(block)?, None));
        }
        let mut inferred = None;
        let at = body.syntax();
        let value = j::Expression::cast(at).at(at)?;
        self.line(at);
        if self.method.ret == Ty::Void {
            if !statement_expression(value) {
                return Err(error(at, "void lambda requires a statement expression"));
            }
            self.discard(value)?;
        } else if (self.method.ret.class_name() == Some("java/lang/Object")
            || self.method.ret.has_open_argument())
            && !crate::expression::functional_operand(value)
        {
            let ty = self.expr(value)?;
            if !self.symbols.convertible(&ty, &self.method.ret, at)? {
                return Err(error(
                    at,
                    format!("lambda returns {ty}, expected {}", self.method.ret),
                ));
            }
            ty.adapt(&self.method.ret, &mut self.code);
            if ty != Ty::Null {
                inferred = Some(ty.wrapper().map_or(ty, |name| Ty::Class(name.into())));
            }
        } else {
            self.expect(value, &self.method.ret)?;
        }
        self.code.return_value(self.method.ret.kind());
        Ok((false, inferred))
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
    throws: Vec<Ty>,
    interface: String,
    method: Member,
    parameters: Vec<Ty>,
    result: Ty,
}

impl Functional {
    fn bind(self, code: &mut Code, captures: &str, implementation: BootstrapArg) {
        let parameters: String = self.parameters.iter().map(Ty::descriptor).collect();
        let instantiated = format!("({parameters}){}", self.result.descriptor());
        code.invoke_dynamic(
            &self.method.name,
            &format!("({captures})L{};", self.interface),
            Bootstrap {
                owner: "java/lang/invoke/LambdaMetafactory".into(),
                name: "metafactory".into(),
                descriptor: concat!(
                    "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;",
                    "Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;",
                    "Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)",
                    "Ljava/lang/invoke/CallSite;"
                )
                .into(),
                arguments: vec![
                    BootstrapArg::MethodType(self.method.descriptor),
                    implementation,
                    BootstrapArg::MethodType(instantiated),
                ],
            },
        );
    }
}

impl Symbols<'_> {
    fn functional(&mut self, target: &Ty, at: Node<'_>) -> Result<Functional> {
        let interface = target
            .class_name()
            .ok_or_else(|| error(at, "expected a functional interface"))?;
        let descriptor = self.functional_method(interface, at)?;
        self.instantiate_functional(target, descriptor, at)
    }

    fn instantiate_functional(
        &mut self,
        target: &Ty,
        (owner, method, serializable): (String, Member, bool),
        at: Node<'_>,
    ) -> Result<Functional> {
        let interface = target.class_name().at(at)?;
        if serializable {
            return Err(unsupported(at, "serializable lambda"));
        }
        if method
            .signature
            .as_deref()
            .is_some_and(|s| s.starts_with('<'))
            && j::MethodReferenceExpression::cast(at).is_none()
        {
            return Err(error(at, "generic method cannot be a lambda target"));
        }
        let ground = self.ground_functional(target, &method, at)?;
        let target = ground.as_ref().unwrap_or(target);
        let args = self.supertype_arguments(target, &owner, at)?;
        let (parameters, result) = self.member_signature(&owner, &method, &args, at)?;
        let throws = self.effective_throws(target, &owner, &method, vec![], at)?;
        Ok(Functional {
            throws,
            interface: interface.to_string(),
            method,
            parameters,
            result,
        })
    }

    // JLS §9.9. Ground at the declared interface before projecting to the
    // owner of its abstract method. For Child<T> extends Parent<List<T>>,
    // grounding Child<?> must substitute T inside List as well.
    fn ground_functional(
        &mut self,
        target: &Ty,
        method: &Member,
        at: Node<'_>,
    ) -> Result<Option<Ty>> {
        let Ty::Applied(name, args) = target else {
            return Ok(None);
        };
        if !args
            .iter()
            .any(|t| matches!(t, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)))
        {
            return Ok(None);
        }
        let bounds = self.functional_bounds(name, at)?;
        // With no dependent bounds or type variables in the descriptor,
        // no inferred argument (even an intersection) can affect the SAM.
        if method.signature.is_none() && bounds.iter().all(|b| !b.is_empty()) {
            return Ok(None);
        }
        let mut args = args.clone();
        for (arg, bounds) in args.iter_mut().zip(bounds) {
            let upper = matches!(arg, Ty::Wildcard | Ty::Extends(_));
            // A substituted lower bound may itself be a captured wildcard,
            // e.g. Function<? super T, R> on Stream<? extends Widget>.
            let mut ground = &*arg;
            while let Ty::Extends(bound) | Ty::Super(bound) = ground {
                ground = bound;
            }
            *arg = ground.clone().read_type();
            if upper {
                for bound in bounds {
                    if self.assignable(&bound, arg, at)? {
                        *arg = bound;
                    } else if !self.assignable(arg, &bound, at)?
                        && self.check_cast(arg, &bound, at).is_ok()
                    {
                        return Err(unsupported(at, "functional intersection type argument"));
                    }
                }
            }
        }
        // Grounding can violate a dependent bound, e.g. V extends List<T>
        // where V becomes ArrayList<? extends String> and T becomes String.
        let grounded = Ty::Applied(name.clone(), args);
        self.validate_arguments(&grounded, at)?;
        Ok(Some(grounded))
    }
}
