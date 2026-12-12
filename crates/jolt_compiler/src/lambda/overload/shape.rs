//! Inspect only standalone result types. Never lower nested calls during
//! overload selection. A lambda tree must not branch into speculative bodies.
use super::Functional;
use crate::{
    Node, Required, Result,
    body::Body,
    error, item,
    lambda::statement_expression,
    literals,
    symbols::{MethodLookup, Symbols, dimensions},
    types::Ty,
    unsupported,
};
use jolt_classfile::{Kind, access};
use jolt_java_syntax::{self as j, Expression as E, JavaSyntaxKind as K};
use jolt_syntax::AstNode;

pub(super) enum Shape {
    Argument(Option<Ty>),
    Lambda {
        params: Vec<Option<Ty>>,
        void: bool,
        value: bool,
        returns: Vec<Option<Ty>>,
        literal: Option<(Ty, jolt_classpath::Constant)>,
    },
    Reference(Vec<Prototype>),
    Conditional,
}

pub(super) struct Prototype {
    params: Vec<Ty>,
    result: Ty,
    varargs: bool,
    generic: bool,
}

impl Shape {
    pub(super) fn inputs(&self) -> Option<Vec<Ty>> {
        match self {
            Self::Lambda { params, .. } if !params.is_empty() => params.iter().cloned().collect(),
            Self::Reference(methods) if self.exact() => Some(methods[0].params.clone()),
            _ => None,
        }
    }

    pub(super) fn exact(&self) -> bool {
        match self {
            Self::Lambda { params, .. } => params.iter().all(Option::is_some),
            Self::Reference(methods) => {
                matches!(methods.as_slice(), [m] if !m.varargs && !m.generic)
            }
            _ => false,
        }
    }

    pub(super) fn unresolved(&self) -> bool {
        matches!(self, Self::Conditional)
            || matches!(self, Self::Lambda {returns,..} if self.exact() && returns.iter().any(Option::is_none))
    }

    pub(super) fn reference_result(&self) -> Option<bool> {
        match self {
            Self::Reference(methods) => Some(methods.first()?.result.kind() == Kind::Ref),
            Self::Lambda { returns, .. } => {
                let first = returns.first()?.as_ref()?.kind() == Kind::Ref;
                returns
                    .iter()
                    .all(|r| r.as_ref().is_some_and(|t| (t.kind() == Kind::Ref) == first))
                    .then_some(first)
            }
            _ => None,
        }
    }

    pub(super) fn accepts(
        &self,
        symbols: &mut Symbols<'_>,
        sam: &Functional,
        target: &Ty,
        generic: bool,
        at: Node<'_>,
    ) -> Result<bool> {
        let arity = sam.parameters.len();
        let void = sam.result == Ty::Void;
        match self {
            Self::Lambda {
                params,
                void: statement,
                value,
                returns,
                literal,
            } => {
                if arity != params.len() || (void && !statement) || (!void && !value) {
                    return Ok(false);
                }
                // JLS §15.12.2.2: an implicitly typed lambda is not
                // pertinent to applicability. Check only syntactic shape.
                if !self.exact() {
                    return Ok(true);
                }
                for (expected, actual) in sam.parameters.iter().zip(params.iter().flatten()) {
                    if expected != actual {
                        if generic && expected.class_name() == Some("java/lang/Object")
                            || target
                                .arguments()
                                .iter()
                                .any(|t| matches!(t, Ty::Super(_) | Ty::Wildcard))
                                && symbols.assignable(expected, actual, at)?
                        {
                            return Err(unsupported(
                                at,
                                "overload requires inference from explicit lambda parameters",
                            ));
                        }
                        return Ok(false);
                    }
                }
                if !void {
                    for result in returns.iter().flatten() {
                        if !symbols.convertible(result, &sam.result, at)?
                            && !literal
                                .as_ref()
                                .is_some_and(|v| crate::constants::fits(v, &sam.result))
                        {
                            return Ok(false);
                        }
                    }
                }
                Ok(true)
            }
            Self::Reference(methods) => {
                if !self.exact() {
                    return Ok(methods.iter().any(|m| {
                        arity == m.params.len() || m.varargs && arity + 1 >= m.params.len()
                    }));
                }
                let m = &methods[0];
                if arity != m.params.len() {
                    return Ok(false);
                }
                for (actual, expected) in sam.parameters.iter().zip(&m.params) {
                    if !symbols.convertible(actual, expected, at)? {
                        if generic && actual.class_name() == Some("java/lang/Object") {
                            return Err(unsupported(
                                at,
                                "overload requires inference from method reference",
                            ));
                        }
                        return Ok(false);
                    }
                }
                Ok(void || symbols.convertible(&m.result, &sam.result, at)?)
            }
            Self::Conditional | Self::Argument(_) => Ok(true),
        }
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn argument_shape(&mut self, mut expr: E<'s>) -> Result<Shape> {
        while let E::ParenthesizedExpression(p) = expr {
            expr = p.expression().at(p.syntax())?;
        }
        Ok(match expr {
            E::LambdaExpression(l) => self.lambda_shape(l)?,
            E::MethodReferenceExpression(r) => self.reference_shape(r)?,
            E::ConditionalExpression(_) if crate::expression::functional_operand(expr) => {
                Shape::Conditional
            }
            _ => Shape::Argument(self.standalone(expr, &[])?),
        })
    }

    pub(super) fn exact_inputs(
        &mut self,
        expr: E<'s>,
        open: &Ty,
        bindings: &mut std::collections::HashMap<String, Ty>,
    ) -> Result<Option<Vec<Ty>>> {
        match expr {
            E::LambdaExpression(l) => {
                let inputs = self.lambda_bindings(l)?;
                if inputs.is_empty()
                    && let Some(o) = l
                        .body()
                        .and_then(|b| j::ObjectCreationExpression::cast(b.syntax()))
                    && o.qualifier().is_none()
                    && let Some(ty) = o.r#type().and_then(|t| j::Type::cast(t.syntax()))
                {
                    let result = self.symbols.ty(self.class.unit, ty)?;
                    let sam = self.symbols.functional(open, l.syntax())?;
                    constrain_result(&sam.result, &result, bindings);
                }
                Ok(if inputs.is_empty() {
                    None
                } else {
                    inputs.into_iter().map(|(_, ty)| ty).collect()
                })
            }
            E::MethodReferenceExpression(r) => match self.reference_shape(r) {
                Ok(shape) => {
                    if let Shape::Reference(methods) = &shape
                        && let Some(method) = methods.first()
                        && (methods.len() == 1
                            && matches!(method.result, Ty::Array(_) | Ty::Applied(..))
                            || r.target().is_some_and(|t| t.kind() == K::NewKw.to_raw()))
                    {
                        let sam = self.symbols.functional(open, r.syntax())?;
                        constrain_result(&sam.result, &method.result, bindings);
                    }
                    Ok(shape.inputs())
                }
                Err(e) if e.kind == crate::DiagnosticKind::Unsupported => Ok(None),
                Err(e) => Err(e),
            },
            _ => Ok(None),
        }
    }

    /// An explicitly typed lambda can narrow an upper wildcard, or
    /// widen a lower wildcard (JLS §18.5.3). Project fresh variables
    /// through inherited SAMs before matching the written parameter types.
    pub(crate) fn explicit_lambda_target(
        &mut self,
        expr: j::LambdaExpression<'s>,
        target: &Ty,
    ) -> Result<Option<Ty>> {
        let at = expr.syntax();
        if !expr
            .parameters()
            .at(at)?
            .elements()
            .filter_map(item)
            .any(|p| p.r#type().is_some())
        {
            return Ok(None);
        }
        let intersection = self.symbols.intersection_bounds(target);
        let components = intersection
            .as_deref()
            .unwrap_or(std::slice::from_ref(target));
        let mut changes = None;
        for (i, ty) in components.iter().enumerate() {
            let Ty::Applied(name, args) = ty else {
                continue;
            };
            if !args
                .iter()
                .any(|t| matches!(t, Ty::Wildcard | Ty::Super(_) | Ty::Extends(_)))
            {
                continue;
            }
            // A marker component has no descriptor to constrain.
            if intersection.is_some()
                && !self.symbols.hierarchy(name, at, |c| {
                    c.methods.iter().any(|m| m.access & access::ABSTRACT != 0)
                })?
            {
                continue;
            }
            let mut open = args.clone();
            for (slot, arg) in open.iter_mut().enumerate() {
                if matches!(arg, Ty::Wildcard | Ty::Super(_) | Ty::Extends(_)) {
                    *arg = Ty::Variable(format!("#lambda{slot}"), "java/lang/Object".into());
                }
            }
            let probe = Ty::Applied(name.clone(), open.clone());
            let sam = self.symbols.functional(&probe, at)?;
            let mut bindings = std::collections::HashMap::new();
            for (formal, (_, actual)) in sam.parameters.iter().zip(self.lambda_bindings(expr)?) {
                if let Some(actual) = actual {
                    constrain_result(formal, &actual, &mut bindings);
                }
            }
            let mut grounded = args.clone();
            for (slot, arg) in grounded.iter_mut().zip(&open) {
                if let Ty::Variable(var, _) = arg
                    && let Some(input) = bindings.get(var)
                {
                    slot.clone_from(input);
                }
            }
            if *args == grounded {
                continue;
            }
            let candidate = Ty::Applied(name.clone(), grounded);
            if !self.symbols.assignable(&candidate, ty, at)? {
                return Err(error(at, "lambda parameter incompatible with target bound"));
            }
            self.symbols.validate_arguments(&candidate, at)?;
            changes.get_or_insert_with(|| components.to_vec())[i] = candidate;
        }
        Ok(changes.map(|types| self.symbols.intersection(types)))
    }

    fn lambda_bindings(
        &mut self,
        l: j::LambdaExpression<'s>,
    ) -> Result<Vec<(&'s str, Option<Ty>)>> {
        let at = l.syntax();
        l.parameters()
            .at(at)?
            .elements()
            .filter_map(item)
            .map(|p| {
                let ty = if let Some(ty) = p.r#type() {
                    let dims = dimensions(p.dimensions()) + usize::from(p.ellipsis().is_some());
                    Some(self.symbols.ty(self.class.unit, ty)?.array(dims, at)?)
                } else {
                    None
                };
                Ok((self.class.unit.text(p.name().at(at)?), ty))
            })
            .collect()
    }

    fn lambda_shape(&mut self, l: j::LambdaExpression<'s>) -> Result<Shape> {
        let at = l.syntax();
        let bindings = self.lambda_bindings(l)?;
        let params: Vec<_> = bindings.iter().map(|(_, ty)| ty.clone()).collect();
        let explicit = params.iter().all(Option::is_some);
        let mut returns = vec![];
        let body = l.body().at(at)?.syntax();
        let mut literal = None;
        let (void, value) = if let Some(block) = j::Block::cast(body) {
            let mut bare = false;
            let mut pending = vec![body];
            while let Some(n) = pending.pop() {
                if j::LambdaExpression::cast(n).is_some() || j::ClassBody::cast(n).is_some() {
                    continue;
                }
                let Some(r) = j::ReturnStatement::cast(n) else {
                    pending.extend(n.children().filter_map(jolt_syntax::SyntaxElement::as_node));
                    continue;
                };
                if let Some(expr) = r.expression() {
                    returns.push(if explicit {
                        self.standalone(expr, &bindings)?
                    } else {
                        None
                    });
                } else {
                    bare = true;
                }
            }
            let last = block
                .statements()
                .into_iter()
                .flat_map(j::BlockStatementList::elements)
                .filter_map(item)
                .last()
                .and_then(j::BlockStatement::item);
            let abrupt = last.is_some_and(|n| j::ThrowStatement::cast(n.syntax()).is_some());
            (returns.is_empty(), !bare && (!returns.is_empty() || abrupt))
        } else {
            let expr = E::cast(body).at(at)?;
            let result = if explicit && let E::LiteralExpression(lit) = expr {
                let (ty, value) = literals::literal(lit, false)?;
                literal = value.map(|v| (ty.clone(), v));
                Some(ty)
            } else if explicit {
                self.standalone(expr, &bindings)?
            } else {
                None
            };
            let value = result != Some(Ty::Void);
            returns.push(result);
            (statement_expression(expr), value)
        };
        Ok(Shape::Lambda {
            params,
            void,
            value,
            returns,
            literal,
        })
    }

    fn reference_shape(&mut self, r: j::MethodReferenceExpression<'s>) -> Result<Shape> {
        let at = r.syntax();
        let receiver = r.receiver().at(at)?.syntax();
        let token = r.target().at(at)?;
        let constructor = token.kind() == K::NewKw.to_raw();
        let name = if constructor {
            "<init>"
        } else {
            self.class.unit.text(token)
        };
        if let Some(array) = j::ArrayType::cast(receiver)
            && (constructor || name == "clone")
        {
            let result = self
                .symbols
                .ty(self.class.unit, j::Type::ArrayType(array))?;
            let input = if constructor { Ty::Int } else { result.clone() };
            return Ok(Shape::Reference(vec![Prototype {
                params: vec![input],
                result,
                varargs: false,
                generic: false,
            }]));
        }
        let variable = self.reference_variable(receiver)?;
        let probe = if let Some(ty) = &variable {
            Some((ty.class_name().at(at)?.to_owned(), true))
        } else {
            self.probe_receiver(receiver, &[])?
        };
        let Some((owner, is_type)) = probe else {
            if j::NameExpression::cast(receiver).is_some() {
                return Err(error(receiver, "cannot resolve method reference receiver"));
            }
            return Err(unsupported(
                at,
                "overload depends on method reference receiver",
            ));
        };
        let mut methods = vec![];
        let mut seen = std::collections::HashSet::new();
        for m in self
            .symbols
            .candidates(MethodLookup::Type(&owner), name, at)?
        {
            if !self.symbols.accessible(&self.class.name, &m, at)?
                || !seen.insert(crate::validate::key(&m.member).1.to_owned())
            {
                continue;
            }
            let static_method = m.member.access & access::STATIC != 0;
            if !is_type && static_method {
                continue;
            }
            let (mut params, mut result) =
                self.symbols
                    .source_parameters(&m.owner, name, &m.member.descriptor, at)?;
            if constructor {
                result = Ty::Class(owner.clone());
            } else {
                if is_type && !static_method {
                    params.insert(
                        0,
                        variable.clone().unwrap_or_else(|| Ty::Class(owner.clone())),
                    );
                }
                let bound = j::NameExpression::cast(receiver)
                    .and_then(j::NameExpression::identifier)
                    .and_then(|name| {
                        self.locals
                            .iter()
                            .rev()
                            .find(|l| l.name == self.class.unit.text(name))
                    })
                    .map(|local| &local.ty);
                if let Some(ty) = self.symbols.reference_result(bound, &m, at)? {
                    result = ty;
                }
            }
            methods.push(Prototype {
                params,
                result,
                varargs: m.member.access & access::VARARGS != 0,
                generic: m
                    .member
                    .signature
                    .as_deref()
                    .is_some_and(|s| s.starts_with('<')),
            });
        }
        if methods.is_empty() {
            return Err(error(
                at,
                format!("invalid method reference {owner}::{name}"),
            ));
        }
        Ok(Shape::Reference(methods))
    }

    fn probe_receiver(
        &mut self,
        at: Node<'s>,
        bindings: &[(&str, Option<Ty>)],
    ) -> Result<Option<(String, bool)>> {
        if let Some(expr) = j::SuperExpression::cast(at) {
            if let Some(q) = expr.qualifier() {
                let Some(n) = j::NameExpression::cast(q.syntax()) else {
                    return Ok(None);
                };
                let name = self.class.unit.text(n.identifier().at(at)?);
                return Ok(self
                    .symbols
                    .resolve(self.class.unit, name, at)?
                    .map(|s| (s, false)));
            }
            return Ok(Some((self.class.parent.clone(), false)));
        }
        if let Some(ty) = j::Type::cast(at) {
            return Ok(self
                .symbols
                .ty(self.class.unit, ty)?
                .class_name()
                .map(|s| (s.to_owned(), true)));
        }
        if let Some(name) = j::NameExpression::cast(at) {
            let name = self.class.unit.text(name.identifier().at(at)?);
            if !bindings.iter().any(|(s, _)| *s == name)
                && !self.locals.iter().any(|l| l.name == name)
                && self
                    .symbols
                    .simple_field(self.class.unit, &self.class.name, name, at)?
                    .is_none()
            {
                return Ok(self
                    .symbols
                    .resolve(self.class.unit, name, at)?
                    .map(|name| (name, true)));
            }
        }
        let Some(expr) = E::cast(at) else {
            return Ok(None);
        };
        Ok(self
            .nested_expression(at, |body| body.standalone(expr, bindings))?
            .and_then(|ty| ty.class_name().map(|s| (s.to_owned(), false))))
    }

    fn standalone(
        &mut self,
        mut expr: E<'s>,
        bindings: &[(&str, Option<Ty>)],
    ) -> Result<Option<Ty>> {
        while let E::ParenthesizedExpression(p) = expr {
            expr = p.expression().at(p.syntax())?;
        }
        let at = expr.syntax();
        Ok(match expr {
            E::ThisExpression(t) if t.qualifier().is_none() => {
                Some(Ty::Class(self.class.name.clone()))
            }
            E::NameExpression(n) => {
                let name = self.class.unit.text(n.identifier().at(at)?);
                if let Some((_, ty)) = bindings.iter().find(|(s, _)| *s == name) {
                    ty.clone()
                } else if let Some(local) = self.locals.iter().rev().find(|l| l.name == name) {
                    Some(local.ty.clone())
                } else if let Some(field) =
                    self.symbols
                        .simple_field(self.class.unit, &self.class.name, name, at)?
                {
                    Some(Ty::parse(&field.member.descriptor, at)?)
                } else {
                    None
                }
            }
            E::LiteralExpression(l) => Some(literals::literal(l, false)?.0),
            E::CastExpression(c) => Some(self.symbols.ty(self.class.unit, c.r#type().at(at)?)?),
            E::ObjectCreationExpression(o) if o.qualifier().is_none() => {
                let ty = j::Type::cast(o.r#type().at(at)?.syntax()).at(at)?;
                Some(self.symbols.ty(self.class.unit, ty)?)
            }
            E::MethodInvocationExpression(m) => self.standalone_call(m, bindings, false)?,
            E::FieldAccessExpression(f) => {
                let Some((owner, _)) =
                    self.probe_receiver(f.receiver().at(at)?.syntax(), bindings)?
                else {
                    return Ok(None);
                };
                let name = self.class.unit.text(f.name().at(at)?);
                self.symbols
                    .find_field(&owner, name, at)?
                    .map(|field| Ty::parse(&field.member.descriptor, at))
                    .transpose()?
            }
            _ => None,
        })
    }

    pub(crate) fn standalone_call(
        &mut self,
        m: j::MethodInvocationExpression<'s>,
        bindings: &[(&str, Option<Ty>)],
        allow_erased: bool,
    ) -> Result<Option<Ty>> {
        let at = m.syntax();
        let (owner, name, args) = match m.form().at(at)? {
            j::MethodInvocationFormSyntax::QualifiedMethodInvocation(q) => {
                let receiver = q.receiver().at(at)?;
                let Some((owner, _)) = self.probe_receiver(receiver.syntax(), bindings)? else {
                    return Ok(None);
                };
                (owner, q.name().at(at)?.element(), q.arguments())
            }
            j::MethodInvocationFormSyntax::UnqualifiedMethodInvocation(u) => (
                self.class.name.clone(),
                u.name().at(at)?.element(),
                u.arguments(),
            ),
            j::MethodInvocationFormSyntax::Bogus(_) => return Ok(None),
        };
        let name = self.class.unit.text(name.first_token().at(at)?);
        let arity = args
            .and_then(j::ArgumentList::arguments)
            .map_or(0, |a| a.elements().count());
        let mut result = None;
        for method in self
            .symbols
            .candidates(MethodLookup::Type(&owner), name, at)?
        {
            let (params, ret) = Ty::method(&method.member.descriptor, at)?;
            if params.len() != arity
                && !(method.member.access & access::VARARGS != 0 && arity + 1 >= params.len())
            {
                continue;
            }
            if ret.kind() == Kind::Ref
                && method.member.signature.as_deref().is_some_and(|sig| {
                    !allow_erased
                        || !sig
                            .split_once(')')
                            .is_some_and(|(_, result)| result.starts_with('L'))
                })
                || result.as_ref().is_some_and(|t| *t != ret)
            {
                return Ok(None);
            }
            result = Some(ret);
        }
        Ok(result)
    }
}

/// Nested invariant slots and array components in a standalone result
/// constrain an invocation's open variables (JLS §18.2.1).
fn constrain_result(
    formal: &Ty,
    actual: &Ty,
    bindings: &mut std::collections::HashMap<String, Ty>,
) {
    match (formal, actual) {
        (Ty::Variable(name, _), ty)
            if ty.kind() == Kind::Ref
                && !matches!(ty, Ty::Wildcard | Ty::Extends(_) | Ty::Super(_)) =>
        {
            bindings.entry(name.clone()).or_insert_with(|| ty.clone());
        }
        (Ty::Array(t), Ty::Array(u))
        | (Ty::Extends(t), Ty::Extends(u))
        | (Ty::Super(t), Ty::Super(u)) => constrain_result(t, u, bindings),
        (Ty::Applied(n, formals), Ty::Applied(m, args)) if n == m => {
            for (f, a) in formals.iter().zip(args) {
                constrain_result(f, a, bindings);
            }
        }
        _ => (),
    }
}
