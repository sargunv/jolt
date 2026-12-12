//! Annotation interfaces and annotation uses (JLS §§9.6–9.7).
use crate::{
    Node, Required, Result, constants,
    declarations::{Declaration, Implementation, Method, modifiers},
    error, feature, item, literals,
    symbols::{Symbols, dimensions, qualified},
    types::Ty,
    unsupported,
};
use jolt_classfile::{Annotation, Annotations, ElementValue as Value, MethodMetadata, access as a};
use jolt_classpath::{AnnotationType, Retention};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;
use std::collections::{HashMap, HashSet};

/// Guard unsupported placements during the existing lexical pass. Every
/// accepted use must have an attribution path, including SOURCE retention.
pub(super) fn check_site(ann: j::Annotation<'_>) -> Result<()> {
    let at = ann.syntax();
    let list = at.parent().at(at)?;
    if j::AnnotationElementValue::cast(list).is_some() || j::ModifierList::cast(list).is_some() {
        return Ok(());
    }
    let parent = list.parent().at(at)?;
    if j::AnnotationList::cast(list).is_some() && j::EnumConstant::cast(parent).is_some()
        || j::ParameterModifierList::cast(list).is_some()
            && j::FormalParameter::cast(parent).is_some()
    {
        return Ok(());
    }
    Err(unsupported(at, "annotation at this location"))
}

pub(super) struct Metadata<'s> {
    pub class: Annotations,
    pub fields: HashMap<&'s str, Annotations>,
}

pub(super) fn element<'s>(
    d: &Declaration<'s>,
    elem: j::AnnotationElementDeclaration<'s>,
    symbols: &mut Symbols<'_>,
) -> Result<Method<'s>> {
    let at = elem.syntax();
    let name = d.unit.text(elem.name().at(at)?);
    modifiers(elem.modifiers(), a::PUBLIC | a::ABSTRACT)?;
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
    let ret = symbols
        .ty(d.unit, elem.r#type().at(at)?)?
        .array(dimensions(elem.dimensions()), at)?;
    let scalar = if let Ty::Array(t) = &ret {
        t.as_ref()
    } else {
        &ret
    };
    let valid = if let Some(owner) = scalar.class_name() {
        matches!(owner, "java/lang/String" | "java/lang/Class")
            || (owner != d.name && symbols.get(owner, at)?.access & (a::ANNOTATION | a::ENUM) != 0)
    } else {
        scalar.numeric() || *scalar == Ty::Boolean
    };
    if !valid {
        return Err(error(at, "invalid annotation element type"));
    }
    let mut method = Method::new(
        at,
        name,
        a::PUBLIC | a::ABSTRACT,
        ret,
        Implementation::Abstract,
    );
    let signature = format!("(){}", method.ret.signature());
    method.member.signature = (signature != method.member.descriptor).then_some(signature);
    Ok(method)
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
    let mut uses = Uses { d, symbols };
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

pub(super) fn prepare<'s>(d: &Declaration<'s>, symbols: &mut Symbols<'_>) -> Result<Metadata<'s>> {
    let at = d.header.node;
    let mut uses = Uses { d, symbols };
    let target = if j::AnnotationInterfaceDeclaration::cast(at).is_some() {
        "ANNOTATION_TYPE"
    } else {
        "TYPE"
    };
    if let Some(ty) = uses.symbols.source[&d.name]
        .annotation
        .as_deref()
        .filter(|t| t.container.is_some())
        .cloned()
        && let Some(container) = &ty.container
    {
        check_container(&d.name, &ty, uses.symbols.get(container, at)?, at)?;
    }
    let class = uses.declaration(at, mods(at), target)?;
    let mut fields = HashMap::new();
    for field in d
        .header
        .members
        .children()
        .filter_map(|n| j::FieldDeclaration::cast(n.as_node()?))
    {
        let anns = uses.declaration(
            field.syntax(),
            field.modifiers().map(AstNode::syntax),
            "FIELD",
        )?;
        if anns.deprecated || !anns.visible.is_empty() || !anns.invisible.is_empty() {
            for var in field.declarators().at(at)?.elements().filter_map(item) {
                fields.insert(d.unit.text(var.name().at(at)?), anns.clone());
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
            "FIELD",
        )?;
        if anns.deprecated || !anns.visible.is_empty() || !anns.invisible.is_empty() {
            fields.insert(d.unit.text(value.name().at(at)?), anns);
        }
    }
    Ok(Metadata { class, fields })
}

pub(super) fn method<'m>(
    d: &Declaration<'_>,
    m: &'m Method<'_>,
    symbols: &mut Symbols<'_>,
) -> Result<MethodMetadata<'m>> {
    let at = m.node;
    let mut uses = Uses { d, symbols };
    let mut result = MethodMetadata {
        signature: m.member.signature.as_deref(),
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
    result.annotations = uses.declaration(at, mods(at), target)?;
    for (index, p) in parameters
        .into_iter()
        .flat_map(j::FormalParameterList::elements)
        .filter_map(item)
        .enumerate()
    {
        let j::FormalParameterSyntax::FormalParameter(p) = p else {
            return Err(feature(p.syntax()));
        };
        let anns = uses.list(p.modifiers().map(AstNode::syntax), "PARAMETER")?;
        if !anns.visible.is_empty() || !anns.invisible.is_empty() {
            result
                .parameters
                .resize_with(m.params.len(), Annotations::default);
            *result.parameters.get_mut(index).at(at)? = anns;
        }
    }
    Ok(result)
}

struct Uses<'a, 's, 'p> {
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
    ) -> Result<Annotations> {
        let mut result = self.list(mods, target)?;
        result.deprecated = at.first_token().is_some_and(j::has_deprecated_tag)
            || result
                .visible
                .iter()
                .any(|ann| ann.descriptor == "Ljava/lang/Deprecated;");
        Ok(result)
    }

    fn list(&mut self, mods: Option<Node<'_>>, target: &str) -> Result<Annotations> {
        let mut result = Annotations::default();
        let mut indices = HashMap::new();
        let mut groups: Vec<(String, Node<'_>, Vec<Annotation>)> = Vec::new();
        for ann in mods.into_iter().flat_map(annotations) {
            let at = ann.syntax();
            let owner = self.owner(ann)?;
            if owner == "java/lang/FunctionalInterface" {
                self.symbols.functional_method(&self.d.name, at)?;
            }
            let value = self.annotation(&owner, ann, 0)?;
            let index = *indices.entry(owner.clone()).or_insert_with(|| {
                groups.push((owner, at, Vec::new()));
                groups.len() - 1
            });
            groups[index].2.push(value);
        }
        for (owner, at, mut values) in groups {
            let ty = self.symbols.get(&owner, at)?.annotation.as_deref().at(at)?;
            applicable(ty, target, at)?;
            let (retention, value) = if values.len() == 1 {
                (ty.retention, values.pop().at(at)?)
            } else {
                let container = ty
                    .container
                    .as_deref()
                    .ok_or_else(|| error(at, format!("duplicate annotation {owner}")))?
                    .to_owned();
                if indices.contains_key(&container) {
                    return Err(error(at, "repeated annotation and explicit container"));
                }
                let container_type = self
                    .symbols
                    .get(&container, at)?
                    .annotation
                    .as_deref()
                    .at(at)?;
                applicable(container_type, target, at)?;
                let array = Value::Array(values.into_iter().map(Value::Annotation).collect());
                (
                    container_type.retention,
                    Annotation {
                        descriptor: format!("L{container};"),
                        elements: vec![("value".into(), array)],
                    },
                )
            };
            match retention {
                Retention::Runtime => result.visible.push(value),
                Retention::Class => result.invisible.push(value),
                Retention::Source => (),
            }
        }
        Ok(result)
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
            if !seen.insert(name) {
                return Err(error(at, format!("duplicate annotation element {name}")));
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
            elements.push((name.to_owned(), self.value(value, &ty, depth)?));
        }
        let class = self.symbols.get(owner, at)?;
        let ty = class
            .annotation
            .as_deref()
            .ok_or_else(|| error(at, "annotation type required"))?;
        for method in &class.methods {
            if method.access & a::ABSTRACT != 0
                && !seen.contains(method.name.as_str())
                && !ty.defaults.contains(&method.name)
            {
                return Err(error(
                    at,
                    format!("missing annotation element {}", method.name),
                ));
            }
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
            let actual = if target.kind() == jolt_classfile::Kind::Ref {
                target.clone()
            } else {
                Ty::Class(target.wrapper().unwrap_or("java/lang/Void").to_owned())
            };
            if !self.symbols.assignable(
                &Ty::Applied("java/lang/Class".into(), vec![actual]),
                ty,
                at,
            )? {
                return Err(error(at, "incompatible class literal"));
            }
            return Ok(Value::Class(target.descriptor()));
        }
        if ty.numeric() || *ty == Ty::Boolean || ty.class_name() == Some("java/lang/String") {
            let constant = constants::annotation(self.d, self.symbols, expr, ty)?;
            let tag = if ty.class_name().is_some() {
                b's'
            } else {
                ty.descriptor().as_bytes()[0]
            };
            return Ok(Value::Constant(tag, literals::constant(&constant)));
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

/// JLS §9.6.1 forbids cycles, even through array components. Visit each
/// source annotation and element once, without recursing on the Rust stack.
pub(super) fn validate(classes: &[Declaration<'_>]) -> std::result::Result<(), crate::Diagnostic> {
    let annotations: HashMap<_, _> = classes
        .iter()
        .filter(|d| d.header.source_flags & a::ANNOTATION != 0)
        .map(|d| (d.name.as_str(), d))
        .collect();
    let mut active = HashSet::new();
    let mut done = HashSet::new();
    let mut stack = Vec::new();
    for start in classes
        .iter()
        .filter(|d| d.header.source_flags & a::ANNOTATION != 0)
    {
        if done.contains(start.name.as_str()) {
            continue;
        }
        active.insert(start.name.as_str());
        stack.push((start, start.methods.iter()));
        while let Some((d, edges)) = stack.last_mut() {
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
            if !active.insert(name) {
                return Err(d
                    .unit
                    .source
                    .diagnostic(error(m.node, "cyclic annotation element")));
            }
            stack.push((next, next.methods.iter()));
        }
    }
    Ok(())
}

fn applicable(ty: &AnnotationType, target: &str, at: Node<'_>) -> Result<()> {
    let Some(targets) = &ty.targets else {
        return Ok(());
    };
    if !matches!(target, "TYPE" | "ANNOTATION_TYPE") && targets.contains("TYPE_USE") {
        return Err(unsupported(at, "type-use annotation"));
    }
    if !includes(targets, target) {
        return Err(error(at, format!("annotation does not target {target}")));
    }
    Ok(())
}

fn includes(targets: &HashSet<String>, target: &str) -> bool {
    targets.contains(target)
        || target == "ANNOTATION_TYPE" && targets.contains("TYPE")
        || matches!(target, "TYPE" | "ANNOTATION_TYPE" | "TYPE_PARAMETER")
            && targets.contains("TYPE_USE")
}

/// JLS §9.6.3. The compiler synthesizes a container when a use repeats, so
/// the container must accept its value array without other required elements.
fn check_container(
    owner: &str,
    elem: &AnnotationType,
    class: &jolt_classpath::Class,
    at: Node<'_>,
) -> Result<()> {
    let container = class
        .annotation
        .as_deref()
        .ok_or_else(|| error(at, "expected an annotation container"))?;
    let expected = format!("()[L{owner};");
    if !class
        .methods
        .iter()
        .any(|m| m.name == "value" && m.descriptor == expected)
        || class.methods.iter().any(|m| {
            m.access & a::ABSTRACT != 0
                && m.name != "value"
                && !container.defaults.contains(&m.name)
        })
    {
        return Err(error(
            at,
            "invalid elements of repeatable annotation container",
        ));
    }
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
    if container.retention < elem.retention
        || elem.documented && !container.documented
        || elem.inherited && !container.inherited
        || !targets
    {
        return Err(error(at, "incompatible repeatable annotation container"));
    }
    Ok(())
}
