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
| Default parity                     |     203/203 |           679 |       679 |       0 |       0 |
| Extended parity                    |     183/188 |           290 |       286 |       4 |       0 |
| Core                               |       20/20 |           395 |       395 |       0 |       0 |
| Local `flow-cleanup-*`             |         3/6 |             7 |         5 |       2 |       0 |
| OpenJDK multi-file compile actions |       17/30 |            80 |        80 |       0 |       0 |
| All library builds                 |       21/46 |         8,638 |     8,333 |     305 |       0 |
| SLF4J API 2.0.17, 47 sources       |         1/1 |            53 |        53 |       0 |       0 |
| Guava 33.4.8-jre, 615 sources      |         0/1 |         1,914 |     1,882 |      32 |       0 |
| Spring combined, 1,325 sources     |         0/1 |         1,758 |     1,648 |     110 |       0 |
| Library clients                    |       33/33 |            62 |        62 |       0 |       0 |

The library suite includes six Spring modules individually and together in
`spring-combined`. Counting only the 45 individual builds gives 6,685 identical
classfiles out of 6,880. All 46 builds agree on acceptance, output paths and
diagnostic streams, including 100 warnings and 34 notes. The remaining 25 builds
differ only in classfile contents.

The default selection includes all of core and 36 rejected programs. The
diagnostic streams match on 158 displayed errors, 67 warnings and 40 notes. One
program triggers 103 errors and checks javac's summary at the display limit. CI
also runs the independent semantic oracle. Neither selection establishes Java
language conformance. The compiler checkpoint for comparison is `38f7f50c`.

## Independent checks

The local semantic oracle agrees on 637 accepted and 925 rejected cases with
seed 2501 and 64 generated methods per family. All 46 library builds pass JVM
verification, API comparison and source order checks. All 33 library clients and
the module-path checks pass with both compilers in each producer and consumer
role. The platform check agrees on 992 accessible and 959 inaccessible inputs.

The [OpenJDK compile sweep](langtools.md) selects 1,517 of 5,554 paths and
excludes 25 more actions whose isolated javac results differ from the upstream
expectations. All 1,492 acceptance decisions agree. All 625 positive programs
pass verification and API comparison. Of 867 negative programs, 844 match on
rejection, diagnostic file and line, and class paths. There are 19 diagnostic
location differences. Four programs leave different class paths because the
shared parser rejects constructs that javac checks during attribution.

The [OpenJDK execution suite](langtools-runtime.md) passes all 151 reviewed
programs. It excludes 5,403 paths, including helpers and programs outside the
reviewed set. These counts measure behavior separately from byte equality.

## What the differences mean

- In `multiple-operands`, Jolt reports only the first unresolved name. This
  accounts for the extended suite's one diagnostic mismatch.
- In `annotation-invocation-cast`, javac records the position of the call and
  then updates it when emitting a synthetic `checkcast` at the same source
  position. Jolt keeps the initial offset. Both compilers agree when the result
  goes to `Object` and the cast is unnecessary.
- In `annotation-nested-locals`, javac records the annotations in declaration
  order. Jolt records them as each scope closes, placing the inner local first.
  The slot numbers and ranges agree.
- In `lambda-ordinal-constructor`, a constructor precedes an instance field
  initializer. Both contain lambdas. Javac numbers them in declaration order.
  Jolt assigns the field's lambda a number when generating the constructor's
  initializers, ahead of the lambda in the constructor body. The other extended
  class difference is `pattern-constant-local` below.
- All six `flow-cleanup-*` cases agree on acceptance and observable behavior.
  The generated matrix executes 216 nesting combinations on five inputs each.
  Some methods use a different temporary slot count and different jump targets.
  The protected switch in `flow-cleanup-pending-locals` has wide jumps and extra
  handler code. The unassigned-local diagnostic points to the same position but
  lacks javac's key.
- The multi-file selector uses 30 descriptions from 5,554 Java files at OpenJDK
  tag `jdk-25+36`. It excludes 5,524 paths as descriptions. Some are sources
  named by selected actions. The report records the reason for each path. All 30
  acceptance decisions and output paths agree. Thirteen rejected batches have
  different diagnostic streams. All 80 generated class files match.
- The 33 clients use javac-built libraries. Their class paths, bytes and
  diagnostics all match. This selection measures client compilation separately
  from the libraries' own output.
- SLF4J API matches on all files and all nine warnings. Guava's 46 warnings and
  four notes match. All 13 Guava and 11 Spring switch mapping classes match
  javac. Guava's `Converter.FunctionBasedConverter.hashCode` uses two constant
  pool entries for the same interface method in javac and one in Jolt. Guava's
  `AbstractNavigableMap.firstEntry` illustrates the same difference as
  `annotation-invocation-cast`. Javac places the `@Nullable` annotation at the
  `checkcast` at bytecode offset 8. Jolt places it at offset 0.

## Locating library differences

Running [ClassDifferences](README.md#exact-javac-parity) on the 45 individual
builds gives one hint per differing class. A hint identifies a place to inspect.
It cannot establish that the rest of the class matches. For example, a different
instruction length also changes subsequent line table offsets.

| First reported clue                          | Classes |
| -------------------------------------------- | ------: |
| Line table offset or line number             |      46 |
| Instruction opcode, type or member reference |      33 |
| Method signature or order                    |      10 |
| Local slot count                             |      15 |
| Type annotation in method code               |       7 |
| Branch target                                |       5 |
| Other byte difference in method code         |      45 |
| Other classfile difference                   |      34 |

Six hints about method signatures or order involve a synthetic lambda method.
Four involve a synthetic accessor for a protected member. For example, javac
uses `access$000` in SnakeYAML's `EnvScalarConstructor` and Jolt uses
`access$0`.

## Clean build timings

The [benchmark](README.md#measuring-clean-builds) used the release CLI and warm
example on macOS 27.0.1 arm64 with 12 logical CPUs. Each row gives median
milliseconds for 11 full builds after 12 warmups. The CLI timings include
startup. Warm builds reuse a file manager or classpath and write to fresh
directories. All 100 generated classes and all 53 SLF4J classes match byte for
byte.

| Input             | javac CLI | Jolt CLI | javac warm | Jolt warm |
| ----------------- | --------: | -------: | ---------: | --------: |
| `--files 100`     |   232.718 |    6.806 |     19.517 |     3.687 |
| `--library slf4j` |   385.688 |   10.541 |     41.534 |     5.138 |

These small inputs do not measure incremental builds or predict performance on
large applications.

## Limits of constant and lambda lowering

A class declaration inside a dead branch can prevent javac from pruning the
condition. Jolt can omit a constant-pool dependency of that condition. Numeric
conditionals passed to overloaded methods can use an extra conversion. A
forwarding anonymous constructor can omit a superclass parameter's `final` flag.
Serializable lambdas have a separate naming algorithm and can differ from javac
even when ordinary lambda methods match.

## Javac and the Java specification

In `pattern-constant-local`, a pattern tests a local `final String` initialized
with a literal. The pinned javac accepts the source but emits `aload_1` before
any instruction has assigned slot 1. Under `java -Xverify:all` the JVM rejects
`Main.main` with `VerifyError` at bytecode offset 0. Jolt loads the constant,
passes verification and prints `3`. This counts as a byte mismatch.

In `new <@Tag String> Build() {}`, javac's `TypeAnnotations.resolveFrame` checks
for an anonymous class before it checks explicit constructor arguments. Both
compilers emit `CLASS_EXTENDS` on the enclosing method, as measured by
`anonymous-constructor-annotations` and the OpenJDK `AllLocations.java` API
check.
[JVMS §4.7.20, tables B and C](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.20)
reserve this target for `ClassFile` and assign constructor arguments to
`CONSTRUCTOR_INVOCATION_TYPE_ARGUMENT` under `Code`. Both compilers use that
target for the same invocation without an anonymous class body.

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
