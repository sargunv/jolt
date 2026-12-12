//! Code type uses share the signature path rules. Only the root target and
//! the point in the instruction stream at which it is attached differ.
use super::{Target, Uses, signature::attach};
use crate::{Node, Required, Result, body::Body, feature, item};
use jolt_classfile::{Annotations, TypeStep};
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
            uses.visit_arguments(segment, Target::New, &mut path, &mut annotations)?;
        } else {
            if expr.body().is_some() {
                path.push(TypeStep::Inner);
            }
            uses.visit(ty, Target::New, &mut path, vec![], &mut annotations)?;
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
        let constructor = args.syntax().parent().is_some_and(|node| {
            j::ConstructorInvocation::cast(node).is_some()
                || j::ObjectCreationExpression::cast(node).is_some()
        });
        for (i, arg) in args
            .arguments()
            .at(args.syntax())?
            .elements()
            .filter_map(item)
            .enumerate()
        {
            let target = if constructor {
                Target::ConstructorArgument(i)
            } else {
                Target::MethodArgument(i)
            };
            let leading = uses.explicit(arg.annotations(), target)?;
            uses.visit(
                arg.r#type().at(arg.syntax())?,
                target,
                &mut vec![],
                leading,
                &mut annotations,
            )?;
        }
        self.code.annotate(annotations);
        Ok(())
    }

    pub(crate) fn annotate_variable(
        &mut self,
        at: Node<'s>,
        mods: Option<j::ParameterModifierList<'s>>,
        ty: Option<j::Type<'s>>,
        dims: Option<j::ArrayDimensions<'s>>,
        target: Target,
    ) -> Result<()> {
        if !self.class.unit.lexical.annotated.contains(&at.id()) {
            return Ok(());
        }
        let mut uses = self.uses();
        let leading = uses.list(
            mods.map(AstNode::syntax),
            "LOCAL_VARIABLE",
            ty.map(|_| target),
        )?;
        if let Some(ty) = ty {
            let mut out = Annotations::default();
            uses.visit(ty, target, &mut vec![], leading.types, &mut out.types)?;
            uses.array_suffix(dims, target, &mut out)?;
            self.code.annotate(out.types);
        }
        Ok(())
    }

    pub(crate) fn annotate_catch(&mut self, param: j::CatchParameter<'s>) -> Result<()> {
        let at = param.syntax();
        if !self.class.unit.lexical.annotated.contains(&at.id()) {
            return Ok(());
        }
        let mut uses = self.uses();
        let leading = uses.list(
            param.modifiers().map(AstNode::syntax),
            "CATCH",
            Some(Target::Catch(0)),
        )?;
        let mut annotations = vec![];
        // The modifier list precedes only the first alternative. The others
        // carry type-use annotations directly, one handler per alternative.
        let types = param.types().and_then(j::CatchTypeList::types).at(at)?;
        let (first, rest) = match types {
            j::CatchParameterTypes::ClassType(t) => (j::Type::ClassType(t), None),
            j::CatchParameterTypes::UnionType(u) => (u.first_type().at(at)?, u.remaining_types()),
            j::CatchParameterTypes::Bogus(_) => return Err(feature(at)),
        };
        uses.visit(
            first,
            Target::Catch(0),
            &mut vec![],
            leading.types,
            &mut annotations,
        )?;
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
