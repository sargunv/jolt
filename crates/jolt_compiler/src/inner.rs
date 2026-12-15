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

//! Enclosing instances (JLS §§8.1.3, 8.8.1, 15.9.2). Keep JVM descriptors
//! intact. Overload resolution and generic signatures see source parameters.
use crate::{
    Node, Required, Result,
    body::Body,
    declarations::{Declaration, Method},
    diagnostic::{ReceiverError, ReceiverUse},
    error, feature, item,
    symbols::{Resolved, Symbols, qualified},
    types::Ty,
    unsupported,
};
use jolt_classfile::{Class as Writer, Code, Field, Invoke, Kind, MethodMetadata, Op, access};
use jolt_classpath::Member;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::{HashMap, HashSet};

/// Only the subclass can issue invokespecial on its superclass or access
/// protected members across packages (JVMS §§4.10.1.9, 5.4.4).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access<'a> {
    Call,
    Super,
    Read {
        qualified_super: bool,
    },
    Write {
        qualified_super: bool,
    },
    Compound {
        qualified_super: bool,
        slot: AccessSlot,
        opcode: Op,
        promoted: &'a Ty,
        argument: &'a Ty,
    },
    Step {
        qualified_super: bool,
        postfix: bool,
        increment: bool,
    },
}

impl Access<'_> {
    // Symbol.OperatorSymbol.AccessCode. Lower.accessSymbol adds one
    // for qualified super, including a field selected via Outer.super.
    fn code(self) -> u8 {
        match self {
            Self::Call => 0,
            Self::Super => 1,
            Self::Read { qualified_super } => u8::from(qualified_super),
            Self::Write { qualified_super } => 2 + u8::from(qualified_super),
            Self::Compound {
                qualified_super,
                opcode,
                argument,
                ..
            } => {
                // AccessCode.from places long-distance shifts after string_add.
                let code = if shift(opcode) && *argument == Ty::Long {
                    Op::LXor as u8 + 2 + (opcode as u8 - Op::IShl as u8)
                } else {
                    opcode as u8
                };
                12 + 2 * (code - Op::IAdd as u8) + u8::from(qualified_super)
            }
            Self::Step {
                qualified_super,
                postfix,
                increment,
            } => 4 + 4 * u8::from(postfix) + 2 * u8::from(!increment) + u8::from(qualified_super),
        }
    }

    fn field_body(
        self,
        body: &mut Code,
        link: &str,
        member: &Member,
        result: &Ty,
        at: Node<'_>,
    ) -> Result<()> {
        let is_static = member.access & access::STATIC != 0;
        let get = if is_static {
            Field::GetStatic
        } else {
            Field::GetField
        };
        let put = if is_static {
            Field::PutStatic
        } else {
            Field::PutField
        };
        let stash = match (is_static, result.wide()) {
            (true, true) => Op::Dup2,
            (true, false) => Op::Dup,
            (false, true) => Op::Dup2X1,
            (false, false) => Op::DupX1,
        };
        if matches!(self, Self::Read { .. }) {
            body.field(get, link, &member.name, &member.descriptor);
            return Ok(());
        }
        if matches!(self, Self::Step { .. } | Self::Compound { .. }) {
            if !is_static {
                body.emit(Op::Dup);
            }
            body.field(get, link, &member.name, &member.descriptor);
        }
        if let Self::Compound {
            opcode,
            promoted,
            argument,
            ..
        } = self
        {
            result.convert(promoted, body);
            body.load(argument.kind(), u16::from(!is_static));
            if shift(opcode) && *argument == Ty::Long {
                body.emit(Op::L2I);
            }
            body.emit(opcode);
            if *result == Ty::Boolean {
                // Gen.visitAssignop coerces an int bitwise result to byte.
                body.emit(Op::I2B);
            } else {
                promoted.convert(result, body);
            }
        }
        if let Self::Step {
            postfix, increment, ..
        } = self
        {
            if postfix {
                body.emit(stash);
            }
            crate::expression::step(body, result, increment, at)?;
        }
        if !matches!(self, Self::Step { postfix: true, .. }) {
            body.emit(stash);
        }
        body.field(put, link, &member.name, &member.descriptor);
        Ok(())
    }
}

fn shift(op: Op) -> bool {
    matches!(
        op,
        Op::IShl | Op::LShl | Op::IShr | Op::LShr | Op::IUShr | Op::LUShr
    )
}

#[derive(Default)]
pub(super) struct Accessors {
    next: usize,
    owners: HashMap<String, Vec<Option<Accessor>>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct AccessSlot {
    number: usize,
    index: usize,
}

struct Accessor {
    name: String,
    descriptor: String,
    exceptions: Vec<String>,
    body: Code,
}

impl Accessors {
    // Lower assigns names and method order on the LHS, even when
    // resolving the operator requires the type of a nested RHS.
    pub(super) fn reserve(&mut self, owner: &str) -> AccessSlot {
        let methods = self.owners.entry(owner.into()).or_default();
        let slot = AccessSlot {
            number: self.next,
            index: methods.len(),
        };
        self.next += 1;
        methods.push(None);
        slot
    }

    pub(super) fn emit(&mut self, decl: &Declaration<'_>, out: &mut Writer) -> Result<()> {
        fn signature(s: &str) -> &str {
            s.split_once(')').map_or(s, |(args, _)| args)
        }
        let Some(methods) = self.owners.remove(&decl.name) else {
            return Ok(());
        };
        let reserved: HashSet<_> = decl
            .methods
            .iter()
            .map(|m| &m.member)
            .filter(|m| m.name.starts_with("access$"))
            .map(|m| (m.name.as_str(), signature(&m.descriptor)))
            .collect();
        if !reserved.is_empty()
            && methods
                .iter()
                .flatten()
                .any(|m| reserved.contains(&(m.name.as_str(), signature(&m.descriptor))))
        {
            return Err(error(
                decl.header.node,
                "method conflicts with synthetic accessor",
            ));
        }
        // Lower.accessDef constructs the method at the owner's class keyword.
        let line = decl
            .unit
            .lexical
            .line(decl.generated_constructor_position());
        let flags = access::STATIC
            | access::SYNTHETIC
            | if decl.header.flags & access::INTERFACE != 0 {
                access::PUBLIC
            } else {
                0
            };
        out.emit_accessors(|out| {
            for method in methods.into_iter().flatten() {
                let mut code = Code::new();
                if let Some(line) = line {
                    code.line(line);
                }
                code.append(method.body);
                out.method_with_metadata(
                    flags,
                    &method.name,
                    &method.descriptor,
                    Some(code),
                    &method.exceptions,
                    MethodMetadata::default(),
                );
            }
        });
        Ok(())
    }
}

impl Symbols<'_> {
    pub(super) fn access_outer(
        &mut self,
        owner: &str,
        target: &Resolved,
        op: Access<'_>,
        code: &mut Code,
        at: Node<'_>,
    ) -> Result<()> {
        // Lower.accessSymbol clones a member onto the enclosing subclass
        // on each use. The clone is a fresh symbol, so even two calls to
        // the same protected method receive distinct nest-wide numbers.
        let member = &target.member;
        let reserved = match op {
            Access::Compound { slot, .. } => slot,
            _ => self.accessors.reserve(owner),
        };
        let name = format!("access${}{:02}", reserved.number, op.code());
        let is_static = member.access & access::STATIC != 0;
        let value = &member.descriptor;
        let mut descriptor = match op {
            Access::Call | Access::Super => value.clone(),
            Access::Read { .. } | Access::Step { .. } => format!("(){value}"),
            Access::Write { .. } => format!("({value}){value}"),
            Access::Compound { argument, .. } => format!("({}){value}", argument.descriptor()),
        };
        if !is_static {
            descriptor.insert_str(1, &format!("L{owner};"));
        }
        let mut body = Code::new();
        let (mut params, result) = Ty::method(&descriptor, at)?;
        if matches!(op, Access::Compound { .. }) {
            // Gen.visitAssignop loads the argument after the old field value.
            params.pop();
        }
        let mut slot = 0;
        for param in params {
            body.load(param.kind(), slot);
            slot += 1 + u16::from(param.wide());
        }
        match op {
            Access::Call | Access::Super => {
                let dispatch = if is_static {
                    Invoke::Static
                } else if op == Access::Super {
                    Invoke::Special
                } else {
                    Invoke::Virtual
                };
                body.invoke(dispatch, &target.owner, &member.name, value);
            }
            _ => {
                let link = if op.code() % 2 == 1 {
                    &target.owner
                } else {
                    owner
                };
                op.field_body(&mut body, link, member, &result, at)?;
            }
        }
        body.return_value(result.kind());
        code.invoke(Invoke::Static, owner, &name, &descriptor);
        self.accessors.owners.get_mut(owner).at(at)?[reserved.index] = Some(Accessor {
            name,
            descriptor,
            exceptions: member.exceptions.clone(),
            body,
        });
        Ok(())
    }
}

/// Lexical lookup follows the direct owner, private access the nest host.
/// Only an inner class has an edge to an enclosing instance.
#[derive(Clone)]
pub(super) struct Nest {
    host: String,
    pub owner: String,
    /// An unqualified inner superclass uses the lexical enclosing type.
    pub lexical_super: bool,
    /// A local declaration in its owner's constructor prologue skips
    /// that owner when capturing the physical enclosing instance.
    prologue: bool,
    capture: Option<Capture>,
}

#[derive(Clone)]
struct Capture {
    level: usize,
    field: String,
    retained: bool,
}

impl Symbols<'_> {
    pub(super) fn nest_host<'a>(&'a self, name: &'a str) -> &'a str {
        self.nests.get(name).map_or(name, |n| &n.host)
    }

    pub(super) fn enter_nest(&mut self, name: &str, owner: &str, prologue: bool) {
        self.nests.insert(
            name.into(),
            Nest {
                owner: owner.into(),
                host: self.nest_host(owner).into(),
                lexical_super: false,
                prologue,
                capture: None,
            },
        );
    }

    pub(super) fn instance_depth(&self, name: &str) -> usize {
        self.nests
            .get(name)
            .and_then(|n| n.capture.as_ref())
            .map_or(0, |c| c.level + 1)
    }

    /// Parent declarations precede children, so the enclosing instance
    /// depth is known even before we know which captures survive lowering.
    pub(super) fn prepare_inner(
        &mut self,
        name: &str,
        owner: &str,
        fields: &[Member],
        methods: &mut [Method<'_>],
    ) {
        let level = self.instance_depth(owner);
        let mut field = format!("this${level}");
        while fields.iter().any(|f| f.name == field) {
            field.push('$');
        }
        let descriptor = format!("L{owner};");
        for m in methods {
            if m.member.name == "<init>" {
                m.member.descriptor.insert_str(1, &descriptor);
            }
        }
        // In a constructor prologue the captured instance can skip the
        // uninitialized receiver. Its field is named for the actual owner,
        // while descendants count the intervening lexical class too.
        let lexical_level = self.instance_depth(&self.nests[name].owner);
        self.nests.get_mut(name).unwrap().capture = Some(Capture {
            level: lexical_level,
            field,
            retained: false,
        });
    }
}

impl Declaration<'_> {
    /// javac rejects a field with the exact name and descriptor of a
    /// superclass's synthetic enclosing instance. A constructor argument
    /// alone does not cause a conflict. Check after lowering the whole nest,
    /// when uses of enclosing instances in sibling classes are known.
    pub(super) fn check_capture_conflict(&self, symbols: &mut Symbols<'_>) -> Result<()> {
        if !self
            .field_sites
            .keys()
            .any(|name| name.starts_with("this$"))
        {
            return Ok(());
        }
        let at = self.header.node;
        let mut parent = self.parent.clone();
        while let Some(class) = symbols.source.get(&parent) {
            let next = class.super_name.clone();
            if let Some(nest) = symbols.nests.get(&parent)
                && let Some(capture) = &nest.capture
                && symbols.source[&self.name].fields.iter().any(|f| {
                    f.name == capture.field
                        && class
                            .enclosing_class
                            .as_ref()
                            .is_some_and(|owner| f.descriptor == format!("L{owner};"))
                })
            {
                let name = capture.field.clone();
                if capture.retained
                    || symbols.hierarchy(&parent, at, |c| c.name == "java/io/Serializable")?
                {
                    let (site, _) = self.field_sites.get(name.as_str()).copied().at(at)?;
                    return Err(error(
                        site,
                        format!("{name} conflicts with an enclosing instance field"),
                    ));
                }
            }
            let Some(super_name) = next else { break };
            parent = super_name;
        }
        Ok(())
    }

    /// Lower.outerThisDef and ClassWriter.requiresParamFlags. Without
    /// -parameters, an enclosing argument triggers the table, but trailing
    /// captures on their own do not. The table covers the full descriptor.
    pub(super) fn inner_parameters(
        &self,
        m: &Method<'_>,
        metadata: &mut MethodMetadata,
    ) -> Result<()> {
        let flags = if self.header.source_flags & access::PRIVATE != 0 {
            access::SYNTHETIC
        } else {
            access::MANDATED
        };
        let params = &mut metadata.method_parameters;
        params.push((None, access::FINAL | flags));
        let captured = self
            .captures
            .iter()
            .filter(|c| c.constant.is_none())
            .count();
        if self.anonymous.is_some() {
            // A forwarding constructor has no source parameter list. The
            // superclass member descriptor does not preserve final modifiers.
            let (types, _) = Ty::method(&m.member.descriptor, m.node)?;
            params.resize(types.len().checked_sub(captured).at(m.node)?, (None, 0));
        } else {
            params.extend(
                m.params
                    .iter()
                    .map(|(_, _, is_final)| (None, if *is_final { access::FINAL } else { 0 })),
            );
        }
        params.resize(
            params.len() + captured,
            (None, access::FINAL | access::SYNTHETIC),
        );
        Ok(())
    }

    pub(super) fn emit_inner(&self, symbols: &mut Symbols<'_>, out: &mut Writer) -> Result<()> {
        // javac preserves this field for serialization compatibility, even
        // if the class only needs its enclosing instance during construction.
        let at = self.header.node;
        let retain = symbols.nests[&self.name].capture.as_ref().at(at)?.retained
            || symbols.hierarchy(&self.name, at, |c| c.name == "java/io/Serializable")?;
        let nest = &symbols.nests[&self.name];
        let descriptor = format!(
            "L{};",
            symbols.source[&self.name]
                .enclosing_class
                .as_deref()
                .at(at)?
        );
        let field = &nest.capture.as_ref().at(at)?.field;
        if retain {
            out.field(access::FINAL | access::SYNTHETIC, field, &descriptor, None);
        }
        for body in out.constructor_bodies() {
            body.complete_deferred(|code| {
                if retain {
                    code.load(Kind::Ref, 0);
                }
                code.load(Kind::Ref, 1);
                check_qualifier(code, None);
                if retain {
                    code.field(Field::PutField, &self.name, field, &descriptor);
                } else {
                    code.emit(Op::Pop);
                }
            });
        }
        Ok(())
    }
}

/// Attr.makeNullCheck inspects the translated expression directly.
/// Parentheses survive, and a reference to an enclosing instance has
/// already become a field read in Lower.
pub(super) fn needs_null_check(expr: j::Expression<'_>, ty: &Ty, current: &str) -> bool {
    match expr {
        j::Expression::ObjectCreationExpression(_) => false,
        j::Expression::ThisExpression(_) => ty.class_name() != Some(current),
        _ => true,
    }
}

pub(super) fn check_qualifier(code: &mut Code, line: Option<u16>) {
    code.emit(Op::Dup);
    // Gen.genNullCheck attributes requireNonNull to its operand.
    if let Some(line) = line {
        code.line(line);
    }
    discard_qualifier(code);
}

/// Consume an evaluated instance qualifier, throwing if it was null.
pub(super) fn discard_qualifier(code: &mut Code) {
    code.invoke(
        Invoke::Static,
        "java/util/Objects",
        "requireNonNull",
        "(Ljava/lang/Object;)Ljava/lang/Object;",
    );
    code.emit(Op::Pop);
}

impl Symbols<'_> {
    /// Walk from the receiver on the stack to the selected enclosing
    /// instance. Synthetic constructor-reference bodies use the same path.
    pub(super) fn outer_fields<'a>(
        &'a mut self,
        code: &mut Code,
        mut current: &'a str,
        enclosing: bool,
        owner: &str,
        at: Node<'_>,
    ) -> Result<()> {
        if enclosing {
            current = self.source[current]
                .enclosing_class
                .as_deref()
                .ok_or_else(|| error(at, "no enclosing instance"))?;
        }
        while current != owner {
            let capture = self
                .nests
                .get_mut(current)
                .and_then(|n| n.capture.as_mut())
                .ok_or_else(|| error(at, "no enclosing instance"))?;
            let parent = self.source[current].enclosing_class.as_deref().at(at)?;
            capture.retained = true;
            code.field(
                Field::GetField,
                current,
                &capture.field,
                &format!("L{parent};"),
            );
            current = parent;
        }
        Ok(())
    }

    pub(super) fn source_parameters(
        &mut self,
        owner: &str,
        name: &str,
        desc: &str,
        at: Node<'_>,
    ) -> Result<(Vec<Ty>, Ty)> {
        let (mut params, ret) = Ty::method(desc, at)?;
        if name == "<init>"
            && let Some(outer) = &self.get(owner, at)?.enclosing_class
        {
            if params.first().and_then(Ty::class_name) != Some(outer.as_str()) {
                return Err(unsupported(
                    at,
                    "inner constructor missing enclosing argument",
                ));
            }
            params.remove(0);
        }
        if name == "<init>"
            && let Some(local) = self.local_types.get(owner)
        {
            params.truncate(params.len().checked_sub(local.captures.len()).at(at)?);
        }
        Ok((params, ret))
    }
}

impl<'s> Body<'s, '_, '_> {
    /// Evaluate the given qualifier once. Java checks for null before
    /// evaluating constructor arguments, including a varargs array.
    pub(super) fn qualified_new(
        &mut self,
        q: j::Expression<'s>,
        ty: j::Type<'s>,
    ) -> Result<(Ty, (Ty, Code))> {
        let at = ty.syntax();
        let j::Type::ClassType(c) = ty else {
            return Err(feature(at));
        };
        let mut segments = c.segments().at(at)?.elements().filter_map(item);
        let segment = segments.next().at(at)?;
        let simple = qualified(segment.name().at(at)?);
        if segments.next().is_some() || simple.contains('/') {
            return Err(error(at, "qualified new requires a simple member name"));
        }
        let (value, mut code) = self.fragment(q)?;
        let owner = value
            .class_name()
            .ok_or_else(|| error(at, "expected an enclosing instance"))?;
        let name = self
            .symbols
            .member_type_name(owner, &simple, at)?
            .ok_or_else(|| error(at, format!("cannot find member class {simple}")))?;
        self.symbols.check_type_access(self.class.unit, &name, at)?;
        let Some(enclosing) = self.symbols.get(&name, at)?.enclosing_class.clone() else {
            return Err(error(at, "qualified new requires an inner class"));
        };
        if !self.symbols.hierarchy(owner, at, |c| c.name == enclosing)? {
            return Err(error(at, "incompatible enclosing instance"));
        }
        let allocated = if let Some(args) = segment.type_arguments() {
            self.symbols.applied_type(self.class.unit, name, args, at)?
        } else {
            Ty::Class(name)
        };
        if needs_null_check(q, &value, &self.class.name) {
            check_qualifier(
                &mut code,
                self.class.unit.lexical.line(crate::body::expression_pos(q)),
            );
        }
        if owner == enclosing && value.enclosing_type().is_some() {
            return Ok((allocated.with_owner(value.clone()), (value, code)));
        }
        let projected = self.symbols.supertype_arguments(&value, &enclosing, at)?;
        let allocated = if projected.is_empty() {
            if segment.type_arguments().is_some()
                && self.symbols.raw_receiver(&enclosing, &[], at)?
            {
                return Err(error(at, "type arguments on a member of a raw type"));
            }
            allocated
        } else {
            allocated.with_owner(Ty::Applied(enclosing, projected))
        };
        Ok((allocated, (value, code)))
    }

    /// Resolve.resolveSelf walks lexical scopes. The synthetic field path
    /// used by Lower skips uninitialized receivers and ends at static scopes.
    fn check_receiver(
        &mut self,
        owner: Option<&str>,
        usage: ReceiverUse<'_>,
        at: Node<'_>,
    ) -> Result<()> {
        let mut static_only = self.is_static();
        let mut early = self.early_receiver();
        if let Some(owner) = owner {
            let mut current = self.class.name.as_str();
            while current != owner {
                let Some(nest) = self.symbols.nests.get(current) else {
                    let name = crate::diagnostic::symbol::class_name(owner, at, self.symbols);
                    return Err(ReceiverError::NotEnclosing(name).at(at));
                };
                early = nest.prologue;
                static_only |= !early && self.symbols.source[current].enclosing_class.is_none();
                current = &nest.owner;
            }
        }
        if static_only || early {
            return Err(usage.invalid(at, self.symbols, !static_only));
        }
        Ok(())
    }

    /// Lower makes the synthetic constructor parameter visible across
    /// the constructor body. Initializers use the enclosing field instead.
    pub(super) fn enclosing_parameter(&self) -> Option<u16> {
        // Slot 1 in a constructor, slot 0 in its static lambda body.
        if self.method.member.name == "<init>" && self.initializing.is_none() {
            Some(1)
        } else {
            self.early_receiver().then_some(0)
        }
    }

    pub(super) fn load_receiver(
        &mut self,
        owner: Option<&str>,
        usage: ReceiverUse<'_>,
        at: Node<'_>,
    ) -> Result<()> {
        self.check_receiver(owner, usage, at)?;
        let Some(owner) = owner else {
            self.code.load(Kind::Ref, 0);
            return Ok(());
        };
        // Only the first hop can use a constructor's hidden parameter.
        // Every further hop needs a field, including before super().
        let parameter = self.enclosing_parameter();
        self.code.load(Kind::Ref, parameter.unwrap_or(0));
        self.symbols.outer_fields(
            &mut self.code,
            &self.class.name,
            parameter.is_some(),
            owner,
            at,
        )
    }

    /// An explicit `this()` or `super()` invocation passes a surrounding
    /// instance. A new-expression instead selects the nearest matching
    /// receiver, even when using it would violate early construction.
    pub(super) fn implicit_outer(
        &mut self,
        owner: &str,
        constructor_chain: bool,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        let Some(outer) = self.symbols.get(owner, at)?.enclosing_class.clone() else {
            return Ok(None);
        };
        let receiver = self.outer_receiver(owner, &outer, constructor_chain, at)?;
        self.load_receiver(receiver.as_deref(), ReceiverUse::This, at)?;
        Ok(Some(outer))
    }

    /// None selects the current receiver, Some names a lexical ancestor.
    pub(super) fn outer_receiver(
        &mut self,
        owner: &str,
        outer: &str,
        constructor_chain: bool,
        at: Node<'_>,
    ) -> Result<Option<String>> {
        // A local class always captures the lexical instance at its
        // declaration, even inside another subclass of that same type.
        let local = self
            .symbols
            .local_types
            .get(owner)
            .is_some_and(|c| !c.member);
        if !constructor_chain
            && (self.class.name == outer
                || !local
                    && self
                        .symbols
                        .hierarchy(&self.class.name, at, |c| c.name == outer)?)
        {
            return Ok(None);
        }
        let mut next = self
            .symbols
            .nests
            .get(&self.class.name)
            .map(|n| n.owner.clone());
        while let Some(name) = next.take() {
            if name == outer || !local && self.symbols.hierarchy(&name, at, |c| c.name == outer)? {
                return Ok(Some(name));
            }
            next = self.symbols.nests.get(&name).map(|n| n.owner.clone());
        }
        Err(error(at, format!("no enclosing instance of {outer}")))
    }

    pub(super) fn qualifier_type(
        &mut self,
        mut q: j::Expression<'s>,
        at: Node<'_>,
    ) -> Result<String> {
        let mut parts = vec![];
        while let j::Expression::FieldAccessExpression(f) = q {
            parts.push(self.class.unit.text(f.name().at(at)?));
            q = f.receiver().at(at)?;
        }
        let j::Expression::NameExpression(n) = q else {
            return Err(feature(at));
        };
        parts.push(self.class.unit.text(n.identifier().at(at)?));
        parts.reverse();
        self.symbols
            .resolve(self.class.unit, &parts.join("/"), at)?
            .ok_or_else(|| error(at, "cannot resolve qualifying type"))
    }

    pub(super) fn qualified_this(&mut self, t: j::ThisExpression<'s>) -> Result<Ty> {
        let at = t.syntax();
        let name = self.qualifier_type(t.qualifier().at(at)?, at)?;
        if self.class.name == name {
            self.load_this(at)?;
        } else {
            self.load_receiver(Some(&name), ReceiverUse::This, at)?;
        }
        Ok(self.this_type(&name))
    }

    /// A class qualifier selects an enclosing instance. An interface
    /// qualifier selects a direct superinterface of the current type
    /// for a non-virtual default method invocation (JLS §15.12.1).
    pub(super) fn super_receiver(
        &mut self,
        expr: j::SuperExpression<'s>,
    ) -> Result<crate::expression::Receiver> {
        use crate::expression::Receiver;
        let at = expr.syntax();
        if let Some(qualifier) = expr.qualifier() {
            let owner = self.qualifier_type(qualifier, at)?;
            if self.symbols.get(&owner, at)?.access & access::INTERFACE != 0 {
                // A direct superinterface qualifies a method invocation
                // or reference only. It never supplies a field receiver.
                if self.is_static()
                    || at
                        .parent()
                        .and_then(j::FieldAccessExpression::cast)
                        .is_some()
                    || !self.symbols.source[&self.class.name]
                        .interfaces
                        .contains(&owner)
                {
                    let name = crate::diagnostic::symbol::class_name(&owner, at, self.symbols);
                    return Err(ReceiverError::NotEnclosing(name).at(at));
                }
                self.load_receiver(None, ReceiverUse::Super, at)?;
                return Ok(Receiver::InterfaceSuper(owner));
            }
            // Lower.visitSelect needs an accessor for C.super even when
            // C is the current class. In a converted method reference
            // the lambda body performs the enclosing field selection.
            if self.class.name == owner {
                self.load_receiver(None, ReceiverUse::Super, at)?;
            } else if at
                .parent()
                .and_then(j::MethodReferenceExpression::cast)
                .is_some()
            {
                self.check_receiver(Some(&owner), ReceiverUse::Super, at)?;
                self.code
                    .load(Kind::Ref, self.enclosing_parameter().unwrap_or(0));
            } else {
                self.load_receiver(Some(&owner), ReceiverUse::Super, at)?;
            }
            let parent = self.symbols.source[&owner].super_name.clone().at(at)?;
            return Ok(Receiver::OuterSuper {
                outer: owner,
                parent,
            });
        } else if self.class.header.flags & access::INTERFACE != 0 {
            return Err(error(at, "interface requires a qualified super invocation"));
        }
        // Gen selects a super item without loading this for static members.
        self.check_receiver(None, ReceiverUse::Super, at)?;
        Ok(Receiver::Super)
    }

    /// JLS §15.12.3 forbids bypassing a more specific implementation
    /// inherited through another direct supertype.
    pub(super) fn check_default_call(
        &mut self,
        qualifier: &str,
        method: &crate::symbols::Resolved,
        at: Node<'_>,
    ) -> Result<()> {
        let m = &method.member;
        if !m.descriptor.starts_with('(') || m.access & (access::PRIVATE | access::STATIC) != 0 {
            return Err(error(at, "interface super requires an instance method"));
        }
        let current = &self.symbols.source[&self.class.name];
        let others: Vec<_> = current
            .interfaces
            .iter()
            .chain(&current.super_name)
            .filter(|ty| ty.as_str() != qualifier)
            .cloned()
            .collect();
        for other in others {
            let mut overrides = Vec::new();
            if self.symbols.hierarchy(&other, at, |ty| {
                if ty.name != method.owner
                    && method.owner != "java/lang/Object"
                    && ty.methods.iter().any(|candidate| {
                        candidate.access & (access::PRIVATE | access::STATIC) == 0
                            && crate::validate::key(candidate) == crate::validate::key(m)
                    })
                {
                    overrides.push(ty.name.clone());
                }
                ty.name == qualifier
            })? {
                return Err(error(at, "redundant superinterface qualifier"));
            }
            for candidate in overrides {
                if self
                    .symbols
                    .hierarchy(&candidate, at, |ty| ty.name == method.owner)?
                {
                    return Err(error(at, "default method overridden in a direct supertype"));
                }
            }
        }
        Ok(())
    }
}
