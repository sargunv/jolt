# Running reviewed OpenJDK compiler tests

This suite **runs third-party Java code** from the pinned OpenJDK 25 build 36
javac tests. Run from the repository root with the JDK pinned in `mise.toml`.

```sh
mise exec -- cargo build --release -p jolt_cli
mise exec -- python tools/compiler/langtools_runtime.py
mise exec -- python tools/compiler/langtools_runtime.py --case 'foreach/*' --jolt target/debug/jolt
mise exec -- python tools/compiler/langtools_runtime.py --self-test
```

The [compile sweeps](langtools.md) verify classes and compare their APIs.
Running a program additionally exercises its method bodies and links calls that
the JVM can defer until execution. For example, `foreach/T6500701.java` puts a
string into a `List<Integer>` through a raw list. Iterating over it with an
`Object` loop variable must read the string without casting it to `Integer`.
Both an incorrect cast and its absence can pass bytecode verification.

## Selection and review

The harness verifies the archive SHA-256 on each run and extracts a fresh copy
under `target/langtools/`. Of 5,554 Java files, the main selector recognizes 508
single-source descriptions. The [runtime allowlist](langtools-runtime.txt)
contains 151 reviewed programs. Each entry pins the complete source file by
SHA-256 and path. The runner checks all entries before executing any. A missing,
changed, duplicate or ineligible entry fails the run. The optional `--case` glob
can narrow this set.

The selection covers lambda captures, method references, overloads, dispatch
through generic bridges, enclosing instances, class initialization, boxing,
compound assignments, arrays, iteration, enum switches, record patterns, nested
switch expressions, exceptions and resource cleanup. Some programs signal
failure by throwing an exception. Others print results to compare.

Review every program before adding its digest and relative path to the list.
Read the full source, including initializers, helpers and callbacks. Require an
unnamed-package main matching the filename, no arguments, bounded work,
deterministic behavior and an observable result or failure condition. Exclude
programs needing other sources, custom options, external state, file or network
access, native code, privileged reflection or process control. Update the
expected count in the runner and run the self-test with javac on both sides. The
separate JVM and timeout do not sandbox untrusted code.

## Verification and reports

Each source compiles alone, first with javac and then with Jolt, with an empty
classpath and fresh output directories. Annotation processing is disabled. The
runner uses the filename for the main class and passes no program arguments. It
never runs jtreg commands. The [oracle](README.md#what-passes) verifies all
classes, then runs each build in separate `java -Xverify:all` processes with
default assertion settings and with `-ea`. Each main has a five-second timeout.
The default is four parallel cases. Use `--jobs 1` to serialize them.

Both builds must compile, verify and exit successfully. Inspected APIs and both
runs' stdout and stderr must match javac byte for byte. A reference failure,
timeout or candidate disagreement fails the suite. The report directory printed
at startup contains these files.

- `summary.json` records the input and compiler identities, filter and counts.
- `excluded.tsv` gives the reason for each omitted file. A full run excludes
  5,046 files at main selection and 357 outside the runtime allowlist.
- `results.tsv` lists the directory index, source path and outcome of each
  selected program. Its numbered directory contains the generated classes,
  successful observations and any `failure.txt`. Sources are under `src/`.
