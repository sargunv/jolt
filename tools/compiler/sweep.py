#!/usr/bin/env python3
"""Sweep all Spring main sources against javac, one file per compilation."""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from cases import ROOT
from oracle import (
    DEFAULT_JOLT,
    DIAGNOSTIC,
    HERE,
    compile_command,
    difference,
    fingerprint as class_files,
    observe,
    prepare,
    run,
)

SPRING = ROOT / "tools/import/.imports/spring-framework"


def sources():
    config = json.loads((SPRING.parent / "manifest.json").read_text())
    entry = next(s for s in config["suites"] if s["name"] == SPRING.name)
    if sum(1 for _ in SPRING.rglob("*.java")) != entry["file_count"]:
        raise SystemExit("Spring import incomplete, run mise install")
    files = sorted(
        path.relative_to(SPRING).as_posix()
        for path in SPRING.glob("*/src/main/java/**/*.java")
        if path.name != "package-info.java"
    )
    if not files:
        raise SystemExit("no production Java files found")
    print(f"{entry['repo']} {entry['commit']}, {len(files)} files", flush=True)
    return files, entry["commit"]


def fingerprint(files):
    digest = hashlib.sha256()
    home = Path(os.environ["JAVA_HOME"])
    for f in [HERE / "Sweep.java", home / "release", home / "lib/modules"]:
        with f.open("rb") as stream:
            digest.update(hashlib.file_digest(stream, "sha256").digest())
    for file in files:
        digest.update(file.encode())
        digest.update(hashlib.sha256((SPRING / file).read_bytes()).digest())
    return digest


def reference(work, previous, files):
    (work / "sources.txt").write_text(
        "".join(f + "\n" for f in files), encoding="utf-8"
    )
    digest = fingerprint(files)
    if previous:
        shutil.copyfile(previous / "reference.tsv", work / "reference.tsv")
    else:
        subprocess.run(
            ["java", "-Xmx768m", "-cp", work, "Sweep", work, SPRING],
            check=True,
            timeout=240,
        )
    manifest = (work / "reference.tsv").read_bytes()
    digest.update(hashlib.sha256(manifest).digest())
    lines = manifest.decode("utf-8").splitlines()
    accepted = []
    for i, (name, line) in enumerate(zip(files, lines, strict=True)):
        source, status, _ = line.split("\t", 2)
        if source != name or status not in ("accepted", "excluded"):
            raise RuntimeError(f"invalid reference result at {name}")
        if status == "accepted":
            out = work / str(i) / "javac"
            if previous:
                shutil.copytree(previous / str(i) / "javac", out)
            digest.update(class_files(out)[0])
            accepted.append((i, name))
    if not accepted:
        raise RuntimeError("javac accepted no files")
    key = digest.hexdigest()
    if previous and (previous / "reference.sha256").read_text().strip() != key:
        raise SystemExit(
            "damaged reference or different Spring sources, helper or JDK"
        )
    (work / "reference.sha256").write_text(key + "\n")
    print(
        f"javac accepted {len(accepted)} and excluded {len(files) - len(accepted)} of {len(files)} inputs",
        flush=True,
    )
    return accepted


def check(work, jolt, index, name):
    root = work / str(index)
    cp = work / "empty"
    output = root / "jolt"
    source = SPRING / name
    result = run(
        compile_command(jolt, output, cp, [source]), check=False, timeout=10
    )
    if result.returncode:
        message = result.stderr.decode(errors="replace").replace(
            str(source), source.name
        )
        reason = DIAGNOSTIC.search(message)
        if result.returncode != 1 or not reason or any(output.rglob("*.class")):
            return "compiler failure", f"exit {result.returncode}\n{message}"
        return (
            "unsupported" if reason[4] == "unsupported" else "false rejection"
        ), message
    reference = observe(work, root / "javac", cp, None)
    actual = observe(work, output, cp, None)
    mismatch = difference(reference, actual)
    return ("api mismatch", mismatch) if mismatch else ("verified", "")


def candidates(work, jolt, accepted, jobs):
    def test(case):
        try:
            return check(work, jolt, *case)
        except subprocess.TimeoutExpired as error:
            return "timeout", str(error)
        except RuntimeError as error:
            return "verification failure", str(error)

    counts = Counter()
    with (
        (work / "jolt.tsv").open("w", encoding="utf-8") as report,
        ThreadPoolExecutor(max_workers=jobs) as pool,
    ):
        for n, ((index, name), (status, detail)) in enumerate(
            zip(accepted, pool.map(test, accepted), strict=True), 1
        ):
            counts[status] += 1
            if detail:
                (work / str(index) / "failure.txt").write_text(
                    detail, encoding="utf-8"
                )
            summary = " ".join(detail.split())[:500]
            print(
                index, name, status, summary, sep="\t", file=report, flush=True
            )
            if n % 50 == 0 or n == len(accepted):
                print(f"Jolt {n}/{len(accepted)}: {dict(counts)}", flush=True)
    return counts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jolt", type=Path, default=DEFAULT_JOLT)
    parser.add_argument("--jobs", type=int, default=min(os.cpu_count() or 1, 4))
    parser.add_argument(
        "--reference",
        type=Path,
        help="reuse javac results from a previous report",
    )
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    files, commit = sources()
    jolt = args.jolt.resolve()
    reports = ROOT / "target/compiler-sweep"
    reports.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(dir=reports))
    print(f"Report: {work.relative_to(ROOT)}", flush=True)
    prepare(work, jolt, HERE / "Sweep.java")
    (work / "empty").mkdir()
    accepted = reference(work, args.reference, files)
    binary = hashlib.sha256(jolt.read_bytes()).hexdigest()
    counts = candidates(work, jolt, accepted, args.jobs)
    if hashlib.sha256(jolt.read_bytes()).hexdigest() != binary:
        raise RuntimeError("the Jolt binary changed during the sweep")
    result = {
        "spring": commit,
        "jolt": binary,
        "sources": len(files),
        "javac": len(accepted),
        "results": counts,
    }
    (work / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
    if counts.keys() - {"verified", "unsupported", "false rejection"}:
        return 1
    return 2 if counts["false rejection"] or counts["unsupported"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
