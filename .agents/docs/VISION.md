# Jolt Vision

## Java formatter

Jolt is a fast, opinionated Java formatter, shipped as a static native CLI and
as a dprint WebAssembly plugin built from the same code.

What it promises:

- **Fast enough to run on every save and commit**, even on large codebases. The
  CLI needs no JVM, and every phase is linear or explicitly bounded.
- **Never loses or moves code.** Every token and comment of the input is in the
  output, and formatting the output again changes nothing. Files with syntax
  errors are refused by default rather than guessed at.
- **One style, few options.** Line width, indent width, and tabs or spaces. No
  compatibility modes, no per-construct knobs. The style is written down in
  [Java style](../../docs/guides/style.md).
- **Layout only.** The formatter may sort imports and normalize a closed list of
  punctuation (see [the formatter design](../../docs/internals/formatter.md)),
  but it never renames, removes unused imports, or refactors.

How it is built: a lossless syntax tree that borrows the source, comments placed
once before layout, and a Wadler/Prettier-style document printer. The syntax
crate supplies the tree and parser primitives. Java layout, markup and printing
are private modules of the same formatter.

## Experimental Java compiler

The goal is a fast native Java 25 compiler in Rust that emits ordinary JVM class
files. The compiler shares the Java parser with the formatter. It reads the JDK
and dependencies directly. The
[compiler design](../../docs/internals/compiler.md) lists supported features and
limitations.

The [differential harness](../../tools/compiler/README.md) uses javac as the
reference and the JVM as the verifier. Preserve negative programs as well as
positive ones. Exercise binary compatibility by compiling a client and its
library separately with each compiler. Measure both fresh command invocations
and warm APIs on identical inputs, with fresh output directories.

These priorities guide the work toward broader use.

1. Guard against false acceptances, verification failures and API mismatches in
   the [OpenJDK sweep](../../tools/compiler/langtools.md). Compare each file
   against a previous run. Minimize disagreements on local classes, generic
   inference, definite assignment and diagnostics into regression tests.
2. Compile larger dependency-backed libraries and run clients against them.
   Exercise module boundaries and services. Track the full input set and explain
   any exclusions.
3. Profile successful clean builds and common edits separately. Protect
   deterministic output, source order for errors and isolation between builds
   when adding parallelism or reuse.

## Other directions

- **More JVM languages.** Kotlin, and perhaps Scala, as formatters sharing the
  syntax primitives and each with its own written style.
- **Source tools beyond formatting.** A linter, and import cleanup that needs
  more semantic knowledge than sorting does.
- **Project tooling.** Explaining, locking, and eventually building JVM projects
  from a small manifest, alongside Gradle and Maven rather than instead of them
  at first.

Each would keep the formatter's principles: a small product surface, boring
defaults, and machinery that users can see and reason about.
