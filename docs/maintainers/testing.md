# Testing and verification

## Workspace tests

Run `mise run test` to run the workspace test suite through cargo-nextest:

- `jolt_syntax/tests/parser.rs`, `jolt_java_syntax/tests/parser_fixtures.rs`,
  and `jolt_java_syntax/tests/codegen/` check parser loop guards, depth limits,
  lossless parsing across fixtures and imported inputs, and generated schema
  code.
- `jolt_formatter/tests/corpus.rs` and `recovery_snapshots.rs` snapshot
  formatted output with insta and check the invariant oracle at line widths 40,
  80, and 120. Run `mise run test --update` when an output change is
  intentional.
- `jolt_formatter/tests/corpus_fixtures.rs` runs the oracle at width 80 across
  imported inputs from google-java-format, palantir-java-format, prettier-java,
  and the CommonMark spec.
- `jolt_formatter/tests/probes.rs` injects comment shapes at every token
  boundary of the comment and trivia fixtures and checks the oracle.
- `jolt_formatter/tests/deep.rs` formats 20,000-element `else if`, binary, and
  receiver chains on a 256 KiB thread, and maximum-depth nested constructs on a
  1 MiB thread matching the WebAssembly stack.
- `jolt_formatter/tests/style_guide.rs` checks every Java code block in
  [Java style](/guides/style) so documented examples cannot drift from the
  formatter.
- `jolt_cli/tests/cli.rs` and `jolt_fmt_dprint/tests/dprint.rs` test config
  resolution, stdin, exit codes, and the dprint plugin end to end.

## The invariant oracle

For an input `S` and output `F = format(S)`, the oracle in `jolt_test_support`
checks five properties:

1. Reparse validity: clean inputs reparse with zero diagnostics; inputs with
   syntax errors keep the same multiset of diagnostic codes.
2. Structural equivalence: for clean inputs, the syntax structure of `F` matches
   `S` modulo normalizations N1 through N8.
3. Comment conservation: every comment appears the same number of times with the
   same canonical content (and for reflowed doc comments, the same
   non-whitespace characters in order).
4. Idempotence: `format(F) == F`.
5. Token conservation: for inputs with syntax errors, the multiset of token
   texts is preserved.

## The JDK doc-comment oracle

`mise run hunt` and `jcheck` also verify every changed doc comment against the
real JDK using `tools/doc-oracle/DocOracle.java` (driven by
`jolt_test_support::doc_oracle`).

Each changed before-and-after doc comment pair is parsed by javac's
`DocTrees.getDocCommentTree` and, for `///` comments, rendered through the JDK's
Markdown doclet. The oracle asserts that the first sentence, full body, block
tags, verbatim regions, and javadoc diagnostics match. `mise run test` never
starts a JVM; the doc oracle runs during `mise run hunt` and `jcheck`.

## Corpus sweep with hunt

`mise run hunt` runs a release-mode sweep across the repository fixtures and the
imported corpora fetched by `tools/import/import.py` (google-java-format,
palantir-java-format, prettier-java, Spring Framework, an OpenJDK slice, and
CommonMark spec examples).

The sweep formats files at widths 40, 80, and 120, injects every comment shape
in `PROBE_SHAPES` at token boundaries, deletes single tokens in small files to
stress recovery, mutates doc comments (`docedit<n>`) with Javadoc and Markdown
fragments, and checks every variant with both the invariant oracle and the JDK
doc oracle.

Reports land in `target/hunt/`. `KNOWN_OPEN` must remain empty, and
`.github/workflows/hunt.yml` runs the sweep nightly on `main`.

To replay a single failure from a hunt report, run `jcheck` with the reported
variant:

```sh
cargo run --release -p jolt_formatter --example jcheck -- path/to/File.java:ownline12
cargo run --release -p jolt_formatter --example jcheck -- path/to/File.java:docedit42@40
cargo run --release -p jolt_formatter --example jcheck -- path/to/File.java:delete7
```

## Checking output diffs

Before changing formatter output, build a baseline from `origin/main` and
compare your build across the imported corpora:

```sh
tools/baseline.sh build
cargo build --release -p jolt_cli
tools/baseline.sh compare target/release/jolt
```

`tools/baseline.sh compare` counts differing files per corpus. Inspect
individual mismatches with `jref`:

```sh
mise run jref -- --input tools/import/.imports/.baseline/input/spring-framework \
  --expected tools/import/.imports/.baseline/output/spring-framework
```
