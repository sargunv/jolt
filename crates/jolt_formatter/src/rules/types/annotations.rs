//! Annotations and their arguments.

use crate::{Doc, cat};
use jolt_java_syntax::{
    Annotation, AnnotationArgumentList, AnnotationArrayInitializer, AnnotationElementValue,
    AnnotationElementValuePair,
};
use jolt_syntax::AstNode;

use crate::Formatter;
use crate::helpers::assignment::assignment_like;
use crate::helpers::lists::{ListLayout, delimited};

pub(crate) fn annotation<'a>(f: &mut Formatter<'a>, node: Annotation<'a>) -> Doc {
    let at = f.token_opt(node.at());
    let name = f.fmt_opt(node.name());
    let arguments = f.fmt_opt(node.arguments());
    cat![f; at, name, arguments]
}

/// `(a, b)` with the break-all list layout of `delimited`.
pub(crate) fn annotation_argument_list<'a>(
    f: &mut Formatter<'a>,
    node: AnnotationArgumentList<'a>,
) -> Doc {
    delimited(
        f,
        node.syntax(),
        node.open_paren(),
        node.elements().map(AstNode::syntax),
        node.close_paren(),
        ListLayout::Plain,
    )
}

pub(crate) fn annotation_element_value<'a>(
    f: &mut Formatter<'a>,
    node: AnnotationElementValue<'a>,
) -> Doc {
    f.fmt_opt(node.value())
}

pub(crate) fn annotation_element_value_pair<'a>(
    f: &mut Formatter<'a>,
    node: AnnotationElementValuePair<'a>,
) -> Doc {
    let name = f.token_opt(node.name());
    let element = node.value();
    let value = element
        .and_then(AnnotationElementValue::value)
        .map(AstNode::syntax);
    let right = f.fmt_opt(element);
    assignment_like(f, name, node.assign(), value, right)
}

/// `{ a, b }` when flat, `{}` when empty; broken, one value per line with a
/// trailing comma (N8).
pub(crate) fn annotation_array_initializer<'a>(
    f: &mut Formatter<'a>,
    node: AnnotationArrayInitializer<'a>,
) -> Doc {
    delimited(
        f,
        node.syntax(),
        node.open_brace(),
        node.values().map(AstNode::syntax),
        node.close_brace(),
        ListLayout::Initializer,
    )
}
