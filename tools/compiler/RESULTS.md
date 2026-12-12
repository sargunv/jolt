# Java compiler measurements

This run used revision `33d29036` on an Apple M6 with 12 logical CPUs, macOS
27.0.1 arm64 and the project's JDK 25.0.3. The [harness guide](README.md)
describes input selection and verification.

## Correctness

- The release build matched all 532 oracle cases at seed 2501. Both compilers
  accepted 190 cases and rejected 342 at the expected file and line. Each
  generator produced 512 methods. The two generated cases also passed at
  seed 15.
- Each separate client ran in all four client and library compiler combinations.
  The calculator uses binary record metadata and a sealed hierarchy to compile
  an exhaustive switch across compilation units.
- The verified library inputs include the full Java sources of fnv-java, Murmur
  1.0.0 and SLF4J API 2.0.17. Imported code was inspected without running its
  main methods or upstream test suites. The SLF4J builds emitted 52 classes with
  Jolt and 53 with javac. An extra synthetic enum switch helper accounts for the
  difference.
- Of 5,000 Spring Framework sources at
  `9e8cea3ef8ae02efb7956b071cd7bbef7c22cb82`, javac accepted 231 with the JDK
  alone in isolation. Jolt matched the inspected APIs and passed JVM
  verification on all 231, individually and in a single batch of 248 class
  files. The other 4,769 files did not enter the comparison. No full Spring
  module build was attempted in this sweep.

These observations cover selected inputs and properties. They establish neither
Java conformance nor runtime equivalence of the imported libraries.

## Clean builds

Median wall times in milliseconds across 11 builds after 12 warmups. Lower is
better. The CLI includes process startup and shutdown. The API uses an existing
process and reuses the binary classpath or standard file manager. Every sample
reads source files and writes a fresh directory on a warm filesystem cache.

| Workload                           | Jolt CLI | javac CLI | Jolt API | javac API |
| ---------------------------------- | -------: | --------: | -------: | --------: |
| SLF4J API, 47 files                |   13.315 |   381.357 |    8.763 |    37.406 |
| Spring standalone batch, 231 files |   29.325 |   480.680 |   23.616 |    66.848 |
| Generated, 1,000 files             |   57.612 |   535.628 |   52.677 |   102.495 |
| Generated, 1 file                  |    3.083 |   147.137 |    0.140 |     5.117 |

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
mise run compiler:bench --library slf4j --warmups 12 --runs 11
mise run compiler:bench --spring-reference target/compiler-sweep/REPORT --warmups 12 --runs 11
mise run compiler:bench --files 1000 --warmups 12 --runs 11
mise run compiler:bench --files 1 --warmups 12 --runs 11
```
