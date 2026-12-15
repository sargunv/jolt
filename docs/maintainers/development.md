# Development setup

This section is for contributors and maintainers working on Jolt itself.

## Prerequisites

Install [mise](https://mise.jdx.dev) and run:

```sh
mise install
```

`mise.toml` pins the entire toolchain (Rust with `wasm32-unknown-unknown`,
`llvm-tools`, `rustfmt`, and `clippy`; Java 25 for the Javadoc oracle; Node and
pnpm; `hk`, `dprint`, `binaryen`, `cargo-nextest`, `cargo-dist`, `hyperfine`,
and `google-java-format`) and installs the `hk` Git hooks automatically.

To run the Playwright docs tests locally, install Chromium once:

```sh
mise exec -- pnpm exec playwright-core install chromium --no-shell
```

## Repository layout

```text
crates/
  jolt_syntax/        # Language-agnostic flat arena tree, cursors, parser primitives
  jolt_java_syntax/   # Java lexer, schema codegen, parser rules, typed AST wrappers
  jolt_formatter/     # Document IR, bounded printer, comment placement, Java rules, doc markup
  jolt_config/        # Shared formatting options (line width, indent width, tabs)
  jolt_cli/           # Native `jolt` binary (CLI, config discovery, directory walk)
  jolt_fmt_dprint/    # dprint WebAssembly plugin (also powers the web playground)
  jolt_test_support/  # Invariant oracle, JDK doc-comment oracle, corpus sweep harness
fixtures/java/        # Parser, recovery, trivia, and style fixtures
tools/                # Corpus importer, baseline diffing, PGO, wasm-opt, benchmarks, DocOracle
docs/                 # VitePress site, Wasm playground, user and maintainer docs
scripts/              # Docs generation (CLI reference, schemas), Wasm copy, Playwright suite
```

## Everyday commands

| Task                                                  | Command                                                           |
| ----------------------------------------------------- | ----------------------------------------------------------------- |
| Run all workspace tests                               | `mise run test`                                                   |
| Update `insta` snapshots                              | `mise run test --update`                                          |
| Run all checks (lint, format, rustdoc, Wasm)          | `mise run check`                                                  |
| Run checks and auto-fixers                            | `mise run fix`                                                    |
| Run the local CLI                                     | `mise run jolt fmt --check .`                                     |
| Run dprint with the local debug Wasm plugin           | `mise run dprint-with-jolt fmt`                                   |
| Build release CLI (profile-guided)                    | `mise run build:jolt --mode release`                              |
| Build release dprint plugin (`wasm-opt` + smoke test) | `mise run build:dprint-plugin --mode release`                     |
| Reference `google-java-format`                        | `mise x aqua:google/google-java-format -- google-java-format ...` |

Run `mise tasks ls --all` for the complete task list.

## Docs and playground

Start the local VitePress dev server (automatically builds the debug Wasm
plugin, regenerates the CLI reference and JSON schemas, and copies the plugin
for the worker):

```sh
mise run docs:dev
```

Build the production site, type-check Vue/TypeScript, and run the end-to-end
Playwright suite against the GitHub Pages base path:

```sh
VITEPRESS_BASE=/jolt/ mise run docs:test
```

## Benchmarks

<Benchmark />

Two benchmark tasks cover engine internals and end-to-end CLI throughput on
Spring Framework:

- **`mise run bench:engine`**: measures warm single-threaded in-memory
  formatting latency and heap allocations separately, repeating both with doc
  comments downgraded to ordinary comments in memory to isolate doc-comment
  cost.
- **`mise run bench`** (`--compare` to also time `google-java-format` and
  `prettier-java` and update `docs/bench.json`): times full end-to-end writes
  and checks using the PGO release binary and optimized Wasm plugin on a quiet
  machine.

## Cutting a release

Jolt uses CalVer tags (`0.YYYYMMDD.n`). Cutting a release bumps versions in
`crates/jolt_cli/Cargo.toml`, `crates/jolt_fmt_dprint/Cargo.toml`,
`dist/jolt/dist.toml`, and `Cargo.lock`:

1. Open a PR with the version bump commit (`chore: release jolt 0.YYYYMMDD.n`)
   because `main`'s branch ruleset blocks direct pushes without a bypass.
2. Once merged, tag the merge commit with
   `git tag -m "jolt 0.YYYYMMDD.n" 0.YYYYMMDD.n` and push the tag.

Pushing the tag triggers `.github/workflows/release.yml`, which builds release
archives with `cargo-dist`, builds the optimized dprint Wasm plugin, generates
the JSON schemas, signs artifacts with GitHub attestations, and publishes the
GitHub Release.
