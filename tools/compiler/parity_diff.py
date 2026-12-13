#!/usr/bin/env python3
"""Identify gains and regressions between two exact javac parity reports."""

import argparse
import json
from collections import Counter
from pathlib import Path


def read(path):
    summary = json.loads(path.read_bytes())
    cases = {}
    for name, entry in summary["cases"].items():
        root = path.parent / entry["directory"]
        case = json.loads((root / "case.json").read_bytes())
        if (
            case["name"] != name
            or case["status"] != entry["status"]
            or case["status"] not in ("identical", "different")
        ):
            raise ValueError(f"invalid or failed case {name} in {root}")

        reference = case["runs"]["javac"]
        candidate = case["runs"]["candidate"]
        # Only the scratch directory varies in the javac command. Compare
        # every recorded output digest, including raw stderr, as stored.
        command = tuple(
            arg.replace(case.get("reference_root", str(root)), "$CASE")
            for arg in reference["command"]
        )
        inputs = case["inputs"]
        dependencies = tuple(
            tuple(entry["sha256"] for entry in inputs[k])
            for k in ("classpath", "module_path")
        )
        observations = ("exit", "stdout", "stderr")
        identity = (
            command,
            inputs["sources"],
            dependencies,
            tuple(reference[k] for k in observations),
            reference["outputs"],
        )
        matches = {k: reference[k] == candidate[k] for k in observations}
        for file in reference["outputs"].keys() | candidate["outputs"].keys():
            matches["file " + file] = reference["outputs"].get(
                file
            ) == candidate["outputs"].get(file)
        if all(matches.values()) != (case["status"] == "identical"):
            raise ValueError(f"inconsistent result for {name} in {root}")
        cases[name] = identity, matches
    if not cases:
        raise ValueError(f"empty report {path}")
    return summary["jdk"], cases


def compare(before, after):
    jdk, old = read(before)
    current, new = read(after)
    if jdk != current:
        raise ValueError("the pinned JDK differs between runs")
    counts = Counter()
    for name in sorted(old.keys() | new.keys()):
        if name not in old or name not in new:
            change = "added" if name in new else "removed"
            print(change, name, sep="\t")
            counts[change] += 1
            continue
        reference, previous = old[name]
        other, actual = new[name]
        if reference != other:
            raise ValueError(
                f"different inputs or javac observations for {name}"
            )
        for key in sorted(previous.keys() | actual.keys()):
            # An extra output violates parity only in runs where it exists.
            if previous.get(key, True) == actual.get(key, True):
                continue
            change = "gain" if actual.get(key, True) else "regression"
            print(change, name, key, sep="\t")
            counts[change] += 1
    print(
        f"{len(old.keys() & new.keys())} shared cases, "
        f"{counts['added']} added, {counts['removed']} removed, "
        f"{counts['gain']} observations gained, {counts['regression']} regressed"
    )
    return int(bool(counts["removed"] or counts["regression"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path, help="baseline summary.json")
    parser.add_argument("after", type=Path, help="candidate summary.json")
    args = parser.parse_args()
    try:
        return compare(args.before.resolve(), args.after.resolve())
    except (OSError, ValueError, KeyError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    raise SystemExit(main())
