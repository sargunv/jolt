# Java compiler measurements

This run used revision `339f5e21` on an Apple M6 with 12 logical CPUs, macOS
27.0.1 arm64 and the project's JDK 25.0.3. The [harness guide](README.md)
describes input selection and verification.

## Correctness

- The release binary matched all 1,140 cases at seed 2501. The suite included
  1,107 local probes, eight Spring groups and 25 library builds. Both compilers
  accepted 464 cases and rejected 676 at the expected file and line. Each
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

### Independent OpenJDK compiler tests

The [OpenJDK sweep](langtools.md) compared 1,491 isolated tests from `jdk-25+36`
with javac 25.0.3. Of these, 1,386 matched and 105 differed. No invalid program
was accepted. Every class produced for a valid input passed JVM verification.

| Reference outcome | Matched | Unsupported |      Wrong decision | Diagnostic location mismatch | API mismatch |
| ----------------- | ------: | ----------: | ------------------: | ---------------------------: | -----------: |
| 624 valid         |     601 |           3 | 19 false rejections |                            0 |            1 |
| 867 invalid       |     785 |          15 | 0 false acceptances |                           67 |            0 |

Thirteen of the 18 unsupported cases involve overload resolution with functional
arguments. Four hit class file limits and one reaches the expression nesting
limit. The sweep does not run the programs. A negative case matches if Jolt
reports an error at the same file and line as javac and emits no classes. That
leaves the diagnostic wording and underlying cause unchecked.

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
| ANTLR runtime, 174 files           |   26.756 |   645.758 |   20.860 |    98.383 |
| Commons Codec, 80 files            |   18.095 |   573.299 |   12.752 |    69.635 |
| Commons Lang, 249 files            |   52.173 |  1117.935 |   43.507 |   235.043 |
| Gson, 81 files                     |   22.959 |   617.047 |   16.205 |    83.743 |
| SnakeYAML, 123 files               |   26.284 |   606.789 |   19.871 |    87.841 |
| JavaPoet, 17 files                 |   11.868 |   421.585 |    6.379 |    48.433 |
| SLF4J API, 47 files                |   10.473 |   383.733 |    5.635 |    40.256 |
| Spring standalone batch, 231 files |   25.531 |   483.677 |   18.006 |    66.393 |
| Checker qualifiers, 357 files      |   24.456 |   454.975 |   19.317 |    69.225 |
| Generated, 1,000 files             |   38.943 |   532.830 |   34.454 |   103.373 |
| Generated, 1 file                  |    2.970 |   147.243 |    0.093 |     5.446 |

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
```
