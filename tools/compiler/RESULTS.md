# Java compiler measurements

This run used revision `97a14513` on an Apple M6 with 12 logical CPUs, macOS
27.0.1 arm64 and the project's JDK 25.0.3. The [harness guide](README.md)
describes input selection and verification.

## Correctness

- The release binary matched all 1,483 cases at seed 2501. The suite included
  1,437 local probes, eight Spring groups and 38 library builds. Both compilers
  accepted 622 cases and rejected 861 at the expected file and line. Each
  generator produced 512 methods. Both generated cases also passed at seed 15.
- With Java executables off `PATH` and `JAVA_HOME` pointing to the pinned JDK,
  Jolt compiled 2,267 sources in 38 library builds. Reversing and shuffling the
  source order within each library reproduced all 3,149 class files byte for
  byte.
- Twenty-seven library clients passed all 108 combinations of client and library
  compiler. They exercise generated source from JavaPoet, annotated records in
  Gson, JSON record binding and Java time in Jackson, YAML aliases in SnakeYAML,
  stream collectors and reflective calls in Commons Lang and other
  [library behavior](README.md#running-library-clients). The separate
  [module path tests](README.md#testing-the-module-path) passed 20 JVM
  executions and 44 rejection checks across the four pairings. Three named
  clients of Gson, Jackson and SLF4J passed all 12 executions.
- The default JDK visibility sweep matched all 1,951 probes. It covered 71
  module imports and both a wildcard import and a package declaration for each
  of 940 packages. Both compilers accepted 992 and rejected 959. These probes
  check acceptance, diagnostic locations and output paths.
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

The `compiler-tools` case builds all five Java helpers from this directory and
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
| ANTLR runtime, 174 files           |   23.233 |   645.959 |   16.979 |    96.954 |
| Commons Codec, 80 files            |   16.287 |   577.723 |   10.894 |    69.681 |
| Commons Lang, 249 files            |   44.019 |  1104.513 |   36.408 |   235.477 |
| Jackson Databind, 478 files        |  108.900 |  1537.864 |   91.007 |   439.760 |
| Gson, 81 files                     |   20.685 |   609.218 |   15.899 |    82.459 |
| SnakeYAML, 123 files               |   24.118 |   604.503 |   17.705 |    87.349 |
| JavaPoet, 17 files                 |   11.368 |   426.461 |    5.981 |    50.744 |
| SLF4J API, 47 files                |   10.238 |   383.106 |    5.350 |    40.411 |
| Spring standalone batch, 231 files |   24.879 |   484.202 |   18.291 |    68.010 |
| Checker qualifiers, 357 files      |   25.003 |   455.901 |   19.956 |    64.023 |
| Generated, 1,000 files             |   38.570 |   531.528 |   34.228 |   103.519 |
| Generated, 1 file                  |    3.210 |   147.118 |    0.092 |     5.799 |

Across the nine libraries and the Spring batch, javac took 14.1 to 37.5 times as
long as Jolt with fresh processes and 3.2 to 8.5 times as long with warm APIs.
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
mise exec -- python tools/compiler/module_path.py
mise exec -- python tools/compiler/module_libraries.py
mise exec -- python tools/compiler/platform_scope.py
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
