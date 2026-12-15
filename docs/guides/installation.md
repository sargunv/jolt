# Installation

Jolt is a fast, opinionated Java formatter with no JVM dependency. You can run
it as a standalone native CLI or as a [dprint](https://dprint.dev) WebAssembly
plugin.

This page covers installing the standalone `jolt` CLI. To run Jolt through
dprint instead, see [Integrations](./integrations#dprint).

## Install the CLI

### Shell installer

macOS and Linux:

```sh
curl -fsSL https://sargunv.github.io/jolt/install.sh | sh
```

Windows (PowerShell):

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/sargunv/jolt/releases/latest/download/jolt_cli-installer.ps1 | iex"
```

### mise

[mise](https://mise.jdx.dev) installs and pins dev tools per project:

```sh
mise use github:sargunv/jolt
```

### eget

[eget](https://github.com/zyedidia/eget) downloads release binaries directly
from GitHub:

```sh
eget sargunv/jolt
```

### Manual download

Download a prebuilt archive for macOS, Linux (musl), or Windows from
[GitHub Releases](https://github.com/sargunv/jolt/releases) and place `jolt` on
your `PATH`.

Each release includes checksums and
[GitHub artifact attestations](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations/using-artifact-attestations-to-establish-provenance-for-builds)
proving the binary was built by this repository's release workflow. To verify a
downloaded archive with the GitHub CLI:

```sh
gh attestation verify PATH/TO/ARTIFACT -R sargunv/jolt
```

## Verify the install

```sh
jolt --version
```

Next, see [Usage](./usage) to format your first project.
