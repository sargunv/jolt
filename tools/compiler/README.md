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
