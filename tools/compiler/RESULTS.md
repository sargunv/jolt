# Java compiler measurements

This run used compiler revision `c3d2b813` and harness revision `38c398ce` on an
Apple M6 with 12 logical CPUs, macOS 27.0.1 arm64 and the project's JDK 25.0.3.
The [harness guide](README.md) describes input selection and verification.

## Correctness

- The release binary matched all 1,564 cases at seed 2501. The suite included
  1,511 local probes, eight Spring groups and 45 library builds. Both compilers
  accepted 656 cases and rejected 908 at the expected file and line. Each
  generator produced 512 methods. Both generated cases also passed at seed 15.
- With Java executables off `PATH` and `JAVA_HOME` pointing to the pinned JDK,
  Jolt compiled 3,592 Java files from 44 libraries into 4,896 class files. A
  45th build combines six of these libraries in one invocation. Reversing and
  shuffling the source order reproduced every Jolt class file byte for byte in
  all 45 builds.
- Thirty-two library client cases passed all 128 combinations of client and
  library compiler. They exercise generated source from JavaPoet, annotated
  records in Gson, JSON record binding and Java time in Jackson, YAML aliases in
  SnakeYAML, stream collectors and reflective calls in Commons Lang and other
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
  Framework qualifiers, thirteen Jackson modules, nine SLF4J artifacts and six
  Spring artifacts. The Jackson modules and SLF4J companions use pinned binary
  dependencies. The inspector loads emitted classes without initializing them.
  No upstream tests or build scripts run. An extra synthetic enum switch helper
  accounts for the difference between 52 SLF4J API classes from Jolt and 53 from
  javac.
- `spring-combined` builds all 1,325 Java files in the Spring Framework 7.0.8
  source JARs for Context, Beans, Expression, AOP, Instrument and Context
  Indexer. They include 98 package descriptors. The 27 binary dependencies
  include Spring Core and exclude all six artifacts built from source. Jolt
  wrote 1,747 class files and javac wrote 1,758. The 11 extra classes are
  synthetic enum switch maps. The inspected APIs matched. The Jolt class files
  were identical to those from the six separate builds against published
  dependencies. The Context client checked dependency injection, conditional
  events, leap-day scheduling and caching asynchronous results. The builds
  exclude Kotlin, annotation processing and Gradle tasks.
- In a separate sweep of 5,000 Spring Framework sources at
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

The three [OpenJDK sweeps](langtools.md) compared 2,005 compile actions from
`jdk-25+36` with javac 25.0.3. Both compilers accepted the same 1,124 programs
and rejected the other 881. All emitted classes passed JVM verification. The
stricter comparison of APIs and diagnostic locations matched in 1,973 cases and
failed in 32. The sweeps do not run the upstream test programs.

| Selection | Reference outcome | Matched | Diagnostic location mismatch | API mismatch |
| --------- | ----------------- | ------: | ---------------------------: | -----------: |
| Compile   | 625 valid         |     624 |                            0 |            1 |
| Compile   | 867 invalid       |     836 |                           31 |            0 |
| Main      | 483 valid         |     483 |                            0 |            0 |
| Multi     | 16 valid          |      16 |                            0 |            0 |
| Multi     | 14 invalid        |      14 |                            0 |            0 |

A negative case matches if Jolt reports an error at the same file and line as
javac and emits no classes. That leaves the diagnostic wording and underlying
cause unchecked. In particular, a source with several errors can hide a missed
error or a rejection of valid code elsewhere. The 34 `conformance-isolated-*`
cases in the local suite check individual expressions and declarations from
these problem areas. They cover constructor prologues, array creation, method
references and lambda bodies in initializers. They do not change how the
independent sweep scores the original programs.

The API mismatch at `c3d2b813` was in
`annotations/typeAnnotations/newlocations/AllLocations.java`. On two annotations
of a constructor type argument in an anonymous class creation, javac 25.0.3
attaches `CLASS_EXTENDS` to the enclosing method. That Jolt build emitted
`CONSTRUCTOR_INVOCATION_TYPE_ARGUMENT` in its `Code` attribute.
[JVMS §4.7.20, tables B and C](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.20-410)
associate constructor type arguments with `Code` and reserve `CLASS_EXTENDS` for
the class itself. See the [parity ledger](PARITY.md) for the current results.

## Clean builds

Median wall times in milliseconds across 11 builds after 12 warmups. Lower is
better. The CLI includes process startup and shutdown. The API uses an existing
process and reuses the binary classpath or standard file manager. Every sample
reads source files and writes a fresh directory on a warm filesystem cache.

| Workload                           | Jolt CLI | javac CLI | Jolt API | javac API |
| ---------------------------------- | -------: | --------: | -------: | --------: |
| Spring combined, 1,325 files       |  155.343 |  2152.143 |  128.942 |   757.499 |
| Spring Context, 625 files          |   81.636 |  1450.065 |   58.500 |   353.510 |
| Spring Beans, 336 files            |   54.962 |  1169.294 |   41.385 |   256.807 |
| Spring Expression, 123 files       |   21.426 |   700.027 |   13.512 |    93.936 |
| Jackson Databind, 478 files        |  100.549 |  1509.635 |   78.271 |   432.424 |
| Commons Lang, 249 files            |   41.988 |  1098.541 |   33.036 |   229.158 |
| ANTLR runtime, 174 files           |   22.258 |   657.497 |   16.144 |    94.861 |
| Commons Codec, 80 files            |   15.353 |   572.954 |    9.677 |    72.717 |
| Gson, 81 files                     |   19.684 |   617.966 |   14.721 |    85.976 |
| SnakeYAML, 123 files               |   22.897 |   608.641 |   15.905 |    89.149 |
| JavaPoet, 17 files                 |   11.415 |   423.043 |    5.153 |    49.129 |
| SLF4J API, 47 files                |   10.020 |   385.300 |    5.002 |    43.880 |
| Checker qualifiers, 357 files      |   23.749 |   462.827 |   18.352 |    65.544 |
| Spring standalone batch, 231 files |   24.502 |   485.588 |   16.947 |    68.676 |
| Generated, 1,000 files             |   37.579 |   538.816 |   32.990 |   101.261 |
| Generated, 1 file                  |    3.004 |   147.339 |    0.089 |     5.282 |

Across the 14 library and Spring workloads, javac took 13.9 to 38.5 times as
long as Jolt with fresh processes and 3.6 to 9.5 times as long with warm APIs.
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
mise exec -- python tools/compiler/oracle.py --suite local --case 'conformance-isolated-*'
mise exec -- python tools/compiler/oracle.py --case 'generated*' --seed 15 --count 512
mise exec -- python tools/compiler/clients.py
mise exec -- python tools/compiler/module_path.py
mise exec -- python tools/compiler/module_libraries.py
mise exec -- python tools/compiler/platform_scope.py
mise exec -- python tools/compiler/sweep.py
mise run compiler:bench --library spring-combined --warmups 12 --runs 11
mise run compiler:bench --library spring-context --warmups 12 --runs 11
mise run compiler:bench --library spring-beans --warmups 12 --runs 11
mise run compiler:bench --library spring-expression --warmups 12 --runs 11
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
