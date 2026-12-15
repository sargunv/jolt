# Testing and verification

Jolt treats correctness as a set of machine-checked invariants rather than a
handful of spot checks.

## Workspace test suite

Run the full test suite with `mise run test` (backed by `cargo-nextest`):

- **Parser & syntax tests** (`jolt_syntax/tests/parser.rs`,
  `jolt_java_syntax/tests/parser_fixtures.rs`, `tests/codegen/`): verify loop
  guards, depth limits, lossless parsing on all fixtures and imported inputs,
  and up-to-date generated schema code.
- **Corpus & recovery snapshots** (`jolt_formatter/tests/corpus.rs`,
  `recovery_snapshots.rs`): snapshot formatted outputs with `insta` and run the
  invariant oracle at widths `40`, `80`, and `120`. Review snapshot diffs with
  `mise run test --update` when intentionally changing output.
- **Upstream fixture oracle** (`jolt_formatter/tests/corpus_fixtures.rs`): runs
  the oracle at width `80` across imported inputs from `google-java-format`,
  `palantir-java-format`, `prettier-java`, and the CommonMark spec.
- **Comment boundary probes** (`jolt_formatter/tests/probes.rs`): injects
  multiple comment shapes at every token boundary of comment/trivia fixtures and
  verifies the oracle holds.
- **Stack-depth tests** (`jolt_formatter/tests/deep.rs`): formats 20,000-long
  `else if`, binary, and receiver chains on a 256 KiB thread and maximum-depth
  nested constructs on a 1 MiB thread (matching the Wasm stack).
- **Style guide verification** (`jolt_formatter/tests/style_guide.rs`): checks
  every `` ```java `` block in [Java style](/guides/style) so documented
  examples can never drift from the formatter.
- **End-to-end CLI & dprint tests** (`jolt_cli/tests/cli.rs`,
  `jolt_fmt_dprint/tests/dprint.rs`): test config resolution, stdin, exit codes,
  and the dprint plugin.

## The invariant oracle

For any input `S` and formatted output `F = format(S)`, the oracle in
`jolt_test_support` verifies:

1. **Reparse validity**: clean inputs reparse with zero diagnostics; dirty
   inputs preserve the same multiset of diagnostic codes.
2. **Structural equivalence**: for clean inputs, the syntax structure of `F`
   matches `S` modulo normalizations **N1–N8** (sorted imports/modifiers/module
   directives, promoted blocks, removed redundant `;`/parentheses, and added
   commas/parentheses).
3. **Comment conservation**: every comment appears the same number of times with
   identical canonical content (and for reflowed doc comments, identical
   non-whitespace characters in order).
4. **Idempotence**: `format(F) == F`.
5. **Token conservation**: for inputs with syntax errors, the multiset of source
   token texts is preserved.

## The JDK doc-comment oracle

Because doc-comment reflow alters whitespace inside `/** ... */` and `///`
comments, `mise run hunt` and `jcheck` verify every changed doc comment with the
real JDK (`tools/doc-oracle/DocOracle.java`, driven by
`jolt_test_support::doc_oracle`).

The tool passes each changed before/after comment pair through `javac`'s
`DocTrees.getDocCommentTree` (and the JDK's Markdown doclet renderer for `///`)
and asserts that the parsed first sentence, body, block tags, verbatim regions,
and any javadoc diagnostics are identical. `mise run test` never launches a JVM;
the doc oracle runs in `mise run hunt` and `jcheck`.

## Corpus fuzzing with `mise run hunt`

`mise run hunt` runs a release-mode sweep across the repository fixtures and all
imported corpora (`tools/import/import.py`: `google-java-format`,
`palantir-java-format`, `prettier-java`, Spring Framework, an OpenJDK slice, and
CommonMark spec examples):

- Formats files at multiple line widths (`40`, `80`, `120`).
- Injects every comment shape in `PROBE_SHAPES` (inline, end-of-line, own-line,
  `/** ... */`, `///`) at token boundaries.
- Deletes every individual token in small files to stress error recovery.
- Mutates doc comments (`docedit<n>`) with Javadoc and Markdown fragments to
  uncover parser/renderer edge cases.
- Checks every variant against the invariant oracle and the JDK doc oracle.

Reports land in `target/hunt/`. `KNOWN_OPEN` must stay empty, and
`.github/workflows/hunt.yml` runs the sweep nightly on `main`.

To reproduce a single failure from a hunt report, run `jcheck` with the reported
variant selector:

```sh
cargo run --release -p jolt_formatter --example jcheck -- path/to/File.java:ownline12
cargo run --release -p jolt_formatter --example jcheck -- path/to/File.java:docedit42@40
cargo run --release -p jolt_formatter --example jcheck -- path/to/File.java:delete7
```

## Reviewing output diffs

Before changing formatting output, compare your build against `origin/main`
across the full imported corpus:

```sh
tools/baseline.sh build
cargo build --release -p jolt_cli
tools/baseline.sh compare target/release/jolt
```

`tools/baseline.sh compare` counts how many files differ per corpus. Inspect
individual file diffs with `mise run jref`:

```sh
mise run jref -- --input tools/import/.imports/.baseline/input/spring-framework \
  --expected tools/import/.imports/.baseline/output/spring-framework
```
