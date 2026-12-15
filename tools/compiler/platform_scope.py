#!/usr/bin/env python3
"""Probe every system module and package from the unnamed module."""

from collections import Counter

from module_path import compile_files, run_suite
from oracle import HERE, run, write_sources


def check(work, jolt):
    inputs = (
        run(["java", "-cp", work, "PlatformScope"]).stdout.decode().splitlines()
    )
    if len(set(inputs)) != len(inputs) or not {
        "import module java.base;",
        "import java.lang.*;",
        "package java.lang;",
    }.issubset(inputs):
        raise RuntimeError("missing or duplicate platform probes")
    sources = {
        f"{i}/Probe.java": f"{line}\nclass Probe {{}}\n"
        for i, line in enumerate(inputs)
    }
    paths = write_sources(work / "src", sources)
    (work / "sources.txt").write_text("\n".join(sources), encoding="utf-8")
    run(["java", "-cp", work, "Sweep", work, work / "src"], timeout=180)
    reference = (
        (work / "reference.tsv").read_text(encoding="utf-8").splitlines()
    )
    counts = Counter()
    mismatches = []
    for i, (name, row) in enumerate(zip(sources, reference, strict=True)):
        file, status, reason = row.split("\t", 2)
        if name != file or status not in ("accepted", "excluded"):
            raise RuntimeError(f"invalid javac result for {name}")
        root = work / str(i)
        root.mkdir(exist_ok=True)
        classes = list((root / "javac").rglob("*.class"))
        error = None
        if status == "excluded":
            position, code, _ = reason.split(": ", 2)
            if (
                not position.startswith("1:")
                or not code.startswith("compiler.err.")
                or classes
            ):
                raise RuntimeError(
                    f"unexpected javac failure for {name}: {reason}"
                )
            error = code.removeprefix("compiler.err.")
        elif len(classes) != 1:
            raise RuntimeError(f"missing or extra javac output for {name}")
        output = root / "candidate"
        try:
            site = compile_files(work, jolt, output, [paths[i]], (), (), error)
            if error:
                if site != ("Probe.java", "1"):
                    raise RuntimeError(f"unexpected diagnostic location {site}")
            elif [p.relative_to(output) for p in output.rglob("*.class")] != [
                classes[0].relative_to(root / "javac")
            ]:
                raise RuntimeError("missing or extra class output")
        except RuntimeError as e:
            mismatches.append(f"{inputs[i]} expected {error or 'success'}: {e}")
            continue
        counts["rejected" if error else "accepted"] += 1
    print(
        f"{len(inputs)} platform probes, {dict(counts)}, {len(mismatches)} mismatches"
    )
    if mismatches:
        raise RuntimeError("\n".join(mismatches))


if __name__ == "__main__":
    raise SystemExit(
        run_suite(
            __doc__,
            "compiler-platform",
            check,
            HERE / "PlatformScope.java",
            HERE / "Sweep.java",
        )
    )
