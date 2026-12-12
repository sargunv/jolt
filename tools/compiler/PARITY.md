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
| Default parity                     |       52/52 |           451 |       451 |       0 |       0 |
| Extended parity                    |       32/35 |            58 |        58 |       0 |       0 |
| Core                               |       20/20 |           395 |       395 |       0 |       0 |
| OpenJDK multi-file compile actions |       15/30 |            80 |        69 |       1 |      10 |
| Guava 33.4.8-jre, 615 sources      |         0/1 |         1,914 |       641 |   1,273 |       0 |
| Spring combined, 1,325 sources     |         0/1 |         1,758 |       766 |     992 |       0 |

The default selection includes ten single-error rejections and all of core. CI
also runs the independent semantic oracle. Neither selection establishes Java
language conformance. The compiler checkpoint for comparison is `38f7f50c`.

## Independent checks

The local semantic oracle agrees on 630 accepted and 925 rejected cases with
seed 2501 and 64 generated methods per family. All 33 library clients and the
module-path checks pass with both compilers in each producer and consumer role.
The platform check agrees on 992 accessible and 959 inaccessible inputs.

The [OpenJDK execution suite](langtools-runtime.md) passes all 151 reviewed
programs. It excludes 5,403 paths, including helpers and programs outside the
reviewed set. These counts measure behavior separately from byte equality.

## What the differences mean

- The extended cases expose a missing `strictfp` warning, two missing
  unchecked-operation notes and a second error in a different method.
- The multi-file selector uses 30 descriptions from 5,554 Java files at OpenJDK
  tag `jdk-25+36`. It excludes 5,524 paths as descriptions. Some are sources
  named by selected actions. The report records the reason for each path. All 30
  acceptance decisions agree. Javac can write classes from valid files in a
  rejected batch, while Jolt withholds all output. Fourteen rejected batches
  have different diagnostic streams. The successful build of
  `flow/T8042741/PositionTest.java` differs in inferred lambda exceptions, field
  owners, local slots and line numbers.
- All 13 Guava and 11 Spring switch mapping classes match javac. Guava also
  produces 46 javac warnings and four notes. Use the per-class offsets and
  decoded diffs to investigate changed files independently.

## Limits of constant and lambda lowering

A class declaration inside a dead branch can prevent javac from pruning the
condition. Jolt can omit a constant-pool dependency of that condition. Numeric
conditionals passed to overloaded methods can use an extra conversion. A
forwarding anonymous constructor can omit a superclass parameter's `final` flag.
Serializable lambdas have a separate naming algorithm and can differ from javac
even when ordinary lambda methods match.

## Javac and the Java specification

Two numeric examples in `numeric-coercions` illustrate why exact output and
language conformance need separate checks.

- JLS §§4.12.4 and 15.29 allow a constant variable initialized with `2L >>> 1L`.
  The pinned compiler's `ConstFold.fold2` handles `lushr` and omits `lushrl`.
  Both compilers emit the shift in the static initializer and omit the field's
  `ConstantValue` attribute. With `2L >>> 1` both write a constant field.
- JLS §§15.8.5 and 15.25 give a numeric conditional with `long` and `float`
  operands the type `float`, including in parentheses. In a method returning
  `double`, both compilers widen the selected `long` directly to `double` for
  `return b ? x : f;`. With `return (b ? x : f);` both convert through `float`.
  For `b = true` and `x = 16777217L`, the two methods return `16777217.0` and
  `16777216.0` respectively.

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
