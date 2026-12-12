# Java compiler measurements

This run used revision `48e6ce97` on an Apple M6 with 12 logical CPUs, macOS
27.0.1 arm64 and the project's JDK 25.0.3. The [harness guide](README.md)
describes input selection and verification.

## Correctness

- The release binary matched all 737 cases at seed 2501. The suite included 708
  local probes, eight Spring groups and 21 library builds. Both compilers
  accepted 288 cases and rejected 449 at the expected file and line. Each
  generator produced 512 methods. Both generated cases also passed at seed 15.
- Each separate client ran in all four client and library compiler combinations.
  The calculator uses binary record metadata and a sealed hierarchy to compile
  an exhaustive switch across compilation units.
- The [library suite](README.md) verifies complete Java source sets. These
  include ANTLR, Apache Commons CLI, Codec and CSV, jopt-simple, lz4-java,
  RE2/J, JSON-java, minimal-json, the Checker Framework qualifiers and nine
  SLF4J artifacts. The SLF4J companions use pinned binary dependencies. The
  inspector loads emitted classes without initializing them. No upstream tests
  or build scripts run. An extra synthetic enum switch helper accounts for the
  difference between 52 SLF4J API classes from Jolt and 53 from javac.
- Of 5,000 Spring Framework sources at
  `9e8cea3ef8ae02efb7956b071cd7bbef7c22cb82`, javac accepted 231 with the JDK
  alone in isolation. Jolt matched the inspected APIs and passed JVM
  verification on all 231, individually and in a single batch of 248 class
  files. The other 4,769 files did not enter the comparison. No full Spring
  module build was attempted in this sweep.

### Independent OpenJDK compiler tests

The [OpenJDK sweep](langtools.md) compared 1,491 isolated tests from `jdk-25+36`
with javac 25.0.3. The suite contains known failures. Every reported successful
compilation passed JVM verification, and every accepted positive program had a
matching inspected API.

| Reference outcome | Matched | Unsupported | Wrong accept or reject decision | Wrong diagnostic line or file |
| ----------------- | ------: | ----------: | ------------------------------: | ----------------------------: |
| 624 valid         |     433 |          88 |            103 false rejections |                             0 |
| 867 invalid       |     613 |         134 |            38 false acceptances |                            82 |

The largest unsupported groups were ambiguous functional argument targets (64),
annotation placement (46) and declarations in blocks (34). The sweep does not
execute programs. Matching a negative case requires the same source and line as
javac and no output files. A matching location alone cannot establish that the
compiler reported the same underlying error.

These observations cover selected inputs and properties. They establish neither
Java conformance nor runtime equivalence of the imported libraries.

## Clean builds

Median wall times in milliseconds across 11 builds after 12 warmups. Lower is
better. The CLI includes process startup and shutdown. The API uses an existing
process and reuses the binary classpath or standard file manager. Every sample
reads source files and writes a fresh directory on a warm filesystem cache.

| Workload                           | Jolt CLI | javac CLI | Jolt API | javac API |
| ---------------------------------- | -------: | --------: | -------: | --------: |
| ANTLR runtime, 174 files           |   29.948 |   658.680 |   25.030 |   103.232 |
| Commons Codec, 80 files            |   20.292 |   579.484 |   15.049 |    70.978 |
| SLF4J API, 47 files                |   12.331 |   387.385 |    7.887 |    40.518 |
| Spring standalone batch, 231 files |   28.965 |   480.319 |   22.196 |    74.171 |
| Checker qualifiers, 357 files      |   30.395 |   454.840 |   25.332 |    66.024 |
| Generated, 1,000 files             |   54.338 |   543.555 |   49.350 |   103.158 |
| Generated, 1 file                  |    2.791 |   148.179 |    0.092 |     5.224 |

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
mise exec -- python tools/compiler/sweep.py
mise run compiler:bench --library antlr --warmups 12 --runs 11
mise run compiler:bench --library commons-codec --warmups 12 --runs 11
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
