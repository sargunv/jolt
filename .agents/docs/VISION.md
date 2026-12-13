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

Jolt aims to be a faithful, fast native Rust port of OpenJDK 25 javac. The
[implementation reference](../../licenses/openjdk/README.md) is the source of
the exact pinned JDK build. The compiler shares the parser with the formatter
and reads platform classes and dependencies directly. Compilation must work
without starting a JVM or delegating to another compiler.

1. **Measure exact output.** The [oracle](../../tools/compiler/README.md) first
   checks javac against itself. Match output paths and every class file byte,
   including instruction choices, pool order and debugging information. Compare
   errors, warnings and partial output on invalid programs. Keep every
   difference visible in the [parity ledger](../../tools/compiler/PARITY.md).
   Record conflicts with the Java specifications separately.
2. **Port one compiler responsibility at a time.** Follow the
   [method body migration plan](COMPILER.md). Separate attribution and flow from
   lowering and generation. Share declarations, types and bindings across
   phases. Resolve conversions, captures and effects before emission. Remove the
   competing implementation as each responsibility moves. The
   [compiler design](../../docs/internals/compiler.md) describes the current
   implementation and its limits.
3. **Check behavior independently.** Verify and execute programs on the JVM.
   Exercise binary replacement and all four compiler pairings for libraries and
   clients. Expand coverage across generated inputs, OpenJDK tests, modules and
   real projects. Report selection, exclusions and regressions.
4. **Measure speed on equivalent work.** Compare fresh command invocations and
   warm APIs with identical inputs and clean output directories. Profile before
   optimizing. Preserve deterministic results and isolation between builds.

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
