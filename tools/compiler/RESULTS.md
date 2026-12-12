# Java compiler measurements

This run used revision `aa4abda4` on an Apple M6 with 12 logical CPUs, macOS
27.0.1 arm64 and the project's JDK 25.0.3. The [harness guide](README.md)
describes input selection and verification.

## Correctness

- The release binary matched all 959 cases at seed 2501. The suite included 927
  local probes, eight Spring groups and 24 library builds. Both compilers
  accepted 371 cases and rejected 588 at the expected file and line. Each
  generator produced 512 methods. Both generated cases also passed at seed 15.
- Thirteen library clients passed all 52 combinations of client and library
  compiler. They exercise generated source from JavaPoet, annotated records in
  Gson, YAML aliases in SnakeYAML and other
  [library behavior](README.md#running-library-clients). A separate named module
  test discovers service providers on the module path.
- The [library suite](README.md) verifies complete Java source sets. These
  include ANTLR, Apache Commons CLI, Codec and CSV, jopt-simple, lz4-java, Gson,
  JavaPoet, SnakeYAML, RE2/J, JSON-java, minimal-json, the Checker Framework
  qualifiers and nine SLF4J artifacts. The SLF4J companions use pinned binary
  dependencies. The inspector loads emitted classes without initializing them.
  No upstream tests or build scripts run. An extra synthetic enum switch helper
  accounts for the difference between 52 SLF4J API classes from Jolt and 53 from
  javac.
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
| 624 valid         |     518 |          42 |             64 false rejections |                             0 |
| 867 invalid       |     743 |          46 |             0 false acceptances |                            78 |

The most frequent unsupported diagnostics were local type declarations (34),
intersection types (7) and overloads with generic function types (7). The sweep
does not execute programs. Matching a negative case requires the same source and
line as javac and no output files. A matching location alone cannot establish
that the compiler reported the same underlying error.

The sweep still has 230 disagreements. Of the 867 negative inputs, 46 stopped at
an unsupported feature and 78 produced an error at a different location. These
measurements cover selected inputs and properties. Full Java conformance and
runtime equivalence of imported libraries remain open.

## Clean builds

Median wall times in milliseconds across 11 builds after 12 warmups. Lower is
better. The CLI includes process startup and shutdown. The API uses an existing
process and reuses the binary classpath or standard file manager. Every sample
reads source files and writes a fresh directory on a warm filesystem cache.

| Workload                           | Jolt CLI | javac CLI | Jolt API | javac API |
| ---------------------------------- | -------: | --------: | -------: | --------: |
| ANTLR runtime, 174 files           |   28.971 |   653.572 |   21.816 |    95.874 |
| Commons Codec, 80 files            |   19.829 |   566.227 |   14.970 |    72.381 |
| Gson, 81 files                     |   26.030 |   611.307 |   19.663 |    82.679 |
| SnakeYAML, 123 files               |   27.984 |   609.374 |   21.523 |    88.249 |
| JavaPoet, 17 files                 |   18.444 |   432.024 |   13.565 |    49.106 |
| SLF4J API, 47 files                |   12.043 |   383.162 |    7.044 |    40.423 |
| Spring standalone batch, 231 files |   25.431 |   481.697 |   18.253 |    65.066 |
| Checker qualifiers, 357 files      |   24.573 |   457.471 |   19.367 |    68.121 |
| Generated, 1,000 files             |   39.015 |   537.506 |   34.889 |   102.988 |
| Generated, 1 file                  |    3.087 |   147.250 |    0.093 |     5.156 |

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
