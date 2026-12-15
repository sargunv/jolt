//! A type annotation can disambiguate a qualified name. Package components
//! never contribute to type paths, and a static selection starts a new path.
use super::{Uses, annotations};
use crate::{
    Node, Required, Result,
    declarations::Unit,
    error, item,
    symbols::{Symbols, qualified},
};
use jolt_java_syntax as j;
use jolt_syntax::AstNode;

/// An annotation written directly on a type segment (as opposed to a
/// declaration modifier) forces that prefix to name a type. Resolve the
/// earliest such prefix, after which every selection must be a member.
pub(crate) fn check_prefix_type(
    symbols: &mut Symbols<'_>,
    unit: &Unit<'_>,
    segment: j::ClassTypeSegmentNode<'_>,
    name: &str,
    at: Node<'_>,
) -> Result<()> {
    let Some(j::NameSyntax::QualifiedName(q)) = segment.name() else {
        return Ok(());
    };
    let parent = at.parent().and_then(|n| {
        if j::ArrayType::cast(n).is_some() {
            n.parent()
        } else {
            Some(n)
        }
    });
    let leading = parent
        .and_then(j::TypeArgument::cast)
        .and_then(j::TypeArgument::annotations)
        .into_iter()
        .chain(segment.annotations())
        .flat_map(|a| annotations(a.syntax()))
        .next();
    let parts = q
        .first_segment()
        .into_iter()
        .chain(q.remaining_segments().at(at)?.elements().filter_map(item));
    // A slash ends each prefix. The full name is resolved by the caller.
    for (i, (part, (end, _))) in parts.zip(name.match_indices('/')).enumerate() {
        let ann = if i == 0 {
            leading
        } else {
            part.annotations()
                .and_then(|a| annotations(a.syntax()).next())
        };
        if let Some(ann) = ann {
            let prefix = &name[..end];
            if symbols.resolve(unit, prefix, at)?.is_none() {
                return Err(error(
                    ann.syntax(),
                    format!("cannot resolve annotated type {}", prefix.replace('/', ".")),
                ));
            }
            break;
        }
    }
    Ok(())
}

/// javac 25 permits a parameterized static member selected with an
/// annotated type application, e.g. `Map<K,V>.@A Entry<K,V>`. The raw or
/// unannotated forms still reject a parameterized qualifier.
pub(crate) fn annotated_application(args: j::TypeArgumentList<'_>) -> bool {
    args.syntax()
        .parent()
        .and_then(j::ClassTypeSegmentNode::cast)
        .is_some_and(|s| {
            matches!(s.name(), Some(j::NameSyntax::Name(_)))
                && s.annotations()
                    .is_some_and(|a| a.elements().next().is_some())
        })
}

impl Uses<'_, '_, '_> {
    /// Find a static boundary after a parameterized type. Only an
    /// annotated application can cross one, so ordinary signatures need
    /// no extra resolution. Member chains are bounded during attribution.
    pub(super) fn static_boundary(&mut self, c: j::ClassType<'_>) -> Result<Option<usize>> {
        let at = c.syntax();
        let segments = c.segments().at(at)?;
        if !segments
            .elements()
            .filter_map(item)
            .skip(1)
            .any(|s| s.type_arguments().is_some_and(annotated_application))
        {
            return Ok(None);
        }
        let mut name = String::new();
        let mut boundary = None;
        for (i, part) in segments.elements().filter_map(item).enumerate() {
            if i != 0 {
                name.push('/');
            }
            name.push_str(&qualified(part.name().at(at)?));
            if i != 0 && part.type_arguments().is_some_and(annotated_application) {
                let owner = self.symbols.resolve(self.d.unit, &name, at)?.at(at)?;
                if self.symbols.get(&owner, at)?.enclosing_class.is_none() {
                    boundary = Some(i);
                }
            }
        }
        Ok(boundary)
    }
}
