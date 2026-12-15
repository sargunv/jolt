#!/usr/bin/env python3
"""Compile an enum switch once, then replace just the enum binary (JLS §13.4.26)."""

import argparse
import json
import os
import subprocess
import tempfile
from pathlib import Path

import oracle
import parity
from cases import ROOT, Case

# GREEN is the first mapped field, RED is shared by both switches, and
# BLUE is mapped last. Removing GREEN must not prevent the other two writes.
CLIENT = """package app;
import api.Color;

public class Client {
    public static int first(Color c) {
        switch (c) {
            case GREEN: return 20;
            case RED: return 10;
            default: return 0;
        }
    }

    public static int second(Color c) {
        switch (c) {
            case RED: return 7;
            case BLUE: return 9;
            default: return 0;
        }
    }
}
"""

# Keep the driver independent of any particular enum constants. A direct
# reference to GREEN here would itself throw NoSuchFieldError after removal.
DRIVER = """import api.Color;
import app.Client;

public class Driver {
    public static void main(String[] args) {
        for (Color c : Color.values()) {
            System.out.print(c.name() + "=" + Client.first(c) + "/" + Client.second(c) + ";");
        }
        try {
            Client.first(null);
            throw new AssertionError("accepted null");
        } catch (NullPointerException expected) {
            System.out.print("NPE");
        }
    }
}
"""

VERSIONS = {
    "original": ("RED, GREEN, BLUE", b"RED=10/7;GREEN=20/0;BLUE=0/9;NPE"),
    "reordered": ("BLUE, RED, GREEN", b"BLUE=0/9;RED=10/7;GREEN=20/0;NPE"),
    "removed": ("RED, BLUE", b"RED=10/7;BLUE=0/9;NPE"),
    "added": (
        "YELLOW, RED, GREEN, BLUE",
        b"YELLOW=0/0;RED=10/7;GREEN=20/0;BLUE=0/9;NPE",
    ),
}


def javac(root, path, source, classpath):
    files = oracle.write_sources(root / "src", {path: source})
    output = root / "out"
    oracle.run(oracle.compile_command(None, output, classpath, files))
    return output


def check(work, jolt):
    oracle.prepare(work, jolt)
    jdk = parity.pinned_jdk()
    empty = work / "empty"
    empty.mkdir()

    def compile_enum(name):
        fields, _ = VERSIONS[name]
        source = f"package api; public enum Color {{ {fields} }}\n"
        return javac(work / name, "api/Color.java", source, empty)

    original = compile_enum("original")
    case = Case(
        "enum-switch",
        {"app/Client.java": CLIENT},
        main=None,
        classpath=(original,),
    )
    root = work / "client"
    report = parity.check(case, root, jolt)
    report["jdk"] = jdk
    (work / "case.json").write_text(
        json.dumps(report, indent=2), encoding="utf-8"
    )
    if report["status"] == "failure":
        raise RuntimeError(report["failure"])
    paths = {"app/Client.class", "app/Client$1.class"}
    runs = report["runs"]
    if runs["javac"]["outputs"].keys() != paths:
        raise RuntimeError("reference fixture did not produce the switch map")
    for path in sorted(paths):
        print(path, runs["javac"]["outputs"][path])
    print("client parity:", report["status"], report["differences"])
    if runs["candidate"]["exit"]:
        raise RuntimeError("candidate rejected the client")

    # Compile the driver once against the reference. Each new JVM gets
    # exactly one client and one enum, never a fallback to the original.
    clients = {side: root / side / "out" for side in ("javac", "candidate")}
    driver = javac(
        work / "driver",
        "Driver.java",
        DRIVER,
        os.pathsep.join(map(str, [clients["javac"], original])),
    )
    passed = report["status"] == "identical"
    for name, (_, expected) in VERSIONS.items():
        enum = original if name == "original" else compile_enum(name)
        cp = os.pathsep.join(map(str, [driver, enum]))
        results = {}
        for side, output in clients.items():
            result = oracle.observe(work, output, cp, "Driver")
            if parity.manifest(output) != runs[side]["outputs"]:
                raise RuntimeError(f"{side} client changed during {name}")
            for key, data in result.items():
                (work / name / f"{side}.{key}").write_bytes(data)
            results[side] = result
        reference = results["javac"]
        if reference["stdout"] != expected or reference["stderr"]:
            raise RuntimeError(f"invalid {name} reference: {reference!r}")
        mismatch = oracle.difference(reference, results["candidate"])
        print(name, mismatch or expected.decode())
        passed &= mismatch is None
    return int(not passed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    compiler = parser.add_mutually_exclusive_group()
    compiler.add_argument("--self-test", action="store_true")
    compiler.add_argument("--jolt", type=Path, default=oracle.DEFAULT_JOLT)
    args = parser.parse_args()
    reports = ROOT / "target/compiler-enum-switch"
    reports.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(dir=reports))
    print(f"report: {work}", flush=True)
    try:
        return check(work, None if args.self_test else args.jolt.resolve())
    except (
        OSError,
        RuntimeError,
        ValueError,
        subprocess.TimeoutExpired,
    ) as exc:
        print(exc)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
