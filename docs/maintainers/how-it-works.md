# How Jolt works

## Packages

The native CLI (`jolt_cli`) and dprint WebAssembly plugin (`jolt_plugin`) use
the same Blood package for parsing, configuration, and formatting.

<Diagram name="packages" />

The `jolt` package lives under `src/`. The syntax layer owns the tree shape,
slot names, token ownership, and error recovery. Formatting rules use the tree's
named fields and ordered lists. The front ends supply resolved options and a
callback that receives each chunk of output. To inspect signatures, run
`mise exec -- blood map --sig src/format/formatter.blood`.

## Java compiler

Only the native CLI depends on `jolt_compiler`. The compiler reads the same
syntax tree as the formatter. Its `tree/` layer translates named fields into
compiler nodes and keeps source locations for diagnostics and line numbers. The
formatter and the WebAssembly plugin have no dependency on compilation or class
path lookup.

`compiler/driver.blood` enters source declarations and resolves the type
hierarchy before checking method bodies. The `classpath` package reads binary
declarations on demand. The driver queues top-level classes with their nested
classes. Completing an import or resolving a superclass can require an earlier
visit to a different source file.

In `compiler/comp/`, attribution resolves names, selects overloads and assigns
types to expressions. A nested invocation can keep inference variables open
until its enclosing call supplies a target type. Flow analysis checks
assignment, checked exceptions and captured variables. Lowering turns language
constructs into operations the JVM supports, such as synthetic methods for
lambda bodies and bridges for generic overrides.

`compiler/jvm/` generates instructions, stack map frames and exception tables,
then writes the class file and its constant pool. The CLI writes the resulting
files and reports diagnostics. See
[compiler verification](/maintainers/testing#java-compiler) for the different
levels of comparison with javac.

## Pipeline

Formatting a file runs in five linear or explicitly bounded stages:

<Diagram name="pipeline" />

### 1. Lexing and lossless parsing

The lexer records token and trivia ranges. The parser reads Java Unicode escapes
in their translated form. A map of replacements lets it return the ranges in the
original source, so formatting can borrow the exact spelling. Input without
escapes needs just the source buffer.

The parser records completed nodes in postorder. The builder reduces these
records into a flat `Tree` of nodes, slots, tokens, and trivia. A slot holds a
node or token ID or marks a gap. The schema in `src/syntax/schema.blood` names
the fields of each fixed shape and defines the items and separators a list
accepts. Parent and child indices let rules navigate the tree without allocating
a wrapper per node.

A table built once per file gives the end of each bracketed group, annotation
run, modifier run, header, and statement. Speculative scans consult this table.
Recursive grammar rules stop at `MAX_DEPTH`. A stalled loop consumes a token
into a bogus node so parsing can continue.

A node whose children do not fit its schema keeps its original children and gets
a `malformed` flag. The builder wraps unexpected list items in bogus nodes. A
separate `recovery` flag propagates missing or malformed syntax to ancestors.
With `--format-with-errors`, Jolt can print malformed subtrees verbatim and
format the surrounding structure using the available children.

### 2. Comment placement and ignore ranges

Formatting rules do not read token trivia or decide where comments go. Before
layout starts, one pass walks every comment in the tree and attaches it as
leading (own-line, start-of-line, or inline), trailing (end-of-line or inline),
or dangling (inside an empty body or list).

Generic rules handle most cases, such as keeping comments inside delimiters and
moving `,` or `;` before end-of-line comments. Five Java-specific hooks in
`src/format/java.blood` (H1 through H5) handle the exceptions:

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

Every rule emits syntax nodes through `Formatter.node` and source tokens through
`Formatter.token`. Those chokepoints automatically attach each item's leading,
dangling, and trailing comments and track emissions. Debug builds assert that
every comment in the tree is emitted once.

Rules append layout commands into a flat `Doc` arena with precomputed flat
widths and forced-break flags: borrowed text slices, groups, indentation, soft
and hard lines, `if_break`, line suffixes for end-of-line comments, `hang`,
`hug`, and dual-form `DocComment` nodes.

Two design constraints keep document building safe and predictable:

Left-deep binary chains, `else if` chains, and postfix receiver chains
(`a.b().c()...`) have unbounded depth in Java, so their rules walk the spine in
an explicit loop instead of recursing through `Formatter.node`. That lets a
20,000-element chain format with bounded stack use in both native and
WebAssembly builds.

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
doc-comment reader and reads Markdown (`///`) doc comments with Blood’s `md`
package plus javac's block-tag and first-sentence rules.

Jolt slices the original comment into fillable words and verbatim spans
(`<pre>`, `<table>`, `{@code ...}`, fenced code blocks, aligned ASCII diagrams,
and so on) and only reflows collapsible whitespace between fillable words.
Anything whose javadoc reading depends on raw whitespace stays as written.

Whether a doc comment can be reflowed also depends on its final position: a
comment sharing a line with code must stay as written. Instead of guessing
before printing, the formatter stores both the reflowed and as-written forms in
a `DocComment` command, and the printer looks ahead up to 256 commands when it
reaches the comment to see whether it starts its output line and ends with a
line break. Because the choice depends only on printed lines, running Jolt twice
always picks the same form.

### 5. Bounded printing

The printer walks the `Doc` arena and passes borrowed slices to a callback. In
write mode the callback fills an output buffer. In `--check` mode it compares
chunks against the original bytes and stops at the first mismatch.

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
syntax tree and `Doc` commands into flat arenas, checking for attached comments
before looking up their positions, halting `--check` on the first differing
byte, and limiting parallel work to the number of files. Release builds add
profile-guided optimization for the native binary (`tools/pgo.py`) and
`wasm-opt` for the WebAssembly plugin (`tools/wasm.sh`).
