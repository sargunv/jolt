//! `if`, loops and `synchronized`, with brace promotion (N4) of their
//! bodies.

use crate::{Doc, ListItem, cat};
use jolt_java_syntax::{
    BasicForStatement, DoStatement, EnhancedForStatement, EnhancedForVariable,
    EnhancedForVariableType, ForInitializer, ForInitializerValue, ForStatement, ForUpdate,
    IfStatement, Statement, StatementExpressionList, SynchronizedStatement, WhileStatement,
};
use jolt_syntax::{AstNode, SyntaxNode};

use crate::Formatter;
use crate::helpers::bodies::{braced, statement_separator};
use crate::helpers::lists::{joined, parenthesized};
use crate::helpers::spaced;
use crate::rules::types::inline_modifiers;

/// `if (condition) body`, then ` else body`. An `else if` chain stays flat;
/// it is walked iteratively (its length is unbounded), each chained `if`'s
/// comments printed around it as `node` would.
pub(crate) fn if_statement<'a>(f: &mut Formatter<'a>, node: IfStatement<'a>) -> Doc {
    let mut docs = Vec::new();
    let mut chained = Vec::new();
    let mut current = node;
    loop {
        let keyword = f.token_opt(current.if_keyword());
        let condition = f.fmt_opt(current.condition());
        let header = parenthesized(
            f,
            current.syntax(),
            current.open_paren(),
            condition,
            current.close_paren(),
        );
        let then_branch = body(f, current.syntax(), current.then_branch());
        docs.extend([keyword, Doc::SPACE, header, then_branch]);
        let keyword = f.token_opt(current.else_keyword());
        docs.push(spaced(f, keyword));
        match current.else_branch() {
            Some(Statement::IfStatement(next)) if !next.syntax().is_malformed() => {
                let leading = f.leading_comments(next.syntax());
                docs.extend([Doc::SPACE, leading]);
                chained.push(next.syntax());
                current = next;
            }
            branch => {
                let else_branch = body(f, current.syntax(), branch);
                docs.push(else_branch);
                break;
            }
        }
    }
    for &node in chained.iter().rev() {
        let trailing = f.trailing_comments(node);
        docs.push(trailing);
    }
    f.concat(docs)
}

pub(crate) fn while_statement<'a>(f: &mut Formatter<'a>, node: WhileStatement<'a>) -> Doc {
    let keyword = f.token_opt(node.while_keyword());
    let condition = f.fmt_opt(node.condition());
    let header = parenthesized(
        f,
        node.syntax(),
        node.open_paren(),
        condition,
        node.close_paren(),
    );
    let body = body(f, node.syntax(), node.body());
    cat![f; keyword, Doc::SPACE, header, body]
}

/// `do body while (condition);`, with `while` on the line of the body's `}`.
pub(crate) fn do_statement<'a>(f: &mut Formatter<'a>, node: DoStatement<'a>) -> Doc {
    let do_keyword = f.token_opt(node.do_keyword());
    let body = body(f, node.syntax(), node.body());
    let while_keyword = f.token_opt(node.while_keyword());
    let condition = f.fmt_opt(node.condition());
    let header = parenthesized(
        f,
        node.syntax(),
        node.open_paren(),
        condition,
        node.close_paren(),
    );
    let semicolon = f.token_opt(node.semicolon());
    cat![
        f;
        do_keyword,
        body,
        Doc::SPACE,
        while_keyword,
        Doc::SPACE,
        header,
        semicolon,
    ]
}

pub(crate) fn for_statement<'a>(f: &mut Formatter<'a>, node: ForStatement<'a>) -> Doc {
    f.fmt_opt(node.form())
}

/// `for (init; condition; update) body`. A header that does not fit puts
/// each part on its own line; an empty header is `for (;;)`.
pub(crate) fn basic_for_statement<'a>(f: &mut Formatter<'a>, node: BasicForStatement<'a>) -> Doc {
    let keyword = f.token_opt(node.for_keyword());
    let empty =
        node.initializer().is_none() && node.condition().is_none() && node.update().is_none();
    let initializer = f.fmt_opt(node.initializer());
    let first = f.token_opt(node.first_semicolon());
    let condition = f.fmt_opt(node.condition());
    let second = f.token_opt(node.second_semicolon());
    let update = f.fmt_opt(node.update());
    let parts = if empty {
        cat![f; first, Doc::SOFT_LINE, second]
    } else {
        cat![f; initializer, first, Doc::LINE, condition, second, Doc::LINE, update]
    };
    let header = parenthesized(
        f,
        node.syntax(),
        node.open_paren(),
        parts,
        node.close_paren(),
    );
    let body = body(f, node.syntax(), node.body());
    cat![f; keyword, Doc::SPACE, header, body]
}

/// `for (Type name : iterable) body`.
pub(crate) fn enhanced_for_statement<'a>(
    f: &mut Formatter<'a>,
    node: EnhancedForStatement<'a>,
) -> Doc {
    let keyword = f.token_opt(node.for_keyword());
    let variable = f.fmt_opt(node.variable());
    let colon = f.token_opt(node.colon());
    let iterable = f.fmt_opt(node.iterable());
    let parts = cat![f; variable, Doc::SPACE, colon, Doc::SPACE, iterable];
    let header = parenthesized(
        f,
        node.syntax(),
        node.open_paren(),
        parts,
        node.close_paren(),
    );
    let body = body(f, node.syntax(), node.body());
    cat![f; keyword, Doc::SPACE, header, body]
}

pub(crate) fn enhanced_for_variable<'a>(
    f: &mut Formatter<'a>,
    node: EnhancedForVariable<'a>,
) -> Doc {
    let modifiers = inline_modifiers(f, node.modifiers());
    let ty = f.element_opt(node.r#type().map(EnhancedForVariableType::element));
    let name = f.token_opt(node.name());
    let dimensions = f.fmt_opt(node.dimensions());
    cat![f; modifiers, ty, Doc::SPACE, name, dimensions]
}

pub(crate) fn for_initializer<'a>(f: &mut Formatter<'a>, node: ForInitializer<'a>) -> Doc {
    match node.value() {
        Some(ForInitializerValue::LocalVariableDeclaration(declaration)) => f.fmt(declaration),
        Some(ForInitializerValue::StatementExpressionList(list)) => expression_list(f, list),
        None => Doc::NIL,
    }
}

pub(crate) fn for_update<'a>(f: &mut Formatter<'a>, node: ForUpdate<'a>) -> Doc {
    node.expressions()
        .map_or(Doc::NIL, |list| expression_list(f, list))
}

/// `a, b` on one line; an end-of-line comment after a `,` ends the line.
fn expression_list<'a>(f: &mut Formatter<'a>, list: StatementExpressionList<'a>) -> Doc {
    joined(f, Some(list.syntax()), Doc::SPACE)
}

pub(crate) fn synchronized_statement<'a>(
    f: &mut Formatter<'a>,
    node: SynchronizedStatement<'a>,
) -> Doc {
    let keyword = f.token_opt(node.synchronized_keyword());
    let expression = f.fmt_opt(node.expression());
    let header = parenthesized(
        f,
        node.syntax(),
        node.open_paren(),
        expression,
        node.close_paren(),
    );
    let block = f.fmt_opt(node.body());
    cat![f; keyword, Doc::SPACE, header, Doc::SPACE, block]
}

/// A control statement's body, preceded by a space. N4: when `owner` is
/// recovery-free, a body that is not a block is wrapped in a synthesized
/// block, and an empty statement becomes an empty block (its `;` elided
/// like an empty statement inside a block).
fn body<'a>(f: &mut Formatter<'a>, owner: SyntaxNode<'a>, body: Option<Statement<'a>>) -> Doc {
    let Some(body) = body else {
        return Doc::NIL;
    };
    let body = match body {
        Statement::Block(_) => f.fmt(body),
        _ if !owner.is_recovery_free() => f.fmt(body),
        Statement::EmptyStatement(empty) => {
            let content = f.item_list([ListItem::Elide(empty.syntax())], statement_separator);
            promoted_block(f, content)
        }
        _ => {
            let content = f.fmt(body);
            promoted_block(f, content)
        }
    };
    cat![f; Doc::SPACE, body]
}

/// A synthesized block around `content`.
fn promoted_block(f: &mut Formatter<'_>, content: Doc) -> Doc {
    let open = f.text("{");
    let close = f.text("}");
    braced(f, None, open, content, close)
}
