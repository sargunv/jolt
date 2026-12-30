# Jolt

Jolt is a fast, opinionated Java formatter. It runs as a native CLI with no JVM,
or as a [dprint](https://dprint.dev) WebAssembly plugin, and has three options:
line width, indent width, and spaces vs. tabs.

[Try Jolt in the playground](https://sargunv.github.io/jolt/#playground) or read
the [Java style guide](https://sargunv.github.io/jolt/guides/style). Formatting
runs locally in a web worker; shared links keep your code and settings in the
URL fragment.

## Install

Download prebuilt binaries from
[GitHub Releases](https://github.com/sargunv/jolt/releases), or install via:

```sh
curl -fsSL https://sargunv.github.io/jolt/install.sh | sh
```

```sh
mise use github:sargunv/jolt
```

```sh
eget sargunv/jolt
```

Or add Jolt as a dprint plugin:

```sh
dprint add sargunv/jolt
```

## Usage

```sh
jolt fmt .             # format Java files under the current directory
jolt fmt --check .     # list files that need formatting
jolt config init       # write a jolt.toml with the defaults
```

The native CLI also includes an experimental Java 25 compiler. With `JAVA_HOME`
pointing to JDK 25, run `jolt compile -d out Main.java`. See
[Compiling Java](docs/guides/compiling.md) for dependencies and limitations.

## Documentation

### Using Jolt

- [Installation](https://sargunv.github.io/jolt/guides/installation)
- [Usage](https://sargunv.github.io/jolt/guides/usage)
- [Configuration](https://sargunv.github.io/jolt/guides/configuration)
- [Integrations](https://sargunv.github.io/jolt/guides/integrations)
- [Java style](https://sargunv.github.io/jolt/guides/style)
- [CLI reference](https://sargunv.github.io/jolt/reference/cli)

### Maintainers

- [Development setup](https://sargunv.github.io/jolt/maintainers/development)
- [How Jolt works](https://sargunv.github.io/jolt/maintainers/how-it-works)
- [Testing and verification](https://sargunv.github.io/jolt/maintainers/testing)

## Development

Run `mise install` to get the pinned Blood toolchain. `mise run test` runs the
workspace tests and exercises the Wasm plugin. `mise run check` checks types,
lint, and formatting. `mise run docs:dev` starts the docs site and playground.
See [Development setup](https://sargunv.github.io/jolt/maintainers/development)
and [AGENTS.md](./AGENTS.md) for the full workflow and benchmark commands.
