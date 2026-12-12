#!/usr/bin/env python3
"""Run local Java clients against pinned libraries built from source.

Each client and its library are compiled independently by javac and Jolt.
The oracle verifies both sets of classes and compares API, stdout and stderr
with javac's for all four combinations. No upstream test suites are run.
"""

import argparse
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from fnmatch import fnmatchcase
from pathlib import Path

from cases import ROOT, library
from oracle import DEFAULT_JOLT, HERE, compare, prepare

# A missing client must fail the suite, even when running offline.
CLIENTS = {
    "guava": "Guava",
    "spring-expression": "SpringExpression",
    "spring-beans": "SpringBeans",
    "spring-aop": "SpringAop",
    "spring-context": "SpringContext",
    "spring-combined": "SpringContext",
    "antlr": "Antlr",
    "javapoet": "Poet",
    "jackson-annotations": "JacksonAnnotations",
    "jackson-core": "JacksonCore",
    "jackson-databind": "JacksonDatabind",
    "jackson-dataformat-cbor": "JacksonCbor",
    "jackson-dataformat-csv": "JacksonCsv",
    "jackson-dataformat-properties": "JacksonProperties",
    "jackson-dataformat-smile": "JacksonSmile",
    "jackson-dataformat-xml": "JacksonXml",
    "jackson-dataformat-yaml": "JacksonYaml",
    "jackson-datatype-jdk8": "JacksonJdk8",
    "jackson-datatype-jsr310": "JacksonJavaTime",
    "jackson-datatype-jsr353": "JacksonJsonp",
    "jackson-module-parameter-names": "JacksonParameterNames",
    "gson": "GsonClient",
    "snakeyaml": "YamlClient",
    "json": "JsonOrg",
    "minimal-json": "MinimalJson",
    "re2j": "Re2j",
    "murmur": "Murmur",
    "commons-codec": "CommonsCodec",
    "commons-csv": "CommonsCsv",
    "commons-cli": "CommonsCli",
    "commons-lang3": "CommonsLang",
    "jopt-simple": "JoptSimple",
    "slf4j": "Slf4j",
}


def client_case(name):
    main = CLIENTS[name]
    client = (HERE / "clients" / f"{main}.java").read_text(encoding="utf-8")
    return replace(next(library(name)), main=main, client=client)


def check(name, work, jolt):
    case = client_case(name)
    root = work / name
    try:
        status, detail = compare(case, root, work, jolt)
    except (RuntimeError, subprocess.TimeoutExpired) as error:
        status, detail = "failure", str(error)
    if status != "accepted":
        (root / "failure.txt").write_text(detail, encoding="utf-8")
        failure = work.parent / f"{name}-{work.name}"
        root.rename(failure)
        detail = f"{detail[:2000].strip()}\nrepro: {failure.relative_to(ROOT)}"
    return status, detail


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--jolt", type=Path, default=DEFAULT_JOLT)
    parser.add_argument("--case", default="*", help="library name or glob")
    parser.add_argument("--jobs", type=int, default=4)
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    names = [name for name in CLIENTS if fnmatchcase(name, args.case)]
    if not names:
        parser.error("no matching clients")
    reports = ROOT / "target/compiler-clients"
    reports.mkdir(parents=True, exist_ok=True)
    jolt = args.jolt.resolve()
    passed = 0
    with tempfile.TemporaryDirectory(dir=reports) as temp:
        work = Path(temp)
        prepare(work, jolt)
        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            results = pool.map(lambda name: check(name, work, jolt), names)
            for name, (status, detail) in zip(names, results, strict=True):
                print(f"{name}: {status}", flush=True)
                if detail:
                    print(detail, flush=True)
                passed += status == "accepted"
    print(f"{passed}/{len(names)} clients passed all four combinations")
    return int(passed != len(names))


if __name__ == "__main__":
    raise SystemExit(main())
