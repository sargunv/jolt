//! Syntax errors.

use crate::{RawSyntaxKind, TextRange, TextSize};

/// Syntax required by the grammar at a diagnostic's location.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expected {
    Token {
        kind: RawSyntaxKind,
        /// End of the preceding token, before any intervening trivia.
        offset: TextSize,
    },
    Expression,
}

/// A lexer or parser error. There is no severity, stage, or owner: every
/// diagnostic is a syntax error at a source range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// A stable code, e.g. `java.parse.expected_syntax`.
    pub code: &'static str,
    /// What is wrong, for a human reader.
    pub message: String,
    /// The source range the error is reported at, usually a token.
    pub range: TextRange,
    /// What the parser expected when it detected missing syntax.
    pub expected: Option<Expected>,
}
