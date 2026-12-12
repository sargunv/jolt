# Java compiler measurements

This run used revision `40ec34a1` on an Apple M6 with 12 logical CPUs, macOS
27.0.1 arm64 and the project's JDK 25.0.3. The [harness guide](README.md)
describes input selection and verification.

## Correctness

- The release binary matched all 663 cases at seed 2501. The suite included 637
  local probes, eight Spring groups and 18 library builds. Both compilers
  accepted 255 cases and rejected 408 at the expected file and line. Each
  generator produced 512 methods. Both generated cases also passed at seed 15.
- Each separate client ran in all four client and library compiler combinations.
  The calculator uses binary record metadata and a sealed hierarchy to compile
  an exhaustive switch across compilation units.
- The [library suite](README.md) verifies complete Java source sets. These
  include Apache Commons CLI, Codec and CSV, RE2/J, JSON-java, minimal-json, the
  Checker Framework qualifiers and nine SLF4J artifacts. The SLF4J companions
  use pinned binary dependencies. The inspector loads emitted classes without
  initializing them. No upstream tests or build scripts run. An extra synthetic
  enum switch helper accounts for the difference between 52 SLF4J API classes
  from Jolt and 53 from javac.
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
| 624 valid         |     412 |         102 |            110 false rejections |                             0 |
| 867 invalid       |     575 |         165 |            47 false acceptances |                            80 |

The largest unsupported groups were ambiguous functional argument targets (62),
annotation placement (46) and multiple levels of named member classes (43). The
sweep does not execute programs. Matching a negative case requires the same
source and line as javac and no output files. A matching location alone cannot
establish that the compiler reported the same underlying error.

These observations cover selected inputs and properties. They establish neither
Java conformance nor runtime equivalence of the imported libraries.

## Clean builds

Median wall times in milliseconds across 11 builds after 12 warmups. Lower is
better. The CLI includes process startup and shutdown. The API uses an existing
process and reuses the binary classpath or standard file manager. Every sample
reads source files and writes a fresh directory on a warm filesystem cache.

| Workload                           | Jolt CLI | javac CLI | Jolt API | javac API |
| ---------------------------------- | -------: | --------: | -------: | --------: |
| Commons Codec, 80 files            |   28.598 |   570.649 |   23.528 |    73.098 |
| SLF4J API, 47 files                |   13.462 |   391.940 |    8.860 |    38.862 |
| Spring standalone batch, 231 files |   30.578 |   482.704 |   23.976 |    69.312 |
| Checker qualifiers, 357 files      |   31.342 |   457.655 |   26.580 |    65.109 |
| Generated, 1,000 files             |   55.786 |   533.716 |   58.174 |   105.802 |
| Generated, 1 file                  |    2.936 |   147.091 |    0.098 |     5.357 |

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
