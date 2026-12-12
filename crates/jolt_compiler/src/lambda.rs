//! Target-typed lambda conversion, JLS §§9.8 and 15.27. A private synthetic
//! method takes captures followed by the functional interface parameters.
//! The JVM links captures with `LambdaMetafactory` at the `invokedynamic` site.

mod overload;

use std::collections::{HashMap, HashSet};

use jolt_classfile::{Bootstrap, BootstrapArg, Class, Code, Invoke, Kind, Op, access};
use jolt_classpath::Member;
use jolt_java_syntax::{self as j, JavaSyntaxKind as K};
use jolt_syntax::AstNode;

use crate::{
    Node, Required, Result,
    body::{Assignment, Body},
    declarations::{Implementation, Method},
    error,
    expression::{Receiver, invocation},
    item,
    symbols::{Call, Symbols, dimensions},
    types::Ty,
    unsupported,
};

#[derive(Default)]
pub(super) struct Lambdas {
    methods: Vec<(Member, Code)>,
    next: usize,
    reserved: HashSet<usize>,
    depth: usize,
}

impl Lambdas {
    pub(super) fn write(self, out: &mut Class) {
        for (method, code) in self.methods {
            out.method_with_metadata(
                method.access,
                &method.name,
                &method.descriptor,
                Some(code),
                &method.exceptions,
                &jolt_classfile::MethodMetadata::default(),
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
        self.lambda_parameters(expr, &sam.parameters, &mut method)?;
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
        self.lambdas.methods.push((method.member, code));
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
            ) || kind == K::NameExpression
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
                && self
                    .symbols
                    .simple_field(self.class.unit, &self.class.name, name, parent)?
                    .is_some_and(|f| f.member.access & access::STATIC == 0)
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
            if local.assigned != Assignment::Always {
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
    ) -> Result<()> {
        let at = expr.syntax();
        let mut params = expr.parameters().at(at)?.elements().filter_map(item);
        for ty in types {
            let param = params
                .next()
                .ok_or_else(|| error(at, "too few lambda parameters"))?;
            let node = param.syntax();
            let name = param.name().at(node)?;
            if name.kind() == K::UnderscoreKw.to_raw() {
                return Err(unsupported(node, "unnamed lambda parameter"));
            }
            let mut is_final = false;
            for t in param
                .modifiers()
                .into_iter()
                .flat_map(|m| m.syntax().tokens())
            {
                if t.kind() == K::FinalKw.to_raw() && !is_final {
                    is_final = true;
                } else if !j::is_contextual(t, "var") {
                    return Err(unsupported(node, "lambda parameter modifier"));
                }
            }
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
        Ok(())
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
        } else if self.method.ret.class_name() == Some("java/lang/Object")
            && !crate::expression::functional_operand(value)
        {
            let ty = self.expr(value)?;
            if ty == Ty::Void {
                return Err(error(at, "lambda must return a value"));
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
            .as_ref()
            .is_some_and(|s| s.starts_with('<'))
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

    // A Type::name reference may be a static method, or its first
    // functional parameter can supply the receiver of an instance method.
    fn reference_call(
        &mut self,
        caller: &str,
        owner: &str,
        name: &str,
        args: &[Ty],
        at: Node<'_>,
    ) -> Result<Call> {
        let direct = self.method(caller, owner, name, args, at);
        let receiver = Ty::Class(owner.to_owned());
        if let Some((first, rest)) = args.split_first()
            && self.assignable(first, &receiver, at)?
            && let Ok(unbound) = self.method(caller, owner, name, rest, at)
            && unbound.method.member.access & access::STATIC == 0
        {
            if direct
                .as_ref()
                .is_ok_and(|c| c.method.member.access & access::STATIC != 0)
            {
                return Err(error(at, "ambiguous method reference"));
            }
            return Ok(unbound);
        }
        let direct = direct?;
        if direct.method.member.access & access::STATIC == 0 {
            return Err(error(at, "method reference requires a receiver"));
        }
        Ok(direct)
    }

    fn check_exceptions(&mut self, thrown: &[Ty], sam: &Functional, at: Node<'_>) -> Result<()> {
        'throws: for ty in thrown {
            for allowed in sam.throws.iter().chain(&[
                Ty::Class("java/lang/RuntimeException".into()),
                Ty::Class("java/lang/Error".into()),
            ]) {
                if self.assignable(ty, allowed, at)? {
                    continue 'throws;
                }
            }
            return Err(error(at, format!("unreported exception {ty}")));
        }
        Ok(())
    }
}

impl<'s> Body<'s, '_, '_> {
    fn reference_receiver(
        &mut self,
        expr: j::MethodReferenceExpression<'s>,
        new: bool,
    ) -> Result<Receiver> {
        let at = expr.syntax();
        let receiver = expr.receiver().at(at)?.syntax();
        // A constructor reference always names a type, even if an
        // expression name in the same scope has the same spelling.
        Ok(if new && let Some(n) = j::NameExpression::cast(receiver) {
            let name = self.class.unit.text(n.identifier().at(at)?);
            Receiver::Type(
                self.symbols
                    .resolve(self.class.unit, name, receiver)?
                    .ok_or_else(|| error(receiver, format!("cannot resolve type {name}")))?,
            )
        } else if let Some(value) = j::Expression::cast(receiver) {
            self.receiver(value)?
        } else if let Some(ty) = j::Type::cast(receiver) {
            let ty = self.symbols.ty(self.class.unit, ty)?;
            Receiver::Type(
                ty.class_name()
                    .ok_or_else(|| unsupported(at, "array constructor reference"))?
                    .to_owned(),
            )
        } else {
            return Err(unsupported(at, "method reference receiver"));
        })
    }

    fn reference_target(
        &mut self,
        receiver: &Receiver,
        name: &str,
        sam: &Functional,
        at: Node<'_>,
    ) -> Result<(Call, String)> {
        let caller = &self.class.name;
        let new = name == "<init>";
        let mut captures = String::new();
        let call = match receiver {
            Receiver::Type(owner) if new => {
                if self.symbols.get(owner, at)?.access & (access::ABSTRACT | access::ENUM) != 0 {
                    return Err(error(at, "cannot instantiate abstract type"));
                }
                if let Some(outer) = self.implicit_outer(owner, false, at)? {
                    captures = format!("L{outer};");
                }
                let mut call = self
                    .symbols
                    .method(caller, owner, name, &sam.parameters, at)?;
                call.ret = Ty::Class(owner.clone());
                call
            }
            Receiver::Type(owner) => {
                self.symbols
                    .reference_call(caller, owner, name, &sam.parameters, at)?
            }
            Receiver::Value(ty) if !new => {
                let owner = ty
                    .class_name()
                    .ok_or_else(|| unsupported(at, "bound method reference receiver"))?;
                let call = self
                    .symbols
                    .method(caller, owner, name, &sam.parameters, at)?;
                if call.method.member.access & access::STATIC != 0 {
                    return Err(error(at, "bound reference to static method"));
                }
                // JLS §15.13.3 checks for null when evaluating the reference.
                crate::inner::check_qualifier(&mut self.code);
                captures = ty.descriptor();
                call
            }
            _ => return Err(unsupported(at, "method reference receiver")),
        };
        // For a generic constructor or method, project the constraints
        // from a parameterized SAM return type onto the produced class.
        // A raw conversion must not hide incompatible type arguments.
        if !sam.result.arguments().is_empty()
            && (new
                || call.method.member.signature.as_deref().is_some_and(|s| {
                    s.starts_with('<')
                        && s.split_once(')')
                            .is_some_and(|(_, r)| r.starts_with('L') && r.contains('<'))
                }))
            && let Some(class) = call.ret.class_name()
            && self.symbols.raw_receiver(class, &[], at)?
        {
            let args = self
                .symbols
                .diamond_arguments(class, Some(&sam.result), at)?;
            self.symbols
                .validate_arguments(&Ty::Applied(class.into(), args), at)?;
        }
        Ok((call, captures))
    }

    pub(super) fn method_reference(
        &mut self,
        expr: j::MethodReferenceExpression<'s>,
        target: &Ty,
    ) -> Result<Option<Ty>> {
        let at = expr.syntax();
        if expr.receiver_type_arguments().is_some() || expr.target_type_arguments().is_some() {
            return Err(unsupported(at, "explicit method reference type arguments"));
        }
        let sam = self.symbols.functional(target, at)?;
        let interface = target;
        let target = expr.target().at(at)?;
        let new = target.kind() == K::NewKw.to_raw();
        let receiver = self.reference_receiver(expr, new)?;
        let name = if new {
            "<init>"
        } else {
            self.class.unit.text(target)
        };
        let caller = &self.class.name;
        let (mut call, captures) = self.reference_target(&receiver, name, &sam, at)?;
        if sam.result != Ty::Void && !self.symbols.convertible(&call.ret, &sam.result, at)? {
            return Err(error(at, "incompatible return type for method reference"));
        }
        let mut refinement = if sam.result.class_name() == Some("java/lang/Object") {
            let result = call
                .ret
                .wrapper()
                .map_or_else(|| call.ret.clone(), |name| Ty::Class(name.into()));
            self.symbols
                .refine_lambda_result(interface, &sam.method, result, at)?
        } else {
            None
        };
        let unbound = matches!(receiver, Receiver::Type(_))
            && !new
            && call.method.member.access & access::STATIC == 0;
        let receiver = match &receiver {
            Receiver::Type(name) => Ty::Class(name.clone()),
            Receiver::Value(ty) => ty.clone(),
            _ => return Err(unsupported(at, "method reference receiver")),
        };
        let owner = receiver.class_name().at(at)?;
        let specialized = if call
            .method
            .member
            .signature
            .as_deref()
            .is_some_and(|sig| sig.starts_with('<') && sig.contains("^T"))
        {
            let site = crate::generics::Inference {
                receiver: receiver.arguments(),
                target: Some(&sam.result),
                ..crate::generics::Inference::default()
            };
            self.symbols.specialize_call(
                owner,
                &mut call,
                site,
                &sam.parameters[usize::from(unbound)..],
                at,
            )?
        } else {
            vec![]
        };
        let thrown = self.symbols.effective_throws(
            &receiver,
            &call.method.owner,
            &call.method.member,
            specialized,
            at,
        )?;
        self.symbols.check_exceptions(&thrown, &sam, at)?;
        self.refine_throws(interface, &sam, &thrown, &mut refinement, at)?;
        let resolved = &mut call.method;
        let needs_adapter = resolved.qualify(self.symbols, caller, owner, at)?;
        let kind = if new {
            Invoke::Special
        } else {
            invocation(resolved.member.access, resolved.interface)
        };
        let implementation = if needs_adapter || call.spread.is_some() {
            self.reference_adapter(call, kind, &captures, at)?
        } else {
            let resolved = call.method;
            BootstrapArg::Method {
                kind,
                owner: resolved.owner,
                name: resolved.member.name,
                descriptor: resolved.member.descriptor,
            }
        };
        sam.bind(&mut self.code, &captures, implementation);
        Ok(refinement)
    }

    // LambdaMetafactory needs direct access to the declaring class even when
    // ordinary bytecode can invoke the method via its public subclass.
    fn reference_adapter(
        &mut self,
        call: Call,
        kind: Invoke,
        captures: &str,
        at: Node<'_>,
    ) -> Result<BootstrapArg> {
        let target = call.method.member;
        let owner = call.method.owner;
        let constructor = target.name == "<init>";
        let mut code = Code::new();
        if constructor {
            code.new_object(&owner);
            code.emit(Op::Dup);
        }
        // The metafactory adapts SAM arguments to this flattened signature.
        // The adapter supplies the receiver and packs the trailing array.
        let mut descriptor = String::from("(");
        let mut slot = 0;
        if !captures.is_empty() || (!constructor && target.access & access::STATIC == 0) {
            if captures.is_empty() {
                descriptor.push_str(&Ty::Class(owner.clone()).descriptor());
            } else {
                descriptor.push_str(captures);
            }
            code.load(Kind::Ref, slot);
            slot += 1;
        }
        let mut load = |ty: &Ty, code: &mut Code| {
            descriptor.push_str(&ty.descriptor());
            code.load(ty.kind(), slot);
            slot += 1 + u16::from(ty.wide());
        };
        let fixed = call.spread.as_ref().map_or(call.params.len(), |(n, _)| *n);
        for ty in &call.params[..fixed] {
            load(ty, &mut code);
        }
        if let Some((_, component)) = call.spread {
            let length = i32::try_from(call.params.len() - fixed)
                .map_err(|_| error(at, "too many arguments"))?;
            code.int(length);
            code.new_array(&component.descriptor());
            for index in 0..length {
                code.emit(Op::Dup);
                code.int(index);
                load(&component, &mut code);
                code.emit(component.array_ops().1);
            }
        }
        descriptor.push(')');
        descriptor.push_str(&call.ret.descriptor());
        code.invoke(kind, &owner, &target.name, &target.descriptor);
        code.return_value(call.ret.kind());
        let name = self.lambdas.name(&self.class.methods);
        let method = Member {
            access: access::PRIVATE | access::STATIC | access::SYNTHETIC,
            name: name.clone(),
            descriptor: descriptor.clone(),
            signature: None,
            constant: None,
            exceptions: target.exceptions,
        };
        self.lambdas.methods.push((method, code));
        Ok(BootstrapArg::Method {
            kind: invocation(
                access::STATIC,
                self.class.header.flags & access::INTERFACE != 0,
            ),
            owner: self.class.name.clone(),
            name,
            descriptor,
        })
    }
}
