# Java compiler measurements

This run used revision `b94911f0` on an Apple M6 with 12 logical CPUs, macOS
27.0.1 arm64 and the project's JDK 25.0.3. The [harness guide](README.md)
describes input selection and verification.

## Correctness

- The release binary matched all 1,473 cases at seed 2501. The suite included
  1,427 local probes, eight Spring groups and 38 library builds. Both compilers
  accepted 620 cases and rejected 853 at the expected file and line. Each
  generator produced 512 methods. Both generated cases also passed at seed 15.
- With Java executables off `PATH` and `JAVA_HOME` pointing to the pinned JDK,
  Jolt compiled 2,267 sources in 38 library builds. Reversing and shuffling the
  source order within each library reproduced all 3,149 class files byte for
  byte.
- Twenty-seven library clients passed all 108 combinations of client and library
  compiler. They exercise generated source from JavaPoet, annotated records in
  Gson, JSON record binding and Java time in Jackson, YAML aliases in SnakeYAML,
  stream collectors and reflective calls in Commons Lang and other
  [library behavior](README.md#running-library-clients). A separate named module
  test discovers service providers on the module path.
- The [library suite](README.md) verifies complete Java source sets. These
  include ANTLR, Apache Commons CLI, Codec, CSV and Lang, jopt-simple, lz4-java,
  Gson, JavaPoet, SnakeYAML, RE2/J, JSON-java, minimal-json, the Checker
  Framework qualifiers, thirteen Jackson modules and nine SLF4J artifacts. The
  Jackson modules and SLF4J companions use pinned binary dependencies. The
  inspector loads emitted classes without initializing them. No upstream tests
  or build scripts run. An extra synthetic enum switch helper accounts for the
  difference between 52 SLF4J API classes from Jolt and 53 from javac.
- Of 5,000 Spring Framework sources at
  `9e8cea3ef8ae02efb7956b071cd7bbef7c22cb82`, javac accepted 231 with the JDK
  alone in isolation. Jolt matched the inspected APIs and passed JVM
  verification on all 231, individually and in a single batch of 248 class
  files. The other 4,769 files did not enter the comparison. No full Spring
  module build was attempted in this sweep.

The `compiler-tools` case builds all four Java helpers from this directory and
runs the resulting inspector on its own class files. The inspector used to check
both builds is always compiled independently with javac.

The CLI test `compile_switch_restores_wide_arguments_after_cleanup` runs
separately. It passes a `long` and a `double` to a constructor before a switch
expression containing `try`, `catch` and `finally`. javac 25.0.3 exits with a
`NullPointerException` in `Gen.doHandleSwitchExpression`. The JVM verified
Jolt's output and both execution paths printed the expected results. This test
is outside the agreement counts.

### Independent OpenJDK compiler tests

The three [OpenJDK sweeps](langtools.md) compared 2,004 compile actions from
`jdk-25+36` with javac 25.0.3. Both compilers accepted the same 1,123 programs
and rejected the other 881. All emitted classes passed JVM verification. The
stricter comparison of APIs and diagnostic locations matched in 1,972 cases and
failed in 32. The sweeps do not run the upstream test programs.

| Selection | Reference outcome | Matched | Diagnostic location mismatch | API mismatch |
| --------- | ----------------- | ------: | ---------------------------: | -----------: |
| Compile   | 624 valid         |     623 |                            0 |            1 |
| Compile   | 867 invalid       |     836 |                           31 |            0 |
| Main      | 483 valid         |     483 |                            0 |            0 |
| Multi     | 16 valid          |      16 |                            0 |            0 |
| Multi     | 14 invalid        |      14 |                            0 |            0 |

A negative case matches if Jolt reports an error at the same file and line as
javac and emits no classes. That leaves the diagnostic wording and underlying
cause unchecked. In particular, a source with several errors can hide a missed
error or a rejection of valid code elsewhere. Tests that isolate each expression
separately help distinguish these cases from differences in diagnostic order.

The API mismatch is in
`annotations/typeAnnotations/newlocations/AllLocations.java`. On two annotations
of a constructor type argument in an anonymous class creation, javac 25.0.3
attaches `CLASS_EXTENDS` to the enclosing method. Jolt emits
`CONSTRUCTOR_INVOCATION_TYPE_ARGUMENT` in its `Code` attribute.
[JVMS §4.7.20, tables B and C](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.20-410)
associate constructor type arguments with `Code` and reserve `CLASS_EXTENDS` for
the class itself. The harness records the difference as a failure.

## Clean builds

Median wall times in milliseconds across 11 builds after 12 warmups. Lower is
better. The CLI includes process startup and shutdown. The API uses an existing
process and reuses the binary classpath or standard file manager. Every sample
reads source files and writes a fresh directory on a warm filesystem cache.

| Workload                           | Jolt CLI | javac CLI | Jolt API | javac API |
| ---------------------------------- | -------: | --------: | -------: | --------: |
| ANTLR runtime, 174 files           |   23.517 |   647.735 |   18.128 |   100.531 |
| Commons Codec, 80 files            |   16.531 |   573.711 |   10.747 |    71.068 |
| Commons Lang, 249 files            |   44.590 |  1100.182 |   36.403 |   230.053 |
| Jackson Databind, 478 files        |  112.303 |  1532.574 |   94.673 |   439.974 |
| Gson, 81 files                     |   20.885 |   614.346 |   14.480 |    82.780 |
| SnakeYAML, 123 files               |   23.809 |   607.352 |   17.934 |    91.472 |
| JavaPoet, 17 files                 |   11.545 |   426.075 |    5.662 |    45.379 |
| SLF4J API, 47 files                |   10.126 |   380.301 |    5.203 |    42.420 |
| Spring standalone batch, 231 files |   25.190 |   481.108 |   17.639 |    69.667 |
| Checker qualifiers, 357 files      |   25.414 |   455.817 |   19.595 |    64.252 |
| Generated, 1,000 files             |   38.527 |   533.282 |   33.966 |   103.480 |
| Generated, 1 file                  |    2.930 |   146.080 |    0.092 |     5.364 |

Across the nine libraries and the Spring batch, javac took 13.6 to 37.6 times as
long as Jolt with fresh processes and 3.3 to 8.2 times as long with warm APIs.
These ratios exclude the two generated workloads. The relative timings depend on
source complexity, filesystem and JVM warmup. Jolt implements a subset of
javac's checks. These measurements exclude annotation processing, incremental
builds and build system overhead.

## Reproduce

Run the following commands in a checkout with the pinned tools and imports. Use
the report directory printed by the sweep in place of `REPORT`.

```sh
mise exec -- cargo build --release -p jolt_cli -p jolt_compiler --bin jolt --example warm
mise exec -- python tools/compiler/oracle.py --suite all --count 512
mise exec -- python tools/compiler/oracle.py --case 'generated*' --seed 15 --count 512
mise exec -- python tools/compiler/clients.py
mise exec -- python tools/compiler/sweep.py
mise run compiler:bench --library antlr --warmups 12 --runs 11
mise run compiler:bench --library commons-codec --warmups 12 --runs 11
mise run compiler:bench --library commons-lang3 --warmups 12 --runs 11
mise run compiler:bench --library jackson-databind --warmups 12 --runs 11
mise run compiler:bench --library gson --warmups 12 --runs 11
mise run compiler:bench --library snakeyaml --warmups 12 --runs 11
mise run compiler:bench --library javapoet --warmups 12 --runs 11
mise run compiler:bench --library checker-qual --warmups 12 --runs 11
mise run compiler:bench --library slf4j --warmups 12 --runs 11
mise run compiler:bench --spring-reference target/compiler-sweep/REPORT --warmups 12 --runs 11
mise run compiler:bench --files 1000 --warmups 12 --runs 11
mise run compiler:bench --files 1 --warmups 12 --runs 11
```

Run the independent sweep separately. It exits with status 1 when it finds false
acceptances or other conformance failures.

```sh
mise exec -- python tools/compiler/langtools.py
mise exec -- python tools/compiler/langtools.py --suite main
mise exec -- python tools/compiler/langtools.py --suite multi
```
