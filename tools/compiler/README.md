# Checking the Java compiler

Run the tools from the repository root with the JDK pinned in `mise.toml`. The
exact comparison checks the JDK release and the contents of the compiler sources
in `lib/src.zip`. The tools clear ambient JVM options and the classpath and
disable annotation processing.

```sh
mise exec -- python tools/compiler/parity.py --self-test --suite core
mise exec -- python tools/compiler/parity.py --jolt target/release/jolt --count 512
mise exec -- python tools/compiler/oracle.py --jolt target/release/jolt --suite local
```

The first command checks the oracle against itself. The second runs javac twice
and compares the candidate's diagnostics and class files with both runs,
including partial output on errors. For repeated comparisons pass
`--reference path/to/summary.json` with the same cases and options. The report
names the directory containing each case's sources and outputs. Use
`--case 'glob*'` to isolate a failure.

The semantic oracle checks acceptance, class structure, JVM verification and the
behavior of programs with an entry point. A byte difference and a runtime
failure are separate findings. For example, the extended suite's
`pattern-constant-local` case exercises a pattern variable read in code that
javac 25.0.3 emits with an uninitialized local.

## Libraries and OpenJDK tests

Use the same binary throughout a sweep. Start with a small job count for
libraries because each job can load a complete project and its dependencies.

```sh
mise exec -- python tools/compiler/oracle.py --suite library --jobs 3 --jolt target/release/jolt
mise exec -- python tools/compiler/langtools.py --suite compile --jobs 4 --jolt target/release/jolt
mise exec -- python tools/compiler/langtools.py --suite main --jobs 4 --jolt target/release/jolt
mise exec -- python tools/compiler/langtools.py --suite multi --jobs 4 --jolt target/release/jolt
mise exec -- python tools/compiler/langtools_runtime.py --jobs 3 --jolt target/release/jolt
```

The library suite builds each batch together and compares the resulting classes
and APIs with javac. It compiles the sources again in reverse and shuffled order
to check that the output stays stable. Use `--case junit-jupiter-api` to select
one batch. Failures retain the inputs and outputs under
`target/compiler-oracle/`.

The langtools sweeps select isolated tests from the pinned OpenJDK source
archive. The report under `target/langtools/` distinguishes exclusions from
compiler differences. The `compile` and `multi` suites check single-source and
multi-source compile actions. For a negative test, the first diagnostic must
match the file and line, have a positive column and leave the expected set of
class files. For a positive test, the generated classes must verify and their
APIs must match. Pass `--reference` the directory of a previous report to reuse
a compatible javac run.

The `main` suite compiles programs without running their entry points.
`langtools_runtime.py` executes only the programs reviewed and pinned by source
hash in `langtools-runtime.txt`. It checks both compilers' output with JVM
verification and assertions enabled.

## Timing clean builds

Build both entry points from the same revision with the same optimization
settings. On Windows, add `.exe` to both output names.

```sh
mise exec -- blood build jolt_cli.main --release -o target/release/jolt
mise exec -- blood build jolt_cli.warm.main --release -o target/release/warm
mise exec -- python tools/compiler/bench.py --files 100
mise exec -- python tools/compiler/bench.py --library junit-jupiter-api
```

The benchmark reports median wall time after three warmups and seven measured
builds. Each CLI sample starts a new process. The warm samples reuse the javac
file manager or Jolt classpath in a single process. Each sample reads the
sources and writes a fresh directory of class files. Source discovery and
verification run outside the timers.

The first CLI pair must agree on the API and program output. Every subsequent
build must reproduce its own compiler's class files byte for byte. The harness
also checks Jolt with reversed and shuffled source paths. For binaries outside
`target/release`, pass both `--jolt` and `--warm-jolt`.
