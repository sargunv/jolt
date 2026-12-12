#!/usr/bin/env python3
"""Compare Jolt with isolated javac compile actions in the OpenJDK 25 tests."""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from fnmatch import fnmatchcase
from pathlib import Path

from cases import ROOT
from langtools_inputs import SHA256, TAG, URL, digest, extract, inventory
from oracle import (
    DEFAULT_JOLT,
    DIAGNOSTIC,
    HERE,
    REFERENCE,
    class_paths,
    compile_command,
    difference,
    observe,
    prepare,
    rejected_output_difference,
    run,
)

REPORTS = ROOT / "target/langtools"


def write_json(path, value):
    path.write_text(
        json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )


def fingerprint(work):
    home = Path(os.environ["JAVA_HOME"])
    files = (
        HERE / "Langtools.java",
        HERE / "Inspect.java",
        HERE / "oracle.py",
        HERE / "langtools.py",
        HERE / "langtools_inputs.py",
        home / "release",
        home / "lib/modules",
        work / "sources.txt",
    )
    return {p.name: digest(p) for p in files} | {"archive": SHA256}


def reference_case(work, index, test, row):
    *sources, status = row.split("\t")
    if tuple(sources) != test.sources or status not in {"accepted", "rejected"}:
        raise RuntimeError(f"invalid javac result for {test.path}")
    root = work / str(index)
    if status == "accepted":
        if test.diagnostic:
            return "excluded", "negative compiled in isolation"
        if not any((root / "javac").rglob("*.class")):
            return "excluded", "no class files"
        # Inspect in an isolated JVM, without initializing any test class.
        api = observe(work, root / "javac", work / "empty", None)["api"]
        (root / "javac.api").write_bytes(api)
        return "accepted", hashlib.sha256(api).hexdigest()
    message = (root / "javac.log").read_text(encoding="utf-8")
    error = REFERENCE.search(message)
    if not error or "An exception has occurred in the compiler" in message:
        raise RuntimeError(f"javac failure for {test.path}: {message[:1000]}")
    if not test.diagnostic:
        return "excluded", "positive failed in isolation: " + error[0]
    if error.groups() != test.diagnostic:
        return "excluded", "different isolated diagnostic: " + error[0]
    # The manifest is hashed and copied on --reference. Reused runs need
    # the paths even when the original javac output tree is unavailable.
    return "rejected", json.dumps(
        {"error": error[0], "classes": class_paths(root / "javac")}
    )


def reference(work, tests, previous, jobs):
    (work / "sources.txt").write_text(
        "".join("\t".join(t.sources) + "\n" for t in tests), encoding="utf-8"
    )
    key = fingerprint(work)
    manifest = work / "reference.tsv"
    if previous:
        cache = json.loads(
            (previous / "cache.json").read_text(encoding="utf-8")
        )
        if (
            cache["key"] != key
            or digest(previous / manifest.name) != cache["sha256"]
        ):
            raise RuntimeError(
                "reference cache damaged or JDK, helpers or source selection changed"
            )
        shutil.copyfile(previous / manifest.name, manifest)
        rows = manifest.read_text(encoding="utf-8").splitlines()
        results = []
        for i, (test, row) in enumerate(zip(tests, rows, strict=True)):
            source, status, detail = row.split("\t", 2)
            if source != test.path or status not in {
                "accepted",
                "rejected",
                "excluded",
            }:
                raise RuntimeError(f"invalid cached reference for {test.path}")
            root = work / str(i)
            root.mkdir()
            if status == "accepted":
                api = previous / str(i) / "javac.api"
                if digest(api) != detail:
                    raise RuntimeError(f"damaged reference API for {test.path}")
                shutil.copyfile(api, root / "javac.api")
            results.append((status, detail))
    else:
        run(["java", "-Xmx768m", "-cp", work, "Langtools", work], timeout=300)
        rows = (work / "javac.tsv").read_text(encoding="utf-8").splitlines()

        def inspect(entry):
            index, (test, row) = entry
            return reference_case(work, index, test, row)

        results = []
        with (
            ThreadPoolExecutor(max_workers=jobs) as pool,
            manifest.open("w", encoding="utf-8") as report,
        ):
            for test, (status, detail) in zip(
                tests,
                pool.map(inspect, enumerate(zip(tests, rows, strict=True))),
                strict=True,
            ):
                results.append((status, detail))
                print(
                    test.path, status, detail, sep="\t", file=report, flush=True
                )
                if len(results) % 500 == 0:
                    print(f"Reference {len(results)}/{len(tests)}", flush=True)
    write_json(work / "cache.json", {"key": key, "sha256": digest(manifest)})
    return results


def compare(work, jolt, index, test, expected, detail):
    root = work / str(index)
    output = root / "jolt"
    sources = [work / "src" / path for path in test.sources]
    try:
        result = run(
            compile_command(jolt, output, work / "empty", sources),
            check=False,
            timeout=10,
        )
    except subprocess.TimeoutExpired:
        return "compiler timeout", "exceeded 10 seconds"
    message = result.stderr.decode(errors="replace")
    if message:
        (root / "jolt.log").write_text(message, encoding="utf-8")
    if result.returncode not in (0, 1):
        return "compiler failure", f"exit {result.returncode}\n{message}"
    if result.returncode == 1:
        error = DIAGNOSTIC.search(message)
        if not error:
            return "compiler failure", f"missing diagnostic\n{message}"
        if error[4] == "unsupported":
            return "unsupported", message
        if expected == "accepted":
            return "false rejection", message
        paths = json.loads(detail)["classes"]
        if mismatch := rejected_output_difference(output, paths):
            return "output after error", f"{mismatch}\n{message}"
        if error.groups()[:2] != test.diagnostic[:2] or int(error[3]) < 1:
            return "diagnostic mismatch", message
        return "rejected", message
    # Check even incorrectly accepted sources for secondary verifier failures.
    try:
        actual = observe(work, output, work / "empty", None)
    except (RuntimeError, subprocess.TimeoutExpired) as exc:
        if expected == "rejected":
            return "false acceptance", f"verification also failed: {exc}"
        return "verification failure", str(exc)
    (root / "jolt.api").write_bytes(actual["api"])
    if expected == "rejected":
        return "false acceptance", "emitted classes passed verification"
    diff = difference({"api": (root / "javac.api").read_bytes()}, actual)
    return ("api mismatch", diff) if diff else ("verified", "")


def sweep(work, jolt, tests, reference_rows, jobs):
    entries = [
        (i, test, status, detail)
        for i, (test, (status, detail)) in enumerate(
            zip(tests, reference_rows, strict=True)
        )
        if status != "excluded"
    ]
    if not entries:
        raise RuntimeError("no eligible isolated test cases")

    def check(entry):
        return compare(work, jolt, *entry)

    counts = {"accepted": Counter(), "rejected": Counter()}
    with (
        ThreadPoolExecutor(max_workers=jobs) as pool,
        (work / "jolt.tsv").open("w", encoding="utf-8") as report,
    ):
        print(
            "index",
            "source",
            "javac",
            "result",
            "detail",
            sep="\t",
            file=report,
        )
        for n, (entry, (result, detail)) in enumerate(
            zip(entries, pool.map(check, entries), strict=True), 1
        ):
            i, test, expected, _ = entry
            counts[expected][result] += 1
            if result not in ("verified", "rejected"):
                (work / str(i) / "failure.txt").write_text(
                    detail, encoding="utf-8"
                )
            print(
                i,
                test.path,
                expected,
                result,
                " ".join(detail.split())[:300],
                sep="\t",
                file=report,
                flush=True,
            )
            if n % 250 == 0:
                print(f"Jolt {n}/{len(entries)}", flush=True)
    return counts


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--suite",
        choices=("compile", "main", "multi"),
        default="compile",
        help="single-source, main or multi-source tests (compile only)",
    )
    parser.add_argument("--jolt", type=Path, default=DEFAULT_JOLT)
    parser.add_argument(
        "--reference", type=Path, help="reuse a previous report's javac results"
    )
    parser.add_argument(
        "--case",
        default="*",
        help="glob relative to test/langtools/tools/javac",
    )
    parser.add_argument("--jobs", type=int, default=4)
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")

    REPORTS.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(dir=REPORTS, prefix="run-"))
    print(f"Report {work}", flush=True)
    jolt = args.jolt.resolve()
    binary = digest(jolt)
    prepare(work, jolt, HERE / "Langtools.java")
    (work / "empty").mkdir()
    extract(REPORTS, work / "src")
    selected, excluded = inventory(work / "src", args.suite)
    tests = []
    for test in selected:
        if fnmatchcase(test.path, args.case):
            tests.append(test)
        else:
            excluded[test.path] = "outside selector"
    if not tests:
        parser.error("no tests match --case")
    print(
        f"Selected {len(tests)} of {len(selected)} {args.suite} tests",
        flush=True,
    )
    refs = reference(work, tests, args.reference, args.jobs)
    for test, (status, detail) in zip(tests, refs, strict=True):
        if status == "excluded":
            excluded[test.path] = detail
    with (work / "excluded.tsv").open("w", encoding="utf-8") as report:
        for path, reason in sorted(excluded.items()):
            print(path, reason, sep="\t", file=report)
    counts = sweep(work, jolt, tests, refs, args.jobs)
    if binary != digest(jolt):
        raise RuntimeError("compiler changed during sweep, results invalid")
    totals = {name: counter.total() for name, counter in counts.items()}
    summary = {
        "tag": TAG,
        "url": URL,
        "archive_sha256": SHA256,
        "jolt_sha256": binary,
        "selector": args.case,
        "sources": len(excluded) + sum(totals.values()),
        "suite": args.suite,
        "candidates": len(selected),
        "exclusions": Counter(
            detail.split(": ", 1)[0] for detail in excluded.values()
        ),
        "compared": totals,
        "results": counts,
    }
    write_json(work / "summary.json", summary)
    print(json.dumps(summary, indent=2, sort_keys=True))
    failures = set(counts["accepted"]) | set(counts["rejected"])
    failures -= {"verified", "rejected"}
    if failures - {"unsupported", "false rejection"}:
        return 1
    return 2 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
