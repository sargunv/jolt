/*
 * Copyright (c) 2003, 2025, Oracle and/or its affiliates. All rights reserved.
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

//! Annotation interfaces and annotation uses (JLS §§9.6–9.7).
mod code;
mod early;
mod qualified;
mod records;
mod signature;

use crate::{
    ClassFile, Node, Required, Result, constants,
    declarations::{Declaration, Header, Implementation, Method, Unit},
    diagnostic::{AnnotationIssue, Detail, symbol::class_name},
    error, feature, item, literals,
    symbols::{Symbols, dimensions, qualified},
    types::Ty,
    unsupported,
};
use jolt_classfile::{Annotation, Annotations, ElementValue as Value, MethodMetadata, access as a};
use jolt_classfile::{TypeAnnotation, TypeTarget as Target};
use jolt_classpath::{AnnotationType, Deprecation, Retention};
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, NodeId};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

pub(super) use early::{Checks, check, syntax_error};
pub(super) use qualified::{annotated_application, check_prefix_type};
pub(super) use signature::check_site;

#[derive(Clone)]
pub(super) struct Metadata<'s> {
    pub class: Annotations,
    pub fields: HashMap<&'s str, Annotations>,
    components: HashMap<&'s str, records::Component>,
    methods: HashMap<NodeId, MethodMetadata>,
}

const PACKAGE_FLAGS: u16 = a::INTERFACE | a::ABSTRACT | a::SYNTHETIC;

/// Attribute descriptor annotations in their own import scope. Neither
/// descriptor has a Deprecated attribute, even for @Deprecated.
pub(super) fn descriptor<'s>(
    unit: &'s Unit<'s>,
    list: j::AnnotationList<'s>,
    symbols: &mut Symbols<'_>,
) -> Result<Annotations> {
    let node = list.syntax().parent().at(list.syntax())?;
    let (name, flags, target) = if j::PackageDeclaration::cast(node).is_some() {
        ("package-info", PACKAGE_FLAGS, "PACKAGE")
    } else {
        ("module-info", a::MODULE, "MODULE")
    };
    let header = Header {
        node,
        name,
        flags,
        source_flags: flags,
        sealing: crate::sealed::Sealing::Ordinary,
        parent: None,
        interfaces: None,
        members: list.syntax(),
        outer: None,
    };
    let scope = Declaration::enter_as(unit, header, unit.qualify(name), None, symbols)?;
    Uses {
        d: &scope,
        symbols,
        locals: &[],
    }
    .list(Some(list.syntax()), target, None)
}

/// Javac's default package-info policy depends on the presence of an
/// annotation in source, including one discarded by SOURCE retention.
pub(super) fn package(unit: &Unit<'_>, symbols: &mut Symbols<'_>) -> Result<Option<ClassFile>> {
    let Some(list) = unit
        .package_site
        .and_then(j::PackageDeclaration::cast)
        .and_then(j::PackageDeclaration::annotations)
        .filter(|list| list.elements().next().is_some())
    else {
        return Ok(None);
    };
    let at = list.syntax();
    let name = unit.qualify("package-info");
    if symbols.source.contains_key(&name) {
        return Err(error(at, "package is already annotated"));
    }
    let mut writer = jolt_classfile::Class::new(PACKAGE_FLAGS, &name, "java/lang/Object");
    writer.source_file("package-info.java");
    writer.annotations(&descriptor(unit, list, symbols)?);
    let bytes = writer
        .finish()
        .map_err(|e| crate::diagnostic::encoding(at, e))?;
    Ok(Some(ClassFile { name, bytes }))
}

pub(super) fn element<'s>(
    d: &Declaration<'s>,
    elem: j::AnnotationElementDeclaration<'s>,
    symbols: &mut Symbols<'_>,
) -> Result<Method<'s>> {
    let at = elem.syntax();
    let name = d.unit.text(elem.name().at(at)?);
    let access = crate::modifiers::Kind::AnnotationElement.check(
        elem.modifiers(),
        elem.name().at(at)?,
        d.unit.source,
        &mut symbols.log,
    );
    let ret = symbols
        .ty(d.unit, elem.r#type().at(at)?)?
        .array(dimensions(elem.dimensions()), at)?;
    let mut method = Method::new(at, name, access, ret, Implementation::Abstract);
    let signature = format!("(){}", method.ret.signature());
    method.member.signature = (signature != method.member.descriptor).then_some(signature);
    Ok(method)
}

fn check_element(method: &Method<'_>, symbols: &mut Symbols<'_>) -> Result<()> {
    let at = method.node;
    let name = method.member.name.as_str();
    let ret = &method.ret;
    // JLS §9.6.1 forbids signatures override-equivalent to public or
    // protected methods of Object or Annotation. Elements take no arguments.
    for parent in ["java/lang/Object", "java/lang/annotation/Annotation"] {
        if symbols.get(parent, at)?.methods.iter().any(|m| {
            m.name == name
                && m.access & (a::PUBLIC | a::PROTECTED) != 0
                && m.descriptor.starts_with("()")
        }) {
            return Err(error(
                at,
                "annotation element overrides an inherited method",
            ));
        }
    }
    let scalar = if let Ty::Array(t) = ret {
        t.as_ref()
    } else {
        ret
    };
    let valid = if let Some(owner) = scalar.class_name() {
        matches!(owner, "java/lang/String" | "java/lang/Class")
            || symbols.get(owner, at)?.access & (a::ANNOTATION | a::ENUM) != 0
    } else {
        scalar.numeric() || *scalar == Ty::Boolean
    };
    if !valid {
        return Err(error(at, "invalid annotation element type"));
    }
    Ok(())
}

const REPEATABLE: &str = "java/lang/annotation/Repeatable";
const RETENTION: &str = "java/lang/annotation/Retention";
const TARGET: &str = "java/lang/annotation/Target";

fn annotations(node: Node<'_>) -> impl Iterator<Item = j::Annotation<'_>> {
    node.children()
        .filter_map(|n| j::Annotation::cast(n.as_node()?))
}

fn mods(node: Node<'_>) -> Option<Node<'_>> {
    node.children()
        .find_map(|n| j::ModifierList::cast(n.as_node()?))
        .map(AstNode::syntax)
}

/// Enter retention, repeatability and target constraints before attribution.
/// Resolve other uses once every source declaration and its defaults are known.
pub(super) fn annotation_type(
    d: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
) -> Result<Box<AnnotationType>> {
    let mut ty = Box::<AnnotationType>::default();
    for elem in d
        .header
        .members
        .children()
        .filter_map(|n| j::AnnotationElementDeclaration::cast(n.as_node()?))
    {
        if elem.default().is_some() {
            ty.defaults
                .insert(d.unit.text(elem.name().at(elem.syntax())?).into());
        }
    }
    let mut uses = Uses {
        d,
        symbols,
        locals: &[],
    };
    for ann in mods(d.header.node).into_iter().flat_map(annotations) {
        let owner = uses.owner(ann)?;
        match owner.as_str() {
            "java/lang/annotation/Documented" => ty.documented = true,
            "java/lang/annotation/Inherited" => ty.inherited = true,
            _ => (),
        }
        if !matches!(owner.as_str(), RETENTION | TARGET | REPEATABLE) {
            continue;
        }
        let at = ann.syntax();
        // No container is available for synthesis. Ordinary attribution
        // still rejects the missing value even if the type never repeats.
        if owner == REPEATABLE
            && ann
                .arguments()
                .and_then(j::AnnotationArgumentList::elements)
                .is_none_or(|args| args.elements().next().is_none())
        {
            continue;
        }
        let value = uses.annotation(&owner, ann, 0)?;
        match value.elements.as_slice() {
            [(_, Value::Class(desc))] if owner == REPEATABLE => {
                let Ty::Class(name) = Ty::parse(desc, at)? else {
                    return Err(error(at, "expected annotation container type"));
                };
                ty.container = Some(name);
            }
            [(_, Value::Enum(_, policy))] if owner == RETENTION => {
                ty.retention = Retention::from_name(policy).at(at)?;
            }
            [(_, Value::Array(values))] if owner == TARGET => {
                let mut targets = HashSet::new();
                for value in values {
                    let Value::Enum(_, target) = value else {
                        return Err(error(at, "expected ElementType"));
                    };
                    if !targets.insert(target.clone()) {
                        return Err(error(at, "duplicate annotation target"));
                    }
                }
                ty.targets = Some(targets);
            }
            _ => return Err(error(at, "invalid meta-annotation")),
        }
    }
    Ok(ty)
}

/// Declaration annotations are attributed after constants are available,
/// before any top-level class can be emitted. Keep the result for bridges
/// and for the writer. Executable uses belong to their enclosing class.
pub(super) fn enter(d: &mut Declaration<'_>, symbols: &mut Symbols<'_>) -> Result<()> {
    let annotated = &d.unit.lexical.annotated;
    let doc = d.unit.lexical.doc_deprecation;
    if d.cyclic || (annotated.is_empty() && !doc && d.header.flags & (a::ANNOTATION | a::ENUM) == 0)
    {
        return Ok(());
    }
    let mut metadata = declaration_metadata(d, symbols)?;
    if d.attr_errors.is_empty()
        && let Err(error) = check_class(d, &metadata, symbols)
    {
        d.attr_errors.push(error);
    }
    for m in &d.methods {
        if (j::AnnotationElementDeclaration::cast(m.node).is_some() && d.attr_errors.is_empty())
            || ((annotated.contains(&m.node.id())
                || doc && m.node.first_token().is_some_and(j::has_deprecated_tag))
                && (j::MethodDeclaration::cast(m.node).is_some()
                    || j::ConstructorDeclaration::cast(m.node).is_some()
                    || j::CompactConstructorDeclaration::cast(m.node).is_some()))
        {
            metadata.methods.insert(m.node.id(), method(d, m, symbols)?);
        }
    }
    if metadata.class.deprecated
        || metadata.fields.values().any(|a| a.deprecated)
        || metadata.methods.values().any(|a| a.annotations.deprecated)
    {
        let class = symbols.source.get_mut(&d.name).at(d.header.node)?;
        class.deprecation = deprecation(&metadata.class);
        for field in &mut class.fields {
            field.deprecation = metadata
                .fields
                .get(field.name.as_str())
                .and_then(deprecation);
        }
        for (method, decl) in class.methods.iter_mut().zip(&d.methods) {
            method.deprecation = metadata
                .methods
                .get(&decl.node.id())
                .and_then(|a| deprecation(&a.annotations));
        }
    }
    d.annotations = Some(Box::new(metadata));
    Ok(())
}

/// `TypeEnter.markDeprecated` records the resolved annotation on the
/// symbol so that uses in other compilation units see the same flags
/// as clients of the emitted class.
fn deprecation(annotations: &Annotations) -> Option<Deprecation> {
    if !annotations.deprecated {
        return None;
    }
    let removal = annotations
        .visible
        .iter()
        .find(|a| a.descriptor == "Ljava/lang/Deprecated;")
        .is_some_and(|a| {
            a.elements.iter().any(|(name, value)| {
                name == "forRemoval"
                    && matches!(
                        value,
                        Value::Constant(b'Z', jolt_classfile::Constant::Int(1))
                    )
            })
        });
    Some(if removal {
        Deprecation::Removal
    } else {
        Deprecation::Standard
    })
}

pub(super) fn prepare<'d, 's>(
    d: &'d Declaration<'s>,
    symbols: &mut Symbols<'_>,
) -> Result<Cow<'d, Metadata<'s>>> {
    if let Some(metadata) = d.annotations.as_deref() {
        early::initializers(d, symbols)?;
        return Ok(Cow::Borrowed(metadata));
    }
    // Local classes are entered in the lexical scope of their body.
    let metadata = declaration_metadata(d, symbols)?;
    check_class(d, &metadata, symbols)?;
    Ok(Cow::Owned(metadata))
}

/// Validate the declaration itself during class attribution. This is distinct
/// from attributing an annotation use and its arguments during member entry.
fn check_class(
    d: &Declaration<'_>,
    metadata: &Metadata<'_>,
    symbols: &mut Symbols<'_>,
) -> Result<()> {
    let at = d.header.node;
    let mut uses = Uses {
        d,
        symbols,
        locals: &[],
    };
    if j::InterfaceDeclaration::cast(at).is_some()
        && metadata
            .class
            .visible
            .iter()
            .any(|a| a.descriptor == "Ljava/lang/FunctionalInterface;")
    {
        for ann in mods(at).into_iter().flat_map(annotations) {
            if uses.owner(ann)? == "java/lang/FunctionalInterface" {
                uses.symbols.check_functional(&d.name, ann.syntax())?;
                break;
            }
        }
    }
    if d.header.flags & a::ANNOTATION == 0 {
        return Ok(());
    }
    if let Some(ty) = uses.symbols.source[&d.name]
        .annotation
        .as_deref()
        .filter(|t| t.container.is_some())
        .cloned()
        && let Some(container) = &ty.container
    {
        for ann in mods(at).into_iter().flat_map(annotations) {
            if uses.owner(ann)? == REPEATABLE {
                check_container(&d.name, &ty, container, ann.syntax(), uses.symbols)?;
                break;
            }
        }
    }
    for m in &d.methods {
        if j::AnnotationElementDeclaration::cast(m.node).is_some() {
            check_element(m, uses.symbols)?;
        }
    }
    Ok(())
}

fn declaration_metadata<'s>(
    d: &Declaration<'s>,
    symbols: &mut Symbols<'_>,
) -> Result<Metadata<'s>> {
    let at = d.header.node;
    let mut uses = Uses {
        d,
        symbols,
        locals: &[],
    };
    let target = if j::AnnotationInterfaceDeclaration::cast(at).is_some() {
        "ANNOTATION_TYPE"
    } else {
        "TYPE"
    };
    // Neither an anonymous class nor the implicit class in a compact
    // source has its own modifiers. A leading doc tag belongs to the
    // enum constant or first member, never to the generated class.
    let mut class = if d.header.name.is_empty() || j::CompilationUnit::cast(at).is_some() {
        Annotations::default()
    } else {
        uses.declaration(at, mods(at), target, None)?
    };
    if uses.annotated(at) {
        uses.class_signature(&mut class)?;
    }
    let mut fields = HashMap::new();
    for field in d
        .header
        .members
        .children()
        .filter_map(|n| j::FieldDeclaration::cast(n.as_node()?))
    {
        let mut anns = uses.declaration(
            field.syntax(),
            field.modifiers().map(AstNode::syntax),
            "FIELD",
            Some(Target::Field),
        )?;
        let annotated = uses.annotated(field.syntax());
        if annotated {
            uses.field_signature(field, &mut anns)?;
        }
        if annotated || anns.deprecated || !anns.visible.is_empty() || !anns.invisible.is_empty() {
            for var in field.declarators().at(at)?.elements().filter_map(item) {
                let mut metadata = anns.clone();
                uses.array_suffix(var.dimensions(), Target::Field, &mut metadata)?;
                fields.insert(d.unit.text(var.name().at(at)?), metadata);
            }
        }
    }
    for value in j::EnumDeclaration::cast(at)
        .and_then(j::EnumDeclaration::body)
        .and_then(j::EnumBody::constants)
        .into_iter()
        .flat_map(j::EnumConstantList::elements)
        .filter_map(item)
    {
        let anns = uses.declaration(
            value.syntax(),
            value.annotations().map(AstNode::syntax),
            "ENUM_CONSTANT",
            None,
        )?;
        if anns.deprecated || !anns.visible.is_empty() || !anns.invisible.is_empty() {
            fields.insert(d.unit.text(value.name().at(at)?), anns);
        }
    }
    let mut metadata = Metadata {
        class,
        fields,
        components: HashMap::new(),
        methods: HashMap::new(),
    };
    uses.components(&mut metadata)?;
    Ok(metadata)
}

pub(super) fn method(
    d: &Declaration<'_>,
    m: &Method<'_>,
    symbols: &mut Symbols<'_>,
) -> Result<MethodMetadata> {
    let at = m.node;
    if let Some(metadata) = &d.annotations
        && let Some(attrs) = metadata.methods.get(&at.id())
    {
        return Ok(attrs.clone());
    }
    let mut uses = Uses {
        d,
        symbols,
        locals: &[],
    };
    let mut result = MethodMetadata {
        signature: m.member.signature.clone(),
        ..MethodMetadata::default()
    };
    let (target, parameters) = if let Some(decl) = j::MethodDeclaration::cast(at) {
        ("METHOD", decl.parameters())
    } else if let Some(ctor) = j::ConstructorDeclaration::cast(at) {
        ("CONSTRUCTOR", ctor.parameters())
    } else if let Some(elem) = j::AnnotationElementDeclaration::cast(at) {
        if let Some(default) = elem.default() {
            result.default = Some(uses.value(default.value().at(at)?, &m.ret, 0)?);
        }
        ("METHOD", None)
    } else if j::CompactConstructorDeclaration::cast(at).is_some() {
        ("CONSTRUCTOR", None)
    } else {
        return Ok(result);
    };
    let ret = (target == "CONSTRUCTOR" || m.ret != Ty::Void).then_some(Target::Return);
    result.annotations = uses.declaration(at, mods(at), target, ret)?;
    if uses.annotated(at) {
        uses.method_signature(at, parameters, m.params.len(), &mut result)?;
    }
    Ok(result)
}

/// A constant cast has no instruction to annotate. Check the use before
/// folding, including when it appears inside an annotation element value.
pub(super) fn constant_cast(
    d: &Declaration<'_>,
    symbols: &mut Symbols<'_>,
    locals: &[crate::body::Local<'_>],
    cast: j::CastExpression<'_>,
) -> Option<()> {
    if symbols.body_depth + 8 > 96 {
        return None;
    }
    let ty = cast.r#type()?;
    // The field-constant pass is speculative. Leave diagnostics on
    // rejected casts to attribution of the enclosing initializer.
    let outer = std::mem::take(&mut symbols.log);
    symbols.body_depth += 8;
    let result =
        Uses { locals, d, symbols }.visit(ty, Target::Cast(0), &mut vec![], vec![], &mut vec![]);
    symbols.body_depth -= 8;
    let log = std::mem::replace(&mut symbols.log, outer);
    result.ok()?;
    if log.has_errors() {
        return None;
    }
    symbols.log.append(log);
    Some(())
}

impl crate::body::Body<'_, '_, '_> {
    /// A pattern's declaration annotations are checked but never enter
    /// the class file (JLS §9.6.4.2).
    pub(super) fn local_modifiers(
        &mut self,
        mods: Option<j::ParameterModifierList<'_>>,
    ) -> Result<bool> {
        let Some(list) = mods else { return Ok(false) };
        if annotations(list.syntax()).next().is_some() {
            Uses {
                d: self.class,
                symbols: self.symbols,
                locals: &self.locals,
            }
            .list(Some(list.syntax()), "PATTERN", None)?;
        }
        crate::declarations::final_modifier(mods)
    }
}

fn duplicate(owner: &str, at: Node<'_>, symbols: &mut Symbols<'_>) -> crate::Error {
    let owner = class_name(owner, at, symbols);
    error(at, format!("duplicate annotation {owner}"))
        .with_detail(Detail::Annotation(AnnotationIssue::MissingContainer(owner)))
}

fn invalid_target(
    owner: &str,
    at: Node<'_>,
    target: &str,
    order: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> crate::Error {
    let issue = if matches!(target, "TYPE_USE" | "TYPE_PARAMETER") {
        AnnotationIssue::InvalidTypeTarget {
            owner: class_name(owner, at, symbols),
            order: order.text_range().start(),
        }
    } else {
        AnnotationIssue::InvalidTarget
    };
    error(at, format!("annotation does not target {target}")).with_detail(Detail::Annotation(issue))
}

struct Uses<'a, 's, 'p> {
    locals: &'a [crate::body::Local<'s>],
    d: &'a Declaration<'s>,
    symbols: &'a mut Symbols<'p>,
}

impl Uses<'_, '_, '_> {
    fn owner(&mut self, ann: j::Annotation<'_>) -> Result<String> {
        let at = ann.syntax();
        let name = qualified(ann.name().at(at)?);
        self.symbols
            .resolve(self.d.unit, &name, at)?
            .ok_or_else(|| error(at, format!("cannot resolve annotation {name}")))
    }

    fn declaration(
        &mut self,
        at: Node<'_>,
        mods: Option<Node<'_>>,
        target: &str,
        type_target: Option<Target>,
    ) -> Result<Annotations> {
        // After method type parameters, an annotation may still apply to
        // the method declaration as well as (or instead of) its result.
        let trailing = j::MethodDeclaration::cast(at)
            .and_then(j::MethodDeclaration::return_annotations)
            .map(AstNode::syntax);
        let mut result = self.list(mods.into_iter().chain(trailing), target, type_target)?;
        result.deprecated = at.first_token().is_some_and(j::has_deprecated_tag)
            || result
                .visible
                .iter()
                .any(|ann| ann.descriptor == "Ljava/lang/Deprecated;");
        Ok(result)
    }

    fn list<'n>(
        &mut self,
        mods: impl IntoIterator<Item = Node<'n>>,
        target: &str,
        type_target: Option<Target>,
    ) -> Result<Annotations> {
        self.collect(mods, target, type_target, None)
    }

    fn collect<'n>(
        &mut self,
        mods: impl IntoIterator<Item = Node<'n>>,
        target: &str,
        type_target: Option<Target>,
        mut generated: Option<&mut records::Generated<'_>>,
    ) -> Result<Annotations> {
        let mut result = Annotations::default();
        let mut indices = HashMap::new();
        let mut groups: Vec<(String, Vec<j::Annotation<'n>>)> = Vec::new();
        for ann in mods.into_iter().flat_map(annotations) {
            let owner = self.owner(ann)?;
            let (index, _) = *indices.entry(owner.clone()).or_insert_with(|| {
                groups.push((owner, Vec::new()));
                (groups.len() - 1, ann.syntax())
            });
            groups[index].1.push(ann);
        }
        for (owner, group) in groups {
            let at = group[0].syntax();
            if owner == "java/lang/FunctionalInterface"
                && j::InterfaceDeclaration::cast(self.d.header.node).is_none()
            {
                self.symbols.check_functional(&self.d.name, at)?;
            }
            let Some((effective_name, value)) = self.group(&owner, &group, &indices)? else {
                continue;
            };
            let effective = self
                .symbols
                .get(&effective_name, at)?
                .annotation
                .as_deref()
                .at(at)?;
            let Some(placement) = applicable(effective, target, type_target, at)? else {
                let failure = if owner == effective_name {
                    // Check validates leading receiver annotations on the
                    // parameter declaration before checking the receiver type.
                    let receiver = at
                        .parent()
                        .and_then(Node::parent)
                        .and_then(j::ReceiverParameter::cast);
                    let site = if receiver.is_some()
                        && effective
                            .targets
                            .as_ref()
                            .is_some_and(|t| !includes(t, "PARAMETER"))
                    {
                        "PARAMETER"
                    } else {
                        target
                    };
                    invalid_target(&owner, at, site, at, self.symbols)
                } else {
                    self.invalid_container(&effective_name, target, at)
                };
                self.symbols.log.at(self.d.unit.source, failure);
                continue;
            };
            let retention = effective.retention;
            let check = if let Some(generated) = generated.as_deref_mut() {
                generated.propagate(at, effective, &value)? && placement.ty.is_some()
            } else {
                !placement.declaration
            };
            if check {
                self.check_prefix(at)?;
            }
            if retention == Retention::Source {
                continue;
            }
            let visible = retention == Retention::Runtime;
            if placement.declaration {
                let values = if visible {
                    &mut result.visible
                } else {
                    &mut result.invisible
                };
                if placement.ty.is_none() {
                    values.push(value);
                    continue;
                }
                values.push(value.clone());
            }
            if let Some(target) = placement.ty {
                result.types.push(TypeAnnotation {
                    target,
                    path: vec![],
                    visible,
                    annotation: value,
                });
            }
        }
        Ok(result)
    }

    // Annotate.processRepeatedAnnotations checks the container's value
    // method for each occurrence. Only a valid group becomes an array.
    fn group<'a>(
        &mut self,
        owner: &'a str,
        group: &[j::Annotation<'_>],
        indices: &HashMap<String, (usize, Node<'_>)>,
    ) -> Result<Option<(Cow<'a, str>, Annotation)>> {
        let first = group[0];
        let at = first.syntax();
        if group.len() == 1 {
            return Ok(Some((
                Cow::Borrowed(owner),
                self.annotation(owner, first, 0)?,
            )));
        }
        let Some(container) = self
            .symbols
            .get(owner, at)?
            .annotation
            .as_deref()
            .at(at)?
            .container
            .clone()
        else {
            for ann in &group[1..] {
                let failure = duplicate(owner, ann.syntax(), self.symbols);
                self.symbols.log.at(self.d.unit.source, failure);
            }
            return Ok(None);
        };
        // Annotate.getContainingType excludes the original type.
        // Check reports the cycle at its element declaration.
        if container == owner {
            return Ok(None);
        }
        if let Some(&(_, explicit)) = indices.get(&container) {
            let name = class_name(&container, explicit, self.symbols);
            let failure = error(explicit, "repeated annotation and explicit container")
                .with_detail(Detail::Annotation(AnnotationIssue::ExplicitContainer(name)));
            self.symbols.log.at(self.d.unit.source, failure);
            return Ok(None);
        }
        if let Err(failure) = container_elements(owner, &container, at, self.symbols) {
            if matches!(
                failure.detail.as_deref(),
                Some(Detail::Annotation(AnnotationIssue::NoDefault(..)))
            ) {
                let issue = AnnotationIssue::InvalidRepeated(class_name(owner, at, self.symbols));
                self.symbols.log.at(
                    self.d.unit.source,
                    failure.with_detail(Detail::Annotation(issue)),
                );
            } else {
                for ann in group {
                    let mut err = failure.clone();
                    err.offset = ann.syntax().text_range().start();
                    self.symbols.log.at(self.d.unit.source, err);
                }
            }
            return Ok(None);
        }
        let mut values = Vec::with_capacity(group.len());
        for &ann in group {
            values.push(Value::Annotation(self.annotation(owner, ann, 0)?));
        }
        let annotation = Annotation {
            descriptor: format!("L{container};"),
            elements: vec![("value".into(), Value::Array(values))],
        };
        Ok(Some((Cow::Owned(container), annotation)))
    }

    fn invalid_container(&mut self, owner: &str, target: &str, at: Node<'_>) -> crate::Error {
        let name = class_name(owner, at, self.symbols);
        let issue = if target == "TYPE_USE" {
            AnnotationIssue::InvalidContainerContext(name)
        } else {
            let mut site = Some(at);
            let mut symbol = None;
            while let Some(node) = site {
                if node == self.d.header.node {
                    break;
                }
                if let Some(method) = self.d.methods.iter().find(|m| m.node == node) {
                    symbol = Some(crate::diagnostic::method_name(self.d, method));
                    break;
                }
                if let Some(field) = j::FieldDeclaration::cast(node) {
                    symbol = field
                        .declarators()
                        .and_then(|list| list.elements().find_map(item))
                        .and_then(j::VariableDeclarator::name)
                        .map(|token| self.d.unit.text(token).to_owned());
                    break;
                }
                site = node.parent();
            }
            AnnotationIssue::InvalidContainerTarget(
                name,
                symbol.unwrap_or_else(|| class_name(&self.d.name, at, self.symbols)),
            )
        };
        error(at, format!("annotation does not target {target}"))
            .with_detail(Detail::Annotation(issue))
    }

    fn annotation(
        &mut self,
        owner: &str,
        ann: j::Annotation<'_>,
        depth: usize,
    ) -> Result<Annotation> {
        let at = ann.syntax();
        if depth > 32 {
            return Err(unsupported(at, "deeply nested annotation"));
        }
        let mut elements = Vec::new();
        let mut seen = HashSet::new();
        let mut shorthand = false;
        for arg in ann
            .arguments()
            .and_then(j::AnnotationArgumentList::elements)
            .into_iter()
            .flat_map(j::AnnotationElementArgumentList::elements)
            .filter_map(item)
        {
            let (name, value) = match arg {
                j::AnnotationArgumentSyntax::AnnotationElementValue(value) => {
                    shorthand = true;
                    ("value", value)
                }
                j::AnnotationArgumentSyntax::AnnotationElementValuePair(pair) => {
                    (self.d.unit.text(pair.name().at(at)?), pair.value().at(at)?)
                }
                j::AnnotationArgumentSyntax::Bogus(_) => return Err(feature(arg.syntax())),
            };
            if shorthand && !elements.is_empty() {
                return Err(error(at, "mixed annotation argument syntax"));
            }
            let member = self
                .symbols
                .get(owner, at)?
                .methods
                .iter()
                .find(|m| m.name == name && m.descriptor.starts_with("()"))
                .ok_or_else(|| error(at, format!("unknown annotation element {name}")))?
                .clone();
            let ty = if let Some(ty) = self.symbols.specialize(owner, &member, &[], &[], at)? {
                ty
            } else {
                Ty::method(&member.descriptor, at)?.1
            };
            let value = self.value(value, &ty, depth)?;
            if seen.insert(name) {
                elements.push((name.to_owned(), value));
            } else {
                let site = arg.syntax();
                let issue = AnnotationIssue::DuplicateMember {
                    name: name.into(),
                    owner: class_name(owner, at, self.symbols),
                };
                let failure = error(site, format!("duplicate annotation element {name}"))
                    .with_detail(Detail::Annotation(issue));
                self.symbols.log.at(self.d.unit.source, failure);
            }
        }
        let class = self.symbols.get(owner, at)?;
        let ty = class
            .annotation
            .as_deref()
            .ok_or_else(|| error(at, "annotation type required"))?;
        // Check.validateAnnotation reports every repeated assignment,
        // followed by a single diagnostic listing all missing members in
        // declaration order (the reverse of javac's scope iteration).
        let names: Vec<_> = class
            .methods
            .iter()
            .filter(|method| {
                method.access & a::ABSTRACT != 0
                    && !seen.contains(method.name.as_str())
                    && !ty.defaults.contains(&method.name)
            })
            .map(|method| method.name.clone())
            .collect();
        if !names.is_empty() {
            let failure = error(
                at,
                format!("missing annotation element {}", names.join(", ")),
            )
            .with_detail(Detail::Annotation(AnnotationIssue::MissingMembers {
                names,
                owner: class_name(owner, at, self.symbols),
            }));
            self.symbols.log.at(self.d.unit.source, failure);
        }
        Ok(Annotation {
            descriptor: format!("L{owner};"),
            elements,
        })
    }

    fn value(
        &mut self,
        value: j::AnnotationElementValue<'_>,
        ty: &Ty,
        depth: usize,
    ) -> Result<Value> {
        use j::AnnotationElementValueContent as E;
        let at = value.syntax();
        let content = value.value().at(at)?;
        if let Ty::Array(t) = ty {
            if matches!(**t, Ty::Array(_)) {
                return Err(error(at, "invalid annotation array type"));
            }
            let values = if let E::AnnotationArrayInitializer(a) = content {
                a.values()
                    .into_iter()
                    .flat_map(j::AnnotationElementValueList::elements)
                    .filter_map(item)
                    .map(|v| self.value(v, t, depth))
                    .collect::<Result<_>>()?
            } else {
                vec![self.value(value, t, depth)?]
            };
            return Ok(Value::Array(values));
        }
        if let E::Annotation(ann) = content {
            let owner = self.owner(ann)?;
            if ty.class_name() != Some(&owner) {
                return Err(error(at, "incorrect nested annotation type"));
            }
            return Ok(Value::Annotation(self.annotation(
                &owner,
                ann,
                depth + 1,
            )?));
        }
        let E::Expression(expr) = content else {
            return Err(error(at, "unexpected annotation array"));
        };
        if ty.class_name() == Some("java/lang/Class") {
            let j::Expression::ClassLiteralExpression(literal) = expr else {
                return Err(error(at, "class literal required"));
            };
            let target = self.symbols.class_literal(self.d.unit, literal)?;
            let descriptor = target.descriptor();
            let actual = target.class_literal_argument();
            if !self.symbols.assignable(
                &Ty::Applied("java/lang/Class".into(), vec![actual]),
                ty,
                at,
            )? {
                return Err(error(at, "incompatible class literal"));
            }
            return Ok(Value::Class(descriptor));
        }
        if ty.numeric() || *ty == Ty::Boolean || ty.class_name() == Some("java/lang/String") {
            let constant = constants::annotation(self.d, self.symbols, self.locals, expr, ty)?;
            let tag = if ty.class_name().is_some() {
                b's'
            } else {
                ty.descriptor().as_bytes()[0]
            };
            return Ok(Value::Constant(tag, literals::constant(&constant)));
        }
        self.enum_constant(expr, ty, at)
    }

    fn enum_constant(&mut self, expr: j::Expression<'_>, ty: &Ty, at: Node<'_>) -> Result<Value> {
        if let j::Expression::NameExpression(id) = expr {
            let name = self.d.unit.text(id.identifier().at(at)?);
            if !self.locals.iter().any(|l| l.name == name)
                && let Some(field) =
                    self.symbols
                        .simple_field(self.d.unit, &self.d.name, name, at)?
                && field.member.access & a::ENUM != 0
                && ty.class_name() == Some(&field.owner)
                // The enum's own constants enter scope inside its body,
                // after the annotations on the enum declaration (JLS §6.3).
                && (field.owner != self.d.name || j::EnumDeclaration::cast(self.d.header.node)
                    .and_then(j::EnumDeclaration::body)
                    .is_some_and(|body| at.text_range().start() >= body.syntax().text_range().start()))
            {
                return Ok(Value::Enum(ty.descriptor(), name.into()));
            }
            return Err(error(at, "invalid enum constant"));
        }
        let j::Expression::FieldAccessExpression(field) = expr else {
            return Err(error(at, "enum constant required"));
        };
        let mut parts = vec![];
        let mut receiver = field.receiver().at(at)?;
        while let j::Expression::FieldAccessExpression(part) = receiver {
            parts.push(self.d.unit.text(part.name().at(at)?));
            receiver = part.receiver().at(at)?;
        }
        let j::Expression::NameExpression(start) = receiver else {
            return Err(error(at, "enum type required"));
        };
        parts.push(self.d.unit.text(start.identifier().at(at)?));
        parts.reverse();
        let owner = self
            .symbols
            .resolve(self.d.unit, &parts.join("/"), at)?
            .ok_or_else(|| error(at, "unknown enum type"))?;
        let name = self.d.unit.text(field.name().at(at)?);
        if ty.class_name() != Some(&owner)
            || !self
                .symbols
                .get(&owner, at)?
                .fields
                .iter()
                .any(|f| f.name == name && f.access & a::ENUM != 0)
        {
            return Err(error(at, "invalid enum constant"));
        }
        Ok(Value::Enum(ty.descriptor(), name.into()))
    }
}

pub(super) fn defer_cycles(classes: &mut [Declaration<'_>]) {
    for (index, e) in cycles(classes) {
        classes[index].attr_errors.push(e);
    }
}

/// Local classes are already inside the enclosing attribution environment.
pub(super) fn validate(classes: &[Declaration<'_>]) -> std::result::Result<(), crate::Diagnostic> {
    if let Some((index, e)) = cycles(classes).into_iter().next() {
        return Err(classes[index].unit.source.diagnostic(e));
    }
    Ok(())
}

/// JLS §9.6.1 forbids cycles, even through array components. Visit each
/// source annotation and element once, without recursing on the Rust stack.
fn cycles(classes: &[Declaration<'_>]) -> Vec<(usize, crate::Error)> {
    let mut errors = Vec::new();
    let annotations: HashMap<_, _> = classes
        .iter()
        .filter(|d| d.header.source_flags & a::ANNOTATION != 0)
        .map(|d| (d.name.as_str(), d))
        .collect();
    let mut active = HashSet::new();
    let mut done = HashSet::new();
    let mut stack = Vec::new();
    for (index, start) in classes
        .iter()
        .enumerate()
        .filter(|(_, d)| d.header.source_flags & a::ANNOTATION != 0)
    {
        if done.contains(start.name.as_str()) {
            continue;
        }
        active.insert(start.name.as_str());
        stack.push((start, start.methods.iter(), None));
        while let Some((d, edges, first)) = stack.last_mut() {
            let Some(m) = edges.next() else {
                active.remove(d.name.as_str());
                done.insert(d.name.as_str());
                stack.pop();
                continue;
            };
            let ty = if let Ty::Array(t) = &m.ret {
                t.as_ref()
            } else {
                &m.ret
            };
            let Some(name) = ty.class_name() else {
                continue;
            };
            let Some(next) = annotations.get(name) else {
                continue;
            };
            if done.contains(name) {
                continue;
            }
            // javac reports the element whose return type first leads
            // into the cycle, even across several annotation interfaces.
            let site = first.unwrap_or(m.node);
            if !active.insert(name) {
                if errors.last().is_none_or(|(i, _)| *i != index) {
                    let name = next
                        .unit
                        .source_name(next.header.node)
                        .unwrap_or_else(|| next.name.replace('/', "."));
                    let mut failure = error(site, "cyclic annotation element")
                        .with_detail(crate::diagnostic::Detail::CyclicAnnotation(name));
                    if let Some(token) = j::AnnotationElementDeclaration::cast(site)
                        .and_then(j::AnnotationElementDeclaration::name)
                    {
                        failure.offset = token.text_range().start();
                    }
                    errors.push((index, failure));
                }
                continue;
            }
            stack.push((next, next.methods.iter(), Some(site)));
        }
    }
    errors
}

/// A modifier can annotate the declaration, its type, or both (JLS §9.7.4).
struct Placement {
    declaration: bool,
    ty: Option<Target>,
}

fn applicable(
    ty: &AnnotationType,
    target: &str,
    type_target: Option<Target>,
    at: Node<'_>,
) -> Result<Option<Placement>> {
    let explicit_type = matches!(target, "TYPE_USE" | "TYPE_PARAMETER");
    let targets = ty.targets.as_ref();
    let declaration = !explicit_type && targets.is_none_or(|t| includes(t, target));
    let type_use =
        targets.is_some_and(|t| includes(t, if explicit_type { target } else { "TYPE_USE" }));
    if type_use && target == "PATTERN" {
        return Err(unsupported(at, "type annotation on pattern variable"));
    }
    let ty = type_target.filter(|_| type_use);
    let generated = target == "RECORD_COMPONENT"
        && targets.is_some_and(|t| {
            ["FIELD", "METHOD", "PARAMETER"]
                .iter()
                .any(|&kind| t.contains(kind))
        });
    if !declaration && !generated && ty.is_none() {
        return Ok(None);
    }
    Ok(Some(Placement { declaration, ty }))
}

fn includes(targets: &HashSet<String>, target: &str) -> bool {
    targets.contains(target)
        || target == "CATCH" && targets.contains("PARAMETER")
        || target == "PATTERN" && targets.contains("LOCAL_VARIABLE")
        || target == "ENUM_CONSTANT" && (targets.contains("FIELD") || targets.contains("TYPE_USE"))
        || target == "ANNOTATION_TYPE" && targets.contains("TYPE")
        || matches!(target, "TYPE" | "ANNOTATION_TYPE" | "TYPE_PARAMETER")
            && targets.contains("TYPE_USE")
}

/// JLS §9.6.3. Synthesizing a container requires an exact array
/// component type and a default for every other element. Binary annotation
/// declarations can have been compiled against an older container.
fn container_elements(
    owner: &str,
    name: &str,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> Result<()> {
    let class = symbols.get(name, at)?;
    let container = class
        .annotation
        .as_deref()
        .ok_or_else(|| error(at, "expected an annotation container"))?;
    let Some(value) = class
        .methods
        .iter()
        .find(|m| m.name == "value" && m.descriptor.starts_with("()"))
    else {
        let container = class_name(name, at, symbols);
        return Err(error(
            at,
            format!("repeatable annotation container {container} has no value() element"),
        )
        .with_detail(Detail::Annotation(AnnotationIssue::NoValue(container))));
    };
    if value.descriptor != format!("()[L{owner};") {
        let result = Ty::method(&value.descriptor, at)?.1;
        let found = crate::diagnostic::symbol::TypePrinter::default().ty(&result, at, symbols)?;
        let container = class_name(name, at, symbols);
        let owner = class_name(owner, at, symbols);
        return Err(error(
            at,
            format!("repeatable annotation container {container}.value() must return {owner}[]"),
        )
        .with_detail(Detail::Annotation(AnnotationIssue::WrongValue {
            container,
            found,
            owner,
        })));
    }
    if let Some(method) = class.methods.iter().find(|m| {
        m.access & a::ABSTRACT != 0 && m.name != "value" && !container.defaults.contains(&m.name)
    }) {
        let member = method.name.clone();
        let container = class_name(name, at, symbols);
        return Err(error(
            at,
            format!("repeatable annotation container {container}.{member}() requires a default"),
        )
        .with_detail(Detail::Annotation(AnnotationIssue::NoDefault(
            container, member,
        ))));
    }
    Ok(())
}

fn check_container(
    owner: &str,
    elem: &AnnotationType,
    name: &str,
    at: Node<'_>,
    symbols: &mut Symbols<'_>,
) -> Result<()> {
    container_elements(owner, name, at, symbols)?;
    let container = symbols.get(name, at)?.annotation.as_deref().at(at)?;
    let targets = match (&elem.targets, &container.targets) {
        (Some(outer), Some(inner)) => inner.iter().all(|t| includes(outer, t)),
        (None, Some(inner)) => !inner.contains("TYPE_PARAMETER") && !inner.contains("TYPE_USE"),
        (Some(outer), None) => [
            "TYPE",
            "FIELD",
            "METHOD",
            "PARAMETER",
            "CONSTRUCTOR",
            "LOCAL_VARIABLE",
            "ANNOTATION_TYPE",
            "PACKAGE",
            "MODULE",
            "RECORD_COMPONENT",
        ]
        .into_iter()
        .all(|t| includes(outer, t)),
        (None, None) => true,
    };
    let issue = if container.retention < elem.retention {
        let policy = |retention| match retention {
            Retention::Source => "SOURCE",
            Retention::Class => "CLASS",
            Retention::Runtime => "RUNTIME",
        };
        AnnotationIssue::ContainerRetention {
            policy: policy(container.retention),
            container: class_name(name, at, symbols),
            owner: class_name(owner, at, symbols),
            required: policy(elem.retention),
        }
    } else {
        let reason = if elem.documented && !container.documented {
            "not.documented"
        } else if elem.inherited && !container.inherited {
            "not.inherited"
        } else if !targets {
            "incompatible.target"
        } else {
            return Ok(());
        };
        AnnotationIssue::ContainerContract {
            reason,
            container: class_name(name, at, symbols),
            owner: class_name(owner, at, symbols),
        }
    };
    Err(error(at, "incompatible repeatable annotation container")
        .with_detail(Detail::Annotation(issue)))
}
