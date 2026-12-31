# Testing and verification

## Workspace tests

Run `mise run test` for the Blood workspace tests and plugin integration suite.

- `src/syntax/` checks parser loop guards, lookahead, depth limits, lossless
  parsing across fixtures and imported inputs, and the trees and diagnostics in
  `tests/syntax/`.
- `src/verify/corpus_tests.blood` checks the output in `tests/format/` and runs
  the invariant oracle at widths 40, 80, and 120. Recovery fixtures and imported
  inputs from google-java-format, palantir-java-format, prettier-java, and the
  CommonMark spec run at width 80.
- `src/verify/probe_tests.blood` injects comment shapes at every token boundary
  of the comment and trivia fixtures and checks the oracle.
- `src/verify/deep_tests.blood` formats 20,000-element `else if`, binary, and
  receiver chains and nested constructs beyond the parser depth limit.
  `cost_tests.blood` exercises the scan budgets for HTML, Markdown, and Javadoc.
- `src/verify/style_tests.blood` checks the Java examples in
  [Java style](/guides/style).
- `cli/cli_tests.blood` checks stdin, file writes, configuration, and exit codes
  against `tests/cli/`. `scripts/test-plugin.mjs` loads the built Wasm plugin in
  dprint and in the JavaScript host used by the playground.

Run `mise run test --update` when an output change is intentional. Review the
snapshot diffs and the list of inputs in `tests/fixtures.txt`.

## Java compiler

Run the compiler and class path tests with the pinned JDK. The integration tests
compile Java fixtures, compare the complete set of class files with javac and
run programs with JVM verification and assertions enabled.

```sh
mise exec -- blood test classpath --timeout 120
mise exec -- blood test compiler --timeout 120
```

The [compiler tools](https://github.com/sargunv/jolt/tree/main/tools/compiler)
also compare generated programs, library builds and selected OpenJDK tests.
Exact parity checks diagnostics and class bytes. The semantic oracle checks
acceptance, class structure and program behavior. A match on one measure does
not imply a match on the other.

## The invariant oracle

For an input `S` and output `F = format(S)`, the oracle in
`src/verify/oracle.blood` checks five properties:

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

Full and single-file `mise run hunt` runs also verify every changed doc comment
against the real JDK using `tools/doc-oracle/DocOracle.java` (driven by
`src/verify/jdk.blood`).

Each changed before-and-after doc comment pair is parsed by javac's
`DocTrees.getDocCommentTree` and, for `///` comments, rendered through the JDK's
Markdown doclet. The oracle asserts that the first sentence, full body, block
tags, verbatim regions, and javadoc diagnostics match. `mise run test` never
starts a JVM; the doc oracle runs during `mise run hunt`.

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

To replay a single failure from a hunt report, pass the reported file and
variant to the same task.

```sh
mise run hunt path/to/File.java:ownline12
mise run hunt path/to/File.java:docedit42@40
mise run hunt path/to/File.java:delete7
```

## Checking output diffs

Before changing formatter output, build a baseline from `origin/main` and
compare your build across the imported corpora:

```sh
mise exec -- tools/baseline.sh build
mise run build:jolt --mode release
tools/baseline.sh compare target/release/jolt
```

`tools/baseline.sh compare` counts differing files per corpus. Inspect
individual mismatches with `jref`:

```sh
mise run jref --input tools/import/.imports/.baseline/input/spring-framework \
  --expected tools/import/.imports/.baseline/output/spring-framework
```

`jref` writes a summary to `target/jref/summary.txt` and mismatched outputs to
`target/jref/jref-diffs/`. Each comparison replaces the generated directory. Use
`--out DIR` to choose a different report location.
