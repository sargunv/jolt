#!/usr/bin/env python3
"""Time formatting the Spring Framework sources with hyperfine. With
--compare, which also times google-java-format and prettier-java, write the
medians to docs/bench.json, which the docs read; without it, only print them,
so the docs never lose their comparison rows.

Run with `mise run bench`, which builds the release CLI and plugin first.
Each run formats a fresh copy of the corpus; copying is not timed. Numbers
from different machines are not comparable, so commit a rerun from the
machine named in docs/bench.json, or replace every number.
"""

import argparse
import datetime
import json
import os
import platform
import shlex
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CORPUS = ROOT / "tools/import/.imports/spring-framework"
JOLT = ROOT / "target/release/jolt"
PLUGIN = ROOT / "target/plugin.wasm"
OUTPUT = ROOT / "docs/bench.json"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--compare",
        action="store_true",
        help="also time google-java-format and prettier-java",
    )
    parser.add_argument("--runs", type=int, default=10)
    args = parser.parse_args()

    files = sorted(CORPUS.rglob("*.java"))
    if not files:
        raise SystemExit(
            f"no Java files under {CORPUS}; run `mise install` to import the corpora"
        )

    with tempfile.TemporaryDirectory() as work:
        work = Path(work)
        copy = work / "copy"
        (work / "dprint.json").write_text("{}\n")
        (work / "files.txt").write_text(
            "".join(f"{copy / path.relative_to(CORPUS)}\n" for path in files)
        )
        (work / "empty").write_text("")
        # A global Git ignore for e.g. "tags" would omit an entire Java
        # package. Check discovery against the pinned import before timing.
        manifest = json.loads((CORPUS.parent / "manifest.json").read_text())
        spring = next(s for s in manifest["suites"] if s["name"] == CORPUS.name)
        if len(files) != spring["file_count"]:
            raise SystemExit(
                "Spring file count disagrees with the import manifest"
            )
        home = work / "home"
        home.mkdir()
        isolated = {
            **os.environ,
            "HOME": str(home),
            "XDG_CONFIG_HOME": str(home),
        }
        clean = work / "formatted"
        shutil.copytree(CORPUS, clean)
        result = subprocess.run(
            [JOLT, "format", "--no-config", clean],
            env=isolated,
            check=True,
            text=True,
            stderr=subprocess.PIPE,
        )
        if f" of {len(files)} files " not in result.stderr:
            raise SystemExit(
                f"Expected {len(files)} Java files. {result.stderr}"
            )
        cli = f"HOME={sh(home)} XDG_CONFIG_HOME={sh(home)} {sh(JOLT)} format --no-config"
        commands = {
            "jolt": f"{cli} {sh(copy)}",
            "jolt, 1 thread": f"{cli} --threads 1 {sh(copy)}",
            "jolt (dprint)": f"cd {sh(copy)} && dprint fmt --config {sh(work / 'dprint.json')} "
            f"--plugins {sh(PLUGIN)} --incremental=false --skip-stable-format '**/*.java'",
        }
        if args.compare:
            file_list = sh(f"@{work / 'files.txt'}")
            commands["google-java-format"] = (
                f"google-java-format --replace {file_list}"
            )
            commands["prettier-java"] = (
                f"cd {sh(ROOT)} && pnpm exec prettier --write --plugin prettier-plugin-java "
                f"--ignore-path {sh(work / 'empty')} --log-level silent "
                f"{sh(f'{copy}/**/*.java')}"
            )
        medians = measure(
            commands,
            work,
            args.runs,
            "--shell=default",
            f"--prepare=rm -rf {sh(copy)} && cp -R {sh(CORPUS)} {sh(copy)}",
        )
        if not args.compare:
            # Shell calibration noise is significant for a single-file run.
            median_file = sorted(files, key=lambda path: path.stat().st_size)[
                len(files) // 2
            ]
            relative = median_file.relative_to(CORPUS)
            print(f"Single-file check: {relative}", flush=True)
            check = f"{sh(JOLT)} format --no-config --check"
            medians.update(
                measure(
                    {
                        "jolt --check (formatted)": f"{check} {sh(clean)}",
                        "jolt --check (one file)": f"{check} {sh(clean / relative)}",
                    },
                    work,
                    args.runs,
                    "--shell=none",
                    env=isolated,
                )
            )

    if not args.compare:
        for name, median in medians.items():
            print(f"{name}: {median} s")
        print(f"Not writing {OUTPUT.relative_to(ROOT)}: it needs --compare")
        return
    OUTPUT.write_text(
        json.dumps(
            {
                "corpus": spring["name"],
                "revision": spring["commit"],
                "runs": args.runs,
                "files": len(files),
                "bytes": sum(path.stat().st_size for path in files),
                "machine": machine(),
                "commit": capture("git", "rev-parse", "--short", "HEAD"),
                "date": datetime.date.today().isoformat(),
                "medianSeconds": medians,
            },
            indent=2,
        )
        + "\n"
    )
    print(f"Wrote {OUTPUT.relative_to(ROOT)}")


def measure(
    commands: dict[str, str],
    work: Path,
    runs: int,
    *options: str,
    env: dict[str, str] | None = None,
) -> dict[str, float]:
    output = work / "results.json"
    args = [
        "hyperfine",
        "--warmup=1",
        f"--runs={runs}",
        f"--export-json={output}",
        *options,
    ]
    for name, command in commands.items():
        args += [f"--command-name={name}", command]
    subprocess.run(args, check=True, env=env)
    results = json.loads(output.read_text())["results"]
    return {
        name: round(result["summary"]["time_wall_clock"]["median"], 4)
        for name, result in zip(commands, results, strict=True)
    }


def sh(path: object) -> str:
    """`path` quoted for the shell hyperfine runs commands in."""
    return shlex.quote(str(path))


def machine() -> str:
    cpu = platform.processor()
    cpuinfo = Path("/proc/cpuinfo")
    if cpuinfo.exists():
        cpu = next(
            (
                line.split(":", 1)[1].strip()
                for line in cpuinfo.read_text().splitlines()
                if line.startswith("model name")
            ),
            cpu,
        )
    elif platform.system() == "Darwin":
        cpu = capture("sysctl", "-n", "machdep.cpu.brand_string")
    return f"{cpu}, {os.cpu_count()} threads, {platform.system()}"


def capture(*args: str) -> str:
    return subprocess.run(
        args, cwd=ROOT, check=True, text=True, capture_output=True
    ).stdout.strip()


if __name__ == "__main__":
    main()
