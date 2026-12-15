# How Jolt works

This page is a high-level narration of how Jolt parses, lays out, and prints
Java source code. For per-item signatures and invariants, build rustdoc with
`cargo doc --workspace --no-deps --document-private-items`.

## Crates and boundaries

Both user-facing distributions—the native `jolt` CLI (`jolt_cli`) and the dprint
WebAssembly plugin (`jolt_fmt_dprint`)—share the same configuration schema
(`jolt_config`) and formatter engine (`jolt_formatter`):

```text
jolt_cli ───────┬─▶ jolt_config ─┐
jolt_fmt_dprint ┘                ▼
                          jolt_formatter ─▶ jolt_java_syntax ─▶ jolt_syntax
                                 └───────────────────────────────────▲
```

Each crate has one job:

- **`jolt_syntax`** provides the language-agnostic lossless syntax tree (stored
  in a flat arena), lightweight `Copy` cursors, diagnostics, and parser
  primitives.
- **`jolt_java_syntax`** implements the Java lexer, grammar rules, error
  recovery, and schema-generated typed AST wrappers.
- **`jolt_formatter`** owns comment placement, `@formatter:off` handling, the
  layout Document IR, the Java formatting rules, Javadoc/Markdown doc-comment
  reflow, and the bounded printer.

Layout decisions never leak into the parser, and the formatter never re-parses
or inspects raw token streams to rediscover syntax.

## The formatting pipeline

Formatting a file runs in five linear (or explicitly bounded) stages:

```text
source ──lex──▶ tokens+trivia ──parse──▶ completed nodes ──build──▶ SyntaxTree
                                                                        │
                                               comment placement pass ◀─┤
                                               formatter-ignore scan  ◀─┘
                                                                        │
                             Formatter::node (chokepoint) ──rules──▶ Doc arena
                                                                        │
                                                     printer ──chunks──▶ Sink
```

### 1. Lexing and lossless parsing

The lexer scans borrowed `&str` slices without copying text, attaching
whitespace and comments as leading and trailing trivia on every token.

The parser consumes tokens and records completed nodes in postorder, then builds
a single flat arena `SyntaxTree` where every node has a fixed slot layout
generated from the Java schema. `SyntaxNode` and `SyntaxToken` are cheap `Copy`
handles `(tree_ptr, source, u32)`—so navigating parents, siblings, and adjacent
tokens is `O(1)`, and hashing or comparing cursors compares IDs rather than
source text.

Error recovery is lossless and explicit:

- Deep speculative nesting is capped at `MAX_DEPTH` using a precomputed bracket
  table so pathological input cannot blow the stack or go quadratic.
- Any node whose children do not match its schema is flagged `MALFORMED` and
  retains its raw children; `HAS_RECOVERY` propagates to ancestors.
- Unparseable regions stay in the tree so `--format-with-errors` can format
  clean parts normally and print malformed subtrees byte for byte without
  dropping or inventing tokens.

### 2. Comment placement and ignore ranges

Formatting rules never inspect token trivia directly and never decide ad hoc how
a comment should print. Before layout begins, a single pre-layout pass walks all
comments and classifies each one relative to its surrounding syntax:

- **Leading** (own-line, start-of-line, or inline before a node/token)
- **Trailing** (end-of-line or inline after a node/token)
- **Dangling** (inside an empty body or list)

Generic placement rules cover most cases (keeping comments inside delimiters,
moving `,` and `;` before end-of-line comments). Five Java-specific hooks
(`java::place_comment`, **H1–H5**) handle the remaining cases:

- **H1**: moves non-inline comments between a header and its body `{` (or
  promoted body) to the first line inside the body (except a `/**` comment
  before a type body with members, which stays before `{`).
- **H2**: treats `<`/`>` of type parameter and argument lists as brackets while
  leaving comparison operators alone.
- **H3**: keeps end-of-line comments before a stray `;` attached to the code
  before the `;` so removing the semicolon does not drop the comment onto a new
  line.
- **H4**: keeps end-of-line comments after a single-statement body inside the
  braces added by brace promotion (`if (a) return; // c`).
- **H5**: keeps end-of-line block comments after `(`, `[`, `<`, assignment
  operators, or before header clauses inline with what follows so a second pass
  makes the same decision.

At the same time, Jolt records `@formatter:off` / `@formatter:on` ranges between
sibling items of a body or top-level compilation unit.

### 3. Building the layout document

Each Java syntax node is formatted through a single chokepoint
(`Formatter::node` and `Formatter::token`), which automatically emits its
attached leading, dangling, and trailing comments and records every comment and
token emission. Debug builds assert that every comment in the tree is emitted
exactly once.

Rules append compact 12-byte commands into a flat `Doc` arena with precomputed
flat widths and forced-break flags: text slices borrowed from source, groups,
indentation, soft/hard lines, `if_break`, line suffixes (for end-of-line
comments), `hang`, `hug`, and dual-form `DocComment` nodes.

Two structural safeguards keep document construction predictable:

- **Deep spines**: left-deep binary chains, `else if` chains, and postfix
  receiver chains (`a.b().c()...`) can be arbitrarily deep in Java. Their rules
  walk the spine iteratively instead of recursing through `Formatter::node`, so
  20,000-element chains format cleanly even inside a 256 KiB native stack or 1
  MiB WebAssembly stack.
- **Closed normalizations (N1–N10)**: Jolt applies semantic-preserving edits
  only on recovery-free nodes, restricted to ten explicit rules:
  - **N1**: import grouping and sorting (respecting comment and error barriers)
  - **N2**: declaration modifier ordering (respecting comment barriers)
  - **N3**: module directive grouping/sorting and `requires` modifier order
  - **N4**: brace promotion on single-statement control-flow bodies
  - **N5**: redundant `;` removal
  - **N6**: redundant parenthesis removal (binary chains, switch guards, single
    untyped lambda parameters—only when comment-free)
  - **N7**: readability parentheses around nested bitwise/shift binary operands
  - **N8**: trailing commas on broken array initializers and member-free enums
  - **N9**: comment margin/trailing-whitespace cleanup and doc-comment reflow
  - **N10**: `\n` line endings, single trailing newline, BOM and trailing SUB

### 4. Reflowing doc comments

The `markup` module parses Javadoc (`/** ... */`) using a port of `javac`'s own
doc-comment reader and parses Markdown (`///`) doc comments using
`pulldown-cmark` layered with `javac`'s block-tag and first-sentence rules.

Rather than rewriting HTML or Markdown ASTs back to text, Jolt slices the
original comment into fillable words and verbatim spans (`<pre>`, `<table>`,
`{@code ...}`, fenced code blocks, aligned plain-text diagrams, etc.) and only
reflows collapsible whitespace between fillable words. Anything whose `javadoc`
reading could change stays verbatim.

Whether a doc comment is safe to reflow also depends on its final output
position: a comment sharing a line with code must stay as written. Instead of
guessing before layout, the formatter builds both the reflowed and as-written
forms in a `DocComment` command, and the printer uses a bounded lookahead
(`LOOKAHEAD` commands) at print time to check whether the comment starts its
line and ends with a line break. Because the choice depends only on the printed
lines, formatting twice always picks the same form.

### 5. Bounded linear printing

The printer walks the `Doc` arena and writes borrowed chunks directly into a
`Sink`:

- In write mode, the sink appends to an output buffer.
- In `--check` mode, the sink compares chunks against the original file bytes
  and halts immediately at the first difference (`ControlFlow::Break`).

To prevent pathological layout backtracking, every group fit check is bounded by
`FIT_BUDGET` commands and stops at the end of the current line. Beyond plain
flat-or-broken groups, Jolt uses two bounded constructs to produce natural Java
layouts:

- **Hang** (`x = value`, `case X -> value;`, casts, and single trailing member
  calls): tries at most three bounded checks—(1) flat on one line, (2) flat on
  the next line indented, (3) broken in place after the operator if the first
  line fits and the same part would break on the next line anyway, or else (4)
  broken on the next line.
- **Hug** (`tasks.register(name, task -> { ... });`): when a call's last
  argument has a block body (block lambda, anonymous class, switch expression,
  or text block) and earlier arguments have no forced breaks, one bounded check
  decides whether the call can stay open on its line up to the body's opening
  brace instead of breaking every argument onto its own line.

## What keeps Jolt fast

- **Zero-copy text**: source tokens, comments, and printed chunks stay borrowed
  slices of the input buffer.
- **Flat arenas & compact nodes**: single-arena `SyntaxTree` and 12-byte `Doc`
  commands keep cache locality high and allocations low.
- **Bitset-gated comment lookup**: tokens without comments skip comment-table
  lookups entirely.
- **No wasted CLI work**: `--check` halts on the first differing byte, and the
  worker pool caps threads to the number of input files so formatting one file
  never spins up idle workers.
- **Optimized builds**: release CLI binaries use profile-guided optimization
  (`tools/pgo.py`), and the dprint plugin runs through `wasm-opt`
  (`tools/wasm.sh`).
