# Jolt

Jolt is a fast, opinionated Java formatter. It runs as a native CLI with no JVM,
or as a [dprint](https://dprint.dev) WebAssembly plugin, and has three options:
line width, indent width, and tabs or spaces.

[Try Jolt in the playground](https://sargunv.github.io/jolt/#playground) or
[explore the Java style guide](https://sargunv.github.io/jolt/guides/style).
Formatting runs locally in a web worker. A shared link contains your source and
settings.

## Install

Download prebuilt binaries from the
[releases page](https://github.com/sargunv/jolt/releases), or install with your
favorite release-downloading tool:

```sh
eget sargunv/jolt
```

```sh
mise use github:sargunv/jolt
```

Or use Jolt through dprint:

```sh
dprint add sargunv/jolt
```

## Usage

```sh
jolt format            # format the Java files under the current directory
jolt format --check    # list the files that need formatting
jolt config init       # write a jolt.toml with the defaults
```

## Experimental Java compiler

A source checkout includes a native compiler for a subset of Java 25. With JDK
25 available through `JAVA_HOME`, run `mise run jolt compile -d out Main.java`.
See the [compiler guide](./docs/internals/compiler.md) for a runnable example
and known limitations, and the [correctness harness](./tools/compiler/README.md)
for differential testing against javac. Run `mise run compiler:parity` to check
exact class files and diagnostics on the initial porting cases.

The compiler and class file writer use
[GPLv2 with the Classpath exception](./licenses/openjdk/README.md). The
independent formatter and parser use [Apache 2.0](./LICENSE).

## Docs

- [Documentation site](https://sargunv.github.io/jolt/)
- [Installation guide](https://sargunv.github.io/jolt/guides/installation)
- [Configuration guide](https://sargunv.github.io/jolt/guides/configuration)
- [CLI reference](https://sargunv.github.io/jolt/reference/cli)
- [Java style](https://sargunv.github.io/jolt/guides/style)

## Development

Run `mise install` to get the pinned toolchain. `mise run test` runs the
workspace tests, and `mise run check` checks lint, formatting, rustdoc and the
WebAssembly build. See [AGENTS.md](./AGENTS.md) for the project map and
formatter invariants.

Use `mise run docs:dev` for the site. To exercise a production build with the
same base path as GitHub Pages, install Chromium once and run the site tests.

```sh
mise exec -- pnpm exec playwright-core install chromium --no-shell
VITEPRESS_BASE=/jolt/ mise run docs:test
```

`mise run bench:engine` measures warm in-memory formatting and heap use.
`mise run bench` measures end-to-end CLI and dprint runs on Spring Framework.
The
[benchmark results](https://sargunv.github.io/jolt/guides/what-is-jolt#performance)
include the corpus revision, machine and measurement method.
