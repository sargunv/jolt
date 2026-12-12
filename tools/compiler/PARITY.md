# Java 25 compiler parity

The reference is Azul Zulu 25.34+17-CA, javac 25.0.3+9. The
[runner](README.md#exact-javac-parity) compares all paths and bytes, including
diagnostics. A case matches only if every check passes. Javac must reproduce its
output in two clean directories before the runner compares Jolt. JVM
verification and execution are independent checks.

## Measured coverage

These are separate, overlapping selections. The generated inputs use seed 2501
and 512 methods per family. All rows used the same native debug build on macOS
arm64. No reference changed between repeats. There were no extra output paths or
harness failures.

| Selection                          | Exact cases | Javac classes | Identical | Changed | Missing |
| ---------------------------------- | ----------: | ------------: | --------: | ------: | ------: |
| Default parity                     |       43/43 |            49 |        49 |       0 |       0 |
| Extended parity                    |       25/28 |            37 |        37 |       0 |       0 |
| Core                               |       18/20 |           395 |       201 |     194 |       0 |
| OpenJDK multi-file compile actions |       12/30 |            80 |        61 |       9 |      10 |
| Guava 33.4.8-jre, 615 sources      |         0/1 |         1,914 |       511 |   1,403 |       0 |
| Spring combined, 1,325 sources     |         0/1 |         1,758 |       700 |   1,058 |       0 |

The default selection includes nine single-error rejections. CI also runs the
independent semantic oracle. Neither selection establishes Java language
conformance. The compiler checkpoint for comparison is `38f7f50c`.

## What the differences mean

- The extended cases expose a missing `strictfp` warning, two missing
  unchecked-operation notes and a second error in a different method.
- The core differences are the mixed numeric generator and the generator
  crossing constant bindings, lambdas and local classes. For example, javac
  records the class owning a folded field reference even if the instruction
  loads a literal.
- The multi-file selector uses 30 descriptions from 5,554 Java files at OpenJDK
  tag `jdk-25+36`. It excludes 5,524 paths as descriptions. Some are sources
  named by selected actions. The report records the reason for each path. All 30
  acceptance decisions agree. Javac can write classes from valid files in a
  rejected batch, while Jolt withholds all output.
- All 13 Guava and 11 Spring switch mapping classes match javac. Guava also
  produces 46 javac warnings and four notes. Use the per-class offsets and
  decoded diffs to investigate changed files independently.

## Limits of the enum checks

The [replacement test](README.md#enum-switches-and-binary-compatibility)
compares the unchanged client and its helper and runs both with four versions of
an enum. The local oracle also checks initializer order and dead branches. When
several switches use the same enum, the order in which Jolt checks bodies can
still differ from javac's traversal of the enclosing type. This can change
numeric keys and the assignment of tables to interface assertion holders.

The JVM can reject a class even when its bytes match javac. For example, two
enums named `a.b.E` and `a$b.E` in different packages both produce the field
name `$SwitchMap$a$b$E` in a shared helper. Both compilers emit duplicate fields
in that case. The JVM reports `ClassFormatError` under JVMS §4.5.
