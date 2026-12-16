#!/usr/bin/env python3
"""Find regressions between two completed OpenJDK compiler sweeps."""

import argparse
import json
from collections import Counter
from pathlib import Path

from langtools_inputs import digest

MATCH = {"verified", "rejected"}
# A sweep can make progress on one case while shipping bad code for another.
# Report each new failure independently, including on previously unsupported inputs.
SEVERE = {
    "false acceptance",
    "verification failure",
    "api mismatch",
    "compiler failure",
    "compiler timeout",
    "output after error",
}


def read(work):
    summary = json.loads((work / "summary.json").read_text(encoding="utf-8"))
    cache = json.loads((work / "cache.json").read_text(encoding="utf-8"))
    manifest = work / "reference.tsv"
    if (
        digest(manifest) != cache["sha256"]
        or digest(work / "sources.txt") != cache["key"]["sources.txt"]
    ):
        raise ValueError(f"corrupt reference in {work}")
    expected = {}
    for index, line in enumerate(
        manifest.read_text(encoding="utf-8").splitlines()
    ):
        name, status, _ = line.split("\t", 2)
        if status != "excluded":
            expected[index] = (name, status)
    counts = {"accepted": Counter(), "rejected": Counter()}
    rows = {}
    with (work / "jolt.tsv").open(encoding="utf-8") as report:
        if next(report, "").strip() != "index\tsource\tjavac\tresult\tdetail":
            raise ValueError(f"unexpected report header in {work}")
        for line in report:
            index, name, javac, result, detail = line.split("\t", 4)
            if expected.pop(int(index), None) != (name, javac) or name in rows:
                raise ValueError(f"unexpected result for {name} in {work}")
            counts[javac][result] += 1
            if result == "false acceptance" and detail.startswith(
                "verification also failed"
            ):
                result = "verification failure"
            rows[name] = result
    if expected or counts != summary["results"] or not rows:
        raise ValueError(f"incomplete or inconsistent sweep in {work}")
    key = cache["key"]
    return (
        cache["sha256"],
        key["archive"],
        key["release"],
        key["modules"],
        key["sources.txt"],
    ), rows


def compare(before, after):
    original, old = read(before)
    current, new = read(after)
    if original != current or old.keys() != new.keys():
        raise ValueError(
            "reports differ in JDK, selection or javac observations"
        )
    gained = regressions = changed = 0
    for name, result in new.items():
        previous = old[name]
        if previous == result:
            continue
        changed += 1
        if result in MATCH:
            gained += 1
            label = "match"
        elif previous in MATCH or result in SEVERE:
            regressions += 1
            label = "regression"
        else:
            label = "changed"
        print(label, name, previous, result, sep="\t")
    print(
        f"{len(new)} cases, {changed} changed, {gained} new matches, {regressions} regressions"
    )
    return int(regressions != 0)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path)
    parser.add_argument("after", type=Path)
    args = parser.parse_args()
    try:
        raise SystemExit(compare(args.before, args.after))
    except (OSError, ValueError, KeyError) as exc:
        parser.error(str(exc))
