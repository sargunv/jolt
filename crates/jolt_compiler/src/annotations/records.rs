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

pub(super) struct Component {
    declared: Annotations,
    accessor: Annotations,
    parameter: Annotations,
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
            let leading = std::mem::take(&mut declared.types);
            self.visit(
                component.r#type().at(at)?,
                Target::Field,
                &mut vec![],
                leading,
                &mut declared.types,
            )?;
            self.varargs(
                component.varargs_annotations(),
                component.ellipsis().is_some(),
                Target::Field,
                &mut declared,
            )?;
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
    pub(crate) fn record_method(
        &mut self,
        unit: &Unit<'_>,
        m: &Method<'_>,
        out: &mut MethodMetadata<'_>,
    ) {
        if self.components.is_empty() {
            return;
        }
        if m.member.name == "<init>" {
            for (i, (name, _, _)) in m.params.iter().enumerate() {
                let Some(component) = self.components.get_mut(unit.text(*name)) else {
                    continue;
                };
                let mut parameter = std::mem::take(&mut component.parameter);
                out.annotations.types.append(&mut parameter.types);
                if !parameter.visible.is_empty() || !parameter.invisible.is_empty() {
                    out.parameters
                        .resize_with(m.params.len(), Annotations::default);
                    out.parameters[i] = parameter;
                }
            }
        } else if m.member.access & access::FINAL == 0
            && let Some(component) = self.components.get_mut(m.member.name.as_str())
        {
            out.annotations = std::mem::take(&mut component.accessor);
        }
    }
}
