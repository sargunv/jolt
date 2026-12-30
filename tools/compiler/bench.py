#!/usr/bin/env python3
"""Time clean builds of generated Java or a pinned library, checking every output."""

import argparse
import hashlib
import os
import platform
import statistics
import tempfile
import time
from pathlib import Path

import sweep
from parity import manifest, pinned_jdk
from cases import Case, library, spring
from libraries import LIBRARIES
from oracle import (
    DEFAULT_JOLT,
    HERE,
    check_order,
    compile_command,
    dependency_paths,
    difference,
    fingerprint,
    observe,
    prepare,
    run,
    with_sources,
    write_sources,
)


def workload(name, count):
    if name == "spring":
        sources = {
            file: text
            for case in spring()
            for file, text in case.sources.items()
        }
        return Case("spring", sources, None)
    if name:
        (case,) = library(name)
        return case
    # One entry point makes every generated method observable. Compile the
    # caller first to exercise cross-file resolution. No annotation processors.
    calls = "\n".join(f"        x = C{i}.mix(x);" for i in range(count))
    main = f"""
    public static void main(String[] args) {{
        int x = 17;
{calls}
        System.out.println(x);
    }}
"""
    generated = {
        f"C{i}.java": f"""package bench;
public class C{i} {{
    public static int mix(int x) {{
        int n = x * 31 + {i};
        if ((n & 1) == 0) return n >>> 7;
        return n ^ (n << 11);
    }}
{main if i == 0 else ""}}}
"""
        for i in range(count)
    }
    return Case("generated", generated, "bench.C0")


def benchmark(work, jolt, warm_jolt, case, warmups, runs):
    files = write_sources(work / "src", case.sources)
    count = len(files)
    cp, mp, classpath = dependency_paths(case, work)
    if case.classpath:
        print("Class path:", ", ".join(p.name for p in case.classpath))
    if case.module_path:
        print("Module path:", ", ".join(p.name for p in case.module_path))
    print(f"{platform.platform()}, {os.cpu_count()} CPUs")
    print(
        f"{case.name}, {count} Java files, {sum(p.stat().st_size for p in files)} bytes"
    )
    print(f"{warmups} warmups, {runs} timed builds, median wall time")
    rounds = runs + warmups
    commands = {"javac CLI": None, "jolt CLI": jolt}
    times = {name: [] for name in commands}
    fingerprints = {}
    expected = None
    for i in range(rounds):
        # Alternate command order after the first (validation) round.
        for name in reversed(commands) if i % 2 else commands:
            output = work / f"{name}-{i}"
            output.mkdir()
            command = compile_command(commands[name], output, cp, files, mp)
            start = time.perf_counter_ns()
            run(command)
            elapsed = time.perf_counter_ns() - start
            if i >= warmups:
                times[name].append(elapsed)
            digest = fingerprint(output)
            if i == 0:
                actual = observe(
                    work,
                    output,
                    classpath,
                    case.main,
                    inspect_options=case.inspect_options,
                )
                if expected is None:
                    expected = actual
                if error := difference(expected, actual):
                    raise RuntimeError(error)
                fingerprints[name] = digest
            elif digest != fingerprints[name]:
                raise RuntimeError(
                    f"{name} output changed between identical runs"
                )

    # Reuse only the classpath or file manager. Each build must emit the
    # same bytes as that compiler's first fresh-process build.
    for compiler, command in [
        ("javac", ["java", "-cp", work, "Warm"]),
        ("jolt", [warm_jolt]),
    ]:
        warm = work / f"warm-{compiler}"
        warm.mkdir()
        result = run(
            with_sources([*command, str(rounds), warm, cp, mp], warm, files),
            timeout=120,
        )
        elapsed = [int(line) for line in result.stdout.splitlines()]
        if len(elapsed) != rounds:
            raise RuntimeError(f"expected {rounds} samples from {compiler}")
        reference = fingerprints[f"{compiler} CLI"]
        for i in range(rounds):
            if fingerprint(warm / str(i)) != reference:
                raise RuntimeError(
                    f"warm {compiler} output differs from its CLI"
                )
        name = f"{compiler} API (warm)"
        times[name] = elapsed[warmups:]
        fingerprints[name] = reference
    check_order(work, jolt, cp, files, fingerprints["jolt CLI"], mp)
    print(
        f"Verified classes: javac {fingerprints['javac CLI'][2]}, Jolt {fingerprints['jolt CLI'][2]}"
    )
    reference = manifest(work / "javac CLI-0")
    candidate = manifest(work / "jolt CLI-0")
    shared = reference.keys() & candidate.keys()
    identical = sum(reference[p] == candidate[p] for p in shared)
    print(
        f"Output files vs javac: {identical} identical, "
        f"{len(shared) - identical} changed, "
        f"{len(reference) - len(shared)} missing, "
        f"{len(candidate) - len(shared)} extra"
    )
    for name, ns in times.items():
        print(
            f"{name:16} {statistics.median(ns) / 1e6:9.3f} ms, {fingerprints[name][1]} class bytes"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jolt", type=Path, default=DEFAULT_JOLT)
    parser.add_argument(
        "--warm-jolt",
        type=Path,
        help="release build of jolt_cli.warm.main",
    )
    inputs = parser.add_mutually_exclusive_group()
    inputs.add_argument("--files", type=int, default=100)
    inputs.add_argument("--library", choices=["fnv", *LIBRARIES, "spring"])
    inputs.add_argument(
        "--spring-reference",
        type=Path,
        help="build every file javac accepted in the specified Spring sweep together",
    )
    parser.add_argument("--warmups", type=int, default=3)
    parser.add_argument("--runs", type=int, default=7)
    args = parser.parse_args()
    if args.warm_jolt is None:
        if args.jolt.resolve() != DEFAULT_JOLT.resolve():
            parser.error("a custom --jolt requires its matching --warm-jolt")
        args.warm_jolt = DEFAULT_JOLT.with_stem("warm")
    if not 1 <= args.files <= 2000 or args.runs < 1 or args.warmups < 1:
        parser.error("expected 1..2000 files, at least one warmup and one run")
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        jolt = args.jolt.resolve()
        warm_jolt = args.warm_jolt.resolve()
        prepare(work, jolt, HERE / "Warm.java")
        jdk = pinned_jdk()
        print(
            f"JDK {jdk['release']['JAVA_RUNTIME_VERSION']} {jdk['release']['SOURCE']}"
        )
        binaries = {
            path: hashlib.sha256(path.read_bytes()).hexdigest()
            for path in (jolt, warm_jolt)
        }
        for binary, digest in binaries.items():
            print(f"{digest}  {binary}")
        if args.spring_reference:
            files, _ = sweep.sources()
            accepted = sweep.reference(work, args.spring_reference, files)
            case = Case(
                "Spring standalone batch",
                {
                    p: (sweep.SPRING / p).read_text(encoding="utf-8")
                    for _, p in accepted
                },
                None,
            )
        else:
            case = workload(args.library, args.files)
        benchmark(work, jolt, warm_jolt, case, args.warmups, args.runs)
        for binary, digest in binaries.items():
            if hashlib.sha256(binary.read_bytes()).hexdigest() != digest:
                raise RuntimeError(f"{binary} changed during the benchmark")


if __name__ == "__main__":
    main()
