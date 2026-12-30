#!/usr/bin/env python3
"""Differentially compile, verify, inspect and run Java 25 programs."""

import argparse
import difflib
import hashlib
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from fnmatch import fnmatchcase
from pathlib import Path

from adversarial_cases import adversarial
from integration_cases import integration
from literal_cases import literal_cases
from cases import (
    LIBRARY,
    ROOT,
    Case,
    core,
    frontier,
    library,
    semantics,
    spring,
)

HERE = Path(__file__).resolve().parent
DEFAULT_JOLT = (
    ROOT / "target/release" / ("jolt.exe" if os.name == "nt" else "jolt")
)
JAVAC = ["javac", "-proc:none", "-encoding", "UTF-8", "-XDrawDiagnostics"]
DIAGNOSTIC = re.compile(
    r"([^/\\\n]+\.java):(\d+):(\d+): (error|unsupported): \S"
)
REFERENCE = re.compile(
    r"([^/\\\n]+\.java):(\d+):(\d+): compiler\.err\.([\w.-]+)"
)
TIMEOUT = 30


def run(command, *, check=True, timeout=TIMEOUT, env=None):
    result = subprocess.run(
        command,
        capture_output=True,
        stdin=subprocess.DEVNULL,
        timeout=timeout,
        env=env,
    )
    if check and result.returncode:
        raise RuntimeError(
            f"{command[0]} exited {result.returncode}\n"
            + result.stderr.decode(errors="replace")
        )
    return result


def prepare(work, jolt, *helpers):
    # The compiler and oracle must read the same JDK and no ambient classpath.
    for var in (
        "CLASSPATH",
        "JDK_JAVA_OPTIONS",
        "JDK_JAVAC_OPTIONS",
        "JAVA_TOOL_OPTIONS",
        "_JAVA_OPTIONS",
    ):
        os.environ.pop(var, None)
    home = Path(run(["mise", "where", "java"]).stdout.decode().strip())
    os.environ["JAVA_HOME"] = str(home)
    os.environ["PATH"] = os.pathsep.join(
        [str(home / "bin"), os.environ["PATH"]]
    )
    for name in ("javac", "java", "jar"):
        path = shutil.which(name)
        if not path or Path(path).resolve().parent != (home / "bin").resolve():
            raise SystemExit(f"missing {name} under {home}, run mise install")
    version = run(["javac", "-version"]).stdout.decode().strip()
    if not version.startswith("javac 25."):
        raise SystemExit(f"expected JDK 25, found {version}")
    if jolt:
        run([jolt, "compile", "--help"])
    print(f"{version} vs {jolt or 'javac (oracle self-test)'}", flush=True)
    run([*JAVAC, "-d", work, HERE / "Inspect.java", *helpers])


def write_sources(root, sources):
    paths = []
    for name, text in sources.items():
        path = root / name
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_text(text, encoding="utf-8", newline="\n")
        paths.append(path)
    return paths


def compile_command(jolt, output, classpath, files, module_path=""):
    compiler = [jolt, "compile"] if jolt else JAVAC
    options = [
        *compiler,
        "-d",
        output,
        "--class-path" if not jolt else "--classpath",
        classpath,
        *(["--module-path", module_path] if module_path else []),
    ]
    return with_sources(options, output, files, javac=not jolt)


def with_sources(options, output, files, *, javac=False):
    command = [*options, *files]
    # CreateProcess limits the whole command line to 32,767 UTF-16 units.
    # Leave room for flags added by callers. Preserve the order of the batch.
    if (
        os.name == "nt"
        and len(subprocess.list2cmdline(command).encode("utf-16-le")) > 60000
    ):
        manifest = output.with_name(output.name + ".sources")
        paths = [Path(file).as_posix() for file in command[len(options) :]]
        lines = [f'"{path}"' for path in paths] if javac else paths
        manifest.write_text("\n".join(lines) + "\n", encoding="utf-8")
        if javac:
            return [*options, f"@{manifest}"]
        return [*options, "--source-list", manifest]
    return command


def class_paths(output):
    """A rejected batch can still contain fully generated top-level classes."""
    return sorted(
        path.relative_to(output).as_posix()
        for path in output.rglob("*.class")
        if path.is_file()
    )


def rejected_output_difference(output, expected):
    actual = class_paths(output)
    if actual != expected:
        return f"expected class paths {expected}, got {actual}"
    return None


def fingerprint(output):
    files = sorted(output.rglob("*.class"))
    if not files:
        raise RuntimeError(f"no class files in {output}")
    digest = hashlib.sha256()
    size = 0
    for file in files:
        data = file.read_bytes()
        digest.update(file.relative_to(output).as_posix().encode())
        digest.update(hashlib.sha256(data).digest())
        size += len(data)
    return digest.digest(), size, len(files)


def check_order(root, jolt, classpath, files, expected, module_path=""):
    """Perturb parallel worker boundaries outside any timed runs."""
    if len(files) < 2:
        return
    shuffled = files.copy()
    random.Random(2501).shuffle(shuffled)
    for name, order in (("reversed", reversed(files)), ("shuffled", shuffled)):
        output = root / name
        run(
            compile_command(jolt, output, classpath, order, module_path),
            env={**os.environ, "PATH": str(root / "no-tools")},
        )
        if fingerprint(output) != expected:
            raise RuntimeError(f"Jolt output changed with {name} source order")


def observe(
    work,
    output,
    classpath,
    main,
    client=None,
    client_compiler=None,
    *,
    assertions=False,
    inspect_options=(),
):
    """Verify every class, then compare API and exact observable output."""
    cp = os.pathsep.join(map(str, [output, classpath]))
    java = ["java", "-Xverify:all", "-cp"]
    # Give the verifier its own loader. The output can itself contain an
    # Inspect.class, and must never resolve a missing dependency from work.
    api = run(
        [
            *java,
            work,
            *inspect_options,
            "Inspect",
            output,
            *str(classpath).split(os.pathsep),
        ]
    )
    if main is None:
        return {"api": api.stdout}
    if client:
        suffix = "-jolt-client" if client_compiler else "-javac-client"
        root = output.with_name(output.name + suffix)
        paths = write_sources(root / "src", {"Client.java": client})
        run(compile_command(client_compiler, root, cp, paths))
        result = observe(work, root, cp, main, assertions=assertions)
        result["client_api"] = result.pop("api")
        result["api"] = api.stdout
        return result
    results = {"api": api.stdout}
    for options in ((), ("-ea",)) if assertions else ((),):
        command = (
            [
                "java",
                "-Xverify:all",
                "--module-path",
                output,
                *options,
                "-m",
                main,
            ]
            if "/" in main
            else [*java, cp, *options, main]
        )
        executed = run(command, timeout=5)
        suffix = " -ea" if options else ""
        results["stdout" + suffix] = executed.stdout
        results["stderr" + suffix] = executed.stderr
    return results


def difference(expected, actual):
    for key, value in expected.items():
        if value == actual[key]:
            continue
        lines = difflib.unified_diff(
            value.decode(errors="replace").splitlines(keepends=True),
            actual[key].decode(errors="replace").splitlines(keepends=True),
            f"javac/{key}",
            f"jolt/{key}",
            n=1,
        )
        return f"different {key}\n" + "".join(lines)[:1600]
    return None


def dependency_paths(case: Case, root):
    """Return the compiler classpath, module path and inspection/client classpath."""
    empty = root / "empty"
    empty.mkdir()
    if case.classpath or case.module_path:
        if case.dependency or (case.main is not None) != bool(case.client):
            raise ValueError(
                "external dependencies require compile-only sources or a local client"
            )
        cp = os.pathsep.join(map(str, case.classpath)) or empty
        mp = os.pathsep.join(map(str, case.module_path))
        runtime = os.pathsep.join(map(str, case.classpath + case.module_path))
        return cp, mp, runtime
    if not case.dependency:
        return empty, "", empty
    files = write_sources(root / "dependency", LIBRARY)
    classes = root / "library"
    run(compile_command(None, classes, empty, files))
    if case.dependency == "directory":
        return classes, "", classes
    if case.dependency != "jar":
        raise ValueError(f"unknown local dependency: {case.dependency}")
    jar = root / "library.jar"
    # Keep the dependency byte-identical across independent parity reports.
    run(
        [
            "jar",
            "--create",
            "--date=2000-01-01T00:00:00Z",
            "--file",
            jar,
            "-C",
            classes,
            ".",
        ]
    )
    return jar, "", jar


def compare(case: Case, root, work, jolt):
    files = write_sources(root / "src", case.sources)
    cp, mp, classpath = dependency_paths(case, root)
    reference = root / "javac"
    candidate = root / "candidate"
    ref = run(compile_command(None, reference, cp, files, mp), check=False)
    reason = REFERENCE.search(ref.stderr.decode(errors="replace"))
    if case.error:
        if ref.returncode != 1 or not reason or reason[4] != case.error:
            raise RuntimeError(
                f"expected javac rejection {case.error}: {ref.stderr!r}"
            )
    elif ref.returncode:
        raise RuntimeError(f"invalid positive fixture: {ref.stderr!r}")

    result = run(
        compile_command(jolt, candidate, cp, files, mp),
        check=False,
        env={**os.environ, "PATH": str(root / "no-tools")} if jolt else None,
    )
    stderr = result.stderr.decode(errors="replace")
    diagnostic = (DIAGNOSTIC if jolt else REFERENCE).search(stderr)
    if result.returncode:
        if result.returncode != 1 or not diagnostic:
            return "compiler failure", f"exit {result.returncode}\n{stderr}"
        if jolt and diagnostic[4] == "unsupported":
            return "unsupported", stderr
        if not case.error:
            return "false rejection", stderr
        if mismatch := rejected_output_difference(
            candidate, class_paths(reference)
        ):
            return "output after error", f"{mismatch}\n{stderr}"
        if (
            diagnostic.groups()[:2] != reason.groups()[:2]
            or int(diagnostic[3]) < 1
        ):
            return "wrong location", f"expected {reason[0]}\n{stderr}"
        return "rejected", ""
    if case.error:
        return "false acceptance", f"expected {reason[0]}"
    expected = observe(
        work,
        reference,
        classpath,
        case.main,
        case.client,
        assertions=case.assertions,
        inspect_options=case.inspect_options,
    )
    actual = observe(
        work,
        candidate,
        classpath,
        case.main,
        case.client,
        assertions=case.assertions,
        inspect_options=case.inspect_options,
    )
    if mismatch := difference(expected, actual):
        return "mismatch", mismatch
    if jolt and len(files) > 1:
        check_order(root, jolt, cp, files, fingerprint(candidate), mp)
    if case.client and jolt:
        for output in (reference, candidate):
            linked = observe(
                work,
                output,
                classpath,
                case.main,
                case.client,
                jolt,
                assertions=case.assertions,
            )
            if mismatch := difference(expected, linked):
                return (
                    "mismatch",
                    f"Jolt client with {output.name} library: {mismatch}",
                )
    return "accepted", ""


def selected(args):
    if args.suite in ("core", "local", "all"):
        yield from core(args.seed, args.count)
    if args.suite in ("frontier", "local", "all"):
        yield from frontier()
    if args.suite in ("semantics", "local", "all"):
        yield from semantics()
        yield from literal_cases()
        yield from adversarial()
    if args.suite in ("integration", "local", "all"):
        yield from integration()
    if args.suite in ("spring", "all"):
        yield from spring()
    if args.suite in ("library", "all"):
        yield from library(args.case)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    candidate = parser.add_mutually_exclusive_group()
    candidate.add_argument(
        "--self-test", action="store_true", help="use javac on both sides"
    )
    candidate.add_argument("--jolt", type=Path, default=DEFAULT_JOLT)
    parser.add_argument(
        "--suite",
        choices=[
            "core",
            "local",
            "frontier",
            "semantics",
            "integration",
            "spring",
            "library",
            "all",
        ],
        default="core",
    )
    parser.add_argument(
        "--case",
        default="*",
        help="case name or glob, within the selected suite",
    )
    parser.add_argument(
        "--jobs",
        type=int,
        default=min(os.cpu_count() or 1, 4),
        help="parallel cases (default up to 4)",
    )
    parser.add_argument("--seed", type=int, default=2501)
    parser.add_argument(
        "--count", type=int, default=64, help="generated methods, 1..512"
    )
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    if not 1 <= args.count <= 512:
        parser.error("--count must be in 1..512")
    cases = [
        case for case in selected(args) if fnmatchcase(case.name, args.case)
    ]
    if not cases:
        parser.error("no matching cases")
    if len({c.name for c in cases}) != len(cases):
        parser.error("duplicate case names")
    jolt = None if args.self_test else args.jolt.resolve()
    reports = ROOT / "target/compiler-oracle"
    reports.mkdir(parents=True, exist_ok=True)
    counts = Counter()
    with tempfile.TemporaryDirectory(dir=reports) as temp:
        work = Path(temp)
        prepare(work, jolt)
        print(f"seed={args.seed} count={args.count} cases={len(cases)}")

        def check(case):
            try:
                return compare(case, work / case.name, work, jolt)
            except (RuntimeError, subprocess.TimeoutExpired) as error:
                return "failure", str(error)

        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            for case, (status, detail) in zip(
                cases, pool.map(check, cases), strict=True
            ):
                root = work / case.name
                counts[status] += 1
                print(f"{case.name}: {status}", flush=True)
                if status not in ("accepted", "rejected"):
                    (root / "failure.txt").write_text(detail, encoding="utf-8")
                    failure = reports / f"{case.name}-{work.name}"
                    root.rename(failure)
                    print(detail[:2000].strip())
                    print(f"repro: {failure.relative_to(ROOT)}", flush=True)
    print(", ".join(f"{n} {status}" for status, n in counts.items()))
    return int(counts["accepted"] + counts["rejected"] != len(cases))


if __name__ == "__main__":
    sys.exit(main())
