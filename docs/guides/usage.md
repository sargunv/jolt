# Usage

`jolt format` (alias `jolt fmt`) formats Java source files in place, checks
whether files need formatting, or formats Java from standard input.

## Format files and directories

Format all `.java` files under the current directory:

```sh
jolt fmt .
```

Pass any mix of files and directories:

```sh
jolt fmt src/Main.java src/test/
```

When scanning directories, Jolt respects `.gitignore`, `.ignore`, and any
`files.include` / `files.exclude` globs from [configuration](./configuration).
When you pass a file path directly, Jolt formats it even if it doesn't match
`files.include`, while still skipping paths matched by `files.exclude`.

## Check without writing

Use `--check` in CI or pre-commit hooks to list files that would change without
modifying them:

```sh
jolt fmt --check .
```

### Exit codes and error handling

- `0`: all selected files are formatted.
- `1`: `--check` found one or more files that need formatting.
- `2`: one or more errors occurred (syntax errors, invalid config, or unreadable
  or missing paths).

Errors affect only the files they apply to. For example, a syntax error in one
file or an invalid `jolt.toml` in a subdirectory skips only those files; Jolt
still formats every other file and reports every error.

## Format standard input

Pass `-` to read from stdin and write formatted Java to stdout:

```sh
jolt fmt - < Main.java
```

Add `--stdin-filename` so Jolt can locate the right `jolt.toml` and include the
file path in diagnostics:

```sh
jolt fmt - --stdin-filename src/Main.java < src/Main.java
```

## Ignore code ranges

Wrap top-level declarations, class members, statements, or module directives in
`// @formatter:off` and `// @formatter:on` (or the same text in `/* ... */`) to
leave them unformatted:

```java
// @formatter:off
int[] matrix = {
  1, 0, 0,
  0, 1, 0,
  0, 0, 1,
};
// @formatter:on
```

See [Formatter-ignore](./style#formatter-ignore) for the exact scope rules.

## Files with syntax errors

By default, Jolt refuses to modify any file with syntax errors and reports every
error's location. Pass `--format-with-errors` to format parsed parts of the file
anyway while leaving malformed regions byte-for-byte as written:

```sh
jolt fmt --format-with-errors src/WorkInProgress.java
```

## Shell completions

Generate completions for `bash`, `elvish`, `fish`, `powershell`, or `zsh`:

```sh
jolt completions zsh > _jolt
```

For the full list of subcommands and flags, see the
[CLI reference](/reference/cli).
