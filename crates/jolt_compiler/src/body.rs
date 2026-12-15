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
// Modified for Jolt on 2026-12-13. Rust port of OpenJDK javac 25.0.3.
// See licenses/openjdk for source files and additional notices.

//! Statement lowering and local-variable flow. A statement's result says
//! whether control can fall through to the following instruction.
use crate::{
    Node, Required, Result,
    capture::Finality,
    control::{Control, intersect},
    declarations::{Declaration, Finals, Implementation, Initializer, Method},
    diagnostic::{AssignmentIssue, Conversion, variable_position},
    error, feature, item,
    symbols::{Phase, Symbols, dimensions},
    types::Ty,
    unsupported,
};
use jolt_classfile::{Code, Condition, Field, Invoke, Kind, Label, Op, PatternScope, access};
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, SyntaxToken, TextSize};

/// Javac records the token that introduced an expression tree. Lower
/// reuses this position for implicit calls. Gen and diagnostics share it.
pub(super) fn expression_pos(expr: j::Expression<'_>) -> jolt_syntax::TextSize {
    use j::{Expression as E, MethodInvocationFormSyntax as Call};
    let position = match expr {
        E::ArrayAccessExpression(a) => a.open_bracket(),
        E::PostfixExpression(p) => p.operator(),
        E::BinaryExpression(b) => b.operator(),
        E::ConditionalExpression(c) => c.question(),
        E::AssignmentExpression(a) => a.operator(),
        E::InstanceofExpression(i) => i.instanceof_keyword(),
        E::FieldAccessExpression(f) => f.dot(),
        E::MethodInvocationExpression(m) => m
            .form()
            .and_then(|call| match call {
                Call::QualifiedMethodInvocation(q) => q.arguments(),
                Call::UnqualifiedMethodInvocation(u) => u.arguments(),
                Call::Bogus(_) => None,
            })
            .and_then(j::ArgumentList::open_paren),
        _ => None,
    };
    position.map_or_else(
        || expr.syntax().text_range().start(),
        |token| token.text_range().start(),
    )
}

/// `TransPatterns` forwards bindings to the outermost expression or
/// statement. A nested body owns its bindings. Record destructuring
/// separately allocates the component slots.
fn hoisted_patterns(expr: j::Expression<'_>) -> impl Iterator<Item = j::Pattern<'_>> {
    let mut stack = vec![expr.syntax()];
    std::iter::from_fn(move || {
        while let Some(node) = stack.pop() {
            if let Some(pattern) = j::Pattern::cast(node) {
                return Some(pattern);
            }
            if j::LambdaExpression::cast(node).is_none()
                && j::ClassBody::cast(node).is_none()
                && j::SwitchBlock::cast(node).is_none()
            {
                stack.extend(
                    node.children()
                        .rev()
                        .filter_map(jolt_syntax::SyntaxElement::as_node),
                );
            }
        }
        None
    })
}

/// `Attr.visitIf` preserves a binding if exactly its own branch completes
/// normally. For an else-if ladder, the false branch can complete if
/// any later arm can. Only the last completing then-arm can preserve
/// its true bindings. This records both facts in one left-to-right pass.
#[derive(Default)]
struct PreservedBindings {
    when_false: Vec<u16>,
    when_true: Vec<u16>,
    before_last_then: usize,
}

impl PreservedBindings {
    fn branch(&mut self, falls: bool, yes: &[Local<'_>], no: &[Local<'_>]) {
        if falls {
            self.before_last_then = self.when_false.len();
            self.when_true.clear();
            self.when_true.extend(yes.iter().flat_map(Local::slots));
        } else {
            self.when_false.extend(no.iter().flat_map(Local::slots));
        }
    }

    /// `TransPatterns.visitBlock` prepends the preserved declarations
    /// outside the synthetic block for the other bindings. An inner
    /// if's slot can outlive its name. Keep the declaration order
    /// within both groups, including two-slot record components.
    fn prepend(
        mut self,
        reserved: std::ops::Range<u16>,
        else_falls: bool,
        code: &mut Code,
        visible: &mut [Local<'_>],
    ) -> u16 {
        if !else_falls {
            self.when_false.truncate(self.before_last_then);
            self.when_false.extend(self.when_true);
        }
        if reserved.is_empty() || (self.when_false.is_empty() && visible.is_empty()) {
            return reserved.start;
        }
        // Mark the preserved slots, then assign the two contiguous
        // ranges in declaration order. Wide locals move as a unit.
        let mut order = vec![0; reserved.len()];
        for slot in self
            .when_false
            .into_iter()
            .chain(visible.iter().flat_map(Local::slots))
        {
            if reserved.contains(&slot) {
                order[usize::from(slot - reserved.start)] = 1;
            }
        }
        let mut kept = reserved.start;
        let mut temporary = kept + order.iter().sum::<u16>();
        for slot in &mut order {
            let next = if *slot == 1 {
                &mut kept
            } else {
                &mut temporary
            };
            *slot = *next;
            *next += 1;
        }
        if order.iter().copied().ne(reserved.clone()) {
            code.remap_locals(reserved.start, &order);
            for local in visible {
                if reserved.contains(&local.slot) {
                    local.slot = order[usize::from(local.slot - reserved.start)];
                }
            }
        }
        kept
    }
}

/// `AliveAnalyzer` continues checking after an unreachable statement.
/// Recovery admits the next statement without establishing a normal
/// exit for a method or switch expression.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Liveness {
    Alive,
    Dead,
    Recovery,
}

impl Liveness {
    pub(super) fn completes(self) -> bool {
        self != Self::Dead
    }

    pub(super) fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::Alive, _) | (_, Self::Alive) => Self::Alive,
            (Self::Dead, Self::Dead) => Self::Dead,
            _ => Self::Recovery,
        }
    }
}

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

    /// AssignAnalyzer.checkInit adds the variable to inits after a
    /// failed read. Keep its definite unassignment bit intact.
    pub(super) fn recover_read(&mut self) {
        *self = if self.is_unassigned() {
            Self::Vacuous
        } else {
            Self::Always
        };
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

impl<'a> ConditionalContext<'a> {
    fn target(self) -> Option<&'a Ty> {
        match self {
            Self::Standalone => None,
            Self::Assignment(ty) => Some(ty),
            Self::Argument(ty) => ty,
        }
    }
}

/// The current value of a type test. An expression on the stack can have
/// a different erased type from its source type, e.g. `List<String>.get`.
pub(super) enum PatternValue {
    Slot(u16),
    Captured(usize),
    Stack(Option<Ty>),
}

#[derive(Clone, Copy)]
enum PatternUse {
    Value,
    Branch(bool),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LocalRole {
    Ordinary,
    Parameter,
    Pattern { start: TextSize, instanceof: bool },
    Inferring(TextSize),
}

/// Check.checkUnique distinguishes two bindings of one expression
/// from shadowing a binding that flowed out into an enclosing statement.
/// Only walk the syntax on a name collision.
fn binding_clash(previous: LocalRole, at: Node<'_>) -> bool {
    let LocalRole::Pattern { start, .. } = previous else {
        return false;
    };
    if j::TypePattern::cast(at).is_none() {
        return false;
    }
    for scope in std::iter::successors(at.parent(), |n| n.parent()) {
        if j::ComponentPatternList::cast(scope).is_some() {
            return scope.text_range().start() <= start;
        }
        if scope.text_range().start() <= start {
            return j::Expression::cast(scope).is_some() || j::SwitchLabel::cast(scope).is_some();
        }
        if j::Statement::cast(scope).is_some() || j::LambdaExpression::cast(scope).is_some() {
            break;
        }
    }
    false
}

fn match_binding(offset: TextSize) -> crate::Error {
    crate::Error {
        offset,
        kind: crate::DiagnosticKind::Error,
        message: "duplicate match binding".into(),
        detail: Some(Box::new(crate::diagnostic::Detail::MatchBinding)),
    }
}

pub(super) struct Local<'s> {
    pub name: &'s str,
    /// First free JVM slot at declaration. A constant consumes no slot.
    pub slot: u16,
    pub ty: Ty,
    pub assigned: Assignment,
    pub is_final: bool,
    pub(super) blank: bool,
    pub(super) role: LocalRole,
    pub(super) finality: Finality,
    pub constant: Option<jolt_classpath::Constant>,
}

impl<'s> Local<'s> {
    fn slots(&self) -> std::ops::Range<u16> {
        self.slot..self.slot + 1 + u16::from(self.ty.wide())
    }

    fn new(name: &'s str, ty: Ty, slot: u16, is_final: bool, assigned: bool) -> Self {
        Self {
            name,
            slot,
            ty,
            is_final,
            blank: !assigned,
            role: LocalRole::Ordinary,
            finality: Finality::Unchanged,
            assigned: if assigned {
                Assignment::Always
            } else {
                Assignment::Never
            },
            constant: None,
        }
    }

    pub(super) fn check_inferred(&self) -> Result<()> {
        if let LocalRole::Inferring(offset) = self.role {
            return Err(inference_error(self.name, offset, "self.ref"));
        }
        Ok(())
    }

    pub(super) fn read(&self, at: Node<'_>) -> Result<()> {
        self.check_inferred()?;
        if !self.assigned.is_assigned() {
            return Err(AssignmentIssue::Uninitialized.error(self.name, variable_position(at)));
        }
        Ok(())
    }
}

fn inference_error(name: &str, offset: TextSize, reason: &'static str) -> crate::Error {
    let message = match reason {
        "self.ref" => format!("cannot infer type of self-referencing variable {name}"),
        "cant.infer.null" => format!("cannot infer type of {name} from null"),
        _ => format!("cannot infer type of {name} from a void expression"),
    };
    crate::Error {
        offset,
        kind: crate::DiagnosticKind::Error,
        message,
        detail: Some(Box::new(crate::diagnostic::Detail::LocalInference {
            name: name.into(),
            reason,
        })),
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
    /// InferenceContext.cachedCapture. One wildcard use has the same
    /// identity during applicability and checking of that expression.
    pub(super) argument_captures: std::collections::HashMap<jolt_syntax::NodeId, (Ty, Ty)>,
    pub(super) control: Control<'s>,
    pub(super) finals: Finals,
    pub(super) lambda_context: Option<LambdaContext<'b, 's>>,
    pub(super) next_slot: u16,
    pub(super) guard_start: Option<u16>,
    pattern_position: Option<jolt_syntax::TextSize>,
    pub(super) prologue_handler: Option<Label>,
    /// `TransPatterns` hoists storage, but names still enter scope only
    /// on the matching edge. Key by declaration, since arms may reuse names.
    pub(super) pattern_slots: std::collections::HashMap<jolt_syntax::NodeId, u16>,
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
            argument_captures: std::collections::HashMap::new(),
            control: Control::default(),
            finals: Finals::new(class, method),
            lambda_context,
            code: Code::new(),
            next_slot: u16::from(method.member.access & access::STATIC == 0),
            guard_start: None,
            pattern_position: None,
            prologue_handler: None,
            pattern_slots: std::collections::HashMap::new(),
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
                if let crate::lambda::Capture::Local(index) = capture.source {
                    let outer = &context.enclosing[index];
                    let local = b.locals.last_mut().at(method.node)?;
                    local.assigned = outer.assigned;
                    if let LocalRole::Inferring(_) = outer.role {
                        local.role = outer.role;
                    }
                    if let Finality::Captured(id) | Finality::Shared(id) = outer.finality {
                        local.finality = Finality::Captured(id);
                    }
                }
            }
        }
        for (token, ty, is_final) in &method.params {
            b.declare(*token, ty.clone(), *is_final, true, method.node)?;
        }
        // A constant variable is a lexical binding, never a parameter of
        // the synthetic method. Keep the JVM parameters contiguous.
        if let Some(context) = lambda_context {
            for &index in context.constants {
                let outer = &context.enclosing[index];
                let mut local = Local::new(outer.name, outer.ty.clone(), b.next_slot, true, true);
                local.constant.clone_from(&outer.constant);
                b.locals.push(local);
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
            Implementation::Block(body) => b.block_flow(body, Liveness::Alive)? == Liveness::Alive,
            Implementation::Lambda(expr) => b.lambda_body(expr)?,
            Implementation::Abstract => return Ok((None, inferred)),
            Implementation::Anonymous => {
                b.constructor_line(None);
                crate::anonymous::constructor(&mut b)?;
                true
            }
            Implementation::Enum => return Ok((Some(crate::enums::compile(&mut b)?), inferred)),
            Implementation::Record => {
                crate::records::compile(&mut b)?;
                return Ok((Some(b.code), inferred));
            }
        };
        if matches!(
            method.body,
            Implementation::Block(_) | Implementation::Lambda(_)
        ) {
            b.finish_patterns(PatternScope::default(), falls)?;
        }
        b.error_uncaught()?;
        if falls {
            b.implicit_return()?;
        }
        Ok((Some(b.code), b.control.lambda))
    }

    fn implicit_return(&mut self) -> Result<()> {
        let end = self.end_position();
        if self.method.ret != Ty::Void {
            let mut failure = error(self.method.node, "missing return statement")
                .with_detail(crate::diagnostic::Detail::MissingReturn);
            if let Some(offset) = end {
                failure.offset = offset;
            }
            return Err(failure);
        }
        self.check_finals(None, end);
        // Lower may synthesize fields in subsequent methods. Gen
        // normalizes a generated constructor only after all of them.
        if !self.method.body.generated_constructor() {
            if let Some(offset) = end {
                self.line_at(offset);
            }
            self.code.return_value(Kind::Void);
        }
        Ok(())
    }

    /// An implicit constructor reports each missing field at its declaration.
    /// Written constructors report their normal and explicit return exits.
    pub(super) fn check_finals(
        &mut self,
        assigned: Option<&[Assignment]>,
        exit: Option<jolt_syntax::TextSize>,
    ) {
        let generated = self.method.body.generated_constructor();
        // Flow checks pending returns after the normal completion edge.
        let pending = assigned.is_some();
        let assigned = assigned.unwrap_or(&self.finals.assigned);
        for (name, state) in self.finals.names.iter().zip(assigned) {
            if state.is_assigned() {
                continue;
            }
            let offset = if generated || matches!(self.method.body, Implementation::StaticInit) {
                self.class.field_sites[name.as_str()].0.text_range().start()
            } else {
                exit.unwrap_or_else(|| self.method.node.text_range().start())
            };
            let issue = if generated {
                AssignmentIssue::DefaultConstructor
            } else {
                AssignmentIssue::Uninitialized
            };
            let order = if pending {
                self.method.node.text_range().end()
            } else {
                offset
            };
            self.symbols.log.at(
                self.class.unit.source,
                issue.ordered_error(name, offset, order),
            );
        }
    }

    /// Gen.genMethod uses TreeInfo.endPos for an implicit return.
    /// Source blocks end at their closing brace. Gen.normalizeDefs
    /// builds the static initializer from its last statement and wraps
    /// `super()` and the instance initializers in a synthetic block.
    fn end_position(&self) -> Option<jolt_syntax::TextSize> {
        let initializers = &self.class.initializers;
        let close = match self.method.body {
            Implementation::Block(block) => block.close_brace(),
            Implementation::Constructor(Some(block)) => block.close_brace(),
            Implementation::Lambda(expr) => match expr.body()? {
                j::LambdaBodySyntax::Block(block) => block.close_brace(),
                _ => None,
            },
            Implementation::StaticInit => {
                return initializers.iter().rev().find_map(|init| match init {
                    Initializer::Block(block, true) => {
                        block.close_brace().map(|t| t.text_range().start())
                    }
                    Initializer::Field {
                        position,
                        is_static: true,
                        ..
                    } => Some(*position),
                    _ => None,
                });
            }
            _ => None,
        };
        close.map(|token| token.text_range().start())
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
        self.reserve_slot(ty.wide(), at)
    }

    pub(super) fn reserve_slot(&mut self, wide: bool, at: Node<'_>) -> Result<u16> {
        let slot = self.next_slot;
        self.next_slot = slot
            .checked_add(1 + u16::from(wide))
            .ok_or_else(|| error(at, "too many local variables"))?;
        self.code.reserve_locals(self.next_slot);
        Ok(slot)
    }

    /// Gen saves Code.nextreg on entry to a scope. Retiring the whole
    /// segment also releases scratch slots with no source-level binding.
    pub(super) fn end_scopes(&mut self, first: u16) {
        self.end_scope_ranges(first, true);
    }

    pub(super) fn end_scope_ranges(&mut self, first: u16, initialized: bool) {
        self.code.end_locals(first..self.next_slot, initialized);
        self.next_slot = first;
    }

    pub(super) fn declare(
        &mut self,
        token: SyntaxToken<'s>,
        ty: Ty,
        is_final: bool,
        assigned: bool,
        at: Node<'_>,
    ) -> Result<u16> {
        let name = self.check_local_name(token);
        self.bind_local(name, ty, is_final, assigned, at)
    }

    pub(super) fn check_local_name(&mut self, token: SyntaxToken<'s>) -> &'s str {
        let name = self.class.unit.text(token);
        // Lambdas share the enclosing method's local namespace (§6.4).
        // This includes unused variables with no runtime capture. Entering
        // a class body starts a new chain, even inside a lambda.
        if name == "_" {
            return name;
        }
        let previous = self.locals.iter().rev().find(|l| l.name == name);
        if previous.is_some_and(|l| binding_clash(l.role, token.parent())) {
            self.symbols.log.at(
                self.class.unit.source,
                match_binding(token.text_range().start()),
            );
        } else if previous.is_some()
            || std::iter::successors(self.lambda_context.as_ref(), |scope| scope.parent)
                .any(|scope| scope.enclosing.iter().any(|l| l.name == name))
        {
            let (location, initializer) =
                crate::diagnostic::symbol::local_owner(self.class, token.parent(), self.symbols);
            // Keep the new binding in scope for recovery. Later uses refer
            // to its type, including when it shadows a formal parameter.
            self.symbols.log.at(
                self.class.unit.source,
                crate::Error {
                    offset: token.text_range().start(),
                    kind: crate::DiagnosticKind::Error,
                    message: format!("duplicate local variable {name}"),
                    detail: Some(Box::new(crate::unique::local(
                        "variable",
                        name,
                        location,
                        initializer,
                    ))),
                },
            );
        }
        name
    }

    fn bind_local(
        &mut self,
        name: &'s str,
        ty: Ty,
        is_final: bool,
        assigned: bool,
        at: Node<'_>,
    ) -> Result<u16> {
        let slot = if !self.pattern_slots.is_empty()
            && let Some(slot) = self.pattern_slots.remove(&at.id())
        {
            slot
        } else {
            self.temp(&ty, at)?
        };
        if let Some(name) = verification_type(&ty) {
            self.code.reference_local(slot, name);
        }
        let mut local = Local::new(name, ty, slot, is_final, assigned);
        if at == self.method.node || j::CatchClause::cast(at).is_some() {
            local.role = LocalRole::Parameter;
        } else if j::TypePattern::cast(at).is_some() {
            local.role = LocalRole::Pattern {
                start: at.text_range().start(),
                instanceof: false,
            };
        }
        self.locals.push(local);
        Ok(slot)
    }

    /// Gen.visitVarDef omits storage for a constant variable (§4.12.4).
    /// Enter the name while probing its initializer so a field with the
    /// same name cannot turn an illegal self-reference into a constant.
    fn constant_local(
        &mut self,
        token: SyntaxToken<'s>,
        declared: Option<&Ty>,
        expr: j::Expression<'s>,
    ) -> Result<bool> {
        let name = self.class.unit.text(token);
        self.locals
            .push(Local::new(name, Ty::Null, self.next_slot, true, true));
        let value = crate::constants::expression(self, expr)?;
        self.locals.pop();
        let Some((ty, value)) = value else {
            return Ok(false);
        };
        let (ty, value) = if let Some(target) = declared {
            let Some(value) = crate::constants::assigned((ty, value), target) else {
                return Ok(false);
            };
            (target.clone(), value)
        } else {
            (ty, value)
        };
        // An unused string never enters the constant pool. Gen still
        // checks the length in UTF-16 units at the declaration.
        let limit = usize::from(u16::MAX);
        if match &value {
            jolt_classpath::Constant::String(s) => {
                s.len() >= limit && s.encode_utf16().count() >= limit
            }
            jolt_classpath::Constant::Utf16(s) => s.len() >= limit,
            _ => false,
        } {
            return Err(error(expr.syntax(), "constant string too long")
                .with_detail(crate::diagnostic::Detail::StringLimit));
        }
        self.check_local_name(token);
        let mut local = Local::new(name, ty, self.next_slot, true, true);
        local.constant = Some(value);
        self.locals.push(local);
        Ok(true)
    }

    /// The scope of a `var` starts in its own initializer (§6.3). Enter
    /// an unreadable, unwritable binding before attributing the expression
    /// so a same-named field or enclosing capture cannot supply its type.
    pub(super) fn inferred_local(
        &mut self,
        token: SyntaxToken<'s>,
        expr: j::Expression<'s>,
        is_final: bool,
        at: Node<'_>,
    ) -> Result<(Ty, u16)> {
        let name = self.check_local_name(token);
        // The null type cannot be the inferred type of a local. Reserve
        // its name only until the initializer determines the slot width.
        let slot = self.next_slot;
        let offset = token.text_range().start();
        let mut pending = Local::new(name, Ty::Null, slot, true, true);
        pending.role = LocalRole::Inferring(offset);
        self.locals.push(pending);
        let (ty, mut init) = self.fragment(expr)?;
        match ty {
            Ty::Void => return Err(inference_error(name, offset, "cant.infer.void")),
            Ty::Null => return Err(inference_error(name, offset, "cant.infer.null")),
            _ => {}
        }
        let ty = self.symbols.upward(ty, at)?;
        // Gen.visitVarDef allocates the variable before evaluating the
        // initializer. Move any pattern bindings above its inferred width.
        init.insert_local(slot, 1 + u16::from(ty.wide()))
            .map_err(|_| error(at, "too many local variables"))?;
        self.code.append(init);
        self.locals.pop();
        let slot = self.bind_local(name, ty.clone(), is_final, true, at)?;
        Ok((ty, slot))
    }

    // MemberEnter gives the generated constructor the class position.
    // Attr inserts implicit super() at the start of a written body.
    pub(super) fn constructor_line(&mut self, block: Option<j::ConstructorBody<'s>>) {
        if let Some(block) = block {
            self.line(block.syntax());
        } else {
            self.line_at(self.class.generated_constructor_position());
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
        self.reserve_captures()?;
        if let Some(invocation) = invocation {
            self.before_super = true;
            let mut live = Liveness::Alive;
            while let Some(j::ConstructorBodyEntry::BlockStatement(stmt)) = entries.peek().copied()
            {
                entries.next();
                live = self.block_statement(stmt, live)?;
            }
            if live == Liveness::Dead {
                self.unreachable(invocation.syntax());
                self.impossible();
            }
        }
        if !delegates && (self.class.is_inner || !self.class.captures.is_empty()) {
            self.constructor_line(block);
            self.initialize_captures();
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
        if delegates {
            self.delegate_finals(args, invocation_site);
        } else {
            self.initialize(false)?;
        }
        self.constructor_epilogue(entries)
    }

    fn constructor_epilogue(
        &mut self,
        entries: impl Iterator<Item = j::ConstructorBodyEntry<'s>>,
    ) -> Result<bool> {
        let patterns = self.code.pattern_scope();
        let mut live = Liveness::Alive;
        for e in entries {
            let j::ConstructorBodyEntry::BlockStatement(stmt) = e else {
                return Err(feature(e.syntax()));
            };
            live = self.block_statement(stmt, live)?;
        }
        self.finish_patterns(patterns, live.completes())?;
        if let Some(handler) = self.prologue_handler
            && let Some(line) = self
                .pattern_position
                .and_then(|p| self.class.unit.lexical.line(p))
        {
            self.code.prologue_handler_line(handler, line);
        }
        Ok(live.completes())
    }

    /// Flow.visitApply assigns every blank final at this(...) after
    /// scanning its arguments and the constructor prologue.
    fn delegate_finals(&mut self, args: Option<j::ArgumentList<'_>>, at: Node<'_>) {
        let offset = args
            .and_then(j::ArgumentList::open_paren)
            .map_or_else(|| at.text_range().start(), |t| t.text_range().start());
        for (name, state) in self.finals.names.iter().zip(&mut self.finals.assigned) {
            if !state.is_unassigned() {
                self.symbols.log.at(
                    self.class.unit.source,
                    AssignmentIssue::Reassigned.error(name, offset),
                );
            }
            *state = Assignment::Always;
        }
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
                    position,
                    ty,
                    is_static,
                } if *is_static == static_init => {
                    self.line_at(*position);
                    if !static_init {
                        self.code.load(Kind::Ref, 0);
                    }
                    if let Err(failure) = self.initializer(*value, ty) {
                        self.check_value(Err(failure))?;
                        continue;
                    }
                    let op = if static_init {
                        Field::PutStatic
                    } else {
                        Field::PutField
                    };
                    self.code
                        .field(op, &self.class.name, name, &ty.descriptor());
                }
                Initializer::Block(block, is_static) if *is_static == static_init => {
                    if !self.try_body(*block, Liveness::Alive)?.completes() {
                        return Err(error(
                            block.syntax(),
                            "initializer cannot complete normally",
                        ));
                    }
                }
                _ => continue,
            }
            self.error_uncaught()?;
        }
        self.locals = params;
        self.initializing = None;
        Ok(())
    }

    pub(super) fn block(&mut self, block: j::Block<'s>) -> Result<bool> {
        Ok(self.block_flow(block, Liveness::Alive)?.completes())
    }

    /// `TransPatterns` attaches a handler to the try body and each
    /// initializer block. Ordinary blocks, catches and finally clauses
    /// contribute their accessor calls to the enclosing handler.
    pub(super) fn try_body(&mut self, block: j::Block<'s>, live: Liveness) -> Result<Liveness> {
        let scope = self.code.pattern_scope();
        let completion = self.block_flow(block, live)?;
        self.finish_patterns(scope, completion.completes())?;
        Ok(completion)
    }

    pub(super) fn invoke_component(&mut self, owner: &str, name: &str, desc: &str, at: Node<'s>) {
        self.line(at);
        self.pattern_position(at.text_range().start());
        self.code.invoke_component(owner, name, desc);
    }

    /// `TransPatterns.preparePatternMatchingCatchIfNeeded` uses the
    /// maker's position when translation of the block ends.
    pub(super) fn pattern_position(&mut self, offset: jolt_syntax::TextSize) {
        self.pattern_position = Some(offset);
    }

    pub(super) fn finish_patterns(
        &mut self,
        scope: PatternScope,
        falls: bool,
    ) -> Result<Option<Label>> {
        let Some(position) = self.pattern_position else {
            return Ok(None);
        };
        let Some((handler, done)) = self.code.gen_pattern_catch(scope, falls) else {
            return Ok(None);
        };
        let cause = self.temp(&Ty::Null, self.method.node)?;
        self.line_at(position);
        self.code.store(Kind::Ref, cause);
        self.code.new_object("java/lang/MatchException");
        self.code.emit(Op::Dup);
        self.code.load(Kind::Ref, cause);
        self.code.invoke(
            Invoke::Virtual,
            "java/lang/Throwable",
            "toString",
            "()Ljava/lang/String;",
        );
        self.code.load(Kind::Ref, cause);
        self.code.invoke(
            Invoke::Special,
            "java/lang/MatchException",
            "<init>",
            "(Ljava/lang/String;Ljava/lang/Throwable;)V",
        );
        self.code.emit(Op::AThrow);
        self.end_scopes(cause);
        self.code.bind(done);
        Ok(Some(handler))
    }

    pub(super) fn block_flow(
        &mut self,
        block: j::Block<'s>,
        mut live: Liveness,
    ) -> Result<Liveness> {
        let start = self.locals.len();
        let first = self.next_slot;
        for s in block
            .statements()
            .into_iter()
            .flat_map(j::BlockStatementList::elements)
            .filter_map(item)
        {
            live = self.block_statement(s, live)?;
        }
        // Top-level locals also cover an implicit return emitted by compile().
        if !block
            .syntax()
            .parent()
            .is_some_and(|n| n.id() == self.method.node.id())
        {
            // Gen.internalVisitBlock sets the closing brace position.
            // Code.endScope commits it only when an initialized local
            // has a range to close. The next statement may replace it.
            if live.completes()
                && self.locals[start..]
                    .iter()
                    .any(|l| l.constant.is_none() && l.assigned == Assignment::Always)
                && let Some(close) = block.close_brace()
            {
                self.line_at(close.text_range().start());
            }
            self.end_scopes(first);
        }
        self.locals.truncate(start);
        Ok(live)
    }

    fn unreachable(&mut self, at: Node<'s>) {
        use j::LocalTypeDeclaration as T;
        let mut failure =
            error(at, "unreachable statement").with_detail(crate::diagnostic::Detail::Unreachable);
        // JCVariableDecl.pos is the name of the first declarator.
        // JCClassDecl.pos is the declaration keyword after modifiers.
        let token = if let Some(d) = j::LocalVariableDeclaration::cast(at) {
            d.declarators()
                .and_then(|list| list.elements().find_map(item))
                .and_then(j::VariableDeclarator::name)
        } else {
            match j::LocalClassOrInterfaceDeclaration::cast(at)
                .and_then(j::LocalClassOrInterfaceDeclaration::declaration)
            {
                Some(T::ClassDeclaration(c)) => c.class_keyword(),
                Some(T::InterfaceDeclaration(c)) => c.interface_keyword(),
                Some(T::RecordDeclaration(c)) => c.record_keyword(),
                Some(T::EnumDeclaration(c)) => c.enum_keyword(),
                _ => None,
            }
        };
        if let Some(token) = token {
            failure.offset = token.text_range().start();
        }
        self.symbols.log.at(self.class.unit.source, failure);
    }

    pub(super) fn block_statement(
        &mut self,
        stmt: j::BlockStatement<'s>,
        mut live: Liveness,
    ) -> Result<Liveness> {
        use j::BlockItem as B;
        let at = stmt.syntax();
        let entry = stmt.item().at(at)?;
        if live == Liveness::Dead {
            self.unreachable(entry.syntax());
            // AliveAnalyzer.scanStat keeps a SKIP dead.
            if matches!(entry, B::EmptyStatement(_)) {
                return Ok(Liveness::Dead);
            }
            self.impossible();
            live = Liveness::Recovery;
        }
        match entry {
            B::LocalVariableDeclaration(decl) => self.local(decl)?,
            B::LocalClassOrInterfaceDeclaration(decl) => {
                self.nested(6, at, |body| body.local_type(decl.declaration().at(at)?))?;
            }
            _ => {
                let statement = j::Statement::cast(entry.syntax()).ok_or_else(|| feature(at))?;
                return self.statement(statement, live);
            }
        }
        Ok(live)
    }

    pub(super) fn line(&mut self, at: Node<'_>) {
        self.line_at(at.text_range().start());
    }

    pub(super) fn line_at(&mut self, offset: jolt_syntax::TextSize) {
        if let Some(n) = self.class.unit.lexical.line(offset) {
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
            let token = v.name().at(at)?;
            if declared.is_none() && v.dimensions().is_some() {
                return Err(error(at, "var cannot have array dimensions"));
            }
            let annotations = self.variable_annotations(
                at,
                decl.modifiers(),
                source,
                v.dimensions(),
                jolt_classfile::TypeTarget::Local(self.next_slot),
            )?;
            let ty = declared
                .clone()
                .map(|base| base.array(dimensions(v.dimensions()), at))
                .transpose()?;
            let expr = v
                .initializer()
                .and_then(j::VariableInitializer::value)
                .and_then(|i| j::Expression::cast(i.syntax()));
            if is_final
                && let Some(expr) = expr
                && self.constant_local(token, ty.as_ref(), expr)?
            {
                // Type uses were checked above. Without a slot there is
                // no local variable range to annotate in the classfile.
                continue;
            }
            self.code.annotate(annotations);
            if v.initializer().is_some() {
                self.line_at(token.text_range().start());
            }
            if let Some(ty) = ty {
                let slot = self.declare(token, ty.clone(), is_final, false, v.syntax())?;
                if let Some(value) = v.initializer() {
                    self.locals.last_mut().at(at)?.blank = false;
                    let init = self.initializer(value, &ty);
                    self.check_value(init)?;
                    self.code.store(ty.kind(), slot);
                    self.locals.last_mut().at(at)?.assigned = Assignment::Always;
                }
            } else {
                let expr = expr.ok_or_else(|| error(at, "var needs an initializer"))?;
                let depth = self.control.switch_depth();
                let base = self.locals.len();
                match self.inferred_local(token, expr, is_final, v.syntax()) {
                    Ok((ty, slot)) => self.code.store(ty.kind(), slot),
                    Err(failure)
                        if failure.offset == token.text_range().start()
                            && matches!(
                                failure.detail.as_deref(),
                                Some(crate::diagnostic::Detail::LocalInference { .. })
                            )
                            && depth == self.control.switch_depth() =>
                    {
                        // The discarded initializer fragment can leave pattern
                        // bindings. Keep just the unreadable name so subsequent
                        // uses cannot resolve a field with the same spelling.
                        self.locals.truncate(base + 1);
                        self.symbols.log.at(self.class.unit.source, failure);
                    }
                    Err(failure) => return Err(failure),
                }
            }
        }
        Ok(())
    }

    /// An erroneous value in a known assignment context does not
    /// invalidate the declared type or the enclosing statement. Continue
    /// attribution with that type. The environment cannot reach Gen.
    /// A receiver error is independent of the functional target. Propagate
    /// target-dependent failures back to the enclosing resolution instead.
    pub(super) fn check_value(&mut self, value: Result<()>) -> Result<()> {
        match value {
            Err(e) if self.can_recover(&e) => {
                self.symbols.log.at(self.class.unit.source, e);
                Ok(())
            }
            other => other,
        }
    }

    fn can_recover(&self, failure: &crate::Error) -> bool {
        use crate::diagnostic::Detail;
        if matches!(failure.detail.as_deref(), Some(Detail::Receiver(_))) {
            return true;
        }
        self.lambda_context.is_none()
            && self.symbols.local_types.get(&self.class.name).is_none()
            && matches!(
                failure.detail.as_deref(),
                Some(
                    Detail::MissingVariable { .. }
                        | Detail::MissingMethod(_)
                        | Detail::Ambiguous(..)
                        | Detail::Application(_)
                        | Detail::Access(_)
                        | Detail::Problem(_)
                        | Detail::BinaryOperator { .. }
                        | Detail::FinalVariable { .. }
                )
            )
    }

    pub(super) fn statement(&mut self, s: j::Statement<'s>, live: Liveness) -> Result<Liveness> {
        self.nested(1, s.syntax(), |body| body.lower_statement(s, live))
    }

    fn lower_statement(&mut self, s: j::Statement<'s>, live: Liveness) -> Result<Liveness> {
        use j::Statement as S;
        let at = s.syntax();
        // Gen.internalVisitBlock clears pending statement positions at
        // the end of the block. A trailing empty statement generates no
        // instruction, unlike a standalone empty arm before an else.
        if !(matches!(s, S::Block(_))
            || matches!(s, S::EmptyStatement(_))
                && at.parent().and_then(j::BlockStatement::cast).is_some())
        {
            self.line(at);
        }
        let falls = match s {
            S::Block(b) => return self.block_flow(b, live),
            S::EmptyStatement(_) => return Ok(live),
            S::AssertStatement(a) => {
                self.assert_statement(a)?;
                return Ok(live);
            }
            S::ExpressionStatement(stmt) => {
                let value = self.discard(stmt.expression().at(at)?);
                self.check_value(value)?;
                return Ok(live);
            }
            S::ReturnStatement(r) => self.return_stmt(r),
            S::ThrowStatement(t) => self.throw_stmt(t),
            S::SynchronizedStatement(stmt) => return self.synchronized(stmt, live),
            S::TryStatement(t) => {
                return self.try_stmt(t.body().at(at)?, t.catches(), t.finally(), None, live);
            }
            S::TryWithResourcesStatement(t) => {
                return self.try_stmt(
                    t.body().at(at)?,
                    t.catches(),
                    t.finally(),
                    t.resources(),
                    live,
                );
            }
            S::SwitchStatement(t) => return self.switch_stmt(t),
            S::YieldStatement(y) => self.yield_value(y.expression().at(at)?),
            S::DoStatement(d) => return self.do_loop(d, live),
            S::IfStatement(i) => return self.if_statement(i, live),
            S::WhileStatement(w) => {
                let first = self.next_slot;
                let base = self.locals.len();
                self.line_at(w.open_paren().at(at)?.text_range().start());
                let falls = self.repeat(w.condition(), w.body().at(at)?, None)?;
                self.end_pattern_scope(first, base, true);
                Ok(falls)
            }
            S::ForStatement(f) => {
                let form = match f.form().at(at)? {
                    j::ForStatementForm::BasicForStatement(form) => form,
                    j::ForStatementForm::EnhancedForStatement(form) => {
                        self.enhanced_for(form)?;
                        return Ok(Liveness::Alive);
                    }
                };
                let start = self.locals.len();
                let first = self.next_slot;
                // TransPatterns.visitForLoop places the declarations
                // outside the loop, ahead of even its initializer.
                if let Some(cond) = form.condition() {
                    self.reserve_guard_bindings(cond)?;
                }
                if let Some(init) = form.initializer().and_then(j::ForInitializer::value) {
                    match init {
                        j::ForInitializerValue::LocalVariableDeclaration(d) => {
                            self.local(d)?;
                        }
                        j::ForInitializerValue::StatementExpressionList(l) => {
                            self.expressions(l)?;
                        }
                    }
                }
                let init_end = self.locals.len();
                if let Some(cond) = form.condition() {
                    self.expression_line(cond);
                }
                let falls = self.repeat(
                    form.condition(),
                    form.body().at(at)?,
                    form.update().and_then(j::ForUpdate::expressions),
                )?;
                // A pattern from the condition can stay in scope after
                // the loop. Its storage outlives the initializer.
                self.locals.drain(start..init_end);
                self.end_pattern_scope(first, start, true);
                Ok(falls)
            }
            S::LabeledStatement(l) => return self.labeled(l, live),
            S::BreakStatement(b) => {
                self.branch(false, b.label().map(|t| self.class.unit.text(t)), at)
            }
            S::ContinueStatement(c) => {
                self.branch(true, c.label().map(|t| self.class.unit.text(t)), at)
            }
            S::Bogus(_) => Err(feature(at)),
        }?;
        Ok(if falls {
            Liveness::Alive
        } else {
            Liveness::Dead
        })
    }

    /// JLS §§14.10 and 16.2.8. Disabled assertions evaluate neither
    /// expression. Only the false branch sees the message and throws.
    fn assert_statement(&mut self, statement: j::AssertStatement<'s>) -> Result<()> {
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
        Ok(())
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

    pub(super) fn merge_assignments(&mut self, other: &[Assignment], intersect: bool) {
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

    /// Lower replaces a constant choice only when doing so preserves
    /// every class declaration. Gen visits the discarded condition's
    /// references separately, even if the selected arm is dynamic.
    fn prune_choice(
        &mut self,
        guard: &mut Guard<'_>,
        at: Node<'_>,
        yes: Node<'_>,
        no: Option<Node<'_>>,
    ) -> Option<bool> {
        let test = guard.constant?;
        let dead = if test { no } else { Some(yes) };
        if dead.is_some_and(|arm| !self.class.unit.lexical.no_class_def_in(arm)) {
            return None;
        }
        if !guard.owners.is_empty() && !self.symbols.outer_cache.pruned {
            self.symbols
                .pruned_trees
                .entry(self.class.name.clone())
                .or_default()
                .insert(
                    crate::constants::position(at),
                    std::mem::take(&mut guard.owners),
                );
        }
        Some(test)
    }

    pub(super) fn reserve_guard_bindings(&mut self, expr: j::Expression<'s>) -> Result<()> {
        for pattern in hoisted_patterns(expr) {
            if let j::Pattern::RecordPattern(record) = pattern {
                self.reserve_guard_record(record)?;
                continue;
            }
            let j::Pattern::TypePattern(pattern) = pattern else {
                continue;
            };
            let node = pattern.syntax();
            if self.class.unit.text(pattern.name().at(node)?) != "_" {
                let slot = self.temp(&Ty::Null, node)?;
                self.pattern_slots.insert(node.id(), slot);
            }
        }
        Ok(())
    }

    /// TransPatterns.BasicBindingContext forwards declarations to its
    /// parent up to the enclosing block. All conditions in an else-if
    /// ladder therefore reserve storage before the first arm's locals.
    fn reserve_if_bindings(&mut self, mut branch: j::IfStatement<'s>) -> Result<bool> {
        if !matches!(branch.else_branch(), Some(j::Statement::IfStatement(_))) {
            // A single short-circuit condition can contain a mix of
            // preserved bindings and bindings local to a subexpression.
            let mut guard = branch.condition().at(branch.syntax())?;
            let op = loop {
                guard = match guard {
                    j::Expression::ParenthesizedExpression(p) => p.expression().at(p.syntax())?,
                    j::Expression::UnaryExpression(u) => u.operand().at(u.syntax())?,
                    j::Expression::BinaryExpression(b) => break b.operator().at(b.syntax())?,
                    j::Expression::InstanceofExpression(test) => {
                        return Ok(matches!(
                            test.target(),
                            Some(j::InstanceofTargetSyntax::RecordPattern(_))
                        ));
                    }
                    _ => return Ok(false),
                };
            };
            if !matches!(j::lexical_text(op).as_ref(), "&&" | "||") {
                return Ok(false);
            }
        }
        loop {
            self.reserve_guard_bindings(branch.condition().at(branch.syntax())?)?;
            let Some(j::Statement::IfStatement(next)) = branch.else_branch() else {
                return Ok(false);
            };
            branch = next;
        }
    }

    fn if_statement(&mut self, i: j::IfStatement<'s>, live: Liveness) -> Result<Liveness> {
        let first_slot = self.next_slot;
        let record = self.reserve_if_bindings(i)?;
        let reserved = first_slot..self.next_slot;
        if reserved.len() < 2 && !record {
            return self.if_ladder(i, reserved, false, live);
        }
        // Only the ladder can refer to these slots. Reorder them once
        // the completion of every arm is known, before appending it.
        let region = self.code.region();
        let parent = std::mem::replace(&mut self.code, region);
        let result = self.if_ladder(i, reserved, record, live);
        let ladder = std::mem::replace(&mut self.code, parent);
        self.code.append(ladder);
        result
    }

    fn if_ladder(
        &mut self,
        mut i: j::IfStatement<'s>,
        mut reserved: std::ops::Range<u16>,
        record: bool,
        mut live: Liveness,
    ) -> Result<Liveness> {
        // Like the parser, walk an arbitrarily long else-if ladder without
        // recursion. Every arm that completes flows to the same join.
        let statement = i.syntax();
        let mut preserved = PreservedBindings::default();
        let base = self.locals.len();
        let end = self.code.label();
        let mut joined = None;
        let mut completion = Liveness::Dead;
        let mut bindings = Vec::new();
        let mut scope = base;
        let mut first = true;
        let initialized;
        let enclosing = self.symbols.outer_cache.pruned;
        let otherwise = loop {
            let at = i.syntax();
            let start = self.locals.len();
            let otherwise = self.code.label();
            let mut negative = self.condition(i.condition().at(at)?, false, otherwise)?;
            // The operand determines the component types. Once the
            // test has retired its temporaries only bindings remain.
            if record {
                reserved.end = self.next_slot;
            }
            let positive = i.then_branch().at(at)?;
            let branch = i.else_branch();
            let choice = self.prune_choice(
                &mut negative,
                at,
                positive.syntax(),
                branch.map(AstNode::syntax),
            );
            let then = self.with_pruned_arm(choice == Some(false), |body| {
                body.scoped_statement(positive, live)
            })?;
            completion = completion.or(then);
            let yes = then.completes();
            live = Liveness::Alive;
            if choice == Some(true) {
                self.symbols.outer_cache.pruned = true;
            }
            if !first && !reserved.is_empty() {
                preserved.branch(yes, &self.locals[start..], &negative.bindings);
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
                // Gen.visitIf always branches over the alternative.
                // Even without an else, this jump can become the next
                // break, continue or back edge through Code.branch.
                self.code.goto(end);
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
                Some(other) => {
                    // Resolving the false edge closes the ranges of bindings
                    // introduced only by the preceding true branches.
                    initialized = self.locals.len() > base;
                    break self.statement(other, live)?;
                }
                None => {
                    // Without an else, Code.endScope sees the ranges left
                    // open by the then arm. A binding introduced only on
                    // the false edge has no open range there.
                    initialized = !bindings.is_empty() || self.locals.len() == base;
                    break live;
                }
            }
        };
        self.symbols.outer_cache.pruned = enclosing;
        self.code.bind(end);
        self.locals.truncate(scope);
        let falls = otherwise.completes();
        if let Some(assigned) = &joined {
            self.merge_assignments(assigned, falls);
            if !falls {
                self.locals.extend(bindings);
            }
        }
        if self.locals.len() > base && self.control.breaks_enclosing_label(statement) {
            self.locals.truncate(base);
        }
        if self.pattern_position.is_some() && self.next_slot > reserved.start {
            self.pattern_position(statement.text_range().start());
        }
        let limit = preserved.prepend(reserved, falls, &mut self.code, &mut self.locals[base..]);
        self.end_pattern_scope(limit, base, initialized);
        Ok(completion.or(otherwise))
    }

    /// TransPatterns.decorateStatement wraps a loop or if statement in
    /// a block for non-escaping bindings. Preserved bindings belong to
    /// the enclosing block and remain live after the statement.
    fn end_pattern_scope(&mut self, first: u16, base: usize, initialized: bool) {
        let limit = self.locals[base..]
            .iter()
            .map(|local| local.slots().end)
            .fold(first, u16::max);
        self.end_scope_ranges(limit, initialized);
    }

    fn scoped_statement(
        &mut self,
        statement: j::Statement<'s>,
        live: Liveness,
    ) -> Result<Liveness> {
        let start = self.locals.len();
        let falls = self.statement(statement, live)?;
        self.locals.truncate(start);
        Ok(falls)
    }

    fn begin_loop(&mut self) {
        let count = self.finals.assigned.len() + self.locals.len();
        self.control.loop_writes.push(vec![None; count]);
    }

    pub(super) fn expression_line(&mut self, expr: j::Expression<'_>) {
        self.line_at(expression_pos(expr));
    }

    // Even a loop whose body always returns has a stack-map entry at
    // its header. A back edge is not required (Gen.genLoop).
    fn loop_header(&mut self, top: Label) {
        self.code.bind(top);
        self.code.entry_point();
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
            let name = if let Some(local) = index.checked_sub(self.finals.assigned.len()) {
                if !self.locals[local].is_final {
                    self.locals[local].reassign(&mut self.symbols.capture_flow);
                    continue;
                }
                self.locals[local].name
            } else {
                &self.finals.names[index]
            };
            self.symbols.log.at(
                self.class.unit.source,
                AssignmentIssue::Loop.error(name, offset),
            );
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
        self.loop_header(top);
        let mut live = Liveness::Alive;
        let negative = if let Some(cond) = condition {
            match self.constant_boolean(cond)? {
                Some(false) => {
                    self.unreachable(body.syntax());
                    live = Liveness::Recovery;
                    Some(self.condition(cond, false, exit)?)
                }
                Some(true) => None,
                None => Some(self.condition(cond, false, exit)?),
            }
        } else {
            None
        };
        // Gen.genLoop resolves continues at the update step. Keep that
        // label even when the step is empty so Code.branch can merge
        // the pending chain when it resolves the back edge.
        self.control.enter(exit, Some(next));
        let falls = self.scoped_statement(body, live)?.completes();
        let state = self.leave(body.syntax(), falls)?;
        self.code.bind(next);
        if falls || state.continues.is_some() {
            if let Some(list) = update {
                self.expressions(list)?;
            }
            self.end_loop(Some(&self.assigned()), body.syntax())?;
            self.code.loop_back(top);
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

    fn do_loop(&mut self, stmt: j::DoStatement<'s>, live: Liveness) -> Result<Liveness> {
        let at = stmt.syntax();
        let base = self.locals.len();
        let first = self.next_slot;
        let cond = stmt.condition().at(at)?;
        self.reserve_guard_bindings(cond)?;
        self.begin_loop();
        let top = self.code.label();
        let exit = self.code.label();
        let next = self.code.label();
        self.loop_header(top);
        self.control.enter(exit, Some(next));
        let mut completion = self.scoped_statement(stmt.body().at(at)?, live)?;
        let state = self.leave(at, completion.completes())?;
        self.code.bind(next);
        if state.continues.is_some() {
            completion = Liveness::Alive;
        }
        if completion.completes() {
            self.line_at(stmt.open_paren().at(at)?.text_range().start());
            let constant = self.constant_boolean(cond)?;
            let edge = self.condition(cond, true, top)?;
            self.end_loop(Some(&edge.assigned), at)?;
            if constant == Some(true) {
                completion = Liveness::Dead;
            }
        } else {
            // Gen.genLoop emits no condition after an abrupt body with
            // no continue edge. Attr and Flow still check the expression.
            self.impossible();
            let slots = self.next_slot;
            self.code_fragment(|body| body.condition(cond, true, top))?;
            self.next_slot = slots;
            self.end_loop(None, at)?;
        }
        self.code.bind(exit);
        if let Some(breaks) = state.breaks {
            self.locals.truncate(base);
            self.merge_assignments(&breaks, completion.completes());
            completion = Liveness::Alive;
        }
        self.end_pattern_scope(first, base, true);
        Ok(completion)
    }

    /// Lower builds the synthetic loop at the start of the translated
    /// expression. A cast inserted by `TransTypes` starts at the original
    /// expression's preferred position, e.g. the opening '(' of a call.
    fn iterable_source(&mut self, expr: j::Expression<'s>) -> Result<(Ty, jolt_syntax::TextSize)> {
        let outer = std::mem::take(&mut self.code);
        let value = self.operand(expr, None)?;
        let mut start = expr.syntax().text_range().start();
        if let Some(erased) = &value.erased
            && let Some(name) = self.coercion(&value.ty, &erased.ty, &value.ty, expr.syntax())?
        {
            erased.checkcast(&mut self.code, &name);
            start = expression_pos(expr);
        }
        let code = std::mem::replace(&mut self.code, outer);
        self.line_at(start);
        self.code.append(code);
        Ok((value.ty, start))
    }

    fn enhanced_for(&mut self, stmt: j::EnhancedForStatement<'s>) -> Result<()> {
        let at = stmt.syntax();
        let j::EnhancedForVariableSyntax::EnhancedForVariable(var) = stmt.variable().at(at)? else {
            return Err(feature(at));
        };
        let iterable = stmt.iterable().at(at)?;
        let (source, start) = self.iterable_source(iterable)?;
        // Evaluate the sequence exactly once, before introducing the variable.
        let top = self.code.label();
        let next = self.code.label();
        let exit = self.code.label();
        let sequence = self.next_slot;
        let (element, index) = self.next_element(source, top, exit, start, iterable.syntax())?;
        let ty = match var.r#type().at(at)? {
            j::EnhancedForVariableType::Type(t) => self
                .symbols
                .ty(self.class.unit, t)?
                .array(dimensions(var.dimensions()), at)?,
            j::EnhancedForVariableType::Token(_) if var.dimensions().is_none() => {
                self.symbols.upward(element.clone(), at)?
            }
            j::EnhancedForVariableType::Token(_) => {
                return Err(error(at, "var cannot have array dimensions"));
            }
        };
        if !self.assignment_compatible(&element, &ty, at)? {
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
        let annotations = self.variable_annotations(
            var.syntax(),
            var.modifiers(),
            source,
            var.dimensions(),
            jolt_classfile::TypeTarget::Local(self.next_slot),
        )?;
        self.code.annotate(annotations);
        let kind = ty.kind();
        let slot = self.declare(var.name().at(at)?, ty, is_final, true, at)?;
        self.code.store(kind, slot);
        self.control.enter(exit, Some(next));
        let body = stmt.body().at(at)?;
        let falls = self.scoped_statement(body, Liveness::Alive)?.completes();
        let state = self.leave(at, falls)?;
        // Lower declares the element inside a synthetic block wrapping
        // the body. Its range ends before the step and the back edge.
        self.end_scopes(slot);
        self.locals.pop();
        self.code.bind(next);
        if falls || state.continues.is_some() {
            self.end_loop(Some(&self.assigned()), at)?;
            if let Some(index) = index {
                self.line_at(start);
                self.code.iinc(index, 1);
            } else if let j::Statement::Block(block) = body
                && let Some(close) = block.close_brace()
            {
                self.line_at(close.text_range().start());
            }
            self.code.loop_back(top);
        } else {
            self.end_loop(None, at)?;
        }
        self.code.bind(exit);
        self.end_scopes(sequence);
        self.restore(&before);
        if let Some(breaks) = state.breaks {
            self.merge(&breaks);
        }
        Ok(())
    }

    fn next_element(
        &mut self,
        source: Ty,
        top: jolt_classfile::Label,
        exit: jolt_classfile::Label,
        start: jolt_syntax::TextSize,
        at: Node<'_>,
    ) -> Result<(Ty, Option<u16>)> {
        let sequence = self.temp(&source, at)?;
        if let Ty::Array(component) = source {
            self.code.store(Kind::Ref, sequence);
            // Lower.visitArrayForeachLoop caches both the array and its
            // length before the first condition, even for an empty loop.
            let length = self.temp(&Ty::Int, at)?;
            self.line_at(start);
            self.code.load(Kind::Ref, sequence);
            self.code.emit(Op::ArrayLength);
            self.code.store(Kind::Int, length);
            let index = self.temp(&Ty::Int, at)?;
            self.code.int(0);
            self.code.store(Kind::Int, index);
            self.loop_header(top);
            self.code.load(Kind::Int, index);
            self.code.load(Kind::Int, length);
            self.code.jump(Condition::IntGe, exit);
            self.code.load(Kind::Ref, sequence);
            self.code.load(Kind::Int, index);
            self.code.emit(component.array_ops().0);
            Ok((component.read_type(), Some(index)))
        } else {
            let (source, secondary) = self.iterable_bound(source, at)?;
            // Lower.visitIterableForeachLoop selects iterator() on the
            // erased expression, which may override its return type. Only
            // a secondary bound requires a cast to Iterable itself.
            let owner = if secondary {
                self.code.checkcast("java/lang/Iterable");
                "java/lang/Iterable"
            } else {
                source.class_name().at(at)?
            };
            let member = self
                .symbols
                .method(&self.class.name, owner, "iterator", &[], at)?
                .method
                .member;
            let interface = self.symbols.get(owner, at)?.access & access::INTERFACE != 0;
            self.line_at(start);
            self.code.invoke(
                crate::expression::invocation(member.access, interface),
                owner,
                "iterator",
                &member.descriptor,
            );
            if member.descriptor != "()Ljava/util/Iterator;" {
                self.code
                    .reference_local(sequence, "java/util/Iterator".into());
            }
            self.code.store(Kind::Ref, sequence);
            self.loop_header(top);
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
    fn iterable_bound(&mut self, source: Ty, at: Node<'_>) -> Result<(Ty, bool)> {
        let iterable = Ty::Class("java/lang/Iterable".into());
        if let Some(bounds) = self.symbols.read_bounds(&source) {
            for (index, bound) in bounds.iter().enumerate() {
                if self.symbols.assignable(bound, &iterable, at)? {
                    return Ok((bound.clone(), index != 0));
                }
            }
        } else if let Ty::Variable(name, _) = &source
            && let Some(parameter) = name.declaration(at)
            && let Some((list, _)) = crate::generics::declared_bounds(parameter)?
        {
            for (index, bound) in crate::generics::bounds(list)?.into_iter().enumerate() {
                let ty = self.symbols.ty(self.class.unit, bound)?;
                if self.symbols.assignable(&ty, &iterable, at)? {
                    return Ok((ty, index != 0));
                }
            }
        }
        if source != Ty::Null && self.symbols.assignable(&source, &iterable, at)? {
            Ok((source, false))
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
    owners: Vec<String>,
    pub(super) assigned: Vec<Assignment>,
    bindings: Vec<Local<'s>>,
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
    fn clashes(&self, other: &[Local<'_>]) -> bool {
        if self.bindings.is_empty() || other.is_empty() {
            return false;
        }
        let names = self
            .bindings
            .iter()
            .map(|local| local.name)
            .collect::<hashbrown::HashSet<_>>();
        other.iter().any(|local| names.contains(local.name))
    }

    fn merge_short(&mut self, other: Self) {
        for (flag, incoming) in self.assigned.iter_mut().zip(other.assigned) {
            flag.merge(incoming);
        }
        self.bindings.clear();
    }
}

/// MatchBindingsComputer.finishBindings. A conditional does not
/// introduce names. Each arm can nevertheless introduce bindings that
/// conflict on one outcome (§6.3.1.4). Visit only operators that can
/// propagate bindings. Nested conditionals check their own arms.
fn introduced<'s>(
    unit: &crate::declarations::Unit<'s>,
    expr: j::Expression<'s>,
    outcome: bool,
) -> Result<hashbrown::HashSet<&'s str>> {
    use j::Expression as E;
    let mut names = hashbrown::HashSet::new();
    let mut pending = Vec::new();
    let mut next = Some((expr, outcome));
    while let Some((expr, sense)) = next {
        let at = expr.syntax();
        next = match expr {
            E::ParenthesizedExpression(p) => Some((p.expression().at(at)?, sense)),
            E::UnaryExpression(u) if j::lexical_text(u.operator().at(at)?) == "!" => {
                Some((u.operand().at(at)?, !sense))
            }
            E::BinaryExpression(b)
                if j::lexical_text(b.operator().at(at)?) == if sense { "&&" } else { "||" } =>
            {
                pending.push((b.right().at(at)?, sense));
                Some((b.left().at(at)?, sense))
            }
            E::InstanceofExpression(i) if sense => {
                let target = i.target().at(at)?.syntax();
                if j::Pattern::cast(target).is_some() {
                    for token in target
                        .descendants()
                        .filter_map(|n| j::TypePattern::cast(n.as_node()?)?.name())
                    {
                        let name = unit.text(token);
                        if name != "_" {
                            names.insert(name);
                        }
                    }
                }
                pending.pop()
            }
            _ => pending.pop(),
        };
    }
    Ok(names)
}

impl<'s> Body<'s, '_, '_> {
    /// Besides the in-scope duplicates checked at declaration, compare
    /// bindings on mutually exclusive paths at the operator itself.
    fn conditional_guard(
        &mut self,
        c: j::ConditionalExpression<'s>,
        otherwise: Label,
    ) -> Result<Guard<'s>> {
        let at = c.syntax();
        let positive = self.locals.len();
        let negative = self.condition(c.condition().at(at)?, false, otherwise)?;
        let yes_arm = c.then_expression().at(at)?;
        let no_arm = c.else_expression().at(at)?;
        for outcome in [true, false] {
            let yes = introduced(self.class.unit, yes_arm, outcome)?;
            let no = introduced(self.class.unit, no_arm, outcome)?;
            if !yes.is_disjoint(&no)
                || self.locals[positive..].iter().any(|l| no.contains(l.name))
                || negative.bindings.iter().any(|l| yes.contains(l.name))
            {
                self.symbols.log.at(
                    self.class.unit.source,
                    match_binding(c.question().at(at)?.text_range().start()),
                );
                break;
            }
        }
        Ok(negative)
    }

    fn report_binding_clash(&mut self, binary: j::BinaryExpression<'s>) {
        let offset = expression_pos(j::Expression::BinaryExpression(binary));
        self.symbols
            .log
            .at(self.class.unit.source, match_binding(offset));
    }

    fn follow(&mut self, guard: Guard<'s>) {
        self.restore(&guard.assigned);
        self.locals.extend(guard.bindings);
    }

    /// Numeric choice contexts (§5.6) can preserve a narrow primitive,
    /// including when the other arm is an int constant that fits it.
    fn narrow_choice(
        yes: &Ty,
        yes_item: Option<&crate::constants::Immediate>,
        no: &Ty,
        no_item: Option<&crate::constants::Immediate>,
    ) -> Option<Ty> {
        let a = yes.primitive();
        let b = no.primitive();
        let a = a.as_ref().unwrap_or(yes);
        let b = b.as_ref().unwrap_or(no);
        match (a, b) {
            (Ty::Short, Ty::Byte) | (Ty::Byte, Ty::Short) => Some(Ty::Short),
            (Ty::Int, _) if yes_item?.fits(b) => Some(b.clone()),
            (_, Ty::Int) if no_item?.fits(a) => Some(a.clone()),
            _ => None,
        }
    }

    /// Like an if statement, each arm of ?: sees only the patterns and
    /// definite assignments on its incoming path. Buffer the second arm
    /// until both result types are available for conversion.
    pub(super) fn conditional(
        &mut self,
        c: j::ConditionalExpression<'s>,
        context: ConditionalContext<'_>,
    ) -> Result<(Ty, Phase)> {
        let target = context.target();
        let at = c.syntax();
        // The shared parser can represent an assignment in either arm.
        // Only the middle operand admits an unparenthesized assignment
        // (JLS §15.25). Otherwise the assignment targets the whole conditional.
        let alternative = c.else_expression().at(at)?;
        if matches!(alternative, j::Expression::AssignmentExpression(_)) {
            return Err(error(at, "cannot assign to a conditional expression"));
        }
        let first_slot = self.next_slot;
        let base = self.locals.len();
        let otherwise = self.code.label();
        let done = self.code.label();
        // Only a choice that survives Lower gets Gen.visitConditional's
        // line numbers. Keep the guard separate until its value is known.
        let condition = c.condition().at(at)?;
        let region = self.code.region();
        let parent = std::mem::replace(&mut self.code, region);
        let mut negative = self.conditional_guard(c, otherwise)?;
        let guard = std::mem::replace(&mut self.code, parent);
        let positive = c.then_expression().at(at)?;
        let test = self.prune_choice(
            &mut negative,
            at,
            positive.syntax(),
            Some(alternative.syntax()),
        );
        if test.is_none() {
            self.conditional_line(condition, first_slot);
        }
        self.code.append(guard);
        if test.is_none() {
            self.expression_line(positive);
        }
        let first = self.with_pruned_arm(test == Some(false), |body| {
            body.deferred_operand(positive, target, Conversion::Conditional)
        });
        self.locals.truncate(base);
        let after = self.assigned();
        self.follow(negative);
        let outer = std::mem::take(&mut self.code);
        if test.is_none() {
            self.expression_line(alternative);
        }
        let second = self.with_pruned_arm(test == Some(true), |body| {
            body.deferred_operand(alternative, target, Conversion::Conditional)
        });
        let fragment = std::mem::replace(&mut self.code, outer);
        self.locals.truncate(base);
        self.merge(&after);
        let ((left, yes_item), (right, no_item)) = self.arm_values(first, second)?;
        let generic = left.generic_result || right.generic_result;
        let (yes, no) = (&left.ty, &right.ty);
        if *yes == Ty::Void || *no == Ty::Void {
            return Err(error(at, "void conditional expression"));
        }
        let primitive_arm = (yes.kind() == Kind::Ref) != (no.kind() == Kind::Ref);
        // Attr.isBooleanOrNumeric includes null literals and boxed values.
        // When both arms qualify, javac reports a failed assignment on
        // the joined type. A generic invocation may depend on the target.
        let scalar = |t: &Ty| *t == Ty::Null || t.kind() != Kind::Ref || t.primitive().is_some();
        let poly = generic || !scalar(yes) || !scalar(no);
        let check_arms = matches!(context, ConditionalContext::Assignment(_)) && poly;
        let mut phase = Phase::Strict;
        let ty = if generic && primitive_arm && !matches!(context, ConditionalContext::Standalone) {
            // One arm must box or unbox for every possible target. Strict
            // invocation cannot choose an overload from just one arm.
            phase = Phase::Loose;
            let boxed = |ty: &Ty| {
                ty.wrapper()
                    .map_or_else(|| ty.clone(), |w| Ty::Class(w.into()))
            };
            self.join_reference(&boxed(yes), &boxed(no), at)?
        } else if let Some(target) = target
            && target.kind() == Kind::Ref
            && poly
            && self.compatible_arm(positive, yes, target, check_arms)?
            && self.compatible_arm(alternative, no, target, check_arms)?
        {
            if yes.kind() != Kind::Ref || no.kind() != Kind::Ref {
                phase = Phase::Loose;
            }
            target.clone()
        } else if let Some(to) = target
            && to.numeric()
            && yes.widens_to(to)
            && no.widens_to(to)
            && at
                .parent()
                .and_then(j::ParenthesizedExpression::cast)
                .is_none()
        {
            // Gen.visitConditional passes the expected type to both arms.
            // Gen.visitParens resets it to the conditional's own type.
            to.clone()
        } else if let Some(narrow) =
            Self::narrow_choice(yes, yes_item.as_ref(), no, no_item.as_ref())
        {
            narrow
        } else {
            self.join_type(yes, no, at)?
        };
        self.convert_arm(&left, yes_item, &ty, positive.syntax())?;
        self.code.goto(done);
        self.code.bind(otherwise);
        self.code.append(fragment);
        self.convert_arm(&right, no_item, &ty, alternative.syntax())?;
        self.bind_conditional(done, &ty, &left, &right, at)?;
        // Gen.visitLetExpr releases the binding after loading the result.
        self.end_expression_bindings(first_slot, j::Expression::ConditionalExpression(c));
        Ok((ty, phase))
    }

    /// Attr.visitConditional checks a poly expression against its target
    /// one arm at a time. An invocation probe may still change the target.
    fn compatible_arm(
        &mut self,
        expr: j::Expression<'_>,
        ty: &Ty,
        target: &Ty,
        check_arms: bool,
    ) -> Result<bool> {
        let at = expr.syntax();
        let compatible = self.assignment_compatible(ty, target, at)?;
        if !compatible && check_arms {
            return Err(crate::diagnostic::incompatible(
                at,
                ty.clone(),
                target,
                Conversion::Conditional,
                self.symbols,
            ));
        }
        Ok(compatible)
    }

    // Gen.visitConditional starts at the translated condition. A local
    // operand needs no synthetic declaration, so its test starts at the
    // binding. A saved operand uses the instanceof keyword instead.
    fn conditional_line(&mut self, condition: j::Expression<'s>, first_slot: u16) {
        if matches!(condition, j::Expression::InstanceofExpression(_))
            && self.next_slot > first_slot
            && let Some(position) = self.pattern_position
        {
            self.line_at(position);
        } else {
            self.expression_line(condition);
        }
    }

    // Attr.visitConditional attributes both arms in their own scope
    // before computing their common type.
    fn arm_values<T>(&mut self, first: Result<T>, second: Result<T>) -> Result<(T, T)> {
        match (first, second) {
            (Err(first), Err(second)) => {
                self.check_value(Err(first))?;
                Err(second)
            }
            (first, second) => Ok((first?, second?)),
        }
    }

    // Code.State.commonSuperClass joins the two stack operands. A
    // target-typed conditional can leave a narrower type in the
    // stack map than its Java type. Keep the latter for attribution.
    fn bind_conditional(
        &mut self,
        done: Label,
        target: &Ty,
        left: &crate::expression::Operand,
        right: &crate::expression::Operand,
        at: Node<'_>,
    ) -> Result<()> {
        // The frame engine already handles identical operands and null.
        // A generic invocation may have been cast to its target.
        let arm = |value: &crate::expression::Operand| {
            value.erased.is_none()
                && value.ty.kind() == Kind::Ref
                && value.ty != Ty::Null
                && value.ty != *target
        };
        if target.kind() == Kind::Ref && left.ty != right.ty && arm(left) && arm(right) {
            let frame = self.symbols.frame_join(&left.ty, &right.ty, at)?;
            self.bind_result(done, &frame);
        } else {
            self.bind_result(done, target);
        }
        Ok(())
    }

    // Restore an erased reference before unboxing it or widening a primitive.
    fn convert_arm(
        &mut self,
        value: &crate::expression::Operand,
        item: Option<crate::constants::Immediate>,
        target: &Ty,
        at: Node<'_>,
    ) -> Result<()> {
        self.retype(value, target, at)?;
        value
            .ty
            .adapt_item(item, target, &mut self.code, self.class.unit.lexical, at);
        Ok(())
    }

    /// TransPatterns.BasicBindingContext decorates a boolean value with
    /// synthetic local declarations at the outer binary operator. An if
    /// condition hoists them to the statement instead. Negation and
    /// parentheses do not introduce a context of their own.
    fn prepare_boolean_bindings(&mut self, mut expr: j::Expression<'s>) -> Result<()> {
        loop {
            expr = crate::operators::unparenthesized(expr)?;
            match expr {
                j::Expression::UnaryExpression(u) => expr = u.operand().at(u.syntax())?,
                j::Expression::InstanceofExpression(i) => {
                    if let Some(pattern) = i.target().and_then(|t| j::Pattern::cast(t.syntax())) {
                        self.line(pattern.syntax());
                    }
                    break;
                }
                j::Expression::BinaryExpression(_) => {
                    let patterns: Vec<_> = hoisted_patterns(expr).collect();
                    if !patterns.is_empty() {
                        self.expression_line(expr);
                    }
                    // BasicBindingContext.decorateExpression wraps each
                    // declaration around the previous LetExpr.
                    for pattern in patterns.into_iter().rev() {
                        let j::Pattern::TypePattern(pattern) = pattern else {
                            continue;
                        };
                        let node = pattern.syntax();
                        if self.class.unit.text(pattern.name().at(node)?) != "_"
                            && !self.pattern_slots.contains_key(&node.id())
                        {
                            let slot = self.temp(&Ty::Null, node)?;
                            self.pattern_slots.insert(node.id(), slot);
                        }
                    }
                    break;
                }
                _ => break,
            }
        }
        Ok(())
    }

    pub(super) fn boolean_value(&mut self, expr: j::Expression<'s>) -> Result<Ty> {
        let first_slot = self.next_slot;
        self.prepare_boolean_bindings(expr)?;
        let base = self.locals.len();
        let no = self.code.label();
        let done = self.code.label();
        let negative = if let j::Expression::InstanceofExpression(test) = expr {
            let at = test.syntax();
            let pattern = j::Pattern::cast(test.target().at(at)?.syntax()).at(at)?;
            self.nested(1, at, |body| {
                body.pattern(test, pattern, PatternUse::Value, no)
            })
        } else {
            self.test_operand(expr, false, no)
        };
        self.locals.truncate(base);
        let negative = negative?;
        self.merge(&negative.assigned);
        self.code.int(1);
        self.code.goto(done);
        self.code.bind(no);
        self.code.int(0);
        self.code.bind(done);
        self.end_expression_bindings(first_slot, expr);
        Ok(Ty::Boolean)
    }

    fn end_expression_bindings(&mut self, first: u16, expr: j::Expression<'s>) {
        let conditional = matches!(expr, j::Expression::ConditionalExpression(_));
        // TransPatterns.BasicBindingContext.decorateExpression places
        // the outer declaration at the operator after visiting both arms.
        if self.next_slot > first
            && (conditional || matches!(expr, j::Expression::BinaryExpression(_)))
        {
            self.pattern_position(expression_pos(expr));
        }
        // A boolean let expression closes before the pending true edge
        // joins its result. A following goto can absorb that edge.
        self.end_scope_ranges(first, conditional);
    }

    pub(super) fn condition(
        &mut self,
        expr: j::Expression<'s>,
        sense: bool,
        target: Label,
    ) -> Result<Guard<'s>> {
        match self.test_operand(expr, sense, target) {
            Ok(guard) => Ok(guard),
            Err(failure) => {
                self.check_value(Err(failure))?;
                Ok(self.unknown_guard())
            }
        }
    }

    fn unknown_guard(&self) -> Guard<'s> {
        Guard {
            constant: None,
            owners: Vec::new(),
            assigned: self.assigned(),
            bindings: Vec::new(),
        }
    }

    fn test_operand(
        &mut self,
        expr: j::Expression<'s>,
        sense: bool,
        target: Label,
    ) -> Result<Guard<'s>> {
        self.nested(1, expr.syntax(), |body| body.test(expr, sense, target))
    }

    pub(super) fn constant_boolean(&mut self, expr: j::Expression<'s>) -> Result<Option<bool>> {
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
                let assigned = self.switch_condition(s, sense, target)?;
                return Ok(Guard {
                    constant: None,
                    owners: vec![],
                    assigned,
                    bindings: Vec::new(),
                });
            }
            E::ParenthesizedExpression(p) => {
                return self.test_operand(p.expression().at(at)?, sense, target);
            }
            E::UnaryExpression(u) if u.operator().is_some_and(|op| j::lexical_text(op) == "!") => {
                let mut guard = self.test_operand(u.operand().at(at)?, !sense, target)?;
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
                    return self.conditional_test(c, yes, no, sense, target);
                }
            }
            E::InstanceofExpression(i) => {
                if let Some(pattern) = j::Pattern::cast(i.target().at(at)?.syntax()) {
                    return self.pattern(i, pattern, PatternUse::Branch(sense), target);
                }
            }
            _ => (),
        }
        // Keep attributing both branches. The JVM verifier must see only
        // the possible edge, since the other one can read uninitialized slots.
        let mut assigned;
        let (constant, owners) = match crate::constants::immediate(self, expr)? {
            Some(crate::constants::Immediate {
                ty: Ty::Boolean,
                value: jolt_classpath::Constant::Integer(n),
                owners,
            }) => (Some(n != 0), owners),
            _ => (None, vec![]),
        };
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
                self.binary_condition(&op, binary)?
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
            owners,
            assigned,
            bindings: Vec::new(),
        })
    }

    /// A boolean conditional has two joins, one per truth value (§16.1.5).
    /// Bindings from the condition are scoped to the appropriate arm.
    fn conditional_test(
        &mut self,
        c: j::ConditionalExpression<'s>,
        yes: j::Expression<'s>,
        no: j::Expression<'s>,
        sense: bool,
        target: Label,
    ) -> Result<Guard<'s>> {
        let base = self.locals.len();
        let otherwise = self.code.label();
        let done = self.code.label();
        let at = c.syntax();
        let mut negative = self.conditional_guard(c, otherwise)?;
        let test = self.prune_choice(&mut negative, at, yes.syntax(), Some(no.syntax()));
        // Gen.genCond always branches on false for the first arm of
        // a surviving conditional. Its true edge is an unconditional
        // jump. Only the second arm inherits the requested jump sense.
        let reverse = sense && test.is_none();
        let scope = self.locals.len();
        let mut taken = self.with_pruned_arm(test == Some(false), |body| {
            body.condition(yes, sense && !reverse, if reverse { done } else { target })
        })?;
        if reverse {
            taken.bindings = self.locals.split_off(scope);
        }
        self.locals.truncate(base);
        let mut fallthrough = self.assigned();
        taken.assigned.truncate(fallthrough.len());
        if reverse {
            std::mem::swap(&mut taken.assigned, &mut fallthrough);
        }
        self.code.goto(if reverse { target } else { done });
        self.code.bind(otherwise);
        self.follow(negative);
        let mut alternative =
            self.with_pruned_arm(test == Some(true), |body| body.condition(no, sense, target))?;
        match test {
            Some(true) => (),
            Some(false) => {
                taken.constant = alternative.constant;
                taken.owners = std::mem::take(&mut alternative.owners);
            }
            None => {
                taken.constant = None;
                taken.owners.clear();
            }
        }
        self.locals.truncate(base);
        self.code.bind(done);
        self.merge(&fallthrough);
        taken.merge_short(alternative);
        Ok(taken)
    }

    /// Keep attributing short-circuit operands with their pattern bindings.
    /// A failed name lookup prevents operator resolution, so a conversion
    /// to boolean requested only by the operator is then immaterial.
    fn logical_operand(
        &mut self,
        expr: j::Expression<'s>,
        sense: bool,
        target: Label,
        failure: &mut Option<crate::Error>,
        binary: Option<j::BinaryExpression<'s>>,
    ) -> Result<Guard<'s>> {
        let (guard, current) = match self.test_operand(expr, sense, target) {
            Ok(guard) if failure.is_none() => return Ok(guard),
            Ok(guard) => (guard, None),
            Err(err) if self.can_recover(&err) => (self.unknown_guard(), Some(err)),
            Err(err) => return Err(err),
        };
        if let Some(err) = &current
            && err.boolean_mismatch().is_none()
        {
            self.symbols.log.at(self.class.unit.source, err.clone());
            *failure = current;
        } else if failure
            .as_ref()
            .is_none_or(|e| e.boolean_mismatch().is_some())
        {
            // Operators.reportErrorIfNeeded requires two resolved operands.
            // Until the right side is known, retain the left type mismatch.
            *failure = if let Some(binary) = binary {
                let left = failure.as_ref().and_then(crate::Error::boolean_mismatch);
                let right = current.as_ref().and_then(crate::Error::boolean_mismatch);
                let token = binary.operator().at(binary.syntax())?;
                let err = crate::operators::invalid_logical(token, left, right);
                self.symbols.log.at(self.class.unit.source, err.clone());
                Some(err)
            } else {
                current
            };
        }
        Ok(guard)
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
            operands.push(inner);
            expr = inner.left().at(at)?;
        }
        let mut failure = None;
        let mut left = self.logical_operand(expr, short, skip, &mut failure, None)?;
        for inner in operands.into_iter().rev() {
            let operand = inner.right().at(at)?;
            let mut next = self.with_pruned_arm(left.constant == Some(short), |body| {
                body.logical_operand(operand, short, skip, &mut failure, Some(inner))
            })?;
            if left.constant == Some(!short) {
                left.constant = next.constant;
                left.owners = std::mem::take(&mut next.owners);
            }
            if left.clashes(&next.bindings) {
                self.report_binding_clash(inner);
            }
            left.merge_short(next);
        }
        let in_scope = self.locals.len();
        let mut right = self.with_pruned_arm(left.constant == Some(short), |body| {
            body.logical_operand(b.right().at(at)?, sense, target, &mut failure, Some(b))
        })?;
        if left.constant == Some(!short) {
            left.constant = right.constant;
            left.owners = std::mem::take(&mut right.owners);
        }
        let matching = if short == sense {
            &right.bindings[..]
        } else {
            &self.locals[in_scope..]
        };
        if left.clashes(matching) {
            self.report_binding_clash(b);
        }
        if short == sense {
            left.merge_short(right);
            return failure.map_or(Ok(left), Err);
        }
        right.constant = left.constant;
        right.owners = left.owners;
        // A taken jump here requires evaluating both sides. It inherits
        // the left operand's bindings plus those established by the right.
        self.locals.truncate(in_scope);
        let mut bindings = self.locals.split_off(base);
        bindings.append(&mut right.bindings);
        right.bindings = bindings;
        right.assigned.truncate(self.finals.assigned.len() + base);
        self.code.bind(skip);
        self.merge(&left.assigned);
        failure.map_or(Ok(right), Err)
    }

    /// TransPatterns.visitTypeTest reuses local variables, including
    /// parameters and earlier pattern bindings. Fields and array elements
    /// must be evaluated once, even if their expressions are simple names.
    fn pattern_value(&mut self, test: j::InstanceofExpression<'s>) -> Result<(Ty, PatternValue)> {
        let expr = crate::operators::unparenthesized(test.expression().at(test.syntax())?)?;
        let at = expr.syntax();
        if let j::Expression::NameExpression(n) = expr {
            let name = self.class.unit.text(n.identifier().at(at)?);
            if let Some(i) = self.locals.iter().rposition(|l| l.name == name) {
                if self.locals[i].constant.is_none() {
                    let slot = self.read_local(i, at)?;
                    return Ok((
                        self.locals[i].ty.clone().read_type(),
                        PatternValue::Slot(slot),
                    ));
                }
            } else if let Some(i) = self.class.lexical_capture(name) {
                // TransPatterns runs before Lower rewrites the local as
                // a synthetic field. Its value is still stable across reads.
                return Ok((
                    self.class.captures[i].ty.clone().read_type(),
                    PatternValue::Captured(i),
                ));
            }
        }
        // TransPatterns.visitTypeTest puts the synthetic operand
        // temporary at the instanceof keyword. Locals need no temporary.
        self.expression_line(j::Expression::InstanceofExpression(test));
        let value = self.operand(expr, None)?;
        Ok((value.ty, PatternValue::Stack(value.erased.map(|e| e.ty))))
    }

    fn pattern(
        &mut self,
        test: j::InstanceofExpression<'s>,
        pattern: j::Pattern<'s>,
        usage: PatternUse,
        target: Label,
    ) -> Result<Guard<'s>> {
        let at = pattern.syntax();
        let (source, value) = self.pattern_value(test)?;
        if source.kind() != Kind::Ref {
            return Err(error(at, "instanceof requires a reference"));
        }
        let sense = matches!(usage, PatternUse::Branch(true));
        let miss = if sense { self.code.label() } else { target };
        let base = self.locals.len();
        let assigned = self.assigned();
        let operand = match pattern {
            j::Pattern::TypePattern(p) => self.test_pattern(&source, &value, p, miss)?,
            j::Pattern::RecordPattern(p) => self.test_record(&source, &value, p, miss)?,
            _ => return Err(feature(at)),
        };
        for local in &mut self.locals[base..] {
            if let LocalRole::Pattern { instanceof, .. } = &mut local.role {
                *instanceof = true;
            }
        }
        // TransPatterns.visitTypeTest wraps a saved operand in a let
        // expression at the instanceof keyword.
        self.pattern_position(if matches!(value, PatternValue::Stack(_)) {
            expression_pos(j::Expression::InstanceofExpression(test))
        } else {
            at.text_range().start()
        });
        // Gen.genCond undefines the operand on both outgoing edges.
        // Gen.visitLetExpr keeps it until the boolean value is loaded.
        if let PatternUse::Branch(_) = usage
            && let Some(slot) = operand
        {
            self.end_scopes(slot);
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
            owners: vec![],
            assigned,
            bindings,
        })
    }

    pub(super) fn guard_condition(
        &mut self,
        expr: j::Expression<'s>,
        matched: Label,
    ) -> Result<()> {
        // Slots allocated before the guard include the case pattern, but
        // exclude bindings introduced inside the guard itself (§6.5.6.1).
        let outer = self.guard_start.replace(self.next_slot);
        let start = self.locals.len();
        let result = self.condition(expr, true, matched);
        self.guard_start = outer;
        self.locals.truncate(start);
        self.follow(result?);
        Ok(())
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

/// Gen.normalizeMethod wraps the implicit super call in a block.
/// The last statement's position becomes the generated return position.
#[derive(Clone, Copy)]
pub(super) enum ConstructorReturn {
    Explicit,
    Unpositioned,
    At(jolt_syntax::TextSize),
    Maker,
}

impl ConstructorReturn {
    pub(super) fn emit(
        self,
        out: &mut jolt_classfile::Class,
        lexical: &crate::declarations::Lexical,
        maker: jolt_syntax::TextSize,
    ) {
        let pos = match self {
            Self::Explicit => return,
            Self::Unpositioned => None,
            Self::At(pos) => Some(pos),
            Self::Maker => Some(maker),
        };
        if let Some(code) = out.constructor_bodies().next() {
            if let Some(line) = pos.and_then(|p| lexical.line(p)) {
                code.line(line);
            }
            code.return_value(Kind::Void);
        }
    }
}

impl Declaration<'_> {
    // Anonymous declarations start at the body brace or enum constant
    // name. A named class starts at its first modifier or keyword.
    fn class_start(&self) -> jolt_syntax::TextSize {
        let at = self.header.node;
        if let Some(body) =
            j::ObjectCreationExpression::cast(at).and_then(j::ObjectCreationExpression::body)
        {
            return body.syntax().text_range().start();
        }
        j::EnumConstant::cast(at)
            .and_then(j::EnumConstant::name)
            .map_or_else(
                || at.text_range().start(),
                |token| token.text_range().start(),
            )
    }

    pub(super) fn generated_constructor_position(&self) -> jolt_syntax::TextSize {
        let at = self.header.node;
        j::ClassDeclaration::cast(at)
            .and_then(j::ClassDeclaration::class_keyword)
            .or_else(|| {
                j::RecordDeclaration::cast(at).and_then(j::RecordDeclaration::record_keyword)
            })
            .or_else(|| j::EnumDeclaration::cast(at).and_then(j::EnumDeclaration::enum_keyword))
            .map_or_else(|| self.class_start(), |token| token.text_range().start())
    }

    /// Gen.normalizeDefs uses the completed field list, including the
    /// assertion flag from a method declared after the constructor.
    pub(super) fn constructor_return(&self) -> ConstructorReturn {
        if !self.methods.iter().any(|m| m.body.generated_constructor()) {
            return ConstructorReturn::Explicit;
        }
        // Lower already wrapped super() in a block for the outer
        // instance or captured locals. Gen.normalizeMethod inserts
        // assignments inside it, leaving its position unchanged.
        if self.is_inner || self.captures.iter().any(|c| c.constant.is_none()) {
            return ConstructorReturn::At(self.generated_constructor_position());
        }
        // TreeMaker is positioned at the last field assignment
        // created by normalizeDefs, if any.
        // Lower prepends the enum values array and assertion flag
        // before the ordinary fields.
        let mut pos = if j::EnumDeclaration::cast(self.header.node).is_some()
            || self.assertions.get().is_some()
        {
            Some(self.class_start())
        } else {
            None
        };
        let mut instance = false;
        for init in &self.initializers {
            let is_static = match init {
                Initializer::Field {
                    position,
                    is_static,
                    ..
                } => {
                    pos = Some(*position);
                    *is_static
                }
                Initializer::Block(_, is_static) => *is_static,
            };
            instance |= !is_static;
        }
        if instance {
            pos.map_or(ConstructorReturn::Maker, ConstructorReturn::At)
        } else {
            ConstructorReturn::Unpositioned
        }
    }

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
        // Lower.assertFlagTest prepends a statement at the start of
        // the class or interface declaration, including its modifiers.
        let mut code = Code::new();
        let start = self.class_start();
        if let Some(line) = self.unit.lexical.line(start) {
            code.line(line);
        }
        if self.header.flags & access::INTERFACE == 0 {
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
            code.append(assertion_flag(out, host, holder));
        } else {
            // Lower's empty if forces initialization of the holder
            // before any user code in the interface.
            let next = code.label();
            code.field(Field::GetStatic, holder, ASSERTIONS_DISABLED, "Z");
            code.jump(Condition::Eq, next);
            code.bind(next);
        }
        if let Some(init) = initializer {
            code.append(init);
        } else {
            code.return_value(Kind::Void);
        }
        out.method(access::STATIC, "<clinit>", "()V", Some(code));
        Ok(())
    }
}
