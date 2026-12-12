//! Java formatting shared by the native CLI and the dprint plugin.

mod comments;
mod dispatch;
mod doc;
mod formatter;
mod helpers;
mod java;
mod markup;
mod printer;
mod rules;

use jolt_java_syntax::JavaParse;
use jolt_syntax::{LineIndex, SyntaxToken, TriviaKind};
use std::{fmt, ops::ControlFlow, path::Path};

use comments::{
    CommentContext, CommentKind, CommentLayout, Placement, is_unclosed, leading_target,
    trailing_target,
};
use doc::{Doc, DocBuilder, cat, group, indent};
use formatter::{Formatter, ListItem, Separator};

/// Whether the CLI and plugin accept this file extension.
#[must_use]
pub fn supports(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "java")
}

/// The options of one format run. The user-facing options, their names and
/// their validation live in `jolt_config`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct FormatOptions {
    /// The width the printer fits lines into, in display columns. Default
    /// 80.
    pub line_width: u16,
    /// Columns per indentation level. With `use_tabs`, the width a tab
    /// counts for fitting. Default 2.
    pub indent_width: u8,
    /// Indent with one tab per level instead of `indent_width` spaces.
    /// Default false.
    pub use_tabs: bool,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            line_width: 80,
            indent_width: 2,
            use_tabs: false,
        }
    }
}

/// Receives rendered output in chunks of about 1 KiB; `Break` stops
/// rendering early, so a sink that compares the output with the source (check
/// mode) stops the printer soon after the first difference.
pub trait Sink {
    /// Takes the next chunk of output.
    fn write(&mut self, chunk: &str) -> ControlFlow<()>;
}

impl Sink for String {
    fn write(&mut self, chunk: &str) -> ControlFlow<()> {
        self.push_str(chunk);
        ControlFlow::Continue(())
    }
}

/// What to do with a source that has syntax errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnSyntaxError {
    /// Write nothing and return the errors.
    Refuse,
    /// Format anyway: the parsed pieces get the normal rules, and what the
    /// parser could not shape prints as written.
    Format,
}

/// A syntax error in the source. Displays as `line:column: code: message`,
/// with a 1-based line and column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxError {
    line: u32,
    column: u32,
    code: &'static str,
    message: String,
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            line,
            column,
            code,
            message,
        } = self;
        write!(f, "{line}:{column}: {code}: {message}")
    }
}

/// Parses and formats Java. A sink can end printing early with `Break`.
///
/// # Errors
///
/// With [`OnSyntaxError::Refuse`], returns all syntax errors before writing
/// any output.
pub fn format(
    source: &str,
    options: &FormatOptions,
    on_error: OnSyntaxError,
    sink: &mut impl Sink,
) -> Result<ControlFlow<()>, Vec<SyntaxError>> {
    let parse = jolt_java_syntax::parse(source);
    if on_error == OnSyntaxError::Refuse && !parse.diagnostics().is_empty() {
        let lines = LineIndex::new(source);
        let errors = parse
            .diagnostics()
            .iter()
            .map(|diagnostic| {
                let at = lines.line_col(diagnostic.range.start());
                SyntaxError {
                    line: at.line + 1,
                    column: at.col + 1,
                    code: diagnostic.code,
                    message: diagnostic.message.clone(),
                }
            })
            .collect();
        return Err(errors);
    }
    Ok(format_parsed(&parse, options, sink))
}

/// Formats the represented tree, including recovered pieces.
pub fn format_parsed(
    parse: &JavaParse<'_>,
    options: &FormatOptions,
    sink: &mut impl Sink,
) -> ControlFlow<()> {
    let root = parse.syntax();
    let mut formatter = Formatter::new(root);
    let doc = formatter.node(root);
    if cfg!(debug_assertions) {
        formatter.assert_emitted();
    }
    let builder = formatter.into_builder();
    if let Some(bom) = special_trivia(root.first_token(), TriviaKind::ByteOrderMark) {
        sink.write(bom)?;
    }
    let open_end = root
        .last_token()
        .and_then(SyntaxToken::prev)
        .is_some_and(|last| {
            last.text_range().end().get() == root.source().len() && java::is_open_literal(last)
        });
    printer::print(&builder, doc, *options, !open_end, sink)?;
    if let Some(substitute) = special_trivia(root.last_token(), TriviaKind::TrailingSubstitute) {
        sink.write(substitute)?;
    }
    ControlFlow::Continue(())
}

fn special_trivia(token: Option<SyntaxToken<'_>>, kind: TriviaKind) -> Option<&str> {
    let token = token?;
    token
        .leading()
        .chain(token.trailing())
        .find(|piece| piece.kind == kind)
        .map(|piece| piece.text)
}
