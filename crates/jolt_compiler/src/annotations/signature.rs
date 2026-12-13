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

//! Map signature annotations onto JVMS §4.7.20 targets and paths. Paths
//! describe the type as seen by the JVM, independently of source spelling.
use super::{Target, Uses};
use crate::{Node, Required, Result, error, feature, generics, item, types::Ty, unsupported};
use jolt_classfile::{Annotations, MethodMetadata, TypeAnnotation, TypeStep as Step, access};
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, NodeId};

/// Identify uses that need attribution during the existing lexical
/// scan. Stop at any syntax without an emission path, even for SOURCE uses.
pub(crate) fn check_site(ann: j::Annotation<'_>) -> Result<Option<NodeId>> {
    use j::JavaSyntaxKind as K;
    let at = ann.syntax();
    let list = at.parent().at(at)?;
    let mut node = list.parent().at(at)?;
    match K::from_raw(list.kind()) {
        K::AnnotationElementValue => return Ok(None),
        K::AnnotationList if j::PackageDeclaration::cast(node).is_some() => return Ok(None),
        K::AnnotationList if j::ModuleDeclaration::cast(node).is_some() => return Ok(None),
        K::AnnotationList if j::EnumConstant::cast(node).is_some() => return Ok(None),
        K::ParameterModifierList if j::TypePattern::cast(node).is_some() => return Ok(None),
        K::AnnotationList | K::ModifierList | K::ParameterModifierList | K::LambdaModifierList => {}
        _ => return Err(unsupported(at, "annotation at this location")),
    }
    loop {
        match K::from_raw(node.kind()) {
            K::TypeArgumentList if invocation_arguments(node) => return Ok(Some(node.id())),
            K::MethodReferenceExpression
            | K::LambdaParameter
            | K::RecordComponent
            | K::CastExpression
            | K::InstanceofExpression
            | K::ObjectCreationExpression
            | K::ArrayCreationExpression
            | K::CatchParameter
            | K::LocalVariableDeclaration
            | K::EnhancedForVariable
            | K::ResourceVariableDeclaration
            | K::FieldDeclaration
            | K::MethodDeclaration
            | K::AnnotationElementDeclaration
            | K::ConstructorDeclaration
            | K::CompactConstructorDeclaration
            | K::ClassDeclaration
            | K::RecordDeclaration
            | K::InterfaceDeclaration
            | K::AnnotationInterfaceDeclaration
            | K::EnumDeclaration => return Ok(Some(node.id())),
            K::ClassType
            | K::DimExpression
            | K::DimExpressionList
            | K::UnionType
            | K::TypeBarList
            | K::CatchTypeList
            | K::ClassTypeSegmentList
            | K::ClassTypeSegmentNode
            | K::PrimitiveType
            | K::QualifiedName
            | K::NameSegmentDotList
            | K::QualifiedNameSegmentNode
            | K::TypeList
            | K::ThrowsClause
            | K::ExtendsClause
            | K::ImplementsClause
            | K::TypeParameter
            | K::TypeParameterList
            | K::TypeParameterSeparatedList
            | K::TypeBoundList
            | K::IntersectionType
            | K::TypeAmpList
            | K::TypeArgumentList
            | K::TypeArgument
            | K::TypeArgumentSeparatedList
            | K::WildcardType
            | K::ArrayType
            | K::ArrayDimension
            | K::ArrayDimensions
            | K::VariableDeclarator
            | K::VariableDeclaratorList
            | K::FormalParameter
            | K::ReceiverParameter
            | K::FormalParameterList => node = node.parent().at(at)?,
            K::ClassLiteralExpression => {
                return Err(error(at, "class literals cannot be annotated"));
            }
            K::NameExpression | K::FieldAccessExpression => {
                // A type qualifier of a method reference may carry a type
                // annotation. An ordinary expression name cannot (JLS §9.7.4).
                let mut outer = node;
                while let Some(p) = outer.parent() {
                    match K::from_raw(p.kind()) {
                        K::FieldAccessExpression => outer = p,
                        K::ClassLiteralExpression => {
                            return Err(error(at, "class literals cannot be annotated"));
                        }
                        K::MethodReferenceExpression => {
                            return Ok(Some(p.id()));
                        }
                        _ => break,
                    }
                }
                return Err(error(at, "cannot annotate an expression name"));
            }
            _ => return Err(unsupported(at, "annotation at this location")),
        }
    }
}

// Keep explicit invocation arguments separate from type arguments
// within the receiver of an expression such as C<A>::<B>new.
fn invocation_arguments(node: Node<'_>) -> bool {
    use j::JavaSyntaxKind as K;
    node.parent().is_some_and(|p| {
        matches!(
            K::from_raw(p.kind()),
            K::QualifiedMethodInvocation
                | K::UnqualifiedMethodInvocation
                | K::ObjectCreationExpression
                | K::ConstructorInvocation
        ) || j::MethodReferenceExpression::cast(p)
            .and_then(j::MethodReferenceExpression::target_type_arguments)
            .is_some_and(|args| args.syntax().id() == node.id())
    })
}

type Types = Vec<TypeAnnotation>;

impl Uses<'_, '_, '_> {
    pub(super) fn annotated(&self, at: Node<'_>) -> bool {
        self.d.unit.lexical.annotated.contains(&at.id())
    }

    pub(super) fn class_signature(&mut self, out: &mut Annotations) -> Result<()> {
        let h = self.d.header;
        if let Some(o) = j::ObjectCreationExpression::cast(h.node) {
            // An anonymous class inherits its annotated superclass or
            // superinterface from the type in the creation expression.
            let target = if self.symbols.source[&self.d.name].interfaces.is_empty() {
                Target::Superclass
            } else {
                Target::Interface(0)
            };
            let ty = j::Type::cast(o.r#type().at(h.node)?.syntax()).at(h.node)?;
            return self.visit(ty, target, &mut vec![], vec![], &mut out.types);
        }
        if let Some(parent) = h.parent {
            let ty = parent
                .types()
                .at(h.node)?
                .elements()
                .find_map(item)
                .at(h.node)?;
            self.visit(ty, Target::Superclass, &mut vec![], vec![], &mut out.types)?;
        }
        for (index, ty) in h
            .interfaces
            .into_iter()
            .flat_map(j::TypeList::elements)
            .filter_map(item)
            .enumerate()
        {
            self.visit(
                ty,
                Target::Interface(index),
                &mut vec![],
                vec![],
                &mut out.types,
            )?;
        }
        // TypeEnter queues the superclass and interfaces before bounds.
        self.parameters(h.node, false, &mut out.types)
    }

    /// Annotate visits types inside the signature first. `TypeAnnotations`
    /// then separates `TYPE_USE` annotations from declaration modifiers.
    /// Parameter symbols contribute their nested types to the owner last.
    pub(super) fn method_signature(
        &mut self,
        at: Node<'_>,
        params: Option<j::FormalParameterList<'_>>,
        count: usize,
        out: &mut MethodMetadata,
    ) -> Result<()> {
        let anns = &mut out.annotations;
        let mut modifiers = std::mem::take(&mut anns.types);
        let throws = if let Some(decl) = j::MethodDeclaration::cast(at) {
            self.signature_type(
                decl.return_type().at(at)?,
                Target::Return,
                decl.dimensions(),
                None,
                &mut modifiers,
                &mut anns.types,
            )?;
            decl.throws()
        } else if let Some(elem) = j::AnnotationElementDeclaration::cast(at) {
            self.signature_type(
                elem.r#type().at(at)?,
                Target::Return,
                elem.dimensions(),
                None,
                &mut modifiers,
                &mut anns.types,
            )?;
            None
        } else {
            if self.d.is_inner {
                let depth = self.symbols.instance_depth(&self.d.name);
                for ann in &mut modifiers {
                    ann.path.extend(std::iter::repeat_n(Step::Inner, depth));
                }
            }
            j::ConstructorDeclaration::cast(at).and_then(j::ConstructorDeclaration::throws)
        };
        self.parameters(at, true, &mut anns.types)?;
        for (index, ty) in throws
            .and_then(j::ThrowsClause::exceptions)
            .into_iter()
            .flat_map(j::TypeList::elements)
            .filter_map(item)
            .enumerate()
        {
            self.visit(
                ty,
                Target::Throws(index),
                &mut vec![],
                vec![],
                &mut anns.types,
            )?;
        }
        anns.types.append(&mut modifiers);
        let mut nested = vec![];
        let mut index = 0;
        for param in params
            .into_iter()
            .flat_map(j::FormalParameterList::elements)
            .filter_map(item)
        {
            match param {
                j::FormalParameterSyntax::ReceiverParameter(r) => {
                    let mut leading = self.explicit(r.annotations(), Target::Receiver)?;
                    self.signature_type(
                        r.r#type().at(at)?,
                        Target::Receiver,
                        None,
                        None,
                        &mut leading,
                        &mut nested,
                    )?;
                    anns.types.append(&mut leading);
                }
                j::FormalParameterSyntax::FormalParameter(p) => {
                    let target = Target::FormalParameter(index);
                    let mut local = self.list(
                        p.modifiers().map(AstNode::syntax),
                        "PARAMETER",
                        Some(target),
                    )?;
                    let varargs = p
                        .ellipsis()
                        .map(|_| self.explicit(p.varargs_annotations(), target))
                        .transpose()?;
                    self.signature_type(
                        p.r#type().at(at)?,
                        target,
                        p.dimensions(),
                        varargs,
                        &mut local.types,
                        &mut nested,
                    )?;
                    anns.types.append(&mut local.types);
                    if !local.visible.is_empty() || !local.invisible.is_empty() {
                        out.parameters.resize_with(count, Annotations::default);
                        *out.parameters.get_mut(index).at(at)? = local;
                    }
                    index += 1;
                }
                j::FormalParameterSyntax::Bogus(_) => return Err(feature(param.syntax())),
            }
        }
        anns.types.append(&mut nested);
        Ok(())
    }

    /// Resolve the paths of modifiers and embedded annotations together,
    /// keeping their attachment order independent. Declarator brackets
    /// precede the base type. The ellipsis is its innermost dimension.
    pub(super) fn signature_type(
        &mut self,
        mut ty: j::Type<'_>,
        target: Target,
        dims: Option<j::ArrayDimensions<'_>>,
        varargs: Option<Types>,
        modifiers: &mut [TypeAnnotation],
        nested: &mut Types,
    ) -> Result<()> {
        let mut path = vec![];
        if let Some(dims) = dims {
            self.dimensions(dims, target, &mut path, nested)?;
        }
        if let j::Type::ArrayType(array) = ty {
            let at = ty.syntax();
            self.dimensions(array.dimensions().at(at)?, target, &mut path, nested)?;
            ty = j::Type::cast(array.element_type().at(at)?.syntax()).at(at)?;
        }
        if let Some(ellipsis) = varargs {
            attach(nested, &path, ellipsis);
            path.push(Step::Array);
        }
        if let j::Type::ClassType(c) = ty {
            return self.class_type(c, target, &mut path, vec![], modifiers, nested);
        }
        if matches!(ty, j::Type::VoidType(_)) && !modifiers.is_empty() {
            return Err(error(ty.syntax(), "void cannot carry a type annotation"));
        }
        for ann in modifiers {
            ann.path.extend_from_slice(&path);
        }
        self.visit(ty, target, &mut path, vec![], nested)
    }

    pub(super) fn field_signature(
        &mut self,
        field: j::FieldDeclaration<'_>,
        out: &mut Annotations,
    ) -> Result<()> {
        let mut modifiers = std::mem::take(&mut out.types);
        self.signature_type(
            field.r#type().at(field.syntax())?,
            Target::Field,
            None,
            None,
            &mut modifiers,
            &mut out.types,
        )?;
        out.types.append(&mut modifiers);
        Ok(())
    }

    fn parameters(&mut self, at: Node<'_>, method: bool, out: &mut Types) -> Result<()> {
        let Some(params) = generics::parameters(at) else {
            return Ok(());
        };
        for (i, param) in params
            .parameters()
            .at(at)?
            .elements()
            .filter_map(item)
            .enumerate()
        {
            let target = if method {
                Target::MethodParameter(i)
            } else {
                Target::ClassParameter(i)
            };
            if let Some(list) = param.annotations() {
                out.extend(
                    self.list(Some(list.syntax()), "TYPE_PARAMETER", Some(target))?
                        .types,
                );
            }
            let Some(list) = param.bounds() else { continue };
            // A missing class bound leaves slot zero empty in the Signature.
            let mut first = 0;
            for (j, bound) in generics::bounds(list)?.into_iter().enumerate() {
                if j == 0 {
                    let ty = self.symbols.ty(self.d.unit, bound)?;
                    if !matches!(ty, Ty::Variable(..))
                        && self.symbols.get(ty.class_name().at(at)?, at)?.access & access::INTERFACE
                            != 0
                    {
                        first = 1;
                    }
                }
                let target = if method {
                    Target::MethodBound(i, j + first)
                } else {
                    Target::ClassBound(i, j + first)
                };
                self.visit(bound, target, &mut vec![], vec![], out)?;
            }
        }
        Ok(())
    }

    pub(super) fn explicit(
        &mut self,
        list: Option<j::AnnotationList<'_>>,
        target: Target,
    ) -> Result<Types> {
        let Some(list) = list else { return Ok(vec![]) };
        Ok(self
            .list(Some(list.syntax()), "TYPE_USE", Some(target))?
            .types)
    }

    /// Brackets after the declarator wrap the entire base type (JLS §10.2).
    pub(super) fn array_suffix(
        &mut self,
        dims: Option<j::ArrayDimensions<'_>>,
        target: Target,
        out: &mut Annotations,
    ) -> Result<()> {
        if let Some(dims) = dims {
            let mut path = vec![];
            let mut base = std::mem::take(&mut out.types);
            self.dimensions(dims, target, &mut path, &mut out.types)?;
            for ann in &mut base {
                ann.path.splice(..0, path.iter().copied());
            }
            out.types.append(&mut base);
        }
        Ok(())
    }

    pub(super) fn dimensions(
        &mut self,
        dims: j::ArrayDimensions<'_>,
        target: Target,
        path: &mut Vec<Step>,
        out: &mut Types,
    ) -> Result<()> {
        for dim in dims.elements().filter_map(item) {
            attach(out, path, self.explicit(dim.annotations(), target)?);
            path.push(Step::Array);
        }
        Ok(())
    }

    pub(super) fn visit(
        &mut self,
        ty: j::Type<'_>,
        target: Target,
        path: &mut Vec<Step>,
        mut leading: Types,
        out: &mut Types,
    ) -> Result<()> {
        let at = ty.syntax();
        let start = path.len();
        match ty {
            j::Type::ArrayType(a) => {
                self.dimensions(a.dimensions().at(at)?, target, path, out)?;
                let ty = j::Type::cast(a.element_type().at(at)?.syntax()).at(at)?;
                self.visit(ty, target, path, leading, out)?;
            }
            j::Type::PrimitiveType(p) => {
                leading.extend(self.explicit(p.annotations(), target)?);
                attach(out, path, leading);
            }
            j::Type::WildcardType(w) => {
                attach(out, path, leading);
                if let Some(bound) = w.bound() {
                    path.push(Step::Wildcard);
                    self.visit(bound, target, path, vec![], out)?;
                }
            }
            j::Type::ClassType(c) => {
                self.class_type(c, target, path, leading, &mut [], out)?;
            }
            j::Type::VoidType(_) if leading.is_empty() => (),
            j::Type::VoidType(_) => return Err(error(at, "void cannot carry a type annotation")),
            _ => return Err(feature(at)),
        }
        path.truncate(start);
        Ok(())
    }

    fn class_type(
        &mut self,
        c: j::ClassType<'_>,
        target: Target,
        path: &mut Vec<Step>,
        mut leading: Types,
        modifiers: &mut [TypeAnnotation],
        out: &mut Types,
    ) -> Result<()> {
        let at = c.syntax();
        let start = path.len();
        // Annotate.TypeAnnotate visits a selected name before its
        // qualifier. TreeScanner.visitTypeApply then visits the
        // arguments, from the outermost application inward.
        let boundary = self.static_boundary(c)?;
        let first = out.len();
        let mut applications = vec![];
        for (index, segment) in c.segments().at(at)?.elements().filter_map(item).enumerate() {
            leading.extend(self.explicit(segment.annotations(), target)?);
            if boundary.is_some_and(|b| index < b) && has_annotations(segment.annotations()) {
                return Err(error(segment.syntax(), "cannot annotate a scoping name"));
            }
            if index == 0 {
                self.class_path(
                    segment,
                    target,
                    path,
                    std::mem::take(&mut leading),
                    modifiers,
                    out,
                )?;
            } else {
                if boundary == Some(index) {
                    path.truncate(start);
                } else {
                    path.push(Step::Inner);
                }
                selection(out, path, std::mem::take(&mut leading));
                if let Some(j::NameSyntax::QualifiedName(q)) = segment.name() {
                    for part in q.remaining_segments().at(at)?.elements().filter_map(item) {
                        path.push(Step::Inner);
                        selection(out, path, self.explicit(part.annotations(), target)?);
                    }
                }
            }
            if let Some(args) = segment.type_arguments() {
                applications.push((args, path.len()));
            }
        }
        out[first..].reverse();
        for (args, depth) in applications {
            path.resize(depth, Step::Inner);
            self.visit_arguments(Some(args), target, path, out)?;
        }
        Ok(())
    }

    pub(super) fn visit_arguments(
        &mut self,
        args: Option<j::TypeArgumentList<'_>>,
        target: Target,
        path: &mut Vec<Step>,
        out: &mut Types,
    ) -> Result<()> {
        if let Some(args) = args.and_then(j::TypeArgumentList::arguments) {
            for (i, arg) in args.elements().filter_map(item).enumerate() {
                path.push(Step::Argument(i));
                let leading = self.explicit(arg.annotations(), target)?;
                self.visit(arg.r#type().at(arg.syntax())?, target, path, leading, out)?;
                path.pop();
            }
        }
        Ok(())
    }

    /// An annotation with only a type target cannot be placed on a
    /// package or on the qualifier of a static member type (JLS §9.7.4).
    /// Check before discarding annotations with SOURCE retention.
    pub(super) fn check_prefix(&mut self, ann: Node<'_>) -> Result<()> {
        use j::JavaSyntaxKind as K;
        let list = ann.parent().at(ann)?;
        let node = list.parent().at(ann)?;
        let ty = match K::from_raw(node.kind()) {
            K::LambdaParameter if j::LambdaModifierList::cast(list).is_some() => {
                j::LambdaParameter::cast(node).and_then(j::LambdaParameter::r#type)
            }
            K::RecordComponent if j::ParameterModifierList::cast(list).is_some() => {
                j::RecordComponent::cast(node).and_then(j::RecordComponent::r#type)
            }
            K::FieldDeclaration => {
                j::FieldDeclaration::cast(node).and_then(j::FieldDeclaration::r#type)
            }
            K::MethodDeclaration => {
                j::MethodDeclaration::cast(node).and_then(j::MethodDeclaration::return_type)
            }
            K::AnnotationElementDeclaration => j::AnnotationElementDeclaration::cast(node)
                .and_then(j::AnnotationElementDeclaration::r#type),
            K::FormalParameter if j::ParameterModifierList::cast(list).is_some() => {
                j::FormalParameter::cast(node).and_then(j::FormalParameter::r#type)
            }
            K::CatchParameter => j::CatchParameter::cast(node)
                .and_then(j::CatchParameter::types)
                .and_then(j::CatchTypeList::types)
                .and_then(|t| match t {
                    j::CatchParameterTypes::ClassType(t) => Some(j::Type::ClassType(t)),
                    j::CatchParameterTypes::UnionType(t) => t.first_type(),
                    j::CatchParameterTypes::Bogus(_) => None,
                }),
            K::LocalVariableDeclaration => j::LocalVariableDeclaration::cast(node)
                .and_then(j::LocalVariableDeclaration::r#type)
                .and_then(|t| match t {
                    j::LocalVariableType::Type(t) => Some(t),
                    j::LocalVariableType::Token(_) => None,
                }),
            K::ResourceVariableDeclaration => j::ResourceVariableDeclaration::cast(node)
                .and_then(j::ResourceVariableDeclaration::r#type)
                .and_then(|t| match t {
                    j::ResourceVariableType::Type(t) => Some(t),
                    j::ResourceVariableType::Token(_) => None,
                }),
            K::EnhancedForVariable => j::EnhancedForVariable::cast(node)
                .and_then(j::EnhancedForVariable::r#type)
                .and_then(|t| match t {
                    j::EnhancedForVariableType::Type(t) => Some(t),
                    j::EnhancedForVariableType::Token(_) => None,
                }),
            K::ReceiverParameter => {
                j::ReceiverParameter::cast(node).and_then(j::ReceiverParameter::r#type)
            }
            K::TypeArgument => j::TypeArgument::cast(node).and_then(j::TypeArgument::r#type),
            K::ClassTypeSegmentNode => node.parent().and_then(Node::parent).and_then(j::Type::cast),
            _ => return Ok(()),
        };
        let ty = match ty {
            Some(j::Type::ArrayType(array)) => {
                array.element_type().and_then(|e| j::Type::cast(e.syntax()))
            }
            ty => ty,
        };
        if let Some(j::Type::ClassType(c)) = ty
            && let Some(segment) = c.segments().at(node)?.elements().find_map(item)
            && (j::ClassTypeSegmentNode::cast(node).is_none() || segment.syntax().id() == node.id())
            && self.scoping_prefix(c, segment)?
        {
            return Err(error(ann, "cannot annotate a scoping name"));
        }
        Ok(())
    }

    fn scoping_prefix(
        &mut self,
        c: j::ClassType<'_>,
        segment: j::ClassTypeSegmentNode<'_>,
    ) -> Result<bool> {
        if self.static_boundary(c)?.is_some() {
            return Ok(true);
        }
        let Some(name @ j::NameSyntax::QualifiedName(q)) = segment.name() else {
            return Ok(false);
        };
        Ok(q.remaining_segments()
            .at(c.syntax())?
            .elements()
            .filter_map(item)
            .count()
            > self.enclosing_depth(name, c.syntax())?)
    }

    fn enclosing_depth(&mut self, name: j::NameSyntax<'_>, at: Node<'_>) -> Result<usize> {
        // Static nested types and package segments are scoping names.
        // Only non-static enclosing instances add INNER_TYPE steps.
        let name = crate::symbols::qualified(name);
        if self
            .symbols
            .variable_type(self.d.unit, &name, at)?
            .is_some()
        {
            return Ok(0);
        }
        let owner = self.symbols.resolve(self.d.unit, &name, at)?.at(at)?;
        self.owner_depth(owner, at)
    }

    pub(super) fn owner_depth(&mut self, mut owner: String, at: Node<'_>) -> Result<usize> {
        let mut depth = 0;
        while let Some(parent) = self.symbols.get(&owner, at)?.enclosing_class.clone() {
            depth += 1;
            if depth > 255 {
                return Err(unsupported(at, "deeply nested type path"));
            }
            owner = parent;
        }
        Ok(depth)
    }

    fn class_path(
        &mut self,
        segment: j::ClassTypeSegmentNode<'_>,
        target: Target,
        path: &mut Vec<Step>,
        leading: Types,
        modifiers: &mut [TypeAnnotation],
        out: &mut Types,
    ) -> Result<()> {
        let at = segment.syntax();
        let name = segment.name().at(at)?;
        let mut parts = vec![];
        if let j::NameSyntax::QualifiedName(q) = name {
            parts.extend(q.remaining_segments().at(at)?.elements().filter_map(item));
        }
        if leading.is_empty()
            && modifiers.is_empty()
            && parts.iter().all(|s| !has_annotations(s.annotations()))
            && segment.type_arguments().is_none()
        {
            return Ok(());
        }
        let depth = self.enclosing_depth(name, at)?;
        let mut offset = depth.saturating_sub(parts.len());
        path.extend(std::iter::repeat_n(Step::Inner, offset));
        // TypeAnnotations.typeWithAnnotations places declaration
        // modifiers on the leftmost written type, after any omitted owners.
        for ann in modifiers {
            ann.path.extend_from_slice(path);
        }
        selection(out, path, leading);
        let total = parts.len();
        for (i, part) in parts.into_iter().enumerate() {
            let remaining = total - i - 1;
            if remaining > depth && has_annotations(part.annotations()) {
                return Err(error(part.syntax(), "cannot annotate a scoping name"));
            }
            if remaining + offset < depth {
                path.push(Step::Inner);
                offset += 1;
            }
            selection(out, path, self.explicit(part.annotations(), target)?);
        }
        Ok(())
    }
}

// Reverse each group once so reversing the whole sequence of selected
// names preserves the source order of annotations on the same name.
fn selection(out: &mut Types, path: &[Step], mut group: Types) {
    group.reverse();
    attach(out, path, group);
}

pub(super) fn attach(out: &mut Types, path: &[Step], mut annotations: Types) {
    for ann in &mut annotations {
        ann.path.extend_from_slice(path);
    }
    out.append(&mut annotations);
}

fn has_annotations(list: Option<j::AnnotationList<'_>>) -> bool {
    list.is_some_and(|a| a.elements().next().is_some())
}
