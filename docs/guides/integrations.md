# Integrations

Use Jolt directly as a native CLI, through [dprint](https://dprint.dev), in your
editor, in Git hooks, or in CI.

## dprint

Add Jolt to a project with a `dprint.json` file:

```sh
dprint add sargunv/jolt
```

Then format or check with dprint as usual:

```sh
dprint fmt
dprint check
```

See [dprint configuration](./configuration#dprint-configuration) for setting
options under the `"jolt"` key.

## Editors

Jolt does not ship dedicated editor plugins. Format in editors either via the
native CLI over stdin or through dprint's editor extensions.

### Zed

Configure the native CLI in `.zed/settings.json` or your user settings:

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

Or format through dprint:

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
and set it as the formatter:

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

Configure Jolt in `dprint.json`, install the
[dprint JetBrains plugin](https://plugins.jetbrains.com/plugin/18192-dprint),
then in `Settings` / `Preferences` → `Tools` → `dprint`:

1. Enable dprint.
2. Enable **Run dprint on save**.
3. Enable **Default formatter override** to route IntelliJ's reformat action
   through dprint.

### Other editors

Any editor that supports external stdin formatters can run:

```sh
jolt fmt - --stdin-filename <file-path>
```

## Git hooks

### hk

[hk](https://github.com/jdx/hk) passes changed files by name (`{{ files }}`),
and Jolt still honors `files.exclude`:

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

Install once with `hk install`, and run manually with `hk check --all` or
`hk fix --all`.

### pre-commit

Add a local hook to `.pre-commit-config.yaml`:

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

Install once with `pre-commit install`, and run manually with
`pre-commit run --all-files`.

## CI

Install Jolt and run `jolt fmt --check .` in your CI workflow. The command exits
with status `1` if any file needs formatting:

```yaml
- name: Install Jolt
  run: curl -fsSL https://sargunv.github.io/jolt/install.sh | sh
- name: Check Java formatting
  run: jolt fmt --check .
```
