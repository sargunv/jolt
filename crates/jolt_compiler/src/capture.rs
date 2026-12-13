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

//! `Flow.CaptureAnalyzer` checks actual references after `AssignAnalyzer` has
//! seen every write, including writes on loop back edges. A synthetic field
//! or parameter forwards the declaration's identity without adding a use.
use crate::{
    Diagnostics, Node, Source,
    body::{Local, LocalRole},
    diagnostic::{AssignmentIssue, variable_position},
};
use jolt_syntax::TextSize;

#[derive(Clone, Copy)]
pub(super) enum Finality {
    Unchanged,
    Reassigned,
    Shared(Binding),
    Captured(Binding),
}

#[derive(Clone, Copy)]
pub(super) struct Binding(usize);

struct Declaration {
    name: Box<str>,
    reassigned: bool,
    write: Write,
}

enum Write {
    Mutable,
    Final,
    Assignment(AssignmentIssue),
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Context {
    Lambda,
    Inner,
    Guard,
    GuardWrite,
    Resource,
}

#[derive(Default)]
pub(super) struct CaptureFlow {
    declarations: Vec<Declaration>,
    uses: Vec<(Binding, TextSize, Context)>,
}

impl Local<'_> {
    /// Only variables referenced across a boundary need a stable index.
    pub(super) fn binding(&mut self, flow: &mut CaptureFlow) -> Binding {
        match self.finality {
            Finality::Shared(id) | Finality::Captured(id) => return id,
            Finality::Unchanged | Finality::Reassigned => (),
        }
        let id = Binding(flow.declarations.len());
        flow.declarations.push(Declaration {
            name: self.name.into(),
            reassigned: matches!(self.finality, Finality::Reassigned),
            write: if !self.is_final {
                Write::Mutable
            } else if self.role == LocalRole::Parameter {
                Write::Assignment(AssignmentIssue::Parameter)
            } else if self.blank {
                Write::Assignment(AssignmentIssue::Reassigned)
            } else {
                Write::Final
            },
        });
        self.finality = Finality::Shared(id);
        id
    }

    pub(super) fn reassign(&mut self, flow: &mut CaptureFlow) {
        match self.finality {
            Finality::Shared(id) => flow.declarations[id.0].reassigned = true,
            Finality::Captured(_) => (),
            _ => self.finality = Finality::Reassigned,
        }
    }
}

impl CaptureFlow {
    pub(super) fn reference(&mut self, id: Binding, at: Node<'_>, context: Context) {
        self.uses.push((id, variable_position(at), context));
    }

    pub(super) fn write(
        &mut self,
        id: Binding,
        at: Node<'_>,
        context: Context,
    ) -> crate::Result<()> {
        let declaration = &mut self.declarations[id.0];
        match declaration.write {
            Write::Final => {
                return Err(crate::expression::final_variable(
                    at,
                    &declaration.name,
                    false,
                ));
            }
            Write::Assignment(issue) => {
                return Err(issue.error(&declaration.name, variable_position(at)));
            }
            Write::Mutable => declaration.reassigned = true,
        }
        self.reference(id, at, context);
        Ok(())
    }

    pub(super) fn finish(&mut self, log: &mut Diagnostics, source: &Source) {
        for (id, offset, context) in self.uses.drain(..) {
            let declaration = &self.declarations[id.0];
            if declaration.reassigned || matches!(context, Context::GuardWrite) {
                log.at(source, context.error(&declaration.name, offset));
            }
        }
        self.declarations.clear();
    }
}
