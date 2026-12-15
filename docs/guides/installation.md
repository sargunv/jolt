# Installation

Jolt ships as a standalone native CLI and as a [dprint](https://dprint.dev)
WebAssembly plugin. Neither requires a JVM. To use Jolt through dprint instead
of the standalone CLI, see [Integrations](./integrations#dprint).

## Shell installer

macOS and Linux:

```sh
curl -fsSL https://sargunv.github.io/jolt/install.sh | sh
```

Windows:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/sargunv/jolt/releases/latest/download/jolt_cli-installer.ps1 | iex"
```

## mise

```sh
mise use github:sargunv/jolt
```

## eget

```sh
eget sargunv/jolt
```

## Manual download

Static binaries for macOS, Linux (musl), and Windows are published on
[GitHub Releases](https://github.com/sargunv/jolt/releases), along with
checksums and
[GitHub artifact attestations](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations/using-artifact-attestations-to-establish-provenance-for-builds).
Download the archive for your platform and put `jolt` on your `PATH`.

To verify a downloaded archive against the release workflow:

```sh
gh attestation verify path/to/archive -R sargunv/jolt
```

Check that it runs:

```sh
jolt --version
```
