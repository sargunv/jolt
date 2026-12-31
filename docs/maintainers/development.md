# Development setup

Install [mise](https://mise.jdx.dev) and run `mise install` from the repository
root. The workspace uses [Blood](https://github.com/anomalyco/blood).
`mise.toml` pins Blood, Clang, LLD, LLVM tools, Java 25 for compilation and the
Javadoc oracle, Node, pnpm, Python, hk, dprint, Binaryen, cargo-dist, hyperfine,
and google-java-format. Installing also sets up the hk Git hooks. The first
`mise run` fetches the packages in `package.lock`, the site dependencies and the
test corpora. Run `mise deps` to fetch them ahead of time.

Use `mise exec -- blood` for direct compiler commands. A native build needs the
host C development tools. On Linux, install GCC and the C library headers. The
`tools/clang` wrapper asks GCC where to find its runtime and startup objects.
Blood finds `tools/ld.lld` beside it, keeping the linker and compiler on the
same LLVM version for ThinLTO. Install `musl-tools` on Ubuntu to build the
static release archive with `mise run release:build`.

To run the Playwright site tests locally, install Chromium once:

```sh
mise exec -- pnpm exec playwright-core install chromium --no-shell
```

## Repository layout

The five packages in `workspace.blood` share one toolchain.

- `src/` contains the `jolt` package. The Java lexer, grammar, recovery, and
  tree schema live in `syntax/`. The `format/` rules use the `layout/` printer
  and the `markup/` doc-comment reader. Both front ends use `config.blood`.
- `classpath/` reads platform classes, archives, directories and module
  descriptors for the compiler.
- `compiler/` implements `jolt_compiler`. It uses the shared Java parser and
  emits Java 25 class files. The comparison tools live in `tools/compiler/`.
- `cli/` builds the `jolt` executable from `jolt_cli.main`. It handles flags,
  configuration discovery, file selection, compilation and concurrent
  formatting. The hunt, reference comparison, and benchmark commands have
  separate entry points backed by `src/verify/`.
- `plugin/` builds the `jolt_plugin` WebAssembly module for dprint and the
  browser playground. The build links `state.wat` into the module to retain a
  Blood handle between host calls and expose the shared buffer address.

Java inputs live in `fixtures/java/` and expected output lives in `tests/`. The
`tools/` directory holds the corpus importer, baseline comparison, build and
benchmark drivers, and `DocOracle.java`. The VitePress site lives in `docs/`.
The scripts in `scripts/` generate the CLI reference and JSON schemas and test
the plugin and site.

## Common commands

Run `mise tasks ls --all` to see every task. The ones you will use most often:

```sh
mise run test                  # run Blood and plugin integration tests
mise run test --update         # regenerate snapshots and the fixture manifest
mise run check                 # run Blood checks, lint and dprint
mise run fix                   # run checks and auto-fixers through hk
mise run jolt fmt --check .    # run the local CLI
mise run dprint-with-jolt fmt  # run dprint with the local debug Wasm plugin
```

The release build stamps the short Git revision into a temporary copy of the
workspace for `jolt --version`. It trains a native CLI on the Java fixtures with
a single worker and uses the merged LLVM profile for the target build. Both
builds use ThinLTO so the optimizer can inline across compilation units. On
macOS, the release build uses Clang and llvm-profdata from the active Xcode
toolchain. Cross-architecture builds skip training. The plugin build runs
`wasm-opt` and formats a Java file through dprint with a project setting.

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
allocations on Spring Framework in memory. It builds the engine with ThinLTO and
no profile training. It repeats both runs with doc comments downgraded to
ordinary comments so you can see the cost of doc-comment handling.

`mise run bench` times end-to-end CLI and dprint runs on Spring Framework using
the release builds. Pass `--compare` on a quiet machine to also time
google-java-format and prettier-java and write `docs/bench.json`.

## Cutting a release

Releases use CalVer tags (`0.YYYYMMDD.n`) and bump versions in
`src/version.blood` and `dist/jolt/dist.toml`.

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

Maintain the release workflow directly. The local jobs build native archives for
Linux, macOS, and Windows on x86-64 and ARM64. Apple Silicon runners also build
Intel Mac binaries, and x86-64 Windows runners build both Windows targets. The
global job needs the Wasm toolchain to build the plugin and a native CLI to
export both schemas. Use `mise exec -- dist plan` to check the target matrix and
artifact list.
