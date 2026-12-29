# Usage

Run `jolt fmt` (or `jolt format`) on files or directories to format Java source
in place:

```sh
jolt fmt .
jolt fmt src/Main.java src/test/
```

When given a directory, Jolt skips anything ignored by `.gitignore`, `.ignore`,
or `files.exclude` in [configuration](./configuration), and picks files matching
`files.include`. When given a file path directly, Jolt formats it even if
`files.include` does not match, while still honoring `files.exclude`.

Jolt reads UTF-8 source files and paths. It rejects command-line arguments with
invalid UTF-8 and skips directory entries whose names are not valid UTF-8.

## Checking formatting

Pass `--check` to list files that would change without modifying them:

```sh
jolt fmt --check .
```

`jolt fmt` exits with 0 when everything is formatted, 1 when `--check` finds
unformatted files, and 2 on errors (syntax errors, invalid config, or missing or
unreadable paths).

An error stops only the files it affects. A syntax error in one file or a broken
`jolt.toml` in a subdirectory skips those files; Jolt formats everything else
and reports every error.

## Standard input

Pass `-` to format stdin and write to stdout. Add `--stdin-filename` so Jolt
picks up the right `jolt.toml` and prints the file path in diagnostics:

```sh
jolt fmt - --stdin-filename src/Main.java < src/Main.java
```

## Ignoring regions

Wrap whole declarations, class members, statements, or module directives in
`// @formatter:off` and `// @formatter:on` (or the same text in `/* ... */`) to
leave them untouched:

```java
// @formatter:off
int[] matrix = {
  1, 0, 0,
  0, 1, 0,
  0, 0, 1,
};
// @formatter:on
```

See [Formatter-ignore](./style#formatter-ignore) for where markers take effect.

## Syntax errors

By default, Jolt leaves files with syntax errors untouched and prints their
locations. Pass `--format-with-errors` to format the parts that parsed while
leaving malformed regions as written:

```sh
jolt fmt --format-with-errors src/WorkInProgress.java
```

## Shell completions

Generate completion scripts for bash, elvish, fish, powershell, or zsh:

```sh
jolt completions zsh > _jolt
```

For every subcommand and flag, see the [CLI reference](/reference/cli).
