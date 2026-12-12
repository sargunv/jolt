# Java compiler measurements

This run used revision `a18310dc` on an Apple M6 with 12 logical CPUs, macOS
27.0.1 arm64 and the project's JDK 25.0.3. The [harness guide](README.md)
describes input selection and verification.

## Correctness

- The release binary matched all 1,287 cases at seed 2501. The suite included
  1,254 local probes, eight Spring groups and 25 library builds. Both compilers
  accepted 534 cases and rejected 753 at the expected file and line. Each
  generator produced 512 methods. Both generated cases also passed at seed 15.
- With Java executables off `PATH` and `JAVA_HOME` pointing to the pinned JDK,
  Jolt compiled 1,392 sources in 25 library builds. Reversing and shuffling the
  source order within each library reproduced all 1,903 class files byte for
  byte.
- Fourteen library clients passed all 56 combinations of client and library
  compiler. They exercise generated source from JavaPoet, annotated records in
  Gson, YAML aliases in SnakeYAML, stream collectors and reflective calls in
  Commons Lang and other [library behavior](README.md#running-library-clients).
  A separate named module test discovers service providers on the module path.
- The [library suite](README.md) verifies complete Java source sets. These
  include ANTLR, Apache Commons CLI, Codec, CSV and Lang, jopt-simple, lz4-java,
  Gson, JavaPoet, SnakeYAML, RE2/J, JSON-java, minimal-json, the Checker
  Framework qualifiers and nine SLF4J artifacts. The SLF4J companions use pinned
  binary dependencies. The inspector loads emitted classes without initializing
  them. No upstream tests or build scripts run. An extra synthetic enum switch
  helper accounts for the difference between 52 SLF4J API classes from Jolt and
  53 from javac.
- Of 5,000 Spring Framework sources at
  `9e8cea3ef8ae02efb7956b071cd7bbef7c22cb82`, javac accepted 231 with the JDK
  alone in isolation. Jolt matched the inspected APIs and passed JVM
  verification on all 231, individually and in a single batch of 248 class
  files. The other 4,769 files did not enter the comparison. No full Spring
  module build was attempted in this sweep.

The CLI test `compile_switch_restores_wide_arguments_after_cleanup` runs
separately. It passes a `long` and a `double` to a constructor before a switch
expression containing `try`, `catch` and `finally`. javac 25.0.3 exits with a
`NullPointerException` in `Gen.doHandleSwitchExpression`. The JVM verified
Jolt's output and both execution paths printed the expected results. This test
is outside the agreement counts.

### Independent OpenJDK compiler tests

The two [OpenJDK sweeps](langtools.md) compared 1,974 isolated tests from
`jdk-25+36` with javac 25.0.3. Of these, 1,890 matched and 84 differed. Jolt
accepted none of the 867 invalid programs. Every class produced for a valid
input passed JVM verification. Neither sweep runs the test programs.

| Selection | Reference outcome | Matched | Unsupported |      Wrong decision | Diagnostic location mismatch | API mismatch |
| --------- | ----------------- | ------: | ----------: | ------------------: | ---------------------------: | -----------: |
| Compile   | 624 valid         |     612 |           3 |  8 false rejections |                            0 |            1 |
| Compile   | 867 invalid       |     806 |           7 | 0 false acceptances |                           54 |            0 |
| Main      | 483 valid         |     472 |           2 |  9 false rejections |                            0 |            0 |

Seven of the 12 unsupported cases involve overload resolution with functional
arguments. Four hit class file limits and one reaches the expression nesting
limit. A negative case matches if Jolt reports an error at the same file and
line as javac and emits no classes. That leaves the diagnostic wording and
underlying cause unchecked.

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
| ANTLR runtime, 174 files           |   29.087 |   650.428 |   21.527 |    96.751 |
| Commons Codec, 80 files            |   18.273 |   580.748 |   12.597 |    71.498 |
| Commons Lang, 249 files            |   53.623 |  1100.428 |   43.741 |   237.833 |
| Gson, 81 files                     |   23.550 |   612.064 |   16.767 |    82.147 |
| SnakeYAML, 123 files               |   26.986 |   610.747 |   20.288 |    89.776 |
| JavaPoet, 17 files                 |   11.914 |   422.640 |    6.324 |    49.094 |
| SLF4J API, 47 files                |   10.402 |   384.064 |    5.650 |    39.050 |
| Spring standalone batch, 231 files |   25.452 |   484.442 |   18.593 |    68.973 |
| Checker qualifiers, 357 files      |   24.887 |   459.246 |   22.981 |    66.260 |
| Generated, 1,000 files             |   39.724 |   533.837 |   35.191 |   108.807 |
| Generated, 1 file                  |    3.068 |   147.008 |    0.094 |     5.536 |

The relative timings depend on source complexity, filesystem and JVM warmup.
Jolt implements a subset of javac's checks. These measurements exclude
annotation processing, incremental builds and build system overhead.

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
```
