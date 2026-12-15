# Configuration

Jolt has three formatting options: line width, indent width, and tabs or spaces.
Set them in `jolt.toml` for the CLI, or in `dprint.json` when running Jolt
through dprint.

Create a `jolt.toml` with the defaults in your project root:

```sh
jolt config init
```

This writes a file with a `#:schema` directive for TOML editors such as Taplo
and Tombi:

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

- `root` stops config discovery from walking above this directory when set to
  `true`. Default is `false`.
- `format.line-width` sets the target maximum line width in columns. Default is
  80.
- `format.indent-width` sets the number of spaces per indentation level, and the
  column width of a tab. Default is 2.
- `format.use-tabs` indents with tabs instead of spaces when `true`. Default is
  `false`.
- `files.include` lists globs of files to discover in directories, relative to
  the config's directory. Default is `["**/*.java"]`. A nearer config replaces a
  farther one's list.
- `files.exclude` lists globs of files to skip, relative to the config's
  directory. Exclude lists from every config in scope apply, along with
  `.gitignore` and `.ignore`.

A file passed explicitly on the command line is formatted even when no
`files.include` glob matches it, while `files.exclude` still skips it. A
pre-commit hook passing staged files by name will still skip generated code.

## Config discovery

Within one directory, Jolt looks for these files from lowest to highest
precedence:

1. `.config/jolt/config.toml`
2. `.config/jolt.toml`
3. `jolt.toml`

For a given Java file, Jolt merges every config between the project root and the
file's directory, with nearer configs taking precedence. The project root is the
nearest ancestor containing a VCS directory (`.git`, `.hg`, `.jj`, `.svn`) or a
config with `root = true`. Without either, the root is the working directory
when the file sits under it, and the file's own directory otherwise.

## Command-line overrides

Flags on `jolt fmt` override all config files:

```sh
jolt fmt --line-width 100 --indent-width 4 --use-tabs=false .
```

Passing `--use-tabs` without a value means `--use-tabs=true`. `--include`
replaces `files.include` and `--exclude` adds to `files.exclude`, both relative
to the working directory. `--config <path>` loads only that file, and
`--no-config` ignores all config files; they cannot be combined.

## Inspecting config

List the config files that apply to a directory or file, lowest precedence
first:

```sh
jolt config list [path]
```

Print the merged effective config, along with comments showing which config set
each glob and whether a target file is selected:

```sh
jolt config resolve [path]
```

## dprint

Put Jolt options under the `jolt` key in `dprint.json` using camelCase names.
Any option left unset falls back to dprint's top-level `lineWidth`,
`indentWidth`, and `useTabs`:

```json
{ "lineWidth": 100, "jolt": { "indentWidth": 4 } }
```

## JSON schemas

Both schemas are published on this site and attached to each GitHub release:
[jolt-schema.json](/schemas/jolt-schema.json) (`jolt config schema`) and
[dprint-schema.json](/schemas/dprint-schema.json)
(`jolt config schema --dprint`).
