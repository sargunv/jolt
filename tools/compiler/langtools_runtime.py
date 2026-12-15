#!/usr/bin/env python3
"""Compile and run individually reviewed OpenJDK javac main programs."""

import argparse
import json
import os
import subprocess
import tempfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from fnmatch import fnmatchcase
from pathlib import Path

from cases import ROOT
from langtools_inputs import SHA256, TAG, digest, extract, inventory
from oracle import (
    DEFAULT_JOLT,
    HERE,
    compile_command,
    difference,
    observe,
    prepare,
    run,
)

REPORTS = ROOT / "target/langtools"
ALLOWLIST = HERE / "langtools-runtime.txt"


def select(work, pattern):
    """A change to the archive or selectors cannot opt new code into execution."""
    sources = work / "src"
    extract(REPORTS, sources)
    tests, excluded = inventory(sources, "main")
    eligible = {test.path for test in tests if test.sources == (test.path,)}
    reviewed = set()
    for line in ALLOWLIST.read_text(encoding="utf-8").splitlines():
        pin, name = line.split()
        if name not in eligible or name in reviewed:
            raise ValueError(f"unexpected or duplicate runtime test: {name}")
        if digest(sources / name) != pin:
            raise ValueError(f"reviewed source changed: {name}")
        reviewed.add(name)
    if len(reviewed) != 151:
        raise ValueError(
            f"expected 151 reviewed programs, found {len(reviewed)}"
        )

    selected = []
    for test in tests:
        if test.path not in reviewed:
            excluded[test.path] = "outside runtime allowlist"
        elif not fnmatchcase(test.path, pattern):
            excluded[test.path] = "outside --case filter"
        else:
            selected.append(test.path)
    with (work / "excluded.tsv").open("w", encoding="utf-8") as report:
        for name, reason in sorted(excluded.items()):
            print(name, reason, sep="\t", file=report)
    return selected, len(excluded)


def check(work, index, name, jolt):
    root = work / str(index)
    root.mkdir()
    source = work / "src" / name
    empty = work / "empty"
    observations = []
    for side, compiler in (("javac", None), ("candidate", jolt)):
        classes = root / side
        phase = "compilation"
        try:
            run(
                compile_command(compiler, classes, empty, [source]),
                env={**os.environ, "PATH": str(work / "no-tools")}
                if compiler
                else None,
            )
            phase = "verification or execution"
            # No jtreg command or argument is interpreted. All reviewed mains
            # are in the unnamed package, with a name matching the source.
            result = observe(
                work, classes, empty, source.stem, assertions=True
            )
        except (RuntimeError, subprocess.TimeoutExpired) as error:
            return f"{side} {phase} failed", str(error)
        for key, value in result.items():
            (root / f"{side}.{key.replace(' ', '')}").write_bytes(value)
        observations.append(result)
    if mismatch := difference(*observations):
        return "mismatch", mismatch
    return "passed", ""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    compiler = parser.add_mutually_exclusive_group()
    compiler.add_argument("--jolt", type=Path, default=DEFAULT_JOLT)
    compiler.add_argument("--self-test", action="store_true")
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument(
        "--case", default="*", help="glob within reviewed paths"
    )
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    jolt = None if args.self_test else args.jolt.resolve()
    binary = digest(jolt) if jolt else None
    REPORTS.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="runtime-", dir=REPORTS))
    print(f"Report: {work.relative_to(ROOT)}", flush=True)
    prepare(work, jolt)
    (work / "empty").mkdir()
    names, excluded = select(work, args.case)
    if not names:
        parser.error("no matching reviewed tests")
    print(f"{len(names)} selected, {excluded} excluded", flush=True)
    counts = Counter()
    with (
        ThreadPoolExecutor(max_workers=args.jobs) as pool,
        (work / "results.tsv").open("w", encoding="utf-8") as report,
    ):
        results = pool.map(
            lambda pair: check(work, *pair, jolt), enumerate(names)
        )
        for index, (name, (status, detail)) in enumerate(
            zip(names, results, strict=True)
        ):
            counts[status] += 1
            print(index, name, status, sep="\t", file=report, flush=True)
            if detail:
                (work / str(index) / "failure.txt").write_text(
                    detail, encoding="utf-8"
                )
                print(f"{name}: {status}\n{detail[:1000]}", flush=True)
    if jolt and digest(jolt) != binary:
        raise RuntimeError("the Jolt binary changed during the sweep")
    summary = {
        "tag": TAG,
        "archive": SHA256,
        "allowlist": digest(ALLOWLIST),
        "javac": run(["javac", "-version"]).stdout.decode().strip(),
        "jolt": binary,
        "case": args.case,
        "selected": len(names),
        "excluded": excluded,
        "results": counts,
    }
    (work / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(f"{counts['passed']}/{len(names)} programs passed")
    return int(counts["passed"] != len(names))


if __name__ == "__main__":
    raise SystemExit(main())
