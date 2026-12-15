# Configuration

Jolt has three formatting options: line width, indent width, and spaces vs.
tabs. Configure them in `jolt.toml` when using the CLI, or in `dprint.json` when
running Jolt as a dprint plugin.

## Quick start

Generate a `jolt.toml` with the defaults in your project root:

```sh
jolt config init
```

The generated file includes a `#:schema` directive for TOML editors and language
servers such as Taplo and Tombi:

::: code-group

<!-- dprint-ignore -->
```toml [jolt.toml]
#:schema https://github.com/sargunv/jolt/releases/download/<version>/jolt-schema.json
root = true

[format]
line-width = 80
indent-width = 2
use-tabs = false

[files]
include = ["**/*.java"]
exclude = ["generated/**"]
```

:::

## Options

| Key                   | Default         | Description                                                                                                                   |
| --------------------- | --------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| `root`                | `false`         | Stops config discovery from walking into parent directories when `true`.                                                      |
| `format.line-width`   | `80`            | Target maximum line width in columns.                                                                                         |
| `format.indent-width` | `2`             | Spaces per indentation level (and column width of a tab).                                                                     |
| `format.use-tabs`     | `false`         | Indent with tabs instead of spaces.                                                                                           |
| `files.include`       | `["**/*.java"]` | Globs of files to discover in directories, relative to the config's directory. A nearer config replaces a farther one's list. |
| `files.exclude`       | `[]`            | Globs of files to skip, relative to the config's directory. Exclude lists accumulate across every config in scope.            |

`.gitignore` and `.ignore` files are always respected when scanning directories.
Passing a file path explicitly on the command line bypasses `files.include`, but
`files.exclude` still applies—so pre-commit hooks passing staged files by name
still skip excluded paths like generated code.

## Config discovery

Within a single directory, Jolt recognizes these filenames from lowest to
highest precedence:

1. `.config/jolt/config.toml`
2. `.config/jolt.toml`
3. `jolt.toml`

For each Java file, Jolt merges every config file from the project root down to
the file's directory, with nearer configs taking precedence.

The project root is the nearest ancestor directory containing either a config
with `root = true` or a VCS directory (`.git`, `.hg`, `.jj`, `.svn`). Without
either, the project root is the current working directory if the file is inside
it, or the file's own directory otherwise.

## Command-line overrides

Flags passed to `jolt format` override every config file:

```sh
jolt fmt --line-width 100 --indent-width 4 --use-tabs=false .
```

- `--use-tabs` without a value means `--use-tabs=true`.
- `--include` replaces `files.include` and `--exclude` adds to `files.exclude`,
  both relative to the working directory.
- `--config <path>` loads only that file; `--no-config` ignores all config
  files. These two flags cannot be combined.

## Inspecting effective config

List every config file that applies to a directory or file (lowest precedence
first):

```sh
jolt config list [path]
```

Print the merged effective configuration for a directory or file, including
which config file defined each glob and whether a target file is selected:

```sh
jolt config resolve [path]
```

## dprint configuration

When running Jolt through dprint, place options under the `"jolt"` key in
`dprint.json` using camelCase names. Unset options fall back to dprint's
top-level `lineWidth`, `indentWidth`, and `useTabs`:

```json
{ "lineWidth": 100, "jolt": { "indentWidth": 4 } }
```

## JSON schemas

JSON schemas are published on this site and attached to every GitHub release:

- [jolt-schema.json](/schemas/jolt-schema.json) (`jolt config schema`)
- [dprint-schema.json](/schemas/dprint-schema.json)
  (`jolt config schema --dprint`)
