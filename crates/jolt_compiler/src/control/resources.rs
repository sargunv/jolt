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

//! Lower.makeTwrBlock (JLS §14.20.3). Each resource protects the opens,
//! body and closes to its right, but never its own close on normal exit.

use std::rc::Rc;

use super::{Cleanup, Finalizer};
use crate::{
    Node, Required, Result,
    body::{Assignment, Body, Liveness},
    error, feature, item,
    operators::unparenthesized,
    types::Ty,
    unsupported,
};
use jolt_classfile::{Code, Condition, Invoke, Kind, Label, Op, TypeTarget, access};
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, TextSize};

const AUTO_CLOSEABLE: &str = "java/lang/AutoCloseable";
const THROWABLE: &str = "java/lang/Throwable";

#[derive(Clone)]
pub(super) struct Resource {
    slot: u16,
    owner: Rc<str>,
    invoke: Invoke,
    nullable: bool,
    cast: bool,
    exit: TextSize,
}

impl Resource {
    fn skip_null(&self, code: &mut Code, done: Label) {
        if self.nullable {
            code.load(Kind::Ref, self.slot);
            code.jump(Condition::Null, done);
        }
    }

    fn close(&self, code: &mut Code) {
        code.load(Kind::Ref, self.slot);
        if self.cast {
            code.checkcast(AUTO_CLOSEABLE);
        }
        code.invoke(self.invoke, &self.owner, "close", "()V");
    }
}

impl<'s> Body<'s, '_, '_> {
    pub(super) fn resources(
        &mut self,
        spec: j::ResourceSpecification<'s>,
        body: j::Block<'s>,
        live: Liveness,
    ) -> Result<Liveness> {
        let at = spec.syntax();
        let statement = at.parent().at(at)?;
        let exit = body.close_brace().at(at)?.text_range().start();
        let keep = self.locals.len();
        let mut parents = Vec::new();
        let mut close = Vec::new();
        for resource in spec.resources().at(at)?.elements().filter_map(item) {
            // Each synthetic try scans its region once. Bound the total
            // nesting of cleanups, including nested resource lists.
            if self.control.cleanups.len() >= 256 {
                return Err(unsupported(at, "too many nested resources"));
            }
            parents.push(self.begin_region());
            let (opened, ty) = self.open_resource(resource, statement, exit)?;
            close.push((ty, resource.syntax()));
            let start = self.code.label();
            self.code.bind(start);
            self.control.cleanups.push(Cleanup {
                start,
                kind: Finalizer::Resource(opened),
                pending: Vec::new(),
            });
        }
        // FlowAnalyzer visits all initializers before marking the implicit
        // close exceptions in declaration order. Lower closes in reverse.
        for (ty, site) in close {
            self.check_close(ty, site)?;
        }
        let completion = self.block_flow(body, live)?;
        for parent in parents.into_iter().rev() {
            let Cleanup { start, kind, .. } = self.control.cleanups.pop().at(at)?;
            let Finalizer::Resource(resource) = kind else {
                unreachable!()
            };
            let end = self.code.label();
            let done = self.code.label();
            self.code.bind(end);
            let ranges = self.code.protected_ranges(start, end);
            if completion.completes() {
                self.release(&resource);
                if !ranges.is_empty() {
                    self.code.goto(done);
                }
            }
            if !ranges.is_empty() {
                self.exceptional_close(&resource, &ranges, statement)?;
            }
            self.code.bind(done);
            self.end_scopes(resource.slot);
            self.code
                .expand_finalizer(start, 0, &Code::new(), true)
                .map_err(|_| error(at, "method too large"))?;
            self.end_region(*parent);
        }
        self.locals.truncate(keep);
        Ok(completion)
    }

    fn open_resource(
        &mut self,
        resource: j::Resource<'s>,
        statement: Node<'s>,
        exit: TextSize,
    ) -> Result<(Resource, Ty)> {
        let at = resource.syntax();
        let value = resource.value().at(at)?;
        let (ty, slot, nullable) = match value {
            j::ResourceValueSyntax::ResourceVariableDeclaration(v) => {
                self.line(at);
                crate::declarations::final_modifier(v.modifiers())?;
                let source = match v.r#type().at(at)? {
                    j::ResourceVariableType::Type(t) => Some(t),
                    j::ResourceVariableType::Token(_) => None,
                };
                let annotations = self.variable_annotations(
                    v.syntax(),
                    v.modifiers(),
                    source,
                    v.dimensions(),
                    TypeTarget::Resource(self.next_slot),
                )?;
                self.code.annotate(annotations);
                let name = self.class.unit.text(v.name().at(at)?);
                let init = v.initializer().at(at)?;
                let expr = j::Expression::cast(init.value().at(at)?.syntax()).at(at)?;
                let nullable = !matches!(
                    unparenthesized(expr)?,
                    j::Expression::ObjectCreationExpression(_)
                );
                let (ty, slot) = if let Some(source) = source {
                    let ty = self.symbols.ty(self.class.unit, source)?;
                    let slot = self.declare(name, ty.clone(), true, false, at)?;
                    self.locals.last_mut().at(at)?.blank = false;
                    self.initializer(init, &ty)?;
                    self.locals.last_mut().at(at)?.assigned = Assignment::Always;
                    (ty, slot)
                } else {
                    self.inferred_local(name, expr, true, at)?
                };
                (ty, slot, nullable)
            }
            j::ResourceValueSyntax::VariableAccess(v) => {
                self.line(statement);
                let expr = j::Expression::cast(v.expression().at(at)?.syntax()).at(at)?;
                let ty = self.resource_access(expr)?;
                let slot = self.temp(&ty, at)?;
                (ty, slot, true)
            }
            j::ResourceValueSyntax::Bogus(_) => return Err(feature(at)),
        };
        // AutoCloseable may be a secondary bound. A synthetic resource
        // can store the cast value directly. A declared one retains its
        // source erasure in the body and casts only at each close.
        let owner = ty.class_name().unwrap_or(AUTO_CLOSEABLE);
        let secondary = matches!(ty, Ty::Variable(..))
            && !self
                .symbols
                .hierarchy(owner, at, |c| c.name == AUTO_CLOSEABLE)?;
        let owner: Rc<str> = if secondary { AUTO_CLOSEABLE } else { owner }.into();
        let interface = self.symbols.get(&owner, at)?.access & access::INTERFACE != 0;
        let synthetic = matches!(value, j::ResourceValueSyntax::VariableAccess(_));
        if secondary && synthetic {
            self.code.checkcast(AUTO_CLOSEABLE);
        }
        self.code.store(Kind::Ref, slot);
        Ok((
            Resource {
                slot,
                owner,
                invoke: if interface {
                    Invoke::Interface
                } else {
                    Invoke::Virtual
                },
                nullable,
                cast: secondary && !synthetic,
                exit,
            },
            ty,
        ))
    }

    /// `BODY_ONLY_FINALIZE` runs on fallthrough and on transfers leaving
    /// the body. A failure here propagates directly to the enclosing try.
    pub(super) fn release(&mut self, resource: &Resource) {
        self.line_at(resource.exit);
        let done = self.code.label();
        resource.skip_null(&mut self.code, done);
        resource.close(&mut self.code);
        self.code.bind(done);
    }

    fn exceptional_close(
        &mut self,
        resource: &Resource,
        ranges: &[(Label, Label)],
        statement: Node<'s>,
    ) -> Result<()> {
        let handler = self.code.label();
        for &(from, to) in ranges {
            self.code.gen_catch(from, to, handler, Some(THROWABLE));
        }
        self.code.bind(handler);
        self.line(statement);
        let throwable = Ty::Class(THROWABLE.into());
        let primary = self.temp(&throwable, statement)?;
        self.code.store(Kind::Ref, primary);
        let rethrow = self.code.label();
        resource.skip_null(&mut self.code, rethrow);

        let start = self.code.label();
        let end = self.code.label();
        let suppress = self.code.label();
        self.code.bind(start);
        resource.close(&mut self.code);
        self.code.bind(end);
        self.code.goto(rethrow);

        self.code.gen_catch(start, end, suppress, Some(THROWABLE));
        self.code.bind(suppress);
        let failure = self.temp(&throwable, statement)?;
        self.code.store(Kind::Ref, failure);
        self.code.load(Kind::Ref, primary);
        self.code.load(Kind::Ref, failure);
        self.code.invoke(
            Invoke::Virtual,
            THROWABLE,
            "addSuppressed",
            "(Ljava/lang/Throwable;)V",
        );
        self.end_scopes(failure);

        self.code.bind(rethrow);
        self.code.load(Kind::Ref, primary);
        self.code.emit(Op::AThrow);
        self.end_scopes(primary);
        Ok(())
    }
}
