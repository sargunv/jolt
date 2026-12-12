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

//! Statement lowering and local-variable flow. A statement's result says
//! whether control can fall through to the following instruction.
use crate::{
    Node, Required, Result,
    control::{Control, intersect},
    declarations::{Declaration, Finals, Implementation, Initializer, Method},
    error, feature, item,
    symbols::{Phase, Symbols, dimensions},
    types::Ty,
    unsupported,
};
use jolt_classfile::{Code, Condition, Field, Invoke, Kind, Label, Op, access};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

/// JLS §16. Reads require assignment on every incoming path. A final
/// variable can be written only when no incoming path has assigned it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Assignment {
    Never,
    Maybe,
    Always,
    /// Both definitely assigned and definitely unassigned on an impossible
    /// edge (§16.1.1). A subsequent write still consumes unassignment.
    Vacuous,
}

impl Assignment {
    pub(super) fn is_assigned(self) -> bool {
        matches!(self, Self::Always | Self::Vacuous)
    }

    pub(super) fn is_unassigned(self) -> bool {
        matches!(self, Self::Never | Self::Vacuous)
    }

    pub(super) fn merge(&mut self, other: Self) {
        if *self == Self::Vacuous {
            *self = other;
        } else if other != Self::Vacuous && *self != other {
            *self = Self::Maybe;
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ConditionalContext<'a> {
    Standalone,
    Assignment(&'a Ty),
    Argument(Option<&'a Ty>),
}

pub(super) struct Local<'s> {
    pub name: &'s str,
    pub slot: u16,
    pub ty: Ty,
    pub assigned: Assignment,
    pub is_final: bool,
    pub(super) blank: bool,
    finality: Finality,
    pub constant: Option<jolt_classpath::Constant>,
}

/// A capture, resource or guard may precede the write that invalidates
/// it. Remember the first use so either order reports the reference.
enum Finality {
    Unchanged,
    Required(jolt_syntax::TextSize),
    Reassigned,
}

impl<'s> Local<'s> {
    fn new(name: &'s str, ty: Ty, slot: u16, is_final: bool, assigned: bool) -> Self {
        Self {
            name,
            slot,
            ty,
            is_final,
            blank: !assigned,
            finality: Finality::Unchanged,
            assigned: if assigned {
                Assignment::Always
            } else {
                Assignment::Never
            },
            constant: None,
        }
    }

    pub(super) fn read(&mut self, at: Node<'_>, requires_final: bool) -> Result<()> {
        if self.ty == Ty::Null {
            return Err(error(
                at,
                format!(
                    "cannot infer type of self-referencing variable {}",
                    self.name
                ),
            ));
        }
        if !self.assigned.is_assigned() {
            return Err(error(at, format!("{} might not be initialized", self.name)));
        }
        if requires_final && !self.is_final {
            match self.finality {
                Finality::Unchanged => self.finality = Finality::Required(at.text_range().start()),
                Finality::Reassigned => {
                    return Err(error(at, format!("{} is not effectively final", self.name)));
                }
                Finality::Required(_) => {}
            }
        }
        Ok(())
    }

    pub(super) fn reassign(&mut self, at: Node<'_>) -> Result<()> {
        if let Finality::Required(offset) = self.finality {
            return Err(crate::Error {
                offset,
                ..error(at, format!("{} is not effectively final", self.name))
            });
        }
        self.finality = Finality::Reassigned;
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct LambdaInference {
    pub result: Option<Ty>,
    pub unchecked: bool,
    pub thrown: Vec<Ty>,
}

/// A lambda inherits the availability of the receiver and blank final
/// fields at its capture site. Its own writes and returns cannot initialize
/// its enclosing class.
#[derive(Clone, Copy)]
pub(super) struct LambdaContext<'a, 's> {
    pub captures: &'a [crate::lambda::Captured<'s>],
    pub constants: &'a [usize],
    pub enclosing: &'a [Local<'s>],
    pub parent: Option<&'a Self>,
    pub infer_result: bool,
    pub finals: &'a Finals,
    pub early: bool,
}

pub(super) struct Body<'s, 'b, 'p> {
    pub class: &'b Declaration<'s>,
    pub method: &'b Method<'s>,
    pub symbols: &'b mut Symbols<'p>,
    pub code: Code,
    pub locals: Vec<Local<'s>>,
    pub(super) control: Control<'s>,
    pub(super) finals: Finals,
    pub(super) lambda_context: Option<LambdaContext<'b, 's>>,
    pub(super) next_slot: u16,
    pub(super) guard_start: Option<u16>,
    pub(super) capture_start: u16,
    pub(super) before_super: bool,
    /// Whether the enclosing field or block initializer is static. Lambda
    /// bodies inherit this context even when lowered to a synthetic method.
    pub(super) initializing: Option<bool>,
    pub(super) lambdas: &'b mut crate::lambda::Lambdas<'s>,
}

impl<'s, 'b, 'p> Body<'s, 'b, 'p> {
    pub(super) fn compile(
        class: &'b Declaration<'s>,
        method: &'b Method<'s>,
        symbols: &'b mut Symbols<'p>,
        lambdas: &'b mut crate::lambda::Lambdas<'s>,
        initializing: Option<bool>,
        lambda_context: Option<LambdaContext<'b, 's>>,
    ) -> Result<(Option<Code>, LambdaInference)> {
        let mut b = Self {
            class,
            method,
            symbols,
            lambdas,
            locals: vec![],
            control: Control::default(),
            finals: Finals::new(class, method),
            lambda_context,
            code: Code::new(),
            next_slot: u16::from(method.member.access & access::STATIC == 0),
            guard_start: None,
            before_super: false,
            capture_start: 0,
            initializing,
        };
        if class.header.flags & access::ENUM != 0
            && matches!(method.body, Implementation::Constructor(_))
        {
            b.next_slot += 2; // Enum name and ordinal precede source parameters.
        }
        if class.is_inner && method.member.name == "<init>" {
            b.next_slot += 1; // JLS §8.8.1. The enclosing instance is slot 1.
        }
        if let Some(context) = lambda_context {
            for capture in context.captures {
                b.bind_local(capture.name, capture.ty.clone(), true, true, method.node)?;
            }
        }
        for (token, ty, is_final) in &method.params {
            b.declare(
                class.unit.text(*token),
                ty.clone(),
                *is_final,
                true,
                method.node,
            )?;
        }
        // A constant variable is a lexical binding, never a parameter of
        // the synthetic method. Keep the JVM parameters contiguous.
        if let Some(context) = lambda_context {
            for &index in context.constants {
                let outer = &context.enclosing[index];
                b.bind_local(outer.name, outer.ty.clone(), true, true, method.node)?;
                b.locals
                    .last_mut()
                    .at(method.node)?
                    .constant
                    .clone_from(&outer.constant);
            }
        }
        let inferred = LambdaInference::default();
        let falls = match method.body {
            Implementation::Constructor(block) => b.constructor(block)?,
            Implementation::StaticInit => {
                if class.header.flags & access::ENUM != 0 && class.anonymous.is_none() {
                    crate::enums::initialize(&mut b)?;
                }
                b.initialize(true)?;
                true
            }
            Implementation::Block(block) => b.block(block)?,
            Implementation::Lambda(expr) => b.lambda_body(expr)?,
            Implementation::Abstract => return Ok((None, inferred)),
            Implementation::Anonymous => {
                if class.header.flags & access::ENUM != 0 {
                    b.line(method.node);
                }
                return Ok((Some(crate::anonymous::constructor(&mut b)?), inferred));
            }
            Implementation::Enum => return Ok((Some(crate::enums::compile(&mut b)?), inferred)),
            Implementation::Record => {
                crate::records::compile(&mut b)?;
                return Ok((Some(b.code), inferred));
            }
        };
        if falls {
            let end = match method.body {
                Implementation::Block(block) => block.close_brace(),
                Implementation::Constructor(Some(block)) => block.close_brace(),
                _ => None,
            };
            if method.ret != Ty::Void {
                let mut failure = error(method.node, "missing return statement")
                    .with_detail(crate::diagnostic::Detail::MissingReturn);
                if let Some(brace) = end {
                    failure.offset = brace.text_range().start();
                }
                return Err(failure);
            }
            b.finals.complete(method.node)?;
            if let Some(brace) = end {
                b.line_at(brace.text_range().start());
            }
            b.code.return_value(Kind::Void);
        }
        Ok((Some(b.code), b.control.lambda))
    }

    /// The restriction on `this` crosses lambda boundaries. Restrictions
    /// on constructor statements (e.g. `return`) apply to the prologue only.
    pub(super) fn early_receiver(&self) -> bool {
        self.before_super || self.lambda_context.is_some_and(|c| c.early)
    }

    pub(super) fn is_static(&self) -> bool {
        self.method.member.access & access::STATIC != 0
    }

    // Budget recursive lowering separately from the parser. Debug builds
    // on a 2 MiB worker stack need room for both the current body and a
    // constant-expression probe. A nested invocation (including argument
    // inference) uses about three times the stack of a nested statement.
    fn nested<T>(
        &mut self,
        cost: usize,
        at: Node<'_>,
        lower: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        if self.symbols.body_depth + cost > 96 {
            return Err(unsupported(at, "statement or expression nesting too deep"));
        }
        self.symbols.body_depth += cost;
        let result = lower(self);
        self.symbols.body_depth -= cost;
        result
    }

    pub(super) fn nested_expression<T>(
        &mut self,
        at: Node<'_>,
        lower: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        self.nested(3, at, lower)
    }

    pub(super) fn temp(&mut self, ty: &Ty, at: Node<'_>) -> Result<u16> {
        let slot = self.next_slot;
        self.next_slot = slot
            .checked_add(1 + u16::from(ty.wide()))
            .ok_or_else(|| error(at, "too many local variables"))?;
        Ok(slot)
    }

    pub(super) fn declare(
        &mut self,
        name: &'s str,
        ty: Ty,
        is_final: bool,
        assigned: bool,
        at: Node<'_>,
    ) -> Result<u16> {
        self.check_local_name(name, at)?;
        self.bind_local(name, ty, is_final, assigned, at)
    }

    fn check_local_name(&self, name: &str, at: Node<'_>) -> Result<()> {
        // Lambdas share the enclosing method's local namespace (§6.4).
        // This includes unused variables with no runtime capture. Entering
        // a class body starts a new chain, even inside a lambda.
        if name != "_"
            && (self.locals.iter().any(|l| l.name == name)
                || std::iter::successors(self.lambda_context.as_ref(), |scope| scope.parent)
                    .any(|scope| scope.enclosing.iter().any(|l| l.name == name)))
        {
            let params = self
                .method
                .params
                .iter()
                .map(|(_, ty, _)| ty.to_string())
                .collect::<Vec<_>>()
                .join(",");
            return Err(
                error(at, format!("duplicate local variable {name}")).with_detail(
                    crate::diagnostic::Detail::DuplicateLocal {
                        name: name.into(),
                        method: format!("{}({params})", self.method.member.name),
                    },
                ),
            );
        }
        Ok(())
    }

    fn bind_local(
        &mut self,
        name: &'s str,
        ty: Ty,
        is_final: bool,
        assigned: bool,
        at: Node<'_>,
    ) -> Result<u16> {
        let slot = self.temp(&ty, at)?;
        if let Some(name) = verification_type(&ty) {
            self.code.reference_local(slot, name);
        }
        self.locals
            .push(Local::new(name, ty, slot, is_final, assigned));
        Ok(slot)
    }

    /// The scope of a `var` starts in its own initializer (§6.3). Enter
    /// an unreadable, unwritable binding before attributing the expression
    /// so a same-named field or enclosing capture cannot supply its type.
    pub(super) fn inferred_local(
        &mut self,
        name: &'s str,
        expr: j::Expression<'s>,
        is_final: bool,
        at: Node<'_>,
    ) -> Result<(Ty, u16)> {
        self.check_local_name(name, at)?;
        // The null type cannot be the inferred type of a local. Reserve
        // its name only until the initializer determines the slot width.
        self.locals
            .push(Local::new(name, Ty::Null, self.next_slot, true, true));
        let (ty, constant) =
            if is_final && let Some((ty, value)) = crate::constants::expression(self, expr)? {
                self.code.constant(crate::literals::constant(&value));
                (ty, Some(value))
            } else {
                (self.expr(expr)?, None)
            };
        if matches!(ty, Ty::Void | Ty::Null) {
            return Err(error(at, "cannot infer local type"));
        }
        self.locals.pop();
        let slot = self.bind_local(name, ty.clone(), is_final, true, at)?;
        self.locals.last_mut().at(at)?.constant = constant;
        Ok((ty, slot))
    }

    // MemberEnter gives the generated constructor the class position.
    // Attr inserts implicit super() at the start of a written body.
    pub(super) fn constructor_line(&mut self, block: Option<j::ConstructorBody<'s>>) {
        let at = self.class.header.node;
        if let Some(block) = block {
            self.line(block.syntax());
        } else if let Some(keyword) = j::ClassDeclaration::cast(at)
            .and_then(j::ClassDeclaration::class_keyword)
            .or_else(|| {
                j::RecordDeclaration::cast(at).and_then(j::RecordDeclaration::record_keyword)
            })
            .or_else(|| j::EnumDeclaration::cast(at).and_then(j::EnumDeclaration::enum_keyword))
        {
            self.line_at(keyword.text_range().start());
        } else {
            self.line(at);
        }
    }

    fn constructor(&mut self, block: Option<j::ConstructorBody<'s>>) -> Result<bool> {
        let mut entries = block
            .and_then(j::ConstructorBody::entries)
            .into_iter()
            .flat_map(j::ConstructorBodyEntryList::items)
            .peekable();
        // A delegating constructor may validate or transform its arguments
        // before this(...) (JLS §8.8.7). Its prologue shares the scope of
        // the epilogue, but cannot use the uninitialized receiver.
        let invocation = block
            .and_then(j::ConstructorBody::entries)
            .and_then(|list| {
                list.items().find_map(|e| match e {
                    j::ConstructorBodyEntry::ConstructorInvocation(i) => Some(i),
                    _ => None,
                })
            });
        let delegates = invocation
            .and_then(j::ConstructorInvocation::target)
            .is_some_and(|t| j::lexical_text(t) == "this");
        self.constructor_line(block);
        self.initialize_captures(delegates)?;
        // A delegating constructor cannot assign blank final fields in
        // either its prologue or its arguments (JLS §16.9).
        if delegates {
            self.finals.delegate();
        }
        if invocation.is_some() {
            self.before_super = true;
            while let Some(j::ConstructorBodyEntry::BlockStatement(stmt)) = entries.peek().copied()
            {
                entries.next();
                if !self.block_statement(stmt, true)? {
                    return Err(error(
                        stmt.syntax(),
                        "constructor invocation is unreachable",
                    ));
                }
            }
        }
        let mut args = None;
        let mut invocation_site = self.method.node;
        let mut qualifier = None;
        if let Some(j::ConstructorBodyEntry::ConstructorInvocation(invocation)) =
            entries.peek().copied()
        {
            qualifier = invocation.qualifier();
            invocation_site = invocation.syntax();
            self.line(invocation_site);
            self.annotate_invocation(invocation.type_arguments())?;
            if delegates && qualifier.is_some() {
                return Err(error(
                    invocation.syntax(),
                    "cannot qualify this constructor",
                ));
            }
            args = invocation.arguments();
            entries.next();
        }
        let owner = if delegates {
            &self.class.name
        } else {
            &self.class.parent
        };
        self.code.load(Kind::Ref, 0);
        self.before_super = true;
        if self.class.header.flags & access::ENUM != 0 {
            if !delegates && args.is_some() {
                return Err(error(
                    self.method.node,
                    "explicit super invocation in enum constructor",
                ));
            }
            self.code.load(Kind::Ref, 1);
            self.code.load(Kind::Int, 2);
            if delegates {
                self.construct(owner, args, invocation_site)?;
            } else {
                self.code
                    .invoke(Invoke::Special, owner, "<init>", "(Ljava/lang/String;I)V");
            }
        } else {
            if let Some(q) = qualifier {
                self.qualified_super(owner, q)?;
            } else {
                self.implicit_outer(owner, true, self.method.node)?;
            }
            self.construct(owner, args, invocation_site)?;
        }
        self.before_super = false;
        if !delegates {
            self.initialize(false)?;
        }
        let mut falls = true;
        for e in entries {
            let j::ConstructorBodyEntry::BlockStatement(stmt) = e else {
                return Err(feature(e.syntax()));
            };
            falls = self.block_statement(stmt, falls)?;
        }
        Ok(falls)
    }

    pub(super) fn initialize(&mut self, static_init: bool) -> Result<()> {
        self.initializing = Some(static_init);
        // Initializers are in class scope, outside the constructor parameters.
        let params = std::mem::take(&mut self.locals);
        for init in &self.class.initializers {
            match init {
                Initializer::Field {
                    name,
                    value,
                    declaration,
                    ty,
                    is_static,
                } if *is_static == static_init => {
                    self.line(*declaration);
                    if !static_init {
                        self.code.load(Kind::Ref, 0);
                    }
                    self.initializer(*value, ty)?;
                    let op = if static_init {
                        Field::PutStatic
                    } else {
                        Field::PutField
                    };
                    self.code
                        .field(op, &self.class.name, name, &ty.descriptor());
                }
                Initializer::Block(block, is_static)
                    if *is_static == static_init && !self.block(*block)? =>
                {
                    return Err(error(
                        block.syntax(),
                        "initializer cannot complete normally",
                    ));
                }
                _ => (),
            }
        }
        self.locals = params;
        self.initializing = None;
        Ok(())
    }

    pub(super) fn block(&mut self, block: j::Block<'s>) -> Result<bool> {
        let start = self.locals.len();
        let first = self.next_slot;
        let mut falls = true;
        for s in block
            .statements()
            .into_iter()
            .flat_map(j::BlockStatementList::elements)
            .filter_map(item)
        {
            falls = self.block_statement(s, falls)?;
        }
        // Top-level locals also cover an implicit return emitted by compile().
        if !block
            .syntax()
            .parent()
            .is_some_and(|n| n.id() == self.method.node.id())
        {
            self.code.end_locals(first);
            for local in &self.locals[start..] {
                self.code.release_local(local.slot);
            }
        }
        self.locals.truncate(start);
        Ok(falls)
    }

    pub(super) fn block_statement(
        &mut self,
        stmt: j::BlockStatement<'s>,
        reachable: bool,
    ) -> Result<bool> {
        let at = stmt.syntax();
        if !reachable {
            return Err(error(at, "unreachable statement"));
        }
        let entry = stmt.item().at(at)?;
        if let j::BlockItem::LocalVariableDeclaration(decl) = entry {
            self.line(at);
            self.local(decl)?;
            return Ok(true);
        }
        if let j::BlockItem::LocalClassOrInterfaceDeclaration(decl) = entry {
            self.nested(6, at, |body| body.local_type(decl.declaration().at(at)?))?;
            return Ok(true);
        }
        self.statement(j::Statement::cast(entry.syntax()).ok_or_else(|| feature(at))?)
    }

    pub(super) fn line(&mut self, at: Node<'_>) {
        self.line_at(at.text_range().start());
    }

    pub(super) fn line_at(&mut self, offset: jolt_syntax::TextSize) {
        let lines = &self.class.unit.lexical.lines;
        if let Ok(n) = u16::try_from(lines.line_col(offset).line + 1) {
            self.code.line(n);
        }
    }

    fn local(&mut self, decl: j::LocalVariableDeclaration<'s>) -> Result<()> {
        let at = decl.syntax();
        let is_final = crate::declarations::final_modifier(decl.modifiers())?;
        let source = match decl.r#type().at(at)? {
            j::LocalVariableType::Type(t) => Some(t),
            j::LocalVariableType::Token(_) => None,
        };
        let declared = source
            .map(|ty| self.symbols.ty(self.class.unit, ty))
            .transpose()?;
        let variables = decl.declarators().at(at)?;
        if declared.is_none() && variables.elements().nth(1).is_some() {
            return Err(error(at, "var requires a single declarator"));
        }
        for v in variables.elements().filter_map(item) {
            let name = self.class.unit.text(v.name().at(at)?);
            if declared.is_none() && v.dimensions().is_some() {
                return Err(error(at, "var cannot have array dimensions"));
            }
            self.annotate_variable(
                at,
                decl.modifiers(),
                source,
                v.dimensions(),
                jolt_classfile::TypeTarget::Local(self.next_slot),
            )?;
            if let Some(base) = &declared {
                let ty = base.clone().array(dimensions(v.dimensions()), at)?;
                let slot = self.declare(name, ty.clone(), is_final, false, v.syntax())?;
                if let Some(value) = v.initializer() {
                    self.locals.last_mut().at(at)?.blank = false;
                    if is_final
                        && let Some(expr) =
                            value.value().and_then(|i| j::Expression::cast(i.syntax()))
                    {
                        let constant = crate::constants::expression(self, expr)?
                            .and_then(|v| crate::constants::assigned(v, &ty));
                        self.locals.last_mut().at(at)?.constant = constant;
                    }
                    self.initializer(value, &ty)?;
                    self.code.store(ty.kind(), slot);
                    self.locals.last_mut().at(at)?.assigned = Assignment::Always;
                }
            } else {
                let expr = v
                    .initializer()
                    .and_then(j::VariableInitializer::value)
                    .and_then(|i| j::Expression::cast(i.syntax()))
                    .ok_or_else(|| error(at, "var needs an initializer"))?;
                let (ty, slot) = self.inferred_local(name, expr, is_final, v.syntax())?;
                self.code.store(ty.kind(), slot);
            }
        }
        Ok(())
    }

    pub(super) fn statement(&mut self, s: j::Statement<'s>) -> Result<bool> {
        self.nested(1, s.syntax(), |body| body.lower_statement(s))
    }

    fn lower_statement(&mut self, s: j::Statement<'s>) -> Result<bool> {
        use j::Statement as S;
        let at = s.syntax();
        self.line(at);
        match s {
            S::Block(b) => self.block(b),
            S::EmptyStatement(_) => Ok(true),
            S::AssertStatement(a) => self.assert_statement(a),
            S::ExpressionStatement(stmt) => {
                self.discard(stmt.expression().at(at)?)?;
                Ok(true)
            }
            S::ReturnStatement(r) => self.return_stmt(r),
            S::ThrowStatement(t) => self.throw_stmt(t),
            S::SynchronizedStatement(stmt) => self.synchronized(stmt),
            S::TryStatement(t) => self.try_stmt(t.body().at(at)?, t.catches(), t.finally(), None),
            S::TryWithResourcesStatement(t) => {
                self.try_stmt(t.body().at(at)?, t.catches(), t.finally(), t.resources())
            }
            S::SwitchStatement(t) => self.switch_stmt(t),
            S::YieldStatement(y) => self.yield_value(y.expression().at(at)?),
            S::DoStatement(d) => self.do_loop(d),
            S::IfStatement(i) => self.if_statement(i),
            S::WhileStatement(w) => self.repeat(w.condition(), w.body().at(at)?, None),
            S::ForStatement(f) => {
                let form = match f.form().at(at)? {
                    j::ForStatementForm::BasicForStatement(form) => form,
                    j::ForStatementForm::EnhancedForStatement(form) => {
                        return self.enhanced_for(form);
                    }
                };
                let start = self.locals.len();
                let first = self.next_slot;
                if let Some(init) = form.initializer().and_then(j::ForInitializer::value) {
                    match init {
                        j::ForInitializerValue::LocalVariableDeclaration(d) => {
                            self.line(d.syntax());
                            self.local(d)?;
                        }
                        j::ForInitializerValue::StatementExpressionList(l) => {
                            self.expressions(l)?;
                        }
                    }
                }
                let init_end = self.locals.len();
                let falls = self.repeat(
                    form.condition(),
                    form.body().at(at)?,
                    form.update().and_then(j::ForUpdate::expressions),
                )?;
                self.code.end_locals(first);
                // A pattern from the loop condition can stay in scope
                // after the loop. Only the initializer's bindings end here.
                for local in self.locals.drain(start..init_end) {
                    self.code.release_local(local.slot);
                }
                Ok(falls)
            }
            S::LabeledStatement(l) => self.labeled(l),
            S::BreakStatement(b) => {
                self.branch(false, b.label().map(|t| self.class.unit.text(t)), at)
            }
            S::ContinueStatement(c) => {
                self.branch(true, c.label().map(|t| self.class.unit.text(t)), at)
            }
            S::Bogus(_) => Err(feature(at)),
        }
    }

    /// JLS §§14.10 and 16.2.8. Disabled assertions evaluate neither
    /// expression. Only the false branch sees the message and throws.
    fn assert_statement(&mut self, statement: j::AssertStatement<'s>) -> Result<bool> {
        let at = statement.syntax();
        let test = statement.condition().at(at)?;
        let always = matches!(
            crate::constants::expression(self, test)?,
            Some((Ty::Boolean, jolt_classpath::Constant::Integer(1)))
        );
        let skip = self.code.label();
        if !always && !self.symbols.outer_cache.pruned {
            let holder = self.class.assertions.get_or_init(|| {
                if self.class.header.flags & access::INTERFACE != 0 {
                    let line = self
                        .class
                        .unit
                        .lexical
                        .lines
                        .line_col(at.text_range().start())
                        .line
                        + 1;
                    self.symbols
                        .assertion_holder(&self.class.name, u16::try_from(line).unwrap_or_default())
                } else {
                    self.class.name.clone()
                }
            });
            self.code
                .field(Field::GetStatic, holder, ASSERTIONS_DISABLED, "Z");
            self.code.jump(Condition::Ne, skip);
        }
        let before = self.assigned();
        let base = self.locals.len();
        let success = self.condition(test, true, skip)?;
        self.code.new_object("java/lang/AssertionError");
        self.code.emit(Op::Dup);
        let descriptor = if let Some(message) = statement.message() {
            match self.with_pruned_arm(always, |body| body.expr(message))? {
                Ty::Void => {
                    return Err(error(
                        message.syntax(),
                        "an assertion message cannot be void",
                    ));
                }
                Ty::Boolean => "(Z)V",
                Ty::Char => "(C)V",
                Ty::Byte | Ty::Short | Ty::Int => "(I)V",
                Ty::Long => "(J)V",
                Ty::Float => "(F)V",
                Ty::Double => "(D)V",
                _ => "(Ljava/lang/Object;)V",
            }
        } else {
            "()V"
        };
        self.code.invoke(
            Invoke::Special,
            "java/lang/AssertionError",
            "<init>",
            descriptor,
        );
        self.code.emit(Op::AThrow);
        self.code.bind(skip);
        self.locals.truncate(base);
        self.restore(&before);
        self.merge(&success.assigned);
        Ok(true)
    }

    fn expressions(&mut self, list: j::StatementExpressionList<'s>) -> Result<()> {
        for expr in list.elements().filter_map(item) {
            self.line(expr.syntax());
            self.discard(expr)?;
        }
        Ok(())
    }

    pub(super) fn assigned(&self) -> Vec<Assignment> {
        self.finals
            .assigned
            .iter()
            .copied()
            .chain(self.locals.iter().map(|l| l.assigned))
            .collect()
    }
    pub(super) fn restore(&mut self, before: &[Assignment]) {
        self.merge_assignments(before, false);
    }

    pub(super) fn merge(&mut self, after: &[Assignment]) {
        self.merge_assignments(after, true);
    }

    fn merge_assignments(&mut self, other: &[Assignment], intersect: bool) {
        let flags = self
            .finals
            .assigned
            .iter_mut()
            .chain(self.locals.iter_mut().map(|l| &mut l.assigned));
        for (flag, &value) in flags.zip(other) {
            if intersect {
                flag.merge(value);
            } else {
                *flag = value;
            }
        }
    }

    fn with_pruned_arm<T>(
        &mut self,
        pruned: bool,
        check: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let enclosing = self.symbols.outer_cache.pruned;
        self.symbols.outer_cache.pruned |= pruned;
        let result = check(self);
        self.symbols.outer_cache.pruned = enclosing;
        result
    }

    fn if_statement(&mut self, mut i: j::IfStatement<'s>) -> Result<bool> {
        // Like the parser, walk an arbitrarily long else-if ladder without
        // recursion. Every arm that completes flows to the same join.
        let base = self.locals.len();
        let end = self.code.label();
        let mut joined = None;
        let mut bindings = Vec::new();
        let mut scope = base;
        let mut first = true;
        let enclosing = self.symbols.outer_cache.pruned;
        let falls = loop {
            let at = i.syntax();
            let start = self.locals.len();
            let otherwise = self.code.label();
            let negative = self.condition(i.condition().at(at)?, false, otherwise)?;
            let positive = i.then_branch().at(at)?;
            let branch = i.else_branch();
            let constant = negative.constant;
            let prune = constant == Some(false)
                && self.class.unit.lexical.no_class_def_in(positive.syntax());
            let yes = self.with_pruned_arm(prune, |body| body.scoped_statement(positive))?;
            if constant == Some(true)
                && branch.is_some_and(|b| self.class.unit.lexical.no_class_def_in(b.syntax()))
            {
                self.symbols.outer_cache.pruned = true;
            }
            if yes {
                // Only the outer if's patterns can escape, and only when
                // exactly one of its branches can complete normally.
                if first {
                    bindings = self.locals.split_off(base);
                } else {
                    bindings.clear();
                }
                intersect(&mut joined, self.assigned());
                if branch.is_some() {
                    self.code.goto(end);
                }
            }
            self.code.bind(otherwise);
            self.locals.truncate(start);
            self.follow(negative);
            if first && !yes {
                scope = self.locals.len();
            }
            match branch {
                Some(j::Statement::IfStatement(next)) => {
                    first = false;
                    i = next;
                    self.line(i.syntax());
                }
                Some(other) => break self.statement(other)?,
                None => break true,
            }
        };
        self.symbols.outer_cache.pruned = enclosing;
        self.code.bind(end);
        self.locals.truncate(scope);
        if let Some(assigned) = joined {
            self.merge_assignments(&assigned, falls);
            if !falls {
                self.locals.extend(bindings);
            }
            return Ok(true);
        }
        Ok(falls)
    }

    fn scoped_statement(&mut self, statement: j::Statement<'s>) -> Result<bool> {
        let start = self.locals.len();
        let falls = self.statement(statement)?;
        self.locals.truncate(start);
        Ok(falls)
    }

    fn begin_loop(&mut self) {
        let count = self.finals.assigned.len() + self.locals.len();
        self.control.loop_writes.push(vec![None; count]);
    }

    /// A write that relied on definite unassignment at loop entry has to
    /// be legal on the next iteration too. Tracking those writes avoids
    /// lowering the body twice. A write under `if (false)` does not depend
    /// on the entry state, even when it reaches the back edge (§16.2).
    fn end_loop(&mut self, back: Option<&[Assignment]>, at: Node<'_>) -> Result<()> {
        let writes = self.control.loop_writes.pop().at(at)?;
        let Some(after) = back else { return Ok(()) };
        for (index, (wrote, now)) in writes.into_iter().zip(after).enumerate() {
            let Some(offset) = wrote else { continue };
            if now.is_unassigned() {
                continue;
            }
            if let Some(local) = index.checked_sub(self.finals.assigned.len())
                && !self.locals[local].is_final
            {
                self.locals[local].reassign(at)?;
                continue;
            }
            return Err(crate::Error {
                offset,
                ..error(at, "final variable might be assigned in a loop")
            });
        }
        Ok(())
    }

    fn repeat(
        &mut self,
        condition: Option<j::Expression<'s>>,
        body: j::Statement<'s>,
        update: Option<j::StatementExpressionList<'s>>,
    ) -> Result<bool> {
        let base = self.locals.len();
        self.begin_loop();
        let top = self.code.label();
        let exit = self.code.label();
        let next = self.code.label();
        self.code.bind(top);
        let negative = if let Some(cond) = condition {
            self.line(cond.syntax());
            match self.constant_boolean(cond)? {
                Some(false) => return Err(error(body.syntax(), "unreachable loop body")),
                Some(true) => None,
                None => Some(self.condition(cond, false, exit)?),
            }
        } else {
            None
        };
        self.control.enter(exit, Some(next));
        let falls = self.scoped_statement(body)?;
        let state = self.leave(body.syntax(), falls)?;
        self.code.bind(next);
        if falls || state.continues.is_some() {
            if let Some(list) = update {
                self.expressions(list)?;
            }
            self.end_loop(Some(&self.assigned()), body.syntax())?;
            self.code.goto(top);
        } else {
            self.end_loop(None, body.syntax())?;
        }
        self.code.bind(exit);
        self.locals.truncate(base);
        if let Some(breaks) = state.breaks {
            self.restore(&breaks);
            if let Some(edge) = negative {
                self.merge(&edge.assigned);
            }
            return Ok(true);
        }
        if let Some(edge) = negative {
            self.follow(edge);
            return Ok(true);
        }
        Ok(false)
    }

    fn do_loop(&mut self, stmt: j::DoStatement<'s>) -> Result<bool> {
        let at = stmt.syntax();
        let base = self.locals.len();
        self.begin_loop();
        let top = self.code.label();
        let exit = self.code.label();
        let next = self.code.label();
        self.code.bind(top);
        self.control.enter(exit, Some(next));
        let falls = self.scoped_statement(stmt.body().at(at)?)?;
        let state = self.leave(at, falls)?;
        self.code.bind(next);
        let cond = stmt.condition().at(at)?;
        let repeats = falls || state.continues.is_some();
        if !repeats {
            self.impossible();
        }
        self.line(cond.syntax());
        let constant = self.constant_boolean(cond)?;
        let edge = self.condition(cond, true, top)?;
        self.end_loop(repeats.then_some(&edge.assigned[..]), at)?;
        self.code.bind(exit);
        let normal = constant != Some(true) && repeats;
        if let Some(breaks) = state.breaks {
            self.locals.truncate(base);
            self.merge_assignments(&breaks, normal);
            return Ok(true);
        }
        Ok(normal)
    }

    fn enhanced_for(&mut self, stmt: j::EnhancedForStatement<'s>) -> Result<bool> {
        let at = stmt.syntax();
        let j::EnhancedForVariableSyntax::EnhancedForVariable(var) = stmt.variable().at(at)? else {
            return Err(feature(at));
        };
        let source = self.expr(stmt.iterable().at(at)?)?;
        // Evaluate the sequence exactly once, before introducing the variable.
        let top = self.code.label();
        let next = self.code.label();
        let exit = self.code.label();
        let sequence = self.next_slot;
        let (element, index) = self.next_element(source, top, exit, at)?;
        let ty = match var.r#type().at(at)? {
            j::EnhancedForVariableType::Type(t) => self
                .symbols
                .ty(self.class.unit, t)?
                .array(dimensions(var.dimensions()), at)?,
            j::EnhancedForVariableType::Token(_) if var.dimensions().is_none() => element.clone(),
            j::EnhancedForVariableType::Token(_) => {
                return Err(error(at, "var cannot have array dimensions"));
            }
        };
        if !self.symbols.convertible(&element, &ty, at)?
            && !self.secondary_assignment(&element, &ty, at)?
        {
            return Err(error(at, "incompatible enhanced-for element type"));
        }
        // The translation of a for-each over Iterable casts next() to
        // the loop variable's type, even if the element type is narrower.
        // A primitive variable first needs the boxed element (§14.14.2).
        if index.is_none() {
            let cast = if ty.kind() == Kind::Ref {
                &ty
            } else {
                &element
            };
            if let Some(name) = verification_type(cast)
                && name != "java/lang/Object"
            {
                self.code.checkcast(&name);
            }
        }
        element.adapt(&ty, &mut self.code);
        let before = self.assigned();
        self.begin_loop();
        let is_final = crate::declarations::final_modifier(var.modifiers())?;
        let source = match var.r#type().at(at)? {
            j::EnhancedForVariableType::Type(t) => Some(t),
            j::EnhancedForVariableType::Token(_) => None,
        };
        self.annotate_variable(
            var.syntax(),
            var.modifiers(),
            source,
            var.dimensions(),
            jolt_classfile::TypeTarget::Local(self.next_slot),
        )?;
        let kind = ty.kind();
        let slot = self.declare(
            self.class.unit.text(var.name().at(at)?),
            ty,
            is_final,
            true,
            at,
        )?;
        self.code.store(kind, slot);
        self.control.enter(exit, Some(next));
        let falls = self.scoped_statement(stmt.body().at(at)?)?;
        let state = self.leave(at, falls)?;
        self.code.bind(next);
        if falls || state.continues.is_some() {
            self.end_loop(Some(&self.assigned()), at)?;
            if let Some(index) = index {
                self.code.iinc(index, 1);
            }
            self.code.goto(top);
        } else {
            self.end_loop(None, at)?;
        }
        self.code.bind(exit);
        self.code.end_locals(slot);
        self.code.release_local(slot);
        self.code.release_local(sequence);
        if let Some(index) = index {
            self.code.release_local(index);
        }
        self.locals.pop();
        self.restore(&before);
        if let Some(breaks) = state.breaks {
            self.merge(&breaks);
        }
        Ok(true)
    }

    fn next_element(
        &mut self,
        source: Ty,
        top: jolt_classfile::Label,
        exit: jolt_classfile::Label,
        at: Node<'_>,
    ) -> Result<(Ty, Option<u16>)> {
        let sequence = self.temp(&source, at)?;
        if let Ty::Array(component) = source {
            self.code.store(Kind::Ref, sequence);
            let index = self.temp(&Ty::Int, at)?;
            self.code.int(0);
            self.code.store(Kind::Int, index);
            self.code.bind(top);
            self.code.load(Kind::Int, index);
            self.code.load(Kind::Ref, sequence);
            self.code.emit(Op::ArrayLength);
            self.code.jump(Condition::IntGe, exit);
            self.code.load(Kind::Ref, sequence);
            self.code.load(Kind::Int, index);
            self.code.emit(component.array_ops().0);
            Ok((component.read_type(), Some(index)))
        } else {
            let source = self.iterable_bound(source, at)?;
            self.code.invoke(
                Invoke::Interface,
                "java/lang/Iterable",
                "iterator",
                "()Ljava/util/Iterator;",
            );
            self.code.store(Kind::Ref, sequence);
            self.code.bind(top);
            self.code.load(Kind::Ref, sequence);
            self.code
                .invoke(Invoke::Interface, "java/util/Iterator", "hasNext", "()Z");
            self.code.jump(Condition::Eq, exit);
            self.code.load(Kind::Ref, sequence);
            self.code.invoke(
                Invoke::Interface,
                "java/util/Iterator",
                "next",
                "()Ljava/lang/Object;",
            );
            // Iterator.next returns Object. Read the wildcard's upper bound
            // before selecting a cast target, just like an ordinary call.
            let element = self
                .symbols
                .supertype_arguments(&source, "java/lang/Iterable", at)?
                .into_iter()
                .next()
                .unwrap_or(Ty::Wildcard)
                .read_type();
            Ok((element, None))
        }
    }

    /// The loop variable reads Iterable's argument as inherited through
    /// the declared bounds of the sequence, including secondary bounds.
    fn iterable_bound(&mut self, source: Ty, at: Node<'_>) -> Result<Ty> {
        let iterable = Ty::Class("java/lang/Iterable".into());
        if let Ty::Variable(name, _) = &source
            && let Some(list) =
                crate::generics::variable(name, at).and_then(j::TypeParameter::bounds)
        {
            for bound in crate::generics::bounds(list)? {
                let ty = self.symbols.ty(self.class.unit, bound)?;
                if self.symbols.assignable(&ty, &iterable, at)? {
                    return Ok(ty);
                }
            }
        }
        if source != Ty::Null && self.symbols.assignable(&source, &iterable, at)? {
            Ok(source)
        } else {
            Err(error(at, "enhanced for requires an array or Iterable"))
        }
    }
}

/// Class names in stack-map entries are erased. Array types retain their
/// entire descriptor, including the dimensions.
pub(super) fn verification_type(ty: &Ty) -> Option<String> {
    match ty {
        Ty::Class(name) | Ty::Applied(name, _) | Ty::Inner(name, _) | Ty::Variable(_, name) => {
            Some(name.clone())
        }
        Ty::Array(_) => Some(ty.descriptor()),
        _ => None,
    }
}

impl Body<'_, '_, '_> {
    pub(super) fn bind_result(&mut self, label: Label, ty: &Ty) {
        if let Some(name) = verification_type(ty) {
            self.code.bind_reference(label, name);
        } else {
            self.code.bind(label);
        }
    }

    /// Common type of two standalone expression arms. A target-typed
    /// conditional can use its declared target directly.
    pub(super) fn join_type(&mut self, left: &Ty, right: &Ty, at: Node<'_>) -> Result<Ty> {
        if left == right {
            return Ok(left.clone());
        }
        if left == &Ty::Void || right == &Ty::Void {
            return Err(error(at, "void branch result"));
        }
        if left.widens_to(right) {
            return Ok(right.clone());
        }
        if right.widens_to(left) {
            return Ok(left.clone());
        }
        let a = left.primitive();
        let b = right.primitive();
        let x = a.as_ref().unwrap_or(left);
        let y = b.as_ref().unwrap_or(right);
        if x == y {
            return Ok(x.clone());
        }
        if x.numeric() && y.numeric() {
            return x.promote(y, at);
        }
        // Box primitives in a reference context such as (flag ? 1 : null).
        let a = left.wrapper().map(|name| Ty::Class(name.into()));
        let b = right.wrapper().map(|name| Ty::Class(name.into()));
        let x = a.as_ref().unwrap_or(left);
        let y = b.as_ref().unwrap_or(right);
        self.join_reference(x, y, at)
    }

    pub(super) fn join_reference(&mut self, left: &Ty, right: &Ty, at: Node<'_>) -> Result<Ty> {
        self.symbols.join_reference(left, right, at)
    }
}

/// Definite assignment and pattern variables carried along one edge of a
/// boolean condition (JLS §§6.3, 16). The complementary, fall-through
/// edge remains in the Body so the next operand can use its bindings.
pub(super) struct Guard<'s> {
    /// The translated condition's truth value, independent of jump sense.
    constant: Option<bool>,
    pub(super) assigned: Vec<Assignment>,
    bindings: Vec<Local<'s>>,
}

/// §15.25 classifies a conditional with one boolean and one numeric
/// operand as a reference expression. Both operands can require boxing.
fn reference_conditional(yes: &Ty, no: &Ty) -> bool {
    let numeric = |t: &Ty| t.numeric() || t.primitive().is_some_and(|p| p.numeric());
    let boolean = |t: &Ty| *t == Ty::Boolean || t.primitive() == Some(Ty::Boolean);
    !(numeric(yes) && numeric(no) || boolean(yes) && boolean(no))
}

pub(super) fn null_arm(mut expr: j::Expression<'_>) -> bool {
    while let j::Expression::ParenthesizedExpression(p) = expr {
        let Some(inner) = p.expression() else {
            return false;
        };
        expr = inner;
    }
    matches!(expr, j::Expression::LiteralExpression(l) if l.literal().is_some_and(|t| j::lexical_text(t) == "null"))
}

impl Guard<'_> {
    fn check_bindings(&self, other: &[Local<'_>], at: Node<'_>) -> Result<()> {
        if !self.bindings.is_empty() && !other.is_empty() {
            let names = self
                .bindings
                .iter()
                .map(|local| local.name)
                .collect::<std::collections::HashSet<_>>();
            if other.iter().any(|local| names.contains(local.name)) {
                return Err(error(at, "duplicate match binding"));
            }
        }
        Ok(())
    }

    fn merge_short(&mut self, other: Self, at: Node<'_>) -> Result<()> {
        self.check_bindings(&other.bindings, at)?;
        for (flag, incoming) in self.assigned.iter_mut().zip(other.assigned) {
            flag.merge(incoming);
        }
        self.bindings.clear();
        Ok(())
    }
}

impl<'s> Body<'s, '_, '_> {
    fn follow(&mut self, guard: Guard<'s>) {
        self.restore(&guard.assigned);
        self.locals.extend(guard.bindings);
    }

    /// Numeric choice contexts (§5.6) can preserve a narrow primitive,
    /// including when the other arm is an int constant that fits it.
    fn narrow_choice(
        &mut self,
        c: j::ConditionalExpression<'s>,
        yes: &Ty,
        no: &Ty,
    ) -> Result<Option<Ty>> {
        let a = yes.primitive();
        let b = no.primitive();
        let a = a.as_ref().unwrap_or(yes);
        let b = b.as_ref().unwrap_or(no);
        let (constant, narrow) = match (a, b) {
            (Ty::Short, Ty::Byte) | (Ty::Byte, Ty::Short) => return Ok(Some(Ty::Short)),
            (Ty::Int, Ty::Byte | Ty::Short | Ty::Char) if yes == &Ty::Int => {
                (c.then_expression(), b)
            }
            (Ty::Byte | Ty::Short | Ty::Char, Ty::Int) if no == &Ty::Int => {
                (c.else_expression(), a)
            }
            _ => return Ok(None),
        };
        Ok(
            crate::constants::expression(self, constant.at(c.syntax())?)?
                .filter(|v| crate::constants::fits(v, narrow))
                .map(|_| narrow.clone()),
        )
    }

    /// Like an if statement, each arm of ?: sees only the patterns and
    /// definite assignments on its incoming path. Buffer the second arm
    /// until both result types are available for conversion.
    pub(super) fn conditional(
        &mut self,
        c: j::ConditionalExpression<'s>,
        context: ConditionalContext<'_>,
    ) -> Result<(Ty, Phase)> {
        let target = match context {
            ConditionalContext::Standalone => None,
            ConditionalContext::Assignment(ty) => Some(ty),
            ConditionalContext::Argument(ty) => ty,
        };
        let at = c.syntax();
        // The shared parser can represent an assignment in either arm.
        // Only the middle operand admits an unparenthesized assignment
        // (JLS §15.25). Otherwise the assignment targets the whole conditional.
        let alternative = c.else_expression().at(at)?;
        if matches!(alternative, j::Expression::AssignmentExpression(_)) {
            return Err(error(at, "cannot assign to a conditional expression"));
        }
        let base = self.locals.len();
        let otherwise = self.code.label();
        let done = self.code.label();
        let negative = self.condition(c.condition().at(at)?, false, otherwise)?;
        let test = negative.constant;
        let positive = c.then_expression().at(at)?;
        let yes = self.with_pruned_arm(
            test == Some(false) && self.class.unit.lexical.no_class_def_in(positive.syntax()),
            |body| body.operand(positive, target),
        )?;
        self.locals.truncate(base);
        let after = self.assigned();
        self.follow(negative);
        let outer = std::mem::take(&mut self.code);
        let no = self.with_pruned_arm(
            test == Some(true)
                && self
                    .class
                    .unit
                    .lexical
                    .no_class_def_in(alternative.syntax()),
            |body| body.operand(alternative, target),
        )?;
        let fragment = std::mem::replace(&mut self.code, outer);
        self.locals.truncate(base);
        self.merge(&after);
        let generic = yes.generic_result || no.generic_result;
        let (yes, no) = (yes.ty, no.ty);
        if yes == Ty::Void || no == Ty::Void {
            return Err(error(at, "void conditional expression"));
        }
        let primitive_arm = (yes.kind() == Kind::Ref) != (no.kind() == Kind::Ref);
        let mut phase = Phase::Strict;
        let ty = if generic && primitive_arm && !matches!(context, ConditionalContext::Standalone) {
            // One arm must box or unbox for every possible target. Strict
            // invocation cannot choose an overload from just one arm.
            phase = Phase::Loose;
            let boxed = |ty: &Ty| {
                ty.wrapper()
                    .map_or_else(|| ty.clone(), |w| Ty::Class(w.into()))
            };
            self.join_reference(&boxed(&yes), &boxed(&no), at)?
        } else if let Some(target) = target
            && target.kind() == Kind::Ref
            && (generic || reference_conditional(&yes, &no))
            && self.symbols.convertible(&yes, target, at)?
            && self.symbols.convertible(&no, target, at)?
        {
            if yes.kind() != Kind::Ref || no.kind() != Kind::Ref {
                phase = Phase::Loose;
            }
            target.clone()
        } else if let Some(narrow) = self.narrow_choice(c, &yes, &no)? {
            narrow
        } else {
            self.join_type(&yes, &no, at)?
        };
        yes.adapt(&ty, &mut self.code);
        self.code.goto(done);
        self.code.bind(otherwise);
        self.code.append(fragment);
        no.adapt(&ty, &mut self.code);
        self.bind_result(done, &ty);
        Ok((ty, phase))
    }

    pub(super) fn boolean_value(&mut self, expr: j::Expression<'s>) -> Result<Ty> {
        let base = self.locals.len();
        let no = self.code.label();
        let done = self.code.label();
        let negative = self.condition(expr, false, no)?;
        self.locals.truncate(base);
        self.merge(&negative.assigned);
        self.code.int(1);
        self.code.goto(done);
        self.code.bind(no);
        self.code.int(0);
        self.code.bind(done);
        Ok(Ty::Boolean)
    }

    pub(super) fn condition(
        &mut self,
        expr: j::Expression<'s>,
        sense: bool,
        target: Label,
    ) -> Result<Guard<'s>> {
        self.nested(1, expr.syntax(), |body| body.test(expr, sense, target))
    }

    fn constant_boolean(&mut self, expr: j::Expression<'s>) -> Result<Option<bool>> {
        Ok(match crate::constants::expression(self, expr)? {
            Some((Ty::Boolean, jolt_classpath::Constant::Integer(n))) => Some(n != 0),
            _ => None,
        })
    }

    pub(super) fn impossible(&mut self) {
        self.finals.assigned.fill(Assignment::Vacuous);
        for local in &mut self.locals {
            local.assigned = Assignment::Vacuous;
        }
    }

    fn test(&mut self, expr: j::Expression<'s>, sense: bool, target: Label) -> Result<Guard<'s>> {
        use j::Expression as E;
        let at = expr.syntax();
        match expr {
            E::SwitchExpression(s) => {
                let assigned = self.switch_condition(s, sense)?;
                self.code
                    .jump(if sense { Condition::Ne } else { Condition::Eq }, target);
                return Ok(Guard {
                    constant: None,
                    assigned,
                    bindings: Vec::new(),
                });
            }
            E::ParenthesizedExpression(p) => {
                return self.condition(p.expression().at(at)?, sense, target);
            }
            E::UnaryExpression(u) if u.operator().is_some_and(|op| j::lexical_text(op) == "!") => {
                let mut guard = self.condition(u.operand().at(at)?, !sense, target)?;
                guard.constant = guard.constant.map(|b| !b);
                return Ok(guard);
            }
            E::BinaryExpression(b) => {
                let op = j::lexical_text(b.operator().at(at)?);
                if matches!(op.as_ref(), "&&" | "||") {
                    return self.logical(b, op == "||", sense, target);
                }
            }
            E::ConditionalExpression(c) => {
                let yes = c.then_expression().at(at)?;
                let no = c.else_expression().at(at)?;
                if matches!(no, E::AssignmentExpression(_)) {
                    return Err(error(at, "cannot assign to a conditional expression"));
                }
                // A null arm needs the type of its other arm for boxing
                // before the condition unboxes the result (§15.25).
                if !null_arm(yes) && !null_arm(no) {
                    return self.conditional_test(c.condition().at(at)?, yes, no, sense, target);
                }
            }
            E::InstanceofExpression(i) => {
                if let Some(pattern) = j::Pattern::cast(i.target().at(at)?.syntax()) {
                    return self.pattern(i.expression().at(at)?, pattern, sense, target);
                }
            }
            _ => (),
        }
        // Keep attributing both branches. The JVM verifier must see only
        // the possible edge, since the other one can read uninitialized slots.
        let mut assigned;
        let constant = self.constant_boolean(expr)?;
        if let Some(value) = constant {
            assigned = self.assigned();
            if value == sense {
                self.code.goto(target);
                self.impossible();
            } else {
                assigned.fill(Assignment::Vacuous);
            }
        } else {
            let condition = if let E::BinaryExpression(binary) = expr
                && let op = j::lexical_text(binary.operator().at(at)?)
                && crate::operators::comparison(&op)
            {
                let left = self.binary_left(binary)?;
                self.compare(&left, &op, binary)?
            } else {
                self.expect(expr, &Ty::Boolean)?;
                Condition::Ne
            };
            self.code
                .jump(if sense { condition } else { !condition }, target);
            assigned = self.assigned();
        }
        Ok(Guard {
            constant,
            assigned,
            bindings: Vec::new(),
        })
    }

    /// A boolean conditional has two joins, one per truth value (§16.1.5).
    /// Bindings from the condition are scoped to the appropriate arm.
    fn conditional_test(
        &mut self,
        test: j::Expression<'s>,
        yes: j::Expression<'s>,
        no: j::Expression<'s>,
        sense: bool,
        target: Label,
    ) -> Result<Guard<'s>> {
        let base = self.locals.len();
        let otherwise = self.code.label();
        let done = self.code.label();
        let negative = self.condition(test, false, otherwise)?;
        let test = negative.constant;
        let mut taken = self.with_pruned_arm(
            test == Some(false) && self.class.unit.lexical.no_class_def_in(yes.syntax()),
            |body| body.condition(yes, sense, target),
        )?;
        self.locals.truncate(base);
        let fallthrough = self.assigned();
        taken.assigned.truncate(fallthrough.len());
        self.code.goto(done);
        self.code.bind(otherwise);
        self.follow(negative);
        let alternative = self.with_pruned_arm(
            test == Some(true) && self.class.unit.lexical.no_class_def_in(no.syntax()),
            |body| body.condition(no, sense, target),
        )?;
        taken.constant = test.and_then(|value| {
            if value {
                taken.constant
            } else {
                alternative.constant
            }
        });
        self.locals.truncate(base);
        self.code.bind(done);
        self.merge(&fallthrough);
        taken.merge_short(alternative, no.syntax())?;
        Ok(taken)
    }

    fn logical(
        &mut self,
        b: j::BinaryExpression<'s>,
        short: bool,
        sense: bool,
        target: Label,
    ) -> Result<Guard<'s>> {
        let at = b.syntax();
        let base = self.locals.len();
        let skip = if short == sense {
            target
        } else {
            self.code.label()
        };
        // All but the last operand short-circuit to the same edge. Fold
        // their flow states in evaluation order, keeping matching bindings
        // on the fall-through path for the next operand.
        let mut expr = b.left().at(at)?;
        let mut operands = Vec::new();
        while let j::Expression::BinaryExpression(inner) = expr {
            let op = j::lexical_text(inner.operator().at(at)?);
            if op != if short { "||" } else { "&&" } {
                break;
            }
            operands.push(inner.right().at(at)?);
            expr = inner.left().at(at)?;
        }
        let mut left = self.condition(expr, short, skip)?;
        for operand in operands.into_iter().rev() {
            let next = self.with_pruned_arm(left.constant == Some(short), |body| {
                body.condition(operand, short, skip)
            })?;
            if left.constant == Some(!short) {
                left.constant = next.constant;
            }
            left.merge_short(next, operand.syntax())?;
        }
        let in_scope = self.locals.len();
        let mut right = self.with_pruned_arm(left.constant == Some(short), |body| {
            body.condition(b.right().at(at)?, sense, target)
        })?;
        if left.constant == Some(!short) {
            left.constant = right.constant;
        }
        right.constant = left.constant;
        if short == sense {
            left.merge_short(right, at)?;
            return Ok(left);
        }
        left.check_bindings(&self.locals[in_scope..], at)?;
        // A taken jump here requires evaluating both sides. It inherits
        // the left operand's bindings plus those established by the right.
        self.locals.truncate(in_scope);
        let mut bindings = self.locals.split_off(base);
        bindings.append(&mut right.bindings);
        right.bindings = bindings;
        right.assigned.truncate(self.finals.assigned.len() + base);
        self.code.bind(skip);
        self.merge(&left.assigned);
        Ok(right)
    }

    fn pattern(
        &mut self,
        expr: j::Expression<'s>,
        pattern: j::Pattern<'s>,
        sense: bool,
        target: Label,
    ) -> Result<Guard<'s>> {
        let at = pattern.syntax();
        let source = self.expr(expr)?;
        if source.kind() != Kind::Ref {
            return Err(error(at, "instanceof requires a reference"));
        }
        // Evaluate once. A separate slot avoids claiming the narrowed
        // type for the source on paths where instanceof was false.
        let temp = self.temp(&source, at)?;
        self.code.store(Kind::Ref, temp);
        let miss = if sense { self.code.label() } else { target };
        let base = self.locals.len();
        let assigned = self.assigned();
        match pattern {
            j::Pattern::TypePattern(p) => {
                self.test_pattern(&source, temp, p, miss)?;
            }
            j::Pattern::RecordPattern(p) => {
                self.test_record(&source, temp, p, miss)?;
            }
            _ => return Err(feature(at)),
        }
        let bindings = if sense {
            self.code.goto(target);
            self.code.bind(miss);
            self.locals.split_off(base)
        } else {
            Vec::new()
        };
        Ok(Guard {
            constant: None,
            assigned,
            bindings,
        })
    }

    /// A failed test branches with the original locals. On success the
    /// typed binding is available to the guard and the matching branch.
    pub(super) fn test_pattern(
        &mut self,
        source: &Ty,
        temp: u16,
        pattern: j::TypePattern<'s>,
        miss: Label,
    ) -> Result<Ty> {
        let at = pattern.syntax();
        let syntax = j::Type::cast(pattern.r#type().at(at)?.syntax()).at(at)?;
        let ty = self
            .symbols
            .ty(self.class.unit, syntax)?
            .array(dimensions(pattern.dimensions()), at)?;
        let name =
            verification_type(&ty).ok_or_else(|| unsupported(at, "primitive type pattern"))?;
        self.check_type_test(source, &ty, at)?;
        self.code.load(Kind::Ref, temp);
        self.code.instance_of(&name);
        self.code.jump(Condition::Eq, miss);
        let id = self.class.unit.text(pattern.name().at(at)?);
        let is_final = self.local_modifiers(pattern.modifiers())?;
        if id != "_" {
            let slot = self.declare(id, ty.clone(), is_final, true, at)?;
            self.code.load(Kind::Ref, temp);
            self.code.checkcast(&name);
            self.code.store(Kind::Ref, slot);
        }
        Ok(ty)
    }

    pub(super) fn guard_condition(&mut self, expr: j::Expression<'s>, miss: Label) -> Result<()> {
        // Slots allocated before the guard include the case pattern, but
        // exclude bindings introduced inside the guard itself (§6.5.6.1).
        let outer = self.guard_start.replace(self.next_slot);
        let result = self.condition(expr, false, miss);
        self.guard_start = outer;
        result.map(drop)
    }
}

const ASSERTIONS_DISABLED: &str = "$assertionsDisabled";

/// The default value enables assertions during recursive initialization
/// (JLS §14.10). The first active use fixes the flag for this class.
pub(super) fn assertion_flag(out: &mut jolt_classfile::Class, host: &str, holder: &str) -> Code {
    out.field(
        access::STATIC | access::FINAL | access::SYNTHETIC,
        ASSERTIONS_DISABLED,
        "Z",
        None,
    );
    let mut code = Code::new();
    code.class_literal(host);
    code.invoke(
        Invoke::Virtual,
        "java/lang/Class",
        "desiredAssertionStatus",
        "()Z",
    );
    let enabled = code.label();
    let join = code.label();
    code.jump(Condition::Ne, enabled);
    code.int(1);
    code.goto(join);
    code.bind(enabled);
    code.int(0);
    code.bind(join);
    code.field(Field::PutStatic, holder, ASSERTIONS_DISABLED, "Z");
    code
}

impl Declaration<'_> {
    pub(super) fn emit_initializer(
        &self,
        out: &mut jolt_classfile::Class,
        initializer: Option<Code>,
        symbols: &mut Symbols<'_>,
    ) -> Result<()> {
        let Some(holder) = self.assertions.get() else {
            if let Some(body) = initializer {
                out.method(access::STATIC, "<clinit>", "()V", Some(body));
            }
            return Ok(());
        };
        let host = symbols.nest_host(&self.name);
        let mut code = if self.header.flags & access::INTERFACE == 0 {
            if symbols.source[holder]
                .fields
                .iter()
                .any(|f| f.name == ASSERTIONS_DISABLED && f.descriptor == "Z")
            {
                return Err(error(
                    self.header.node,
                    "field conflicts with generated assertion flag",
                ));
            }
            assertion_flag(out, host, holder)
        } else {
            // Force initialization of the holder before any user code.
            let mut code = Code::new();
            code.field(Field::GetStatic, holder, ASSERTIONS_DISABLED, "Z");
            code.emit(Op::Pop);
            code
        };
        if let Some(init) = initializer {
            code.append(init);
        } else {
            code.return_value(Kind::Void);
        }
        out.method(access::STATIC, "<clinit>", "()V", Some(code));
        Ok(())
    }
}
