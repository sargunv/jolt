/*
 * Copyright (c) 2009, 2025, Oracle and/or its affiliates. All rights reserved.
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

//! JLS §§8.10.1, 8.10.3–4. A component is one source use at up to
//! four declaration sites. Resolve values, repeatable containers and
//! type paths once. Explicit methods retain their own annotations.
use super::{Metadata, Target, Uses};
use crate::{
    Node, Required, Result,
    declarations::{Implementation, Method, Unit},
    error, item,
};
use jolt_classfile::{Annotation, Annotations, Class as Writer, MethodMetadata, access};
use jolt_classpath::{AnnotationType, Class, Retention};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::HashSet;

#[derive(Clone)]
pub(super) struct Component {
    declared: Annotations,
    accessor: Annotations,
    parameter: Annotations,
    modifiers: usize,
}

pub(super) struct Generated<'a> {
    field: &'a mut Annotations,
    accessor: Option<&'a mut Annotations>,
    parameter: Option<&'a mut Annotations>,
}

impl Generated<'_> {
    /// A modifier before a qualified type must have a declaration target
    /// at each generated site, or else apply to the leftmost type name.
    /// The component and field share a single source declaration.
    pub(super) fn propagate(
        &mut self,
        at: Node<'_>,
        ty: &AnnotationType,
        value: &Annotation,
    ) -> Result<bool> {
        let mut type_only = false;
        for (target, out) in [
            ("FIELD", Some(&mut *self.field)),
            ("METHOD", self.accessor.as_deref_mut()),
            ("PARAMETER", self.parameter.as_deref_mut()),
        ] {
            let Some(out) = out else {
                continue;
            };
            if let Some(targets) = &ty.targets
                && !targets.contains(target)
            {
                type_only |= target != "FIELD" || !targets.contains("RECORD_COMPONENT");
                continue;
            }
            if target == "METHOD" && value.descriptor == "Ljava/lang/SafeVarargs;" {
                return Err(error(
                    at,
                    "record accessor cannot be a variable arity method",
                ));
            }
            match ty.retention {
                Retention::Source => continue,
                Retention::Runtime => out.visible.push(value.clone()),
                Retention::Class => out.invisible.push(value.clone()),
            }
            if target != "PARAMETER" && value.descriptor == "Ljava/lang/Deprecated;" {
                out.deprecated = true;
            }
        }
        Ok(type_only)
    }
}

impl<'s> Uses<'_, 's, '_> {
    pub(super) fn components(&mut self, metadata: &mut Metadata<'s>) -> Result<()> {
        let Some(record) = j::RecordDeclaration::cast(self.d.header.node) else {
            return Ok(());
        };
        if self.d.unit.lexical.annotated.is_empty() {
            return Ok(());
        }
        let implicit: HashSet<_> = self
            .d
            .methods
            .iter()
            .filter(|m| {
                matches!(m.body, Implementation::Record) && m.member.access & access::FINAL == 0
            })
            .map(|m| m.member.name.as_str())
            .collect();
        for (index, component) in record
            .components()
            .into_iter()
            .flat_map(j::RecordComponentList::elements)
            .filter_map(item)
            .enumerate()
        {
            let at = component.syntax();
            if !self.annotated(at) {
                continue;
            }
            let name = self.d.unit.text(component.name().at(at)?);
            let mut field = Annotations::default();
            let mut accessor = Annotations::default();
            let mut parameter = Annotations::default();
            let mut generated = Generated {
                field: &mut field,
                accessor: implicit.contains(name).then_some(&mut accessor),
                parameter: implicit.contains("<init>").then_some(&mut parameter),
            };
            let mut declared = self.collect(
                component.modifiers().map(AstNode::syntax),
                "RECORD_COMPONENT",
                Some(Target::Field),
                Some(&mut generated),
            )?;
            let mut leading = std::mem::take(&mut declared.types);
            let modifiers = leading.len();
            let varargs = component
                .ellipsis()
                .map(|_| self.explicit(component.varargs_annotations(), Target::Field))
                .transpose()?;
            self.signature_type(
                component.r#type().at(at)?,
                Target::Field,
                None,
                varargs,
                &mut leading,
                &mut declared.types,
            )?;
            // The component, field and accessor carry the embedded
            // annotations first, then the separated modifiers.
            declared.types.append(&mut leading);
            generated.field.types.clone_from(&declared.types);
            for (target, out) in [
                (Target::Return, generated.accessor),
                (Target::FormalParameter(index), generated.parameter),
            ] {
                let Some(out) = out else {
                    continue;
                };
                out.types.clone_from(&declared.types);
                for annotation in &mut out.types {
                    annotation.target = target;
                }
            }
            metadata.fields.insert(name, field);
            metadata.components.insert(
                name,
                Component {
                    declared,
                    accessor,
                    parameter,
                    modifiers,
                },
            );
        }
        Ok(())
    }
}

impl Metadata<'_> {
    pub(crate) fn record(&self, class: &Class, out: &mut Writer) {
        if let Some(components) = &class.record_components {
            out.record(components.iter().map(|m| {
                (
                    m.name.as_str(),
                    m.descriptor.as_str(),
                    m.signature.as_deref(),
                    self.components.get(m.name.as_str()).map(|c| &c.declared),
                )
            }));
        }
    }

    /// Called only for `Implementation::Record` bodies. Explicit accessors
    /// and normal canonical constructors keep their own annotations.
    pub(crate) fn record_method(&self, unit: &Unit<'_>, m: &Method<'_>, out: &mut MethodMetadata) {
        if self.components.is_empty() {
            return;
        }
        if m.member.name == "<init>" {
            // As in method_signature, the parameter modifiers reach
            // the constructor before any parameter's embedded types.
            let mut nested = vec![];
            for (i, (name, _, _)) in m.params.iter().enumerate() {
                let Some(component) = self.components.get(unit.text(*name)) else {
                    continue;
                };
                let mut parameter = component.parameter.clone();
                let start = parameter.types.len() - component.modifiers;
                out.annotations.types.extend(parameter.types.drain(start..));
                nested.append(&mut parameter.types);
                if !parameter.visible.is_empty() || !parameter.invisible.is_empty() {
                    out.parameters
                        .resize_with(m.params.len(), Annotations::default);
                    out.parameters[i] = parameter;
                }
            }
            out.annotations.types.append(&mut nested);
        } else if m.member.access & access::FINAL == 0
            && let Some(component) = self.components.get(m.member.name.as_str())
        {
            out.annotations.clone_from(&component.accessor);
        }
    }
}
