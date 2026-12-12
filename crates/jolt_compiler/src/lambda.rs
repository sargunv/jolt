//! Target-typed lambda conversion, JLS §§9.8 and 15.27. A private synthetic
//! method takes captures followed by the functional interface parameters.
//! The JVM links captures with `LambdaMetafactory` at the `invokedynamic` site.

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
    expression::Receiver,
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
        method.member.exceptions.clone_from(&sam.method.exceptions);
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
        );
        self.lambdas.depth -= 1;
        let (code, inferred) = body?;
        let code = code.at(at)?;
        let refinement = if let Some(result) = inferred {
            self.symbols
                .refine_lambda_result(target, &sam.method, result, at)?
        } else {
            None
        };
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
            let statement = matches!(
                value,
                j::Expression::AssignmentExpression(_)
                    | j::Expression::MethodInvocationExpression(_)
                    | j::Expression::ObjectCreationExpression(_)
                    | j::Expression::PostfixExpression(_)
            ) || matches!(value,j::Expression::UnaryExpression(u) if u.operator().is_some_and(|t|matches!(K::from_raw(t.kind()),K::PlusPlus|K::MinusMinus)));
            if !statement {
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
/// Keep the erased declaration and instantiated types together. The JVM
/// links the former, then adapts the implementation to the latter.
struct Functional {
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

fn invocation(flags: u16, interface: bool) -> Invoke {
    match (flags & access::STATIC != 0, interface) {
        (true, false) => Invoke::Static,
        (true, true) => Invoke::StaticInterface,
        (false, false) => Invoke::Virtual,
        (false, true) => Invoke::Interface,
    }
}

impl Symbols<'_> {
    fn functional(&mut self, target: &Ty, at: Node<'_>) -> Result<Functional> {
        let interface = target
            .class_name()
            .ok_or_else(|| error(at, "expected a functional interface"))?;
        let (owner, method, serializable) = self.functional_method(interface, at)?;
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
        // JLS §9.9: ground the wildcard arguments before instantiating the
        // function type. Consumer<? super E> accepts E at the lambda boundary.
        let mut args = self.supertype_arguments(target, &owner, at)?;
        for arg in &mut args {
            // A substituted lower bound may itself be a captured wildcard,
            // e.g. Function<? super T, R> on Stream<? extends Widget>.
            let mut ground = &*arg;
            while let Ty::Extends(bound) | Ty::Super(bound) = ground {
                ground = bound;
            }
            *arg = ground.clone().read_type();
        }
        let (parameters, result) = self.member_signature(&owner, &method, &args, at)?;
        Ok(Functional {
            interface: interface.to_string(),
            method,
            parameters,
            result,
        })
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

    fn check_exceptions(&mut self, method: &Member, sam: &Member, at: Node<'_>) -> Result<()> {
        'throws: for name in &method.exceptions {
            let ty = Ty::Class(name.clone());
            for allowed in ["java/lang/RuntimeException", "java/lang/Error"]
                .into_iter()
                .chain(sam.exceptions.iter().map(String::as_str))
            {
                if self.assignable(&ty, &Ty::Class(allowed.to_owned()), at)? {
                    continue 'throws;
                }
            }
            return Err(error(at, format!("unreported exception {name}")));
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
        let mut captures = String::new();
        let mut call = match &receiver {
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
        if sam.result != Ty::Void && !self.symbols.convertible(&call.ret, &sam.result, at)? {
            return Err(error(at, "incompatible return type for method reference"));
        }
        let refinement = if sam.result.class_name() == Some("java/lang/Object") {
            let result = call
                .ret
                .wrapper()
                .map_or_else(|| call.ret.clone(), |name| Ty::Class(name.into()));
            self.symbols
                .refine_lambda_result(interface, &sam.method, result, at)?
        } else {
            None
        };
        let resolved = &mut call.method;
        let owner = match &receiver {
            Receiver::Type(name) => name,
            Receiver::Value(ty) => ty.class_name().at(at)?,
            _ => return Err(unsupported(at, "method reference receiver")),
        };
        let needs_adapter = resolved.qualify(self.symbols, caller, owner, at)?;
        self.symbols
            .check_exceptions(&resolved.member, &sam.method, at)?;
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
