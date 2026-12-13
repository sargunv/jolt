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

//! Code type uses share the signature path rules. Only the root target and
//! the point in the instruction stream at which it is attached differ.
use super::{Target, Uses, signature::attach};
use crate::{Node, Required, Result, body::Body, error, feature, item};
use jolt_classfile::TypeStep;
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

impl<'s, 'p> Body<'s, '_, 'p> {
    fn uses(&mut self) -> Uses<'_, 's, 'p> {
        Uses {
            d: self.class,
            symbols: self.symbols,
            locals: &self.locals,
        }
    }

    pub(crate) fn annotate_type(
        &mut self,
        at: Node<'s>,
        ty: j::Type<'s>,
        target: Target,
    ) -> Result<()> {
        if !self.class.unit.lexical.annotated.contains(&at.id()) {
            return Ok(());
        }
        let mut annotations = vec![];
        self.uses()
            .visit(ty, target, &mut vec![], vec![], &mut annotations)?;
        self.code.annotate(annotations);
        Ok(())
    }

    pub(crate) fn annotate_new(
        &mut self,
        expr: j::ObjectCreationExpression<'s>,
        ty: j::Type<'s>,
        owner: &str,
    ) -> Result<()> {
        let at = expr.syntax();
        if !self.class.unit.lexical.annotated.contains(&at.id()) {
            return Ok(());
        }
        let mut uses = self.uses();
        let mut annotations = vec![];
        let mut path = vec![];
        if expr.qualifier().is_some() {
            // In x.new @A Inner(), Inner is selected on x. It need not
            // denote a type in the lexical scope of the expression.
            let segment = j::ClassType::cast(ty.syntax())
                .and_then(j::ClassType::segments)
                .and_then(|list| list.elements().find_map(item))
                .at(at)?;
            path.resize(uses.owner_depth(owner.to_owned(), at)?, TypeStep::Inner);
            attach(
                &mut annotations,
                &path,
                uses.explicit(segment.annotations(), Target::New)?,
            );
            uses.visit_arguments(
                segment.type_arguments(),
                Target::New,
                &mut path,
                &mut annotations,
            )?;
        } else {
            uses.visit(ty, Target::New, &mut path, vec![], &mut annotations)?;
        }
        if expr.body().is_some() {
            // The anonymous class carries the full annotated supertype.
            // Only annotations on the selected type also apply to NEW,
            // with a single INNER_TYPE step for the anonymous class.
            let depth = uses.owner_depth(owner.to_owned(), at)?;
            annotations.retain_mut(|a| {
                if a.path.len() != depth || !a.path.iter().all(|p| matches!(p, TypeStep::Inner)) {
                    return false;
                }
                a.path.resize(1, TypeStep::Inner);
                true
            });
        }
        self.code.annotate(annotations);
        Ok(())
    }

    pub(crate) fn annotate_array(
        &mut self,
        array: j::ArrayCreationExpression<'s>,
        base: j::Type<'s>,
    ) -> Result<()> {
        if !self
            .class
            .unit
            .lexical
            .annotated
            .contains(&array.syntax().id())
        {
            return Ok(());
        }
        let mut uses = self.uses();
        let mut annotations = vec![];
        let mut path = vec![];
        for dim in array
            .dimension_expressions()
            .into_iter()
            .flat_map(j::DimExpressionList::elements)
            .filter_map(item)
        {
            attach(
                &mut annotations,
                &path,
                uses.explicit(dim.annotations(), Target::New)?,
            );
            path.push(TypeStep::Array);
        }
        if let Some(dims) = array.dimensions() {
            uses.dimensions(dims, Target::New, &mut path, &mut annotations)?;
        }
        uses.visit(base, Target::New, &mut path, vec![], &mut annotations)?;
        self.code.annotate(annotations);
        Ok(())
    }

    pub(crate) fn annotate_invocation(
        &mut self,
        args: Option<j::TypeArgumentList<'s>>,
    ) -> Result<()> {
        let Some(args) =
            args.filter(|a| self.class.unit.lexical.annotated.contains(&a.syntax().id()))
        else {
            return Ok(());
        };
        let mut annotations = vec![];
        let mut uses = self.uses();
        let parent = args.syntax().parent().at(args.syntax())?;
        let target: fn(usize) -> Target = if let Some(expr) =
            j::MethodReferenceExpression::cast(parent)
        {
            if expr.target().at(parent)?.kind() == j::JavaSyntaxKind::NewKw.to_raw() {
                Target::ConstructorReferenceArgument
            } else {
                Target::MethodReferenceArgument
            }
        } else if j::ObjectCreationExpression::cast(parent).is_some_and(|e| e.body().is_some()) {
            // TypeAnnotations.resolveFrame checks NEW_CLASS.def before
            // typeargs. Even explicit constructor arguments therefore
            // get CLASS_EXTENDS on the enclosing method in javac 25.
            |_| Target::Superclass
        } else if j::ConstructorInvocation::cast(parent).is_some()
            || j::ObjectCreationExpression::cast(parent).is_some()
        {
            Target::ConstructorArgument
        } else {
            Target::MethodArgument
        };
        for (i, arg) in args
            .arguments()
            .at(args.syntax())?
            .elements()
            .filter_map(item)
            .enumerate()
        {
            let target = target(i);
            let leading = uses.explicit(arg.annotations(), target)?;
            uses.visit(
                arg.r#type().at(arg.syntax())?,
                target,
                &mut vec![],
                leading,
                &mut annotations,
            )?;
        }
        if matches!(
            annotations.first().map(|a| a.target),
            Some(Target::MethodArgument(_))
        ) {
            self.code
                .annotate_at(args.syntax().id().index(), annotations);
        } else {
            self.code.annotate(annotations);
        }
        Ok(())
    }

    pub(crate) fn annotate_reference(
        &mut self,
        expr: j::MethodReferenceExpression<'s>,
        constructor: bool,
        owner: Option<&str>,
    ) -> Result<()> {
        let at = expr.syntax();
        let target = if constructor {
            Target::ConstructorReference
        } else {
            Target::MethodReference
        };
        let node = expr.receiver().at(at)?.syntax();
        if let Some(ty) = j::Type::cast(node) {
            return self.annotate_type(at, ty, target);
        }
        let Some(owner) = owner else {
            return Err(error(node, "cannot annotate an expression name"));
        };
        // The parser keeps an ambiguous name as an expression until
        // resolution. Its leading annotation precedes the first segment.
        let args = expr.receiver_type_arguments().or_else(|| {
            j::FieldAccessExpression::cast(node).and_then(j::FieldAccessExpression::type_arguments)
        });
        let mut head = node;
        let mut dots = 0;
        while let Some(field) = j::FieldAccessExpression::cast(head) {
            head = field.receiver().at(at)?.syntax();
            dots += 1;
        }
        let mut uses = self.uses();
        let depth = uses.owner_depth(owner.to_owned(), at)?;
        let mut path = vec![TypeStep::Inner; depth];
        let mut annotations = vec![];
        let leading = j::NameExpression::cast(head).and_then(j::NameExpression::annotations);
        if dots > depth && leading.into_iter().any(|a| a.elements().next().is_some()) {
            return Err(error(node, "cannot annotate a scoping name"));
        }
        attach(&mut annotations, &path, uses.explicit(leading, target)?);
        uses.visit_arguments(args, target, &mut path, &mut annotations)?;
        self.code.annotate(annotations);
        Ok(())
    }

    /// javac emits the explicit type uses on the synthetic body method.
    /// Indices count source parameters, excluding synthetic captures.
    /// Declaration annotations and inferred types are checked only.
    pub(crate) fn lambda_annotations(
        &mut self,
        parameter: j::LambdaParameter<'s>,
        index: usize,
        out: &mut Vec<jolt_classfile::TypeAnnotation>,
    ) -> Result<()> {
        let at = parameter.syntax();
        if !self.class.unit.lexical.annotated.contains(&at.id()) {
            return Ok(());
        }
        let target = Target::FormalParameter(index);
        let mut uses = self.uses();
        let mut local = uses.list(
            parameter.modifiers().map(AstNode::syntax),
            "PARAMETER",
            Some(target),
        )?;
        if let Some(ty) = parameter.r#type() {
            let varargs = parameter
                .ellipsis()
                .map(|_| uses.explicit(parameter.varargs_annotations(), target))
                .transpose()?;
            let mut nested = vec![];
            uses.signature_type(
                ty,
                target,
                parameter.dimensions(),
                varargs,
                &mut local.types,
                &mut nested,
            )?;
            out.append(&mut local.types);
            out.append(&mut nested);
        }
        Ok(())
    }

    pub(crate) fn variable_annotations(
        &mut self,
        at: Node<'s>,
        mods: Option<j::ParameterModifierList<'s>>,
        ty: Option<j::Type<'s>>,
        dims: Option<j::ArrayDimensions<'s>>,
        target: Target,
    ) -> Result<Vec<jolt_classfile::TypeAnnotation>> {
        if !self.class.unit.lexical.annotated.contains(&at.id()) {
            return Ok(vec![]);
        }
        let mut uses = self.uses();
        let mut leading = uses.list(
            mods.map(AstNode::syntax),
            "LOCAL_VARIABLE",
            ty.map(|_| target),
        )?;
        if let Some(ty) = ty {
            let mut nested = vec![];
            uses.signature_type(ty, target, dims, None, &mut leading.types, &mut nested)?;
            leading.types.append(&mut nested);
            return Ok(leading.types);
        }
        Ok(vec![])
    }

    pub(crate) fn annotate_catch(&mut self, param: j::CatchParameter<'s>) -> Result<()> {
        let at = param.syntax();
        if !self.class.unit.lexical.annotated.contains(&at.id()) {
            return Ok(());
        }
        let mut uses = self.uses();
        let mut leading = uses.list(
            param.modifiers().map(AstNode::syntax),
            "CATCH",
            Some(Target::Catch(0)),
        )?;
        let mut nested = vec![];
        // The modifier list precedes only the first alternative. The others
        // carry type-use annotations directly, one handler per alternative.
        let types = param.types().and_then(j::CatchTypeList::types).at(at)?;
        let (first, rest) = match types {
            j::CatchParameterTypes::ClassType(t) => (j::Type::ClassType(t), None),
            j::CatchParameterTypes::UnionType(u) => (u.first_type().at(at)?, u.remaining_types()),
            j::CatchParameterTypes::Bogus(_) => return Err(feature(at)),
        };
        uses.signature_type(
            first,
            Target::Catch(0),
            None,
            None,
            &mut leading.types,
            &mut nested,
        )?;
        leading.types.append(&mut nested);
        let mut annotations = leading.types;
        for (i, ty) in rest
            .into_iter()
            .flat_map(j::TypeBarList::elements)
            .filter_map(item)
            .enumerate()
        {
            uses.visit(
                ty,
                Target::Catch(i + 1),
                &mut vec![],
                vec![],
                &mut annotations,
            )?;
        }
        self.code.annotate(annotations);
        Ok(())
    }
}
