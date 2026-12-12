//! The formatter oracle: reparse, structure fingerprint, comment multiset,
//! idempotence.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use jolt_formatter::FormatOptions;
use jolt_syntax::{Diagnostic, Language, SyntaxElement, SyntaxNode, TriviaKind, TriviaPiece};

use crate::doc_oracle;

/// What a language provides to the oracle, the corpus tests and the sweep.
pub trait CorpusLanguage: Sync {
    type Syntax: Language;
    /// Human-readable language name for assertion messages. Lowercased, it
    /// names the sweep's report directory.
    fn name(&self) -> &'static str;
    /// The extension of the source files the sweep checks.
    fn extension(&self) -> &'static str;
    /// Parses `source` and hands the root and diagnostics to `visit`.
    fn with_parse<R>(
        &self,
        source: &str,
        visit: impl FnOnce(SyntaxNode<'_>, &[Diagnostic]) -> R,
    ) -> R;
    fn format(&self, source: &str, options: &FormatOptions) -> String;
    /// The tree edits the formatter may make.
    fn structure_policy(&self) -> &StructurePolicy<<Self::Syntax as Language>::Kind>;
    /// End offsets of the tokens where a probe comment may be inserted
    /// (positions inside literals are excluded by construction: only token
    /// ends are offered).
    fn token_end_offsets(&self, source: &str) -> Vec<usize> {
        self.with_parse(source, |root, _| {
            root.tokens()
                .filter(|token| !token.text().is_empty())
                .map(|token| token.text_range().end().get())
                .collect()
        })
    }
    /// The byte ranges of the non-empty tokens, which the sweep deletes one
    /// at a time.
    fn token_ranges(&self, source: &str) -> Vec<(usize, usize)> {
        self.with_parse(source, |root, _| {
            root.tokens()
                .filter(|token| !token.text().is_empty())
                .map(|token| {
                    let range = token.text_range();
                    (range.start().get(), range.end().get())
                })
                .collect()
        })
    }
    /// Whether the fixture at `relative` is expected to carry diagnostics.
    fn expects_diagnostics(&self, relative: &str) -> bool;
}

/// Owned facts about one parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseFacts {
    pub diagnostics: Vec<Diagnostic>,
    pub comments: BTreeMap<String, usize>,
    pub structure: String,
    /// Tokens other than normalizable punctuation, by kind and text. The
    /// structure check covers clean inputs; this covers dirty ones, whose
    /// recovered trees may reparse differently.
    pub tokens: BTreeMap<String, usize>,
    /// The doc comments as javac groups them, in canonical text (see
    /// `doc_oracle`), for the JDK's reading.
    pub docs: Vec<String>,
}

pub fn parse_facts<C: CorpusLanguage>(language: &C, source: &str) -> ParseFacts {
    let policy = language.structure_policy();
    language.with_parse(source, |root, diagnostics| {
        let (comments, docs) = comment_inventory(root, diagnostics.is_empty());
        ParseFacts {
            diagnostics: diagnostics.to_vec(),
            comments,
            structure: structure_fingerprint::<C::Syntax>(root, policy),
            tokens: token_inventory::<C::Syntax>(root, policy),
            docs,
        }
    })
}

fn token_inventory<L: Language>(
    root: SyntaxNode<'_>,
    policy: &StructurePolicy<L::Kind>,
) -> BTreeMap<String, usize> {
    let mut tokens = BTreeMap::new();
    for token in root.tokens() {
        let kind = L::from_raw(token.kind());
        if token.text().is_empty() || policy.normalizable_punctuation.contains(&kind) {
            continue;
        }
        if policy.splittable_tokens.contains(&kind) {
            for piece in token.text().chars() {
                *tokens.entry(piece.to_string()).or_default() += 1;
            }
            continue;
        }
        // Line endings become `\n` (text blocks included) and lines lose
        // trailing whitespace (only an unterminated literal has any).
        let text = token.text().replace("\r\n", "\n").replace('\r', "\n");
        let text = text.trim_end_matches([' ', '\t', '\x0c']);
        *tokens.entry(text.to_owned()).or_default() += 1;
    }
    tokens
}

/// Diagnostic codes with their counts.
#[must_use]
fn diagnostic_codes(diagnostics: &[Diagnostic]) -> BTreeMap<&'static str, usize> {
    let mut codes = BTreeMap::new();
    for diagnostic in diagnostics {
        *codes.entry(diagnostic.code).or_default() += 1;
    }
    codes
}

/// Every comment by kind and canonical text, and the doc comments as javac
/// groups them (see `doc_oracle`). A doc comment's text may be reflowed, so
/// its inventory form is its characters other than whitespace, after the
/// frame javac strips (the delimiters, and each line's leading `*`s or
/// `///`): a layout may change whitespace but not lose, add or reorder a
/// character. What javadoc reads is compared by the JDK in the hunt. In a
/// source with syntax errors (`!clean`), whose malformed nodes may put a
/// blank line inside a run, the `///` lines of the whole file are one form.
#[must_use]
fn comment_inventory(root: SyntaxNode<'_>, clean: bool) -> (BTreeMap<String, usize>, Vec<String>) {
    let mut comments = BTreeMap::new();
    let mut runs = MarkdownRuns {
        clean,
        ..MarkdownRuns::default()
    };
    for token in root.tokens() {
        for piece in token.leading() {
            inventory_piece(piece, &mut runs, &mut comments);
        }
        if !token.text().is_empty() {
            runs.end_run(&mut comments);
        }
        for piece in token.trailing() {
            inventory_piece(piece, &mut runs, &mut comments);
        }
    }
    runs.end_run(&mut comments);
    if !clean && !runs.all.is_empty() {
        comments.insert(format!("markdown:{}", runs.all), 1);
    }
    (comments, runs.docs)
}

/// Adds one trivia piece to the comment inventory.
fn inventory_piece<'a>(
    piece: TriviaPiece<'a>,
    runs: &mut MarkdownRuns<'a>,
    comments: &mut BTreeMap<String, usize>,
) {
    let (kind, text) = match piece.kind {
        TriviaKind::Newline => {
            runs.newline();
            return;
        }
        TriviaKind::LineComment if runs.member(piece.text, comments) => return,
        TriviaKind::LineComment => ("line", canonical_comment_text(piece.text)),
        TriviaKind::BlockComment | TriviaKind::UnterminatedBlockComment => {
            ("block", canonical_comment_text(piece.text))
        }
        TriviaKind::DocComment => {
            runs.end_run(comments);
            runs.docs.push(canonical_javadoc(piece.text));
            ("javadoc", javadoc_characters(piece.text))
        }
        TriviaKind::Whitespace => return,
        TriviaKind::ByteOrderMark | TriviaKind::TrailingSubstitute => {
            runs.end_run(comments);
            return;
        }
    };
    runs.end_run(comments);
    *comments.entry(format!("{kind}:{text}")).or_default() += 1;
}

/// A `/**` comment's characters other than whitespace, without its
/// delimiters and each line's leading run of `*`s.
fn javadoc_characters(text: &str) -> String {
    let body = text.strip_prefix("/**").unwrap_or(text);
    let body = body
        .strip_suffix("*/")
        .unwrap_or(body)
        .trim_end_matches('*');
    let mut out = String::new();
    for line in body.split(['\r', '\n']) {
        let line = line
            .trim_start_matches([' ', '\t', '\x0c'])
            .trim_start_matches('*');
        out.extend(line.chars().filter(|ch| !ch.is_whitespace()));
    }
    out
}

/// A `/**` comment's canonical text: each line after the first loses the
/// whitespace before a leading `*`, and line breaks are `\n`.
fn canonical_javadoc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, line) in text
        .split("\r\n")
        .flat_map(|part| part.split(['\r', '\n']))
        .enumerate()
    {
        if index > 0 {
            out.push('\n');
            let trimmed = line.trim_start_matches([' ', '\t', '\x0c']);
            if trimmed.starts_with('*') {
                out.push_str(trimmed);
                continue;
            }
        }
        out.push_str(line);
    }
    out
}

/// Groups `///` lines into runs as javac does (JEP 467): line comments that
/// start with `///` (`////` too), one after the other with only whitespace
/// before each on its line and no blank line between. The first may follow
/// code on its line.
#[derive(Default)]
struct MarkdownRuns<'a> {
    /// The source parses without diagnostics.
    clean: bool,
    /// The characters of every run, for a source that doesn't.
    all: String,
    run: Vec<&'a str>,
    /// Line breaks since the run's last line.
    newlines: usize,
    /// The doc comments read so far, in canonical text.
    docs: Vec<String>,
}

impl<'a> MarkdownRuns<'a> {
    const fn newline(&mut self) {
        self.newlines += 1;
    }

    /// Adds a `///` comment to the runs; false for any other line comment.
    fn member(&mut self, text: &'a str, comments: &mut BTreeMap<String, usize>) -> bool {
        if !text.starts_with("///") {
            return false;
        }
        if self.newlines != 1 {
            self.end_run(comments);
        }
        self.run.push(text);
        self.newlines = 0;
        true
    }

    /// Code or a comment that is not a run member: the run ends.
    fn end_run(&mut self, comments: &mut BTreeMap<String, usize>) {
        self.newlines = 0;
        if self.run.is_empty() {
            return;
        }
        let run = std::mem::take(&mut self.run);
        let mut characters = String::new();
        for line in &run {
            let content = line.strip_prefix("///").unwrap_or(line);
            characters.extend(content.chars().filter(|ch| !ch.is_whitespace()));
        }
        if self.clean {
            *comments
                .entry(format!("markdown:{characters}"))
                .or_default() += 1;
        } else {
            self.all.push_str(&characters);
        }
        self.docs.push(run.join("\n"));
    }
}

/// A comment's text, ignoring delimiters, star decoration, blank lines, and
/// trailing whitespace. Indentation stays where re-indentation cannot change
/// it: after the `*` (and one space) of a star line, and relative to the
/// other continuation lines when no line starts with `*`.
#[must_use]
fn canonical_comment_text<'t>(text: &'t str) -> String {
    let doc = text.starts_with("/**");
    let body = text
        .strip_prefix("//")
        .or_else(|| {
            text.strip_prefix("/**")
                .and_then(|text| text.strip_suffix("*/"))
        })
        .or_else(|| {
            text.strip_prefix("/*")
                .and_then(|text| text.strip_suffix("*/"))
        })
        .or_else(|| text.strip_prefix("/*"))
        .unwrap_or(text);
    let star_text = |line: &'t str| {
        line.trim_start().strip_prefix('*').map_or_else(
            || line.trim(),
            |after| {
                let after = after.trim_end();
                after.strip_prefix(' ').unwrap_or(after)
            },
        )
    };
    let mut lines = body
        .split(['\r', '\n'])
        .filter(|line| !line.trim().is_empty());
    let mut canonical: Vec<&str> = Vec::new();
    if !body.contains(['\r', '\n']) {
        canonical.push(body.trim());
    } else if doc {
        canonical.extend(lines.map(star_text));
    } else {
        let opener = body.split(['\r', '\n']).next().unwrap_or("").trim();
        if !opener.is_empty() {
            lines.next();
        }
        let rest: Vec<&str> = lines.collect();
        canonical.push(opener);
        if opener.starts_with('*') || rest.iter().any(|line| line.trim_start().starts_with('*')) {
            canonical.extend(rest.iter().map(|line| star_text(line)));
        } else {
            let indentation = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
            let first = rest.first().copied().unwrap_or("");
            let shared = rest.iter().fold(indentation(first), |shared, line| {
                first
                    .bytes()
                    .zip(line.bytes())
                    .take(shared)
                    .take_while(|(left, right)| left == right)
                    .count()
            });
            canonical.extend(rest.iter().map(|line| &line.trim_end()[shared..]));
        }
    }
    canonical.retain(|line| !line.is_empty());
    canonical.join("\n")
}

/// The tree edits a language's formatter may make, which the structure
/// fingerprint is blind to.
pub struct StructurePolicy<K: 'static> {
    /// Punctuation the formatter may insert or drop.
    pub normalizable_punctuation: &'static [K],
    /// Nodes whose children are order-insensitive (recovery-free children
    /// only).
    pub unordered_nodes: &'static [K],
    /// Nodes whose keyword tokens are order-insensitive.
    pub unordered_keywords: &'static [K],
    /// Child kinds of an `unordered_keywords` node that may cross its other
    /// children but keep their order among themselves.
    pub unordered_keywords_ordered_children: &'static [K],
    /// Child kinds that may reorder among their own positions.
    pub reorderable_children: &'static [K],
    /// Single-child wrappers without delimiters of their own.
    pub elidable_wrappers: &'static [K],
    /// The wrapper of a promoted statement body, transparent only directly
    /// under `brace_promoting_parents`.
    pub promoted_body_wrapper: Option<K>,
    pub brace_promoting_parents: &'static [K],
    /// Nodes that may be dropped.
    pub elidable_nodes: &'static [K],
    /// Tokens the parser may split, counted by character in the token
    /// multiset (a split token's pieces relex as one where they touch).
    pub splittable_tokens: &'static [K],
}

/// Reports where two fingerprints first diverge.
#[must_use]
fn describe_divergence(expected: &str, actual: &str) -> String {
    const WINDOW: usize = 160;
    let prefix = expected
        .bytes()
        .zip(actual.bytes())
        .position(|(left, right)| left != right)
        .unwrap_or_else(|| expected.len().min(actual.len()));
    let window = |text: &str| {
        let mut start = prefix.saturating_sub(WINDOW / 2);
        while !text.is_char_boundary(start.min(text.len())) {
            start -= 1;
        }
        let mut end = (prefix + WINDOW).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        let start = start.min(end);
        format!("…{}…", &text[start..end])
    };
    format!(
        "first divergence at byte {prefix}\nexpected: {}\nactual:   {}",
        window(expected),
        window(actual)
    )
}

/// Work left in a depth-first walk. A close records where this node and
/// the entries for its direct children start in the two output buffers.
enum Step<'a> {
    Visit(SyntaxElement<'a>),
    Close(SyntaxNode<'a>, usize, usize),
}

/// A trivia-insensitive rendering of a tree's kinds, nesting and significant
/// tokens. Each element starts with one space. Even transparent wrappers
/// and reordered subtrees use the same stack, so depth costs no call frames.
fn structure_fingerprint<L: Language>(
    root: SyntaxNode<'_>,
    policy: &StructurePolicy<L::Kind>,
) -> String {
    let mut out = String::new();
    let mut children = Vec::new();
    let mut steps = vec![Step::Visit(SyntaxElement::Node(root))];
    while let Some(step) = steps.pop() {
        match step {
            Step::Visit(element) => {
                let kind = L::from_raw(element.kind());
                let start = out.len();
                match element {
                    SyntaxElement::Node(node) => {
                        if policy.elidable_nodes.contains(&kind) {
                            continue;
                        }
                        write!(out, " ({}", L::kind_name(node.kind())).unwrap();
                        steps.push(Step::Close(node, start, children.len()));
                        steps.extend(node.children().rev().map(Step::Visit));
                    }
                    SyntaxElement::Token(token) => {
                        if !policy.normalizable_punctuation.contains(&kind) {
                            write!(out, " {}={}", L::kind_name(token.kind()), token.text())
                                .unwrap();
                            children.push((element, start));
                        }
                    }
                }
            }
            Step::Close(node, start, base) => {
                let slots = &children[base..];
                let kind = L::from_raw(node.kind());
                let transparent = policy.elidable_wrappers.contains(&kind)
                    || (policy.promoted_body_wrapper == Some(kind)
                        && node.parent().is_some_and(|p| {
                            policy
                                .brace_promoting_parents
                                .contains(&L::from_raw(p.kind()))
                        }));
                if transparent && slots.len() <= 1 {
                    // Remove the wrapper, retaining the child’s leading space.
                    let end = slots.first().map_or(out.len(), |&(_, offset)| offset);
                    out.drain(start..end);
                } else {
                    canonicalize::<L>(&mut out, slots, kind, policy);
                    out.push(')');
                }
                children.truncate(base);
                if out.len() > start {
                    children.push((SyntaxElement::Node(node), start));
                }
            }
        }
    }
    out
}

/// Sort only the children which a normalization can move. Each child
/// occupies one contiguous slice of the fingerprint, including its space.
fn canonicalize<L: Language>(
    out: &mut String,
    slots: &[(SyntaxElement<'_>, usize)],
    kind: L::Kind,
    policy: &StructurePolicy<L::Kind>,
) {
    if slots.len() < 2 {
        return;
    }
    let unordered = policy.unordered_nodes.contains(&kind);
    let keywords = policy.unordered_keywords.contains(&kind);
    let movable = |element: SyntaxElement<'_>| match element {
        SyntaxElement::Node(node) => {
            node.is_recovery_free()
                && (unordered
                    || policy
                        .reorderable_children
                        .contains(&L::from_raw(node.kind())))
        }
        SyntaxElement::Token(_) => unordered,
    };
    if !keywords && !slots.iter().any(|&(element, _)| movable(element)) {
        return;
    }
    let mut parts: Vec<_> = slots
        .iter()
        .enumerate()
        .map(|(i, &(element, start))| {
            let end = slots.get(i + 1).map_or(out.len(), |&(_, pos)| pos);
            (element, &out[start..end])
        })
        .collect();
    if keywords {
        // Sorted keywords, then annotations in source order, then the rest.
        parts.sort_by_key(|&(element, text)| match element {
            SyntaxElement::Token(_) => (0, text),
            SyntaxElement::Node(node)
                if node.is_recovery_free()
                    && policy
                        .unordered_keywords_ordered_children
                        .contains(&L::from_raw(node.kind())) =>
            {
                (1, "")
            }
            SyntaxElement::Node(_) => (2, ""),
        });
    } else {
        let mut sorted: Vec<_> = parts
            .iter()
            .filter_map(|&(e, text)| movable(e).then_some(text))
            .collect();
        sorted.sort_unstable();
        for ((_, part), text) in parts.iter_mut().filter(|(e, _)| movable(*e)).zip(sorted) {
            *part = text;
        }
    }
    let sorted: String = parts.into_iter().map(|(_, text)| text).collect();
    out.truncate(slots[0].1);
    out.push_str(&sorted);
}

/// The entries of `left` that `right` lacks, with the missing counts.
fn multiset_difference(
    left: &BTreeMap<String, usize>,
    right: &BTreeMap<String, usize>,
) -> BTreeMap<String, usize> {
    left.iter()
        .filter_map(|(key, &count)| {
            let missing = count.saturating_sub(right.get(key).copied().unwrap_or(0));
            (missing > 0).then(|| (key.clone(), missing))
        })
        .collect()
}

/// Checks the oracle for `source` at `options`, returning the failed checks
/// as `(check, detail)` pairs. Panics in the formatter propagate.
pub fn check_source<C: CorpusLanguage>(
    language: &C,
    source: &str,
    options: &FormatOptions,
) -> Vec<(&'static str, String)> {
    let mut failures = Vec::new();
    let input = parse_facts(language, source);
    let clean = input.diagnostics.is_empty();
    let formatted = language.format(source, options);
    let output = parse_facts(language, &formatted);
    if clean && !output.diagnostics.is_empty() {
        failures.push((
            "reparse-dirty",
            format!("diagnostics: {:?}\n{formatted}", output.diagnostics),
        ));
    }
    if !clean && diagnostic_codes(&input.diagnostics) != diagnostic_codes(&output.diagnostics) {
        failures.push((
            "diagnostics-changed",
            format!(
                "expected: {:?}\nactual: {:?}",
                diagnostic_codes(&input.diagnostics),
                diagnostic_codes(&output.diagnostics)
            ),
        ));
    }
    if !clean && input.tokens != output.tokens {
        failures.push((
            "tokens-changed",
            format!(
                "expected: {:?}\nactual: {:?}\n{formatted}",
                multiset_difference(&input.tokens, &output.tokens),
                multiset_difference(&output.tokens, &input.tokens)
            ),
        ));
    }
    if clean && input.structure != output.structure {
        failures.push((
            "structure-changed",
            describe_divergence(&input.structure, &output.structure),
        ));
    }
    if input.comments != output.comments {
        failures.push((
            "comments-changed",
            format!(
                "expected: {:?}\nactual: {:?}",
                input.comments, output.comments
            ),
        ));
    }
    // javadoc reads no file with syntax errors.
    if doc_oracle::enabled() && clean {
        doc_oracle::record(&input.docs, &output.docs);
    }
    let repeated = language.format(&formatted, options);
    if repeated != formatted {
        failures.push((
            "not-idempotent",
            format!("--- first\n{formatted}--- second\n{repeated}"),
        ));
    }
    failures
}
