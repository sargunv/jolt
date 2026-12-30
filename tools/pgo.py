#!/usr/bin/env python3
"""Train the Blood CLI on the Java fixtures and smoke-test the release."""

import os
import platform
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORK = ROOT / "target/pgo"


def run(*args: str | Path, **options) -> None:
    print("+", " ".join(map(str, args)), flush=True)
    subprocess.run(args, check=True, **options)


def prepare_workspace(work: Path) -> None:
    """Stamp both builds without writing into the checkout."""
    for file in ("workspace.blood", "package.lock"):
        shutil.copy2(ROOT / file, work)
    for manifest in ROOT.glob("*/package.blood"):
        package = manifest.parent
        shutil.copytree(package, work / package.name)
    if shutil.which("git"):
        result = subprocess.run(
            ["git", "rev-parse", "--short", "HEAD"],
            cwd=ROOT,
            capture_output=True,
            text=True,
        )
        if result.returncode == 0:
            revision = result.stdout.strip()
            (work / "cli/revision.blood").write_text(
                f'namespace jolt_cli\n\npriv const REVISION: str = "{revision}"\n'
            )


def main() -> None:
    target = os.environ.get("CARGO_DIST_TARGET")
    name = "jolt.exe" if os.name == "nt" else "jolt"
    out = ROOT / ("dist/jolt/out" if target else "target/release")
    out.mkdir(parents=True, exist_ok=True)
    build = ["blood", "build", "jolt_cli.main", "--release", "--lto", "thin"]
    # The SDK, profiling runtime and profile reader must agree. On macOS
    # use the active Xcode toolchain for both native and cross builds.
    profdata = ["llvm-profdata"]
    if platform.system() == "Darwin":
        os.environ["BLOOD_CC"] = "/usr/bin/clang"
        profdata = ["xcrun", "llvm-profdata"]
    elif os.name == "nt":
        # mise's Conda launchers are .cmd scripts. Clang's expanded object
        # list exceeds cmd.exe's limit when it invokes lld-link through one.
        bins = []
        for tool in ("clang", "conda:lld", "conda:llvm-tools"):
            prefix = subprocess.check_output(
                ["mise", "where", tool], cwd=ROOT, text=True
            )
            bins.append(str(Path(prefix.strip()) / "Library" / "bin"))
        os.environ["PATH"] = os.pathsep.join([*bins, os.environ["PATH"]])
    native = build
    if target:
        build = [*build, "--target", target]
        os.environ["BLOOD_CPU"] = "generic"

    # A host cannot run the training binary for another architecture.
    host = platform.machine().lower()
    if host in ("arm64", "aarch64"):
        host = "aarch64"
    elif host == "amd64":
        host = "x86_64"

    WORK.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=WORK) as directory:
        work = Path(directory)
        prepare_workspace(work)
        if target and not target.startswith(host + "-"):
            run(*build, "-o", out / name, cwd=work)
            return

        training = work / "java"
        profiles = work / "profiles"
        profiles.mkdir()
        # Train on the host libc. The LLVM profile runtime uses glibc-only
        # symbols, while the distributed Linux executable links musl statically.
        run(
            *native,
            "--pgo",
            f"generate={profiles}",
            "-o",
            work / name,
            cwd=work,
        )
        shutil.copytree(ROOT / "fixtures/java", training)
        run(
            work / name,
            "fmt",
            "--no-config",
            "--format-with-errors",
            "--threads",
            "1",
            training,
            cwd=work,
            env={
                **os.environ,
                "HOME": str(work),
                "XDG_CONFIG_HOME": str(work),
                "LLVM_PROFILE_FILE": str(profiles / "jolt-%m-%p.profraw"),
            },
        )
        raw = sorted(profiles.glob("*.profraw"))
        if not raw:
            raise SystemExit("training wrote no profiles")
        profile = work / "jolt.profdata"
        run(*profdata, "merge", "-o", profile, *raw)
        run(*build, "--pgo", f"use={profile}", "-o", work / name, cwd=work)
        run(work / name, "--version")
        smoke = subprocess.run(
            [work / name, "fmt", "--no-config", "-"],
            input="class Smoke{}\n",
            text=True,
            check=True,
            capture_output=True,
        )
        if smoke.stdout != "class Smoke {}\n":
            raise SystemExit(f"smoke test produced {smoke.stdout!r}")
        (work / name).replace(out / name)
        print(f"Built {out / name}")


if __name__ == "__main__":
    main()
