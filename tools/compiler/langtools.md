# Checking isolated OpenJDK compiler tests

Run from the repository root with the JDK pinned in `mise.toml`.

```sh
mise exec -- cargo build --release -p jolt_cli
mise exec -- python tools/compiler/langtools.py
mise exec -- python tools/compiler/langtools.py --suite main
mise exec -- python tools/compiler/langtools.py --suite multi
mise exec -- python tools/compiler/langtools.py --case 'generics/InstanceOf1.java' --jolt target/debug/jolt
```

The sweep downloads the
[OpenJDK 25 build 36 source archive](https://github.com/openjdk/jdk/tree/jdk-25%2B36/test/langtools/tools/javac)
once to `target/langtools/jdk-25+36.tar.gz` (about 128 MiB). It checks the
SHA-256 pin in `langtools_inputs.py` on every run. It copies only regular
`.java`, `.out` and `TEST.properties` files from `test/langtools/tools/javac`
into a fresh directory under `target/langtools`. Upstream source and reports
stay there. No jtreg actions, upstream programs, processors or build scripts
run.

## Which files count

The archive contains 5,554 Java files in this directory tree. The default sweep
recognizes 1,517 files with one jtreg test description and a single simple
compile action of either form below.

```text
@compile Example.java
@compile/fail/ref=Example.out -XDrawDiagnostics Example.java
```

The separate `--suite main` selection checks the compilation of 508 other files.
It recognizes a bare test description with the default main action,
`@run main Example` or `@run main/othervm Example`. An explicit compile of the
same file may precede the run directive. The harness never invokes that action
or looks for a main method. These tests exercise code generation and linkage
even when the upstream test checks runtime behavior.

The `--suite multi` selection checks 30 other test descriptions. Each names two
to 32 source files in one compile action, in the same directory or below. For
example, a description in `HiddenAbstractMethod/Test.java` requests a
compilation of two other files.

```text
@compile/fail/ref=Test.out -XDrawDiagnostics one/Parent.java two/Child.java
```

The harness passes both compilers the sources in the listed order. A diagnostic
can refer to any listed file. Each basename must be unique within its action
because javac identifies files by basename. The pinned suite has 84 source
arguments across 77 distinct files, including shared helpers.

Other options, implicit dependencies, multiple actions and special jtreg
configuration are outside these checks. The optional `--case` glob matches the
relative path of the test description, including subdirectories. Quote it to
prevent the shell from expanding it.

The harness runs one javac compilation per selected action with annotation
processing disabled, empty class and source paths and a fresh output directory.
A positive case needs a successful build and inspectable classes. A negative
case needs the same first error key, source name, line and column as its
upstream reference. This catches accidental failures from missing helper
classes. In the default sweep with javac 25.0.3, 14 positive cases fail alone,
and 11 negative cases report a different first error. That leaves **625 positive
and 867 negative cases**, including a `package-info.java` whose only output is a
synthetic package descriptor. In the main selection, 25 files fail to compile
alone, leaving **483 positive cases**. The multi-source selection has **16
positive and 14 negative cases**. Selection and exclusions depend only on the
upstream metadata and the javac reference. Each report accounts for all 5,554
files.

## Reading a report

The first line of output gives the report directory. `summary.json` records the
archive and Jolt binary digests, selection, exclusion counts and outcomes
grouped by javac result. `excluded.tsv` gives the reason for every omitted test
description or file without one. Each line in `sources.txt` lists the
tab-separated inputs to one action. The corresponding line in `reference.tsv`
gives its description path and javac result. `jolt.tsv` gives each comparison
with its zero-based directory index. For example, to locate invalid programs
that Jolt accepted, run this in the report directory.

```sh
awk -F '\t' '$4 == "false acceptance" {print $1, $2}' jolt.tsv
```

Look under `src/` for the input and in its numbered directory for class files,
diagnostics, API listings and `failure.txt` when applicable.

- **Verified** means that both outputs passed JVM verification and their
  [inspected class APIs](README.md#what-passes) matched. The JVM resolves
  classes and members without initializing the classes. The sweep cannot detect
  incorrect runtime behavior that preserves these observations.
- **Rejected** requires Jolt to exit with status 1, report an error on the
  expected file and line with a positive column, and leave the same class file
  paths as javac. The reference manifest records those paths for each rejection.
  An error elsewhere counts as a diagnostic mismatch. Matching the line alone
  cannot establish that the error has the same cause.
- **Unsupported** records an explicit feature limitation on either kind of
  input. It never counts as a correct rejection.
- **False acceptance** means Jolt reported success for an invalid program. The
  sweep also attempts verification for these outputs and records any failure
  under the same result. **False rejection** means Jolt reported an error for a
  valid program.

A completed sweep exits with 0 for full agreement, 2 if only unsupported
features or false rejections remain, and 1 for any other disagreement. A setup
or reference failure stops the run without a summary. A matching subset only
establishes agreement on those inputs.

## Reusing a reference

Pass `--reference` with the directory printed by an earlier run using the same
source selection. The sweep checks the archive, ordered source groups, JDK
release and modules, helper files, reference manifest and individual API
digests. It copies the manifest and API listings into a fresh report, then
reruns Jolt and JVM inspection. The original report retains the javac logs and
class files. Use `--jobs 1` to serialize the comparisons. The default is four
workers.

## Comparing reports

Use two completed reports from the same JDK and test selection.

```sh
mise exec -- python tools/compiler/langtools_diff.py target/langtools/BEFORE target/langtools/AFTER
```

The comparison checks the javac results and the report counts before listing
changed outcomes by source path. It exits 1 for a lost match or a change to
false acceptance, invalid output, API mismatch, timeout or compiler failure.
Changes between unsupported inputs, false rejections and diagnostic mismatches
are listed for review. An exit code of 0 means the comparison found no such
regressions. Read the sweep summary for outstanding failures.
