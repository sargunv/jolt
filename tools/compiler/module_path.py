#!/usr/bin/env python3
"""Compile separate Java 25 modules and link both compilers' output.

Each compiler produces a library graph. Both compilers build clients of each
graph. Compare descriptors, class APIs, execution and negative diagnostics
against the all-javac pairing. Preserve failed builds and compiler commands.
"""

import argparse
import os
import shlex
import shutil
import subprocess
import tempfile
from pathlib import Path

from cases import ROOT, Case
from oracle import (
    DEFAULT_JOLT,
    DIAGNOSTIC,
    REFERENCE,
    compile_command,
    difference,
    fingerprint,
    observe,
    prepare,
    run,
    write_sources,
)

# The client reads the API through a transitive edge. Its service provider
# must be discovered without a requires directive. A fourth, unrelated module
# exports the same package as the API and must stay outside the resolved graph.
API = {
    "module-info.java": """module sample.api {
        exports api;
        exports friend to client.app;
    }""",
    "api/Greeting.java": """package api;
        public interface Greeting { String greet(String name); }
    """,
    "friend/Key.java": """package friend;
        public class Key extends hidden.Secret {}
    """,
    "hidden/Secret.java": """package hidden;
        public class Secret {
            public static class Token {}
            public int i = 33;
            public int number() { return 42; }
            public static String value() { return "Ada"; }
        }
    """,
}
BRIDGE = {
    "module-info.java": """module sample.bridge {
        requires transitive sample.api;
        exports bridge;
    }""",
    "bridge/Bridge.java": """package bridge;
        public class Bridge {
            public static String call(api.Greeting service, String name) {
                return service.greet(name);
            }
        }
    """,
}
PROVIDER = {
    "module-info.java": """module sample.provider {
        requires sample.api;
        provides api.Greeting with impl.Hello;
    }""",
    "impl/Hello.java": """package impl;
        public class Hello implements api.Greeting {
            public String greet(String name) { return "Hello, " + name; }
        }
    """,
}
CLASH = {
    "module-info.java": "module sample.clash { exports api; }",
    "api/Other.java": "package api; public class Other {}",
}
CLIENT = {
    "module-info.java": """module client.app {
        requires sample.bridge;
        uses api.Greeting;
    }""",
    "app/Main.java": """package app;
        import module sample.bridge;
        import friend.Key;
        import java.util.ServiceLoader;
        public class Main {
            Key.Token token;
            public static void main(String[] args) {
                // All three references must link through the visible subclass.
                Key key = new Key();
                java.util.function.IntSupplier read = key::number;
                System.out.println(key.i + key.number() + read.getAsInt());
                for (Greeting service : ServiceLoader.load(Greeting.class)) {
                    System.out.println(service.getClass().getModule().getName());
                    System.out.println(Bridge.call(service, Key.value()));
                }
            }
        }
    """,
}
# An explicit class path treats a modular JAR as an ordinary library.
UNNAMED = {
    "Main.java": """class Main {
        public static void main(String[] args) {
            System.out.println(hidden.Secret.value());
        }
    }"""
}


# One automatic name comes from the manifest, the other from the filename.
# Reading either makes both readable. Importing just the second must bring
# the exported classes of both into scope.
AUTO = {
    "module-info.java": "module client.auto { requires vendors.size; }",
    "app/Main.java": """package app;
        import module vendors.text;
        public class Main {
            public static void main(String[] args) {
                System.out.println(Length.size(Text.say()));
                System.out.println(Text.class.getModule().getName());
                System.out.println(Length.class.getModule().getName());
            }
        }
    """,
}


def path_list(paths):
    return os.pathsep.join(map(str, paths))


def compile_files(
    work, compiler, output, files, modules, classpath, error=None
):
    cp = path_list(classpath) if classpath else work / "empty"
    command = compile_command(compiler, output, cp, [])
    if modules:
        command.extend(["--module-path", path_list(modules)])
    command.extend(files)
    with (work / "commands.txt").open("a", encoding="utf-8") as log:
        print(shlex.join(map(str, command)), file=log)
    result = run(
        command,
        check=False,
        env={**os.environ, "PATH": str(work / "no-tools")}
        if compiler
        else None,
    )
    stderr = result.stderr.decode(errors="replace")
    if stderr:
        output.with_suffix(".log").write_text(stderr, encoding="utf-8")
    if error is None:
        if result.returncode:
            raise RuntimeError(f"{output}: exit {result.returncode}\n{stderr}")
        return None
    diagnostic = (DIAGNOSTIC if compiler else REFERENCE).search(stderr)
    expected = "error" if compiler else error
    if (
        result.returncode != 1
        or not diagnostic
        or diagnostic[4] != expected
        or int(diagnostic[3]) < 1
        or any(output.rglob("*.class"))
    ):
        raise RuntimeError(
            f"{output}: expected rejection {error} without output, "
            f"exit {result.returncode}\n{stderr}"
        )
    return diagnostic.groups()[:2]


def build(work, compiler, root, sources, modules=(), classpath=()):
    """Build once per input ordering, then verify and inspect the output."""
    files = write_sources(root / "src", sources)
    output = root / "classes"
    compile_files(work, compiler, output, files, modules, classpath)
    if (
        "module-info.java" in sources
        and not (output / "module-info.class").is_file()
    ):
        raise RuntimeError(f"missing module descriptor in {output}")
    original = fingerprint(output)
    # Perturb each order independently. These paths contain unique module
    # names, so reversing them cannot change the selected definitions.
    for label, inputs, path in [
        ("sources", files[::-1], modules),
        ("modules", files, modules[::-1]),
    ]:
        if inputs == files and path == modules:
            continue
        other = root / f"reverse-{label}"
        compile_files(work, compiler, other, inputs, path, classpath)
        if original != fingerprint(other):
            raise RuntimeError(f"{root}: class files changed reversing {label}")
    # Inspect resolves every class without initialization. Its class loader
    # needs the individual entries even for a directory of modules.
    entries = []
    for path in modules:
        if path.is_dir() and not (path / "module-info.class").exists():
            entries.extend(sorted(path.iterdir()))
        else:
            entries.append(path)
    entries.extend(classpath)
    observed = observe(work, output, path_list(entries) or work / "empty", None)
    (root / "api.txt").write_bytes(observed["api"])
    return output, observed


def dependencies(work, compiler, root):
    apis = {}
    jars = {}
    classes = {}

    def library(name, sources, modules=(), *, manifest=None, version=None):
        output, observed = build(work, compiler, root / name, sources, modules)
        classes[name] = output
        apis[name] = observed["api"]
        jar = root / f"{name}.jar"
        command = ["jar", "--create", "--file", jar]
        if version:
            command.extend(["--module-version", version])
        if manifest:
            mf = root / name / "MANIFEST.MF"
            mf.write_text(manifest + "\n", encoding="utf-8")
            command.extend(["--manifest", mf])
        run([*command, "-C", output, "."])
        jars[name] = jar

    library("api", API)
    # The JAR version must reach the binary requires entry in its client.
    library("bridge", BRIDGE, (classes["api"],), version="2.4")
    library("provider", PROVIDER, (jars["api"],))
    library("clash", CLASH)
    mixed = root / "mixed"
    shutil.copytree(classes["bridge"], mixed / "sample.bridge")
    for name in ("api", "provider", "clash"):
        shutil.copyfile(jars[name], mixed / jars[name].name)
    layouts = {
        "exploded": tuple(classes.values()),
        "jars": tuple(jars.values()),
        "directory": (mixed,),
    }

    library(
        "vendors.text-1.2",
        {
            "text/Text.java": """package text;
                public class Text {
                    public static String say() { return "hello"; }
                }
            """
        },
    )
    library(
        "mislabeled",
        {
            "count/Length.java": """package count;
                public class Length {
                    public static int size(String s) { return s.length(); }
                }
            """
        },
        manifest="Automatic-Module-Name: vendors.size",
    )
    # Only the named dependency provides Bridge.call.
    library(
        "decoy",
        {"bridge/Bridge.java": "package bridge; public class Bridge {}"},
    )
    return apis, jars, layouts


def execute(work, compiler, root, case, modules, expected):
    output, result = build(
        work, compiler, root, case.sources, modules, case.classpath
    )
    if modules:
        args = ["--module-path", path_list([output, *modules])]
        if case.classpath:
            args.extend(["-cp", path_list(case.classpath)])
        args.extend(["-m", case.main])
    else:
        args = ["-cp", path_list([output, *case.classpath]), case.main]
    process = run(["java", "-Xverify:all", *args], timeout=10)
    if process.stdout.splitlines() != expected.splitlines():
        raise RuntimeError(f"{root}: unexpected output {process.stdout!r}")
    return result | {"stdout": process.stdout, "stderr": process.stderr}


def applications(jars, layouts):
    for name, modules in layouts.items():
        cp = (jars["decoy"],) if name == "jars" else ()
        yield (
            Case(name, CLIENT, "client.app/app.Main", classpath=cp),
            modules,
            b"117\nsample.provider\nHello, Ada",
        )
    yield (
        Case("automatic", AUTO, "client.auto/app.Main"),
        (jars["mislabeled"], jars["vendors.text-1.2"]),
        b"5\nvendors.text\nvendors.size",
    )
    yield Case("classpath", UNNAMED, classpath=(jars["api"],)), (), b"Ada"


def negatives(jars, modules):
    def inaccessible(name, imported, descriptor=None, classpath=()):
        sources = {
            "app/Bad.java": f"package app;\nimport {imported};\nclass Bad {{}}"
        }
        if descriptor:
            sources["module-info.java"] = descriptor
        return Case(
            name, sources, None, "package.not.visible", classpath=classpath
        )

    for name, module, requires, imported in [
        ("hidden", "client.app", "sample.bridge", "hidden.Secret"),
        ("qualified", "client.other", "sample.api", "friend.Key"),
        ("non-transitive", "client.app", "sample.provider", "api.Greeting"),
    ]:
        header = f"module {module} {{ requires {requires}; }}"
        yield inaccessible(name, imported, header), modules

    # A source package with the same name as a hidden package cannot
    # import the latter's classes, even through the source module itself.
    for name, imported in [
        ("hidden-star", "hidden.*"),
        ("hidden-self", "module client.app"),
        ("hidden-member", "friend.Key.*"),
    ]:
        ty = "Token" if name == "hidden-member" else "Secret"
        sources = {
            "module-info.java": "module client.app { requires sample.api; exports hidden; }",
            "hidden/Local.java": "package hidden; public class Local {}",
            "app/Bad.java": f"package app;\nimport {imported};\nclass Bad {{ {ty} item; }}",
        }
        yield Case(name, sources, None, "cant.resolve.location"), modules

    named = inaccessible(
        "named-classpath",
        "bridge.Bridge",
        "module client.app {}",
        (jars["decoy"],),
    )
    yield named, (jars["clash"],)
    unnamed = inaccessible("unnamed-module-path", "api.Greeting")
    yield unnamed, (jars["api"],)

    def invalid(name, descriptor, error, classpath=()):
        sources = {"module-info.java": descriptor}
        return Case(name, sources, None, error, classpath=classpath)

    # Rebuild sample.api with an edge back to its compiled dependent.
    cycle = invalid(
        "cycle",
        "module sample.api {\n requires sample.bridge;\n}",
        "cyclic.requires",
    )
    yield cycle, (jars["bridge"],)
    split = invalid(
        "split",
        """module client.app {
            requires sample.bridge;
            requires sample.clash;
        }""",
        "package.clash.from.requires",
    )
    yield split, modules
    # A modular JAR on the ordinary class path cannot satisfy requires.
    missing = invalid(
        "missing",
        "module client.app {\n requires sample.api;\n}",
        "module.not.found",
        (jars["api"],),
    )
    yield missing, (jars["clash"],)


def check(work, jolt):
    baseline = {}
    locations = {}
    compilers = [("reference", None), ("candidate", jolt)]
    for producer, compiler in compilers:
        root = work / producer
        apis, jars, layouts = dependencies(work, compiler, root)
        if mismatch := difference(baseline.setdefault("libraries", apis), apis):
            raise RuntimeError(f"{producer} module API: {mismatch}")
        for consumer, client in compilers:
            pair = root / consumer
            for app, modules, stdout in applications(jars, layouts):
                actual = execute(
                    work, client, pair / app.name, app, modules, stdout
                )
                expected = baseline.setdefault(app.name, actual)
                if mismatch := difference(expected, actual):
                    raise RuntimeError(f"{pair}/{app.name}: {mismatch}")
            for case, modules in negatives(jars, layouts["jars"]):
                target = pair / case.name
                files = write_sources(target / "src", case.sources)
                site = compile_files(
                    work,
                    client,
                    target / "classes",
                    files,
                    modules,
                    case.classpath,
                    case.error,
                )
                expected = locations.setdefault(case.name, site)
                if site != expected:
                    raise RuntimeError(
                        f"{target}: expected {expected}, got {site}"
                    )
            print(
                f"{producer} libraries + {consumer} client passed", flush=True
            )


def run_suite(description, suite, check, *helpers):
    parser = argparse.ArgumentParser(description=description)
    candidate = parser.add_mutually_exclusive_group()
    candidate.add_argument(
        "--self-test", action="store_true", help="use javac on both sides"
    )
    candidate.add_argument("--jolt", type=Path, default=DEFAULT_JOLT)
    args = parser.parse_args()
    jolt = None if args.self_test else args.jolt.resolve()
    reports = ROOT / "target" / suite
    reports.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(dir=reports))
    try:
        prepare(work, jolt, *helpers)
        (work / "empty").mkdir()
        check(work, jolt)
    except (
        RuntimeError,
        OSError,
        ValueError,
        subprocess.TimeoutExpired,
    ) as error:
        (work / "failure.txt").write_text(str(error), encoding="utf-8")
        print(f"{error}\nrepro: {work.relative_to(ROOT)}")
        return 1
    shutil.rmtree(work)
    return 0


if __name__ == "__main__":
    raise SystemExit(run_suite(__doc__, "compiler-module-path", check))
