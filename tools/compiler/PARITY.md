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
| Default parity                     |       85/85 |           480 |       480 |       0 |       0 |
| Extended parity                    |       65/68 |            89 |        89 |       0 |       0 |
| Core                               |       20/20 |           395 |       395 |       0 |       0 |
| OpenJDK multi-file compile actions |       16/30 |            80 |        79 |       1 |       0 |
| Guava 33.4.8-jre, 615 sources      |         0/1 |         1,914 |       683 |   1,231 |       0 |
| Spring combined, 1,325 sources     |         0/1 |         1,758 |       782 |     976 |       0 |

The default selection includes all of core and 34 rejected programs. The
diagnostic streams match on 156 displayed errors, four warnings and 14 notes.
One program triggers 103 errors and checks javac's summary at the display limit.
CI also runs the independent semantic oracle. Neither selection establishes Java
language conformance. The compiler checkpoint for comparison is `38f7f50c`.

## Independent checks

The local semantic oracle agrees on 630 accepted and 925 rejected cases with
seed 2501 and 64 generated methods per family. All 33 library clients and the
module-path checks pass with both compilers in each producer and consumer role.
The platform check agrees on 992 accessible and 959 inaccessible inputs.

The [OpenJDK compile sweep](langtools.md) selects 1,517 of 5,554 paths and
excludes 25 more actions whose isolated javac results differ from the upstream
expectations. Of 625 positive programs, 623 pass verification and API
comparison. Jolt rejects `generics/inference/8159680/T8159680.java` and differs
on type annotations in `AllLocations.java`. Of 867 negative programs, 843 match
on rejection, diagnostic file and line, and class paths. There are 19 diagnostic
location differences. Four programs leave different class paths because the
shared parser rejects constructs that javac checks during attribution. Jolt
accepts the invalid lambda in
`lambda/T8038182/CrashFunctionDescriptorExceptionTest.java`.

The [OpenJDK execution suite](langtools-runtime.md) passes all 151 reviewed
programs. It excludes 5,403 paths, including helpers and programs outside the
reviewed set. These counts measure behavior separately from byte equality.

## What the differences mean

- The extended cases expose missing deprecation notes, a missing removal warning
  and a second unresolved name in one addition expression. All 89 class files
  match, including those produced by rejected batches.
- The multi-file selector uses 30 descriptions from 5,554 Java files at OpenJDK
  tag `jdk-25+36`. It excludes 5,524 paths as descriptions. Some are sources
  named by selected actions. The report records the reason for each path. All 30
  acceptance decisions and output paths agree. Thirteen rejected batches have
  different diagnostic streams. In `flow/T8042741/PositionTest.java`, javac
  reuses the first catch parameter's slot. Jolt allocates a second slot. This
  changes two bytes, the local variable count and the second store instruction.
- All 13 Guava and 11 Spring switch mapping classes match javac. For Guava,
  javac reports 46 warnings and four notes. Jolt reports the two
  unchecked-operation notes and omits the deprecation notes and removal
  warnings. Use the per-class offsets and decoded diffs to investigate changed
  files independently.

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
