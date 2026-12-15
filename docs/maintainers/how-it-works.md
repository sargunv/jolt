# How Jolt works

This page walks through how Jolt turns Java source into formatted output. For
exact signatures and per-item contracts, build rustdoc with
`cargo doc --workspace --no-deps --document-private-items`.

## Crates

The native CLI (`jolt_cli`) and the dprint WebAssembly plugin
(`jolt_fmt_dprint`) share the same configuration crate (`jolt_config`) and the
same formatter (`jolt_formatter`):

<Diagram name="crates" />

`jolt_syntax` provides the lossless arena tree, cursors, diagnostics, and parser
primitives. `jolt_java_syntax` layers the Java lexer, grammar rules, error
recovery, and schema-generated typed AST wrappers on top of it. `jolt_formatter`
owns comment placement, `@formatter:off` handling, the document IR, the Java
formatting rules, doc-comment reflow, and the printer.

Syntax crates own tree shape and error recovery; the formatter never re-parses
or walks raw token streams to infer grammar rules.

## Pipeline

Formatting a file runs in five linear or explicitly bounded stages:

<Diagram name="pipeline" />

### 1. Lexing and lossless parsing

The lexer scans borrowed slices of the input without cloning text, attaching
whitespace and comments to every token as leading and trailing trivia.

The parser records completed nodes in postorder and packs them into one flat
arena (`SyntaxTree`) where each node kind has a fixed slot layout generated from
the Java schema. `SyntaxNode` and `SyntaxToken` are `Copy` handles carrying a
tree pointer, source reference, and `u32` ID. Moving to a parent, sibling, or
neighboring token is `O(1)`, and cursor equality compares IDs rather than text.

Error recovery stays bounded and lossless. Speculative nesting is capped at
`MAX_DEPTH` using a precomputed table of matching brackets so pathological input
cannot overflow the stack or go quadratic. Any node whose children do not fit
its schema is marked `MALFORMED` and keeps its raw children, while
`HAS_RECOVERY` propagates up to its ancestors. Nothing is dropped or invented,
so `--format-with-errors` can format every clean subtree normally and print
malformed subtrees verbatim.

### 2. Comment placement and ignore ranges

Formatting rules do not read token trivia or decide where comments go. Before
layout starts, one pass walks every comment in the tree and attaches it as
leading (own-line, start-of-line, or inline), trailing (end-of-line or inline),
or dangling (inside an empty body or list).

Generic rules handle most cases, such as keeping comments inside delimiters and
moving `,` or `;` before end-of-line comments. Five Java-specific hooks in
`java::place_comment` (H1 through H5) handle the exceptions:

- H1 moves a non-inline comment between a header and its body `{` (or promoted
  body) to the first line inside the body, except a `/**` comment before a type
  body with members, which stays before `{` so it does not document the first
  member.
- H2 treats `<` and `>` of type parameter and argument lists as brackets while
  leaving comparison operators alone.
- H3 keeps an end-of-line comment before a stray `;` attached to the code before
  the `;`, so removing the semicolon does not drop the comment onto the next
  line.
- H4 keeps an end-of-line comment after a promoted single-statement body inside
  the new braces (`if (a) return; // c`).
- H5 keeps an end-of-line block comment after `(`, `[`, `<`, or an assignment
  operator, or before a declaration header clause, inline with what follows so a
  second pass makes the same decision.

In the same setup step, Jolt records `@formatter:off` and `@formatter:on` ranges
between sibling items of a body or compilation unit.

### 3. Building the layout document

Every rule emits syntax nodes through `Formatter::node` and source tokens
through `Formatter::token`. Those chokepoints automatically attach each item's
leading, dangling, and trailing comments and track emissions. Debug builds
assert that every comment in the tree is emitted once.

Rules append compact 12-byte commands into a flat `Doc` arena with precomputed
flat widths and forced-break flags: borrowed text slices, groups, indentation,
soft and hard lines, `if_break`, line suffixes for end-of-line comments, `hang`,
`hug`, and dual-form `DocComment` nodes.

Two design constraints keep document building safe and predictable:

Left-deep binary chains, `else if` chains, and postfix receiver chains
(`a.b().c()...`) have unbounded depth in Java, so their rules walk the spine in
an explicit loop instead of recursing through `Formatter::node`. That lets a
20,000-element chain format inside a 256 KiB thread stack or a 1 MiB WebAssembly
stack.

Semantic-preserving rewrites apply only to recovery-free nodes and are limited
to a closed list of ten normalizations (N1 through N10):

- N1: import grouping and sorting, respecting comment and error barriers.
- N2: declaration modifier ordering, respecting comment barriers.
- N3: module directive grouping and sorting, and `requires` modifier order.
- N4: adding braces around single-statement control-flow bodies.
- N5: removing redundant semicolons.
- N6: removing redundant parentheses (binary chains, switch guards, single
  untyped lambda parameters) when they carry no comments.
- N7: adding readability parentheses around nested bitwise and shift operands.
- N8: trailing commas on broken array initializers and member-free enums.
- N9: comment margin alignment, trailing-whitespace cleanup, and doc-comment
  reflow.
- N10: `\n` line endings, one trailing newline, and preserving BOM and trailing
  SUB.

### 4. Reflowing doc comments

The `markup` module reads Javadoc (`/** ... */`) with a port of javac's own
doc-comment reader and reads Markdown (`///`) doc comments with `pulldown-cmark`
plus javac's block-tag and first-sentence rules.

Rather than serializing a parsed HTML or Markdown AST back to text, Jolt slices
the original comment into fillable words and verbatim spans (`<pre>`, `<table>`,
`{@code ...}`, fenced code blocks, aligned ASCII diagrams, and so on) and only
reflows collapsible whitespace between fillable words. Anything whose javadoc
reading depends on raw whitespace stays as written.

Whether a doc comment can be reflowed also depends on its final position: a
comment sharing a line with code must stay as written. Instead of guessing
before printing, the formatter stores both the reflowed and as-written forms in
a `DocComment` command, and the printer looks ahead up to `LOOKAHEAD` commands
when it reaches the comment to see whether it starts its output line and ends
with a line break. Because the choice depends only on printed lines, running
Jolt twice always picks the same form.

### 5. Bounded printing

The printer walks the `Doc` arena and writes borrowed slices to a `Sink`. In
write mode the sink fills an output buffer; in `--check` mode it compares chunks
against the original bytes and stops at the first mismatch.

Every group fit check stops at the end of the line or after `FIT_BUDGET`
commands, so layout cost stays linear. Besides ordinary flat-or-broken groups,
the printer supports two bounded layouts:

`hang` lays out values after an operator (`x = value`, `case X -> value;`,
casts) and a single trailing call on a receiver. It runs at most three bounded
checks: flat on one line; flat on the next line indented; broken in place after
the operator when the first line fits and the same outer part would break on the
next line anyway; otherwise broken on the next line.

`hug` handles call arguments whose last argument has a block body (a block
lambda, anonymous class, switch expression, or text block) when earlier
arguments have no forced breaks. One bounded check decides whether the call can
stay open on its line up to the body's opening brace
(`tasks.register(name, task -> {`) instead of breaking every argument onto its
own line.

## Performance notes

Jolt stays fast by keeping text borrowed from the input buffer, packing the
syntax tree and `Doc` commands into flat arenas, skipping comment-table lookups
whenever a token's comment bit is clear, halting `--check` on the first
differing byte, and capping CLI worker threads to the number of input files.
Release builds add profile-guided optimization for the native binary
(`tools/pgo.py`) and `wasm-opt` for the WebAssembly plugin (`tools/wasm.sh`).
