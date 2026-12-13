//! Checks that need completed annotation declarations, but no executable
//! code. In particular a malformed container cannot represent a repeated
//! use, even if some of that use's individual element values are missing.
use super::{REPEATABLE, annotations, applicable, mods};
use crate::{
    Diagnostic, Node, Required, Result,
    declarations::{Declaration, Unit},
    error,
    symbols::{Symbols, qualified},
};
use jolt_classfile::TypeTarget;
use jolt_java_syntax as j;
use jolt_syntax::{AstNode, NodeId};
use std::collections::HashMap;

/// The parser allows annotations on names until their containing
/// expression is known. Preserve an earlier grammar error (for example
/// an annotated class literal) when the parser also recovered later.
pub(crate) fn syntax_error(root: Node<'_>, before: jolt_syntax::TextSize) -> Option<crate::Error> {
    root.tokens()
        .take_while(|t| t.text_range().start() < before)
        .filter(|t| t.kind() == j::JavaSyntaxKind::At.to_raw())
        .filter_map(|t| j::Annotation::cast(t.parent()))
        .filter(|a| a.syntax().is_recovery_free())
        .filter_map(|a| super::check_site(a).err())
        .find(|e| e.kind == crate::DiagnosticKind::Error)
}

#[derive(Default)]
pub(crate) struct Checks {
    signatures: Vec<Site>,
    initializers: HashMap<NodeId, Vec<Site>>,
}

struct Site {
    list: NodeId,
    anonymous_base: bool,
}

impl Checks {
    /// The lexical scan encounters each list in order. Most annotations
    /// are single declaration modifiers and need no additional work.
    pub(crate) fn record(&mut self, ann: j::Annotation<'_>, owner: NodeId) -> Result<()> {
        let at = ann.syntax();
        let list = at.parent().at(at)?;
        let mut group = annotations(list);
        if group.next() != Some(ann) {
            return Ok(());
        }
        let anonymous_base =
            j::ObjectCreationExpression::cast(at.node(owner)).is_some_and(|o| o.body().is_some());
        if !anonymous_base && group.next().is_none() {
            return Ok(());
        }
        // Within a block or local type a new declaration can shadow a
        // source or imported annotation. Resolve those during lowering.
        let site = Site {
            list: list.id(),
            anonymous_base,
        };
        let mut initializer = false;
        let mut enclosing = None;
        for n in std::iter::successors(list.parent(), |n| n.parent()) {
            use j::JavaSyntaxKind as K;
            match K::from_raw(n.kind()) {
                K::Block | K::ConstructorBody | K::LambdaExpression => return Ok(()),
                K::ClassBody
                    if n.parent().is_some_and(|p| {
                        j::ObjectCreationExpression::cast(p).is_some()
                            || j::EnumConstant::cast(p).is_some()
                    }) =>
                {
                    return Ok(());
                }
                K::VariableInitializer | K::EnumConstant => initializer = true,
                K::ClassDeclaration
                | K::InterfaceDeclaration
                | K::EnumDeclaration
                | K::RecordDeclaration
                | K::AnnotationInterfaceDeclaration
                | K::CompilationUnit
                    if initializer =>
                {
                    enclosing.get_or_insert(n.id());
                }
                _ => {}
            }
        }
        if let Some(owner) = enclosing {
            self.initializers.entry(owner).or_default().push(site);
        } else {
            self.signatures.push(site);
        }
        Ok(())
    }
}

pub(crate) fn check(
    units: &[Unit<'_>],
    classes: &[Declaration<'_>],
    symbols: &mut Symbols<'_>,
) -> std::result::Result<(), Diagnostic> {
    for unit in units {
        let Some(root) = unit.classes.first() else {
            continue;
        };
        for site in &unit.lexical.checks.signatures {
            site.check(root.node, unit, classes, symbols)
                .map_err(|e| unit.source.diagnostic(e))?;
        }
    }
    Ok(())
}

/// Anonymous supertypes and duplicate annotation lists in initializers
/// are checked before method bodies, during attribution of this class.
/// An empty @Repeatable is already rejected on its own declaration.
pub(super) fn initializers(d: &Declaration<'_>, symbols: &mut Symbols<'_>) -> Result<()> {
    let root = d.header.node;
    if let Some(sites) = d.unit.lexical.checks.initializers.get(&root.id()) {
        for site in sites {
            site.check(root, d.unit, &[], symbols)?;
        }
    }
    Ok(())
}

impl Site {
    fn check<'s>(
        &self,
        root: Node<'s>,
        unit: &Unit<'s>,
        classes: &[Declaration<'_>],
        symbols: &mut Symbols<'_>,
    ) -> Result<()> {
        let mut seen = HashMap::new();
        for ann in annotations(root.node(self.list)) {
            let at = ann.syntax();
            let name = qualified(ann.name().at(at)?);
            let Some(owner) = symbols.resolve(unit, &name, at)? else {
                continue;
            };
            let Some(ty) = symbols.get(&owner, at)?.annotation.as_deref() else {
                continue;
            };
            let repeatable = ty.container.is_some();
            if self.anonymous_base {
                // The anonymous type's supertype is checked as part of its
                // declaration as well as at the NEW instruction.
                if applicable(ty, "TYPE_USE", Some(TypeTarget::Superclass), at)?.is_none() {
                    let failure = super::invalid_target(&owner, at, "TYPE_USE", root, symbols);
                    symbols.log.at(unit.source, failure);
                }
            }
            if !repeatable && let Some(first) = seen.insert(owner.clone(), at) {
                if missing_container(&owner, classes, symbols)? {
                    return Err(error(
                        first,
                        format!("cannot repeat {name} without a container in @Repeatable"),
                    ));
                }
                let failure = super::duplicate(&owner, at, symbols);
                symbols.log.at(unit.source, failure);
            }
        }
        Ok(())
    }
}

/// An empty @Repeatable and an annotation without @Repeatable have
/// different errors. Look up the source declaration only on failure.
fn missing_container(
    owner: &str,
    classes: &[Declaration<'_>],
    symbols: &mut Symbols<'_>,
) -> Result<bool> {
    let Some(d) = classes.iter().find(|d| d.name == owner) else {
        return Ok(false);
    };
    for ann in mods(d.header.node).into_iter().flat_map(annotations) {
        let at = ann.syntax();
        let name = qualified(ann.name().at(at)?);
        if symbols.resolve(d.unit, &name, at)?.as_deref() == Some(REPEATABLE) {
            return Ok(true);
        }
    }
    Ok(false)
}
