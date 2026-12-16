#!/usr/bin/env python3
"""Compare named clients against pinned Jackson, SLF4J and source-built Gson."""

from libraries import JACKSON_DEPS, LIBRARIES, SLF4J_API
from module_path import build, path_list, run_suite
from oracle import HERE, difference, run

# Databind must make core and annotations readable through transitive
# requires. Only the two serializers need reflective access to the records.
DESCRIPTOR = """module library.client {
    requires com.fasterxml.jackson.databind;
    requires org.slf4j;
    requires com.google.gson;
    opens app to com.fasterxml.jackson.databind, com.google.gson;
}"""
CLIENTS = ("JacksonDatabind", "Slf4j", "GsonClient")


def clients(work, compiler, root, modules):
    sources = {"module-info.java": DESCRIPTOR}
    for name in CLIENTS:
        source = HERE / "clients" / f"{name}.java"
        sources[f"app/{name}.java"] = "package app;\n" + source.read_text(
            encoding="utf-8"
        )
    output, observed = build(work, compiler, root, sources, modules)
    path = path_list([output, *modules])
    for name in CLIENTS:
        command = [
            "java",
            "-Xverify:all",
            "--module-path",
            path,
            "-m",
            f"library.client/app.{name}",
        ]
        process = run(command, timeout=10)
        if not process.stdout:
            raise RuntimeError(f"{root}: no output from {name}")
        observed[f"{name}.stdout"] = process.stdout
        observed[f"{name}.stderr"] = process.stderr
    return observed


def check(work, jolt):
    jars = tuple(jar.fetch() for jar in (*JACKSON_DEPS, SLF4J_API))
    sources = LIBRARIES["gson"].sources()
    if "module-info.java" not in sources:
        raise RuntimeError("missing Gson module descriptor")
    compilers = [("reference", None), ("candidate", jolt)]
    baseline = {}
    for producer, compiler in compilers:
        root = work / producer
        gson, api = build(work, compiler, root / "gson", sources)
        if mismatch := difference(baseline.setdefault("gson", api), api):
            raise RuntimeError(f"{root}/gson: {mismatch}")
        for consumer, client in compilers:
            result = clients(work, client, root / consumer, (*jars, gson))
            if mismatch := difference(
                baseline.setdefault("clients", result), result
            ):
                raise RuntimeError(f"{root}/{consumer}: {mismatch}")
            print(f"{producer} Gson + {consumer} clients passed", flush=True)


if __name__ == "__main__":
    raise SystemExit(run_suite(__doc__, "compiler-module-libraries", check))
