#!/usr/bin/env python3
"""Require byte-for-byte javac 25.0.3 outputs, including diagnostics."""

import argparse
import difflib
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import tempfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from fnmatch import fnmatchcase
from pathlib import Path
from zipfile import ZipFile

import oracle
from cases import ROOT, Case, core
from clients import CLIENTS, client_case
from langtools_inputs import SHA256, TAG, URL, digest, extract, inventory
from parity_cases import extended, parity

RELEASE = {
    "IMPLEMENTOR": "Azul Systems, Inc.",
    "IMPLEMENTOR_VERSION": "Zulu25.34+17-CA",
    "JAVA_RUNTIME_VERSION": "25.0.3+9-LTS",
    "JAVA_VERSION": "25.0.3",
    "SOURCE": ".:git:a6c8c3aa940a",
}
COMPILER_SHA256 = (
    "ea09acb03877303a59a8bf1603c0f1c99b71d770b2f503a502ca3730f29f233a"
)
DIAGNOSTIC = re.compile(
    r"^(?:(.+?):(\d+):(\d+): |- )(compiler\.(?:err|warn|note)\.[\w.-]+)(?:: (.*))?$"
)


def pinned_jdk():
    home = Path(os.environ["JAVA_HOME"])
    release = dict(
        re.findall(
            r'^([A-Z_]+)="(.*)"$',
            (home / "release").read_text(encoding="utf-8"),
            re.MULTILINE,
        )
    )
    for key, expected in RELEASE.items():
        if release.get(key) != expected:
            raise ValueError(
                f"expected {key}={expected}, got {release.get(key)}"
            )
    # Exclude ZIP timestamps, compression, directory entries and other modules.
    sources = hashlib.sha256()
    with ZipFile(home / "lib/src.zip") as archive:
        names = sorted(
            entry.filename
            for entry in archive.infolist()
            if entry.filename.startswith("jdk.compiler/") and not entry.is_dir()
        )
        for name in names:
            sources.update(name.encode() + b"\0")
            sources.update(hashlib.sha256(archive.read(name)).digest())
    if sources.hexdigest() != COMPILER_SHA256:
        raise ValueError(
            f"unexpected jdk.compiler source SHA-256: {sources.hexdigest()}"
        )
    version = oracle.run(["javac", "-version"]).stdout.decode().strip()
    if version != "javac " + RELEASE["JAVA_VERSION"]:
        raise ValueError(f"unexpected javac version: {version}")
    suffix = ".exe" if os.name == "nt" else ""
    tools = [
        f"bin/{tool}{suffix}" for tool in ("java", "javac", "javap", "jar")
    ]
    return {
        "home": str(home),
        "release": release,
        "version": version,
        "sha256": {
            name: digest(home / name)
            for name in ["release", "lib/modules", *tools]
        },
        "jdk.compiler": {
            "entries": len(names),
            "sha256": sources.hexdigest(),
            "algorithm": "SHA256 of sorted jdk.compiler/ files: UTF-8 ZIP name, NUL, raw SHA256 of bytes",
        },
    }


def manifest(root):
    paths = {}
    # Path.rglob suppresses I/O errors. An unreadable directory must fail.
    stack = [root]
    while stack:
        file = stack.pop()
        if file.is_symlink():
            raise ValueError(f"unexpected symbolic link: {file}")
        if file.is_dir():
            stack.extend(file.iterdir())
        elif file.is_file():
            paths[file.relative_to(root).as_posix()] = digest(file)
        else:
            raise ValueError(f"unexpected path: {file}")
    return dict(sorted(paths.items()))


def dependencies(search_path):
    result = []
    if not search_path:
        return result
    for name in str(search_path).split(os.pathsep):
        path = Path(name)
        result.append(
            {
                "path": name,
                "sha256": manifest(path) if path.is_dir() else digest(path),
            }
        )
    return result


def diagnostics(data):
    # An index for inspection. Even unrecognized lines count in the byte check.
    for line in data.decode("utf-8", errors="replace").splitlines():
        if match := DIAGNOSTIC.fullmatch(line):
            file, row, column, key, args = match.groups()
            yield {
                "file": file,
                "line": int(row) if row else None,
                "column": int(column) if column else None,
                "key": key,
                "arguments": args,
            }


def compile_once(root, jolt, files, cp, mp):
    output = root / "out"
    output.mkdir(parents=True)
    command = oracle.compile_command(jolt, output, cp, files, mp)
    env = None
    if jolt:
        command.insert(2, "--draw-diagnostics")
        env = {**os.environ, "PATH": str(root / "no-tools")}
    result = oracle.run(command, check=False, env=env)
    (root / "stdout").write_bytes(result.stdout)
    (root / "stderr").write_bytes(result.stderr)
    return {
        "command": list(map(str, command)),
        "path": (env or os.environ)["PATH"],
        "exit": result.returncode,
        "stdout": hashlib.sha256(result.stdout).hexdigest(),
        "stderr": hashlib.sha256(result.stderr).hexdigest(),
        "diagnostics": list(diagnostics(result.stderr)),
        "outputs": manifest(output),
    }


def first_difference(left, right):
    for index, (a, b) in enumerate(zip(left, right)):
        if a != b:
            return index
    return min(len(left), len(right))


def compare(root, runs, name):
    reference, candidate = runs["javac"], runs[name]
    left, right = root / "javac", root / name
    mismatch = {}
    if reference["exit"] != candidate["exit"]:
        mismatch["exit"] = [reference["exit"], candidate["exit"]]
    for stream in ("stderr", "stdout"):
        a = (left / stream).read_bytes()
        b = (right / stream).read_bytes()
        if a != b:
            mismatch[stream] = first_difference(a, b)
    if reference["diagnostics"] != candidate["diagnostics"]:
        mismatch["diagnostics"] = first_difference(
            reference["diagnostics"], candidate["diagnostics"]
        )

    expected, actual = reference["outputs"].keys(), candidate["outputs"].keys()
    if missing := expected - actual:
        mismatch["missing"] = sorted(missing)
    if extra := actual - expected:
        mismatch["extra"] = sorted(extra)
    for path in sorted(expected & actual):
        a = (left / "out" / path).read_bytes()
        b = (right / "out" / path).read_bytes()
        if a != b:
            mismatch.setdefault("changed", {})[path] = first_difference(a, b)
    return mismatch


def explain(root, name, mismatch):
    """Show one differing class. javap never participates in the verdict."""
    path = next(
        (p for p in mismatch.get("changed", {}) if p.endswith(".class")), None
    )
    if not path:
        return
    texts = []
    for side in ("javac", name):
        result = oracle.run(
            ["javap", "-v", "-p", root / side / "out" / path], check=False
        )
        data = result.stdout + result.stderr
        (root / side / "javap.txt").write_bytes(data)
        texts.append(data.splitlines(keepends=True))
    # Bound difflib on generated classes. Both complete dumps stay on disk.
    limit = 2000
    delta = difflib.diff_bytes(
        difflib.unified_diff,
        texts[0][:limit],
        texts[1][:limit],
        f"javac/{path}".encode(),
        f"{name}/{path}".encode(),
    )
    with (root / f"{name}.javap.diff").open("wb") as file:
        file.writelines(delta)
        if any(len(lines) > limit for lines in texts):
            file.write(
                b"\nDiff limited to first 2000 lines; see full javap.txt files.\n"
            )


def inputs(root, cp, mp):
    return {
        "sources": manifest(root / "src"),
        "classpath": dependencies(cp),
        "module_path": dependencies(mp),
    }


def saved_references(path, summary, cases):
    """Accept only original reports from the same suite and toolchain."""
    original = json.loads(path.read_bytes())
    for key in ("jdk", "cwd", "platform", "environment"):
        if original[key] != summary[key]:
            raise ValueError(f"reference {key} changed")
    suite = summary["options"]["suite"]
    if (
        original["options"]["suite"] != suite
        or original["options"].get("reference")
        or "failure" in original
        or original["counts"]["cases"]["failure"]
        or (
            suite.startswith("langtools-")
            and original["langtools"]["sha256"] != SHA256
        )
    ):
        raise ValueError("expected a fresh reference for the same suite")
    roots = {}
    for case in cases:
        name = f"client/{case.name}" if suite == "clients" else case.name
        entry = original["cases"].get(name)
        if not entry or entry["status"] not in ("identical", "different"):
            raise ValueError(f"missing or failed reference for {case.name}")
        roots[case.name] = path.parent / str(int(entry["directory"]))
    return roots


def reuse_pair(case, saved, root, report, *, library):
    # Regenerate every command from the current selector. Never execute a
    # command from a report. Use the original source paths for both compilers.
    directory = saved.parent if library else saved
    old = json.loads((directory / "case.json").read_bytes())
    if library:
        old = old["library"]
    files = [saved / "src" / name for name in case.sources]
    # Derive external paths from the selector, including their order. Build
    # local dependencies again and check the bytes at the original path.
    cp, mp, _ = oracle.dependency_paths(case, root)
    expected = inputs(root, cp, mp)
    if not case.classpath:
        cp = saved / Path(cp).relative_to(root)
        expected["classpath"][0]["path"] = str(cp)
    if (
        old["name"] != case.name
        or old["inputs"] != expected
        or inputs(saved, cp, mp) != expected
    ):
        raise ValueError("reference inputs changed")
    report["reference_root"] = str(saved)
    report["inputs"] = expected
    for side in ("javac", "repeat"):
        run = old["runs"][side]
        src, dst = saved / side, root / side
        command = oracle.compile_command(None, src / "out", cp, files, mp)
        if (
            run["command"] != list(map(str, command))
            or run["path"] != os.environ["PATH"]
        ):
            raise ValueError(f"{side} invocation changed")
        dst.mkdir()
        for stream in ("stdout", "stderr"):
            shutil.copyfile(src / stream, dst / stream)
            if digest(dst / stream) != run[stream]:
                raise ValueError(f"{side} {stream} changed")
        if manifest(src / "out") != run["outputs"]:
            raise ValueError(f"{side} outputs changed")
        shutil.copytree(src / "out", dst / "out")
        if manifest(dst / "out") != run["outputs"]:
            raise ValueError(f"{side} outputs changed during copy")
        run["diagnostics"] = list(diagnostics((dst / "stderr").read_bytes()))
        report["runs"][side] = run
    return files, cp, mp


def reference(
    case, root, report, upstream_test=None, saved=None, *, library=False
):
    files = oracle.write_sources(root / "src", case.sources)
    runs = report["runs"] = {}
    if saved:
        files, cp, mp = reuse_pair(case, saved, root, report, library=library)
    else:
        cp, mp, _ = oracle.dependency_paths(case, root)
        report["inputs"] = inputs(root, cp, mp)
        for side in ("javac", "repeat"):
            runs[side] = compile_once(root / side, None, files, cp, mp)
    ref = runs["javac"]
    if mismatch := compare(root, runs, "repeat"):
        report["unstable_reference"] = mismatch
        explain(root, "repeat", mismatch)
        raise ValueError("repeated javac builds differ")
    errors = [
        d["key"]
        for d in ref["diagnostics"]
        if d["key"].startswith("compiler.err.")
    ]
    if upstream_test:
        # A jtreg action can depend on neighboring files or test options.
        # Compare the isolated compilation even if its result differs from
        # jtreg, preserving both expectations and flagging every disagreement.
        stderr = (root / "javac/stderr").read_text(encoding="utf-8")
        first = oracle.REFERENCE.search(stderr)
        observed = first.groups() if first else None
        if (
            ref["exit"] not in (0, 1)
            or "An exception has occurred in the compiler" in stderr
            or bool(ref["exit"]) != bool(observed)
            or (not ref["exit"] and not ref["outputs"])
        ):
            raise ValueError("invalid isolated javac result")
        report["upstream_diagnostic"] = upstream_test.diagnostic
        if observed != upstream_test.diagnostic:
            report["isolated_disagreement"] = observed
    elif case.error:
        if ref["exit"] != 1 or errors[:1] != ["compiler.err." + case.error]:
            raise ValueError(
                f"expected javac rejection {case.error}, got exit {ref['exit']} and {errors}"
            )
    elif (
        ref["exit"]
        or errors
        or not any(p.endswith(".class") for p in ref["outputs"])
    ):
        raise ValueError("positive fixture failed or emitted no classes")

    return files, cp, mp


def check(case, root, jolt, *, client=False, upstream_test=None, saved=None):
    report = {"name": case.name, "expected_error": case.error}
    try:
        if client:
            report["name"] = f"client/{case.name}"
            library = report["library"] = {"name": case.name}
            build = root / "library"
            original = saved / "library" if saved else None
            _, cp, mp = reference(
                case, build, library, saved=original, library=True
            )
            if inputs(original or build, cp, mp) != library["inputs"]:
                raise ValueError("library inputs changed")
            case = Case(
                report["name"],
                {"Client.java": case.client},
                main=None,
                classpath=(
                    (original or build) / "javac/out",
                    *case.classpath,
                    *case.module_path,
                ),
            )

        files, cp, mp = reference(case, root, report, upstream_test, saved)
        runs = report["runs"]
        runs["candidate"] = compile_once(
            root / "candidate", jolt, files, cp, mp
        )
        if runs["candidate"]["exit"] not in (0, 1):
            raise ValueError(
                f"compiler failure, exit {runs['candidate']['exit']}"
            )
        report["differences"] = compare(root, runs, "candidate")
        if inputs(saved or root, cp, mp) != report["inputs"]:
            raise ValueError("compiler inputs changed")
        explain(root, "candidate", report["differences"])
        report["status"] = "different" if report["differences"] else "identical"
    except (
        OSError,
        KeyError,
        RuntimeError,
        ValueError,
        subprocess.TimeoutExpired,
    ) as error:
        report["failure"] = str(error)
        report["status"] = "failure"
    return report


def errors(run):
    return (
        d for d in run["diagnostics"] if d["key"].startswith("compiler.err.")
    )


def rejection_difference(runs):
    """Classify raw stderr gaps without changing the comparison verdict."""
    if runs["javac"]["stderr"] == runs["candidate"]["stderr"]:
        return "identical"

    expected = next(errors(runs["javac"]), None)
    actual = next(errors(runs["candidate"]), None)
    if not expected or not actual:
        return "no decoded error"
    if expected["key"] != actual["key"]:
        return "key"
    if any(expected[k] != actual[k] for k in ("file", "line", "column")):
        return "position"
    if expected["arguments"] != actual["arguments"]:
        return "arguments"
    return "other stderr"


def rejections_by_key(reports):
    """Keep exact cases separate from matching first errors and matching stderr."""
    groups = {}
    for report in reports:
        if "differences" not in report:
            continue
        runs = report["runs"]
        if runs["javac"]["exit"] == 0:
            continue
        reference = errors(runs["javac"])
        expected = next(reference, None)
        actual = next(errors(runs["candidate"]), None)
        key = expected["key"] if expected else "no decoded javac error"
        group = groups.setdefault(key, Counter())
        group["cases"] += 1
        group["identical"] += report["status"] == "identical"
        group["multiple_javac_errors"] += next(reference, None) is not None
        group["no_decoded_candidate_error"] += actual is None
        group["first_error_matches"] += (
            expected is not None and expected == actual
        )
    return dict(sorted(groups.items()))


def counts(reports):
    classes = Counter(javac=0, candidate=0, changed=0, missing=0, extra=0)
    totals = Counter(identical=0, different=0, failure=0)
    outcomes = {"accepted": Counter(), "rejected": Counter()}
    rejection_stderr = Counter()
    diagnostics = {
        side: Counter(err=0, warn=0, note=0) for side in ("javac", "candidate")
    }
    for report in reports:
        totals[report["status"]] += 1
        if "isolated_disagreement" in report:
            totals["isolated_disagreement"] += 1
        if "differences" not in report:
            continue
        rejected = report["runs"]["javac"]["exit"] != 0
        outcomes["rejected" if rejected else "accepted"][report["status"]] += 1
        if rejected:
            rejection_stderr[rejection_difference(report["runs"])] += 1
        differences = report["differences"]
        for side in ("javac", "candidate"):
            run = report["runs"][side]
            classes[side] += sum(p.endswith(".class") for p in run["outputs"])
            for message in run["diagnostics"]:
                diagnostics[side][message["key"].split(".")[1]] += 1
        for change in ("changed", "missing", "extra"):
            classes[change] += sum(
                p.endswith(".class") for p in differences.get(change, ())
            )
        for change in ("exit", "stdout", "stderr", "diagnostics"):
            totals[change] += change in differences
    classes["identical"] = (
        classes["javac"] - classes["changed"] - classes["missing"]
    )
    return {
        "cases": totals,
        "classes": classes,
        "diagnostics": diagnostics,
        "by_javac_outcome": outcomes,
        "rejection_stderr": rejection_stderr,
    }


def upstream(work, suite, pattern):
    # Keep the upstream spelling, line endings and argument order. Only
    # compile inputs. Do not launch a jtreg action or an upstream program.
    cache = ROOT / "target/langtools"
    cache.mkdir(parents=True, exist_ok=True)
    tree = work / "langtools"
    extract(cache, tree)
    selected, excluded = inventory(tree, suite)
    cases = []
    tests = {}
    for test in selected:
        if not fnmatchcase(test.path, pattern):
            excluded[test.path] = "outside selector"
            continue
        sources = {
            name: (tree / name).read_bytes().decode("utf-8")
            for name in test.sources
        }
        key = test.diagnostic[3] if test.diagnostic else None
        cases.append(Case(test.path, sources, None, key))
        tests[test.path] = test
    return (
        cases,
        tests,
        {
            "tag": TAG,
            "archive": URL,
            "sha256": SHA256,
            "candidates": len(selected),
            "excluded": excluded,
        },
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group()
    group.add_argument(
        "--self-test",
        action="store_true",
        help="compare three fresh javac builds",
    )
    group.add_argument("--jolt", type=Path, default=oracle.DEFAULT_JOLT)
    parser.add_argument(
        "--suite",
        default="parity",
        choices=[
            "parity",
            "extended",
            "langtools-compile",
            "langtools-main",
            "langtools-multi",
            "core",
            "local",
            "frontier",
            "semantics",
            "integration",
            "spring",
            "library",
            "clients",
            "all",
        ],
    )
    parser.add_argument(
        "--reference",
        type=Path,
        help="reuse a verified pair of javac runs from a fresh summary.json",
    )
    parser.add_argument("--case", default="*", help="case name or glob")
    parser.add_argument("--jobs", type=int, default=min(os.cpu_count() or 1, 4))
    parser.add_argument("--seed", type=int, default=2501)
    parser.add_argument(
        "--count", type=int, default=64, help="generated methods"
    )
    args = parser.parse_args()
    if args.jobs < 1 or not 1 <= args.count <= 512:
        parser.error("jobs must be positive and count must be in 1..512")
    if args.reference and args.self_test:
        parser.error("--reference requires a native candidate")
    jolt = None if args.self_test else args.jolt.resolve()
    base = ROOT / "target/compiler-parity"
    base.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(dir=base))
    print(f"report: {work / 'summary.json'}", flush=True)
    # Make locale, time and file encoding reproducible without recording
    # personal shell settings or authentication variables in the report.
    os.environ.update(LC_ALL="C", LANG="C", TZ="UTC")
    oracle.prepare(work, jolt)
    summary = {
        "jdk": pinned_jdk(),
        "jolt_sha256": digest(jolt) if jolt else None,
        "options": vars(args),
        "cwd": os.getcwd(),
        "platform": platform.platform(),
        "environment": {
            name: os.environ.get(name)
            for name in (
                "JAVA_HOME",
                "PATH",
                "CLASSPATH",
                "LC_ALL",
                "LANG",
                "TZ",
                "_JAVA_OPTIONS",
                "JDK_JAVA_OPTIONS",
                "JDK_JAVAC_OPTIONS",
                "JAVA_TOOL_OPTIONS",
            )
        },
        "cases": {},
    }

    tests = {}
    if args.suite == "clients":
        cases = [
            client_case(name)
            for name in CLIENTS
            if fnmatchcase(name, args.case)
        ]
    elif args.suite.startswith("langtools-"):
        cases, tests, summary["langtools"] = upstream(
            work, args.suite.removeprefix("langtools-"), args.case
        )
    else:
        cases = []
        if args.suite == "parity":
            cases.extend(parity())
            cases.extend(core(args.seed, args.count))
        if args.suite in ("extended", "all"):
            # The combined suite gets shared lowering and serialization
            # cases from the semantic oracle. Keep all other names disjoint.
            cases.extend(extended(include_shared=args.suite == "extended"))
        cases.extend(oracle.selected(args))
        cases = [case for case in cases if fnmatchcase(case.name, args.case)]

    if not cases or len({case.name for case in cases}) != len(cases):
        parser.error("empty or duplicate case selection")

    saved = {}
    if args.reference:
        try:
            saved = saved_references(args.reference.resolve(), summary, cases)
        except (OSError, ValueError, KeyError) as error:
            parser.error(str(error))

    def check_case(item):
        index, case = item
        root = work / str(index)
        root.mkdir()
        report = check(
            case,
            root,
            jolt,
            client=args.suite == "clients",
            upstream_test=tests.get(case.name),
            saved=saved.get(case.name),
        )
        (root / "case.json").write_text(
            json.dumps(report, indent=2), encoding="utf-8"
        )
        return {"directory": str(index), "status": report["status"]}, report

    reports = []
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        for entry, report in pool.map(check_case, enumerate(cases)):
            reports.append(report)
            summary["cases"][report["name"]] = entry
            detail = report.get("failure") or ", ".join(
                report.get("differences", {})
            )
            if "isolated_disagreement" in report:
                detail += " (isolated javac differs from jtreg)"
            print(
                f"{entry['directory']} {report['name']}: {entry['status']} {detail}".rstrip(),
                flush=True,
            )
    summary["counts"] = counts(reports)
    summary["rejections_by_key"] = rejections_by_key(reports)
    if jolt and digest(jolt) != summary["jolt_sha256"]:
        summary["failure"] = "candidate executable changed during the run"
    (work / "summary.json").write_text(
        json.dumps(summary, indent=2, default=str), encoding="utf-8"
    )
    print(json.dumps(summary["counts"]))
    return int(
        "failure" in summary
        or any(report["status"] != "identical" for report in reports)
    )


if __name__ == "__main__":
    raise SystemExit(main())
