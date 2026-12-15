# Development setup

Install [mise](https://mise.jdx.dev) and run `mise install` from the repository
root. `mise.toml` pins the whole toolchain: Rust (with the
`wasm32-unknown-unknown` target, `llvm-tools`, `rustfmt`, and `clippy`), Java 25
for the Javadoc oracle, Node and pnpm, hk, dprint, binaryen, cargo-nextest,
cargo-dist, hyperfine, and google-java-format. Installing also sets up the hk
Git hooks.

To run the Playwright site tests locally, install Chromium once:

```sh
mise exec -- pnpm exec playwright-core install chromium --no-shell
```

## Repository layout

The workspace crates live under `crates/`:

- `jolt_syntax` holds the language-agnostic flat arena tree, cursors, and parser
  primitives.
- `jolt_java_syntax` implements the Java lexer, schema codegen, parser rules,
  and typed AST wrappers.
- `jolt_formatter` owns the document IR, bounded printer, comment placement,
  Java rules, and doc-comment markup reader.
- `jolt_config` defines the formatting options shared by the CLI and plugin.
- `jolt_cli` builds the standalone `jolt` binary (CLI flags, config discovery,
  directory walking).
- `jolt_fmt_dprint` builds the dprint WebAssembly plugin, which also powers the
  browser playground.
- `jolt_test_support` provides the invariant oracle, the JDK doc-comment oracle,
  and the corpus sweep harness.

Outside `crates/`, `fixtures/java/` holds parser, recovery, trivia, and style
fixtures; `tools/` holds the corpus importer, baseline diffing script, PGO
driver, Wasm build script, benchmark runner, and `DocOracle.java`; `docs/` holds
the VitePress site and documentation; and `scripts/` generates the CLI reference
and JSON schemas and runs the Playwright suite.

## Common commands

Run `mise tasks ls --all` to see every task. The ones you will use most often:

```sh
mise run test                  # run workspace tests via cargo-nextest
mise run test --update         # update insta snapshots
mise run check                 # run clippy, rustdoc, dprint, machete, wasm check
mise run fix                   # run checks and auto-fixers through hk
mise run jolt fmt --check .    # run the local CLI
mise run dprint-with-jolt fmt  # run dprint with the local debug Wasm plugin
```

Release builds use profile-guided optimization for the CLI and `wasm-opt` plus a
smoke test for the dprint plugin:

```sh
mise run build:jolt --mode release
mise run build:dprint-plugin --mode release
```

To check what google-java-format does on a file, run the pinned version through
mise:

```sh
mise x aqua:google/google-java-format -- google-java-format path/to/File.java
```

## Docs and playground

Start the local VitePress dev server with `mise run docs:dev`. That task builds
the debug Wasm plugin, regenerates `docs/reference/cli.md` and the JSON schemas,
and copies the plugin for the web worker.

To test the production build against the GitHub Pages base path (including
`vue-tsc` and the Chromium test suite):

```sh
VITEPRESS_BASE=/jolt/ mise run docs:test
```

## Benchmarks

<Benchmark />

`mise run bench:engine` measures warm single-threaded latency and heap
allocations on Spring Framework in memory. It repeats both runs with doc
comments downgraded to ordinary comments so you can see the cost of doc-comment
handling.

`mise run bench` times end-to-end CLI and dprint runs on Spring Framework using
the release builds. Pass `--compare` on a quiet machine to also time
google-java-format and prettier-java and write `docs/bench.json`.

## Cutting a release

Releases use CalVer tags (`0.YYYYMMDD.n`) and bump versions in
`crates/jolt_cli/Cargo.toml`, `crates/jolt_fmt_dprint/Cargo.toml`,
`dist/jolt/dist.toml`, and `Cargo.lock`.

Because `main` is protected by a branch ruleset, land the version bump commit
(`chore: release jolt 0.YYYYMMDD.n`) through a pull request, then tag the merge
commit and push the tag:

```sh
git tag -m "jolt 0.YYYYMMDD.n" 0.YYYYMMDD.n
git push origin 0.YYYYMMDD.n
```

Pushing the tag triggers `.github/workflows/release.yml`, which builds release
archives with cargo-dist, builds the optimized Wasm plugin and JSON schemas,
signs the artifacts with GitHub attestations, and publishes the GitHub Release.
