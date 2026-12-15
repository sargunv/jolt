# Integrations

Jolt works directly as a CLI, as a dprint plugin, in editors, in Git hooks, and
in CI.

## dprint

Add Jolt to a project that uses [dprint](https://dprint.dev):

```sh
dprint add sargunv/jolt
```

Then run `dprint fmt` and `dprint check` as usual. See
[dprint configuration](./configuration#dprint) for options in `dprint.json`.

## Editors

Jolt has no dedicated editor plugins. Format in an editor either by piping to
`jolt fmt -` or through dprint's editor extensions.

### Zed

Using the native CLI in `.zed/settings.json` or your user settings:

::: code-group

```json [.zed/settings.json]
{
  "languages": {
    "Java": {
      "formatter": {
        "external": {
          "command": "jolt",
          "arguments": ["fmt", "-", "--stdin-filename", "{buffer_path}"]
        }
      },
      "format_on_save": "on"
    }
  }
}
```

:::

Or through dprint:

::: code-group

```json [.zed/settings.json]
{
  "languages": {
    "Java": {
      "formatter": {
        "external": {
          "command": "dprint",
          "arguments": ["fmt", "--stdin", "{buffer_path}"]
        }
      },
      "format_on_save": "on"
    }
  }
}
```

:::

### VS Code

Configure Jolt in `dprint.json`, install the
[dprint extension](https://marketplace.visualstudio.com/items?itemName=dprint.dprint),
and select it as the default formatter:

::: code-group

```json [.vscode/settings.json]
{
  "editor.formatOnSave": true,
  "editor.defaultFormatter": "dprint.dprint",
  "json.schemaDownload.trustedDomains": ["https://dprint.dev"]
}
```

:::

### IntelliJ IDEA

Configure Jolt in `dprint.json` and install the
[dprint JetBrains plugin](https://plugins.jetbrains.com/plugin/18192-dprint).
Open Settings or Preferences > Tools > dprint, enable dprint, enable Run dprint
on save, and enable Default formatter override so IntelliJ's reformat action
routes through dprint.

### Other editors

Any editor that can pipe a buffer through an external command can run:

```sh
jolt fmt - --stdin-filename <path>
```

## Git hooks

### hk

[hk](https://github.com/jdx/hk) passes changed files by name (`{{ files }}`),
and Jolt still skips paths matched by `files.exclude`:

::: code-group

```text [hk.pkl]
amends "package://github.com/jdx/hk/releases/download/v2.11.1/hk@2.11.1#/Config.pkl"

steps {
  ["jolt"] {
    glob = "**/*.java"
    check = "jolt fmt --check {{ files }}"
    fix = "jolt fmt {{ files }}"
  }
}
```

:::

Run `hk install` once to wire up the Git hook, and `hk check --all` or
`hk fix --all` to run manually.

### pre-commit

Define a local hook in `.pre-commit-config.yaml`:

::: code-group

```yaml [.pre-commit-config.yaml]
repos:
  - repo: local
    hooks:
      - id: jolt
        name: jolt
        entry: jolt fmt
        language: unsupported
        files: \.java$
```

:::

Run `pre-commit install` once, and `pre-commit run --all-files` to run manually.

## CI

Install Jolt and run `jolt fmt --check .`, which exits with 1 if any file needs
formatting:

```yaml
- name: Install Jolt
  run: curl -fsSL https://sargunv.github.io/jolt/install.sh | sh
- name: Check Java formatting
  run: jolt fmt --check .
```
