# Java 25 compiler parity

The reference is Azul Zulu 25.34+17-CA, javac 25.0.3+9. The
[runner](README.md#exact-javac-parity) compares all paths and bytes, including
diagnostics. A case matches only if every check passes. Javac must reproduce its
output in two clean directories before the runner compares Jolt. JVM
verification and execution are independent checks.

## Measured coverage

These are separate, overlapping selections. The generated inputs use seed 2501
and 512 methods per family. The measurements used native debug builds on macOS
arm64. For the default, extended and combined selections, `42fc4029` reproduced
every output hash, stream hash and exit status from a run against two fresh
javac builds. The totals include a separate comparison of
`serialization-generic-captures` against two fresh javac builds. The library
comparison also matched on replay. The OpenJDK selections reuse verified pairs
of javac builds via `--reference`. No reference changed between repeats. There
were no extra output paths or harness failures.

| Selection                          | Exact cases | Javac classes | Identical | Changed | Missing |
| ---------------------------------- | ----------: | ------------: | --------: | ------: | ------: |
| Default parity                     |     434/434 |           913 |       913 |       0 |       0 |
| Extended parity                    |     414/419 |           519 |       518 |       1 |       0 |
| Combined `all` selection           | 1,309/2,023 |        11,344 |    11,267 |      77 |       0 |
| Core                               |       20/20 |           395 |       395 |       0 |       0 |
| Local `flow-cleanup-*`             |         5/6 |             7 |         6 |       1 |       0 |
| OpenJDK compile actions            |   848/1,517 |         2,231 |     2,188 |      39 |       4 |
| OpenJDK main actions, compile only |     414/508 |         1,701 |     1,617 |      84 |       0 |
| OpenJDK multi-file compile actions |       19/30 |            80 |        80 |       0 |       0 |
| All library builds                 |       46/46 |         8,638 |     8,638 |       0 |       0 |
| SLF4J API 2.0.17, 47 sources       |         1/1 |            53 |        53 |       0 |       0 |
| Guava 33.4.8-jre, 615 sources      |         1/1 |         1,914 |     1,914 |       0 |       0 |
| Spring combined, 1,325 sources     |         1/1 |         1,758 |     1,758 |       0 |       0 |
| Library clients                    |       33/33 |            62 |        62 |       0 |       0 |

The library suite includes six Spring modules individually and together in
`spring-combined`. Counting only the 45 individual builds gives 6,880 identical
classfiles out of 6,880. All 46 builds agree on acceptance, output paths and
diagnostic streams, including 100 warnings and 34 notes.

The default selection includes all of core and 164 rejected programs. The
diagnostic streams match on 410 displayed errors, 70 warnings and 66 notes. One
program triggers 103 errors and checks javac's summary at the display limit. CI
also runs the independent semantic oracle. Neither selection establishes Java
language conformance. The compiler checkpoint for comparison is `38f7f50c`.

### Combined selection

The `all` selection takes the union of the extended cases, the local semantic
cases, standalone Spring inputs and the library suite. It counts each case name
once. It excludes the separate OpenJDK actions and cross-compiler clients. Both
compilers agree on acceptance and output paths for all 2,023 cases.

| Javac outcome | Cases | Exact | Classfile differences | Diagnostic differences |
| ------------- | ----: | ----: | --------------------: | ---------------------: |
| Accepted      |   937 |   862 |                    75 |                      1 |
| Rejected      | 1,086 |   447 |                     0 |                    639 |

The one successful case with different diagnostics also has a different
classfile. In `reference-secondary-receiver`, javac emits two unchecked
operation notes for a program that casts an `Object` to an intersection
containing `Right<String>`. Jolt emits neither note.

Of the 639 nonmatching rejections, 561 lack a decoded Jolt error. The first
decoded error differs in key for 26, position for eight and arguments for 41.
Three have matching first errors and other differences in stderr. The largest
groups of nonmatching rejections start with `prob.found.req` (59),
`cant.apply.symbol` (34) and `unreported.exception.need.to.catch.or.throw` (28).

## Isolated OpenJDK results

The selectors use the 5,554 Java files at tag `jdk-25+36`. Each selects test
descriptions, some of which use other paths as sources. Each report records the
excluded paths and reasons. The runner compares every selected action with the
pinned javac, including actions where javac in isolation disagrees with the
upstream expectation. The `main` row measures compilation only.

| Selection  | Excluded paths | Isolated disagreements | Exact javac successes | Exact javac rejections |
| ---------- | -------------: | ---------------------: | --------------------: | ---------------------: |
| Compile    |          4,037 |                     25 |               584/625 |                264/892 |
| Main       |          5,046 |                     25 |               413/483 |                   1/25 |
| Multi-file |          5,524 |                      0 |                 16/16 |                   3/14 |

All three selections agree on acceptance. Of the 41 nonmatching successful
compile actions, 38 have classfile differences and three have different warnings
or notes. Of the 628 nonmatching rejections, 482 have no decoded Jolt error. The
first decoded error differs in key for 65, in position for 16 and in arguments
for 28. The other 37 have matching first errors and differences elsewhere in
stderr. Four rejections also lack a classfile.

One source of different errors is the scope of switch labels. `T4704365.java`
uses a constant from an earlier switch arm in a later case label. Jolt checks
the labels before entering the preceding arm's declarations. It reports a
missing constant where javac reports a variable that might not have been
initialized.

The compile selection has 181 distinct first error keys. Of 892 rejections, 355
produce multiple javac errors. Jolt matches the first error in 301 cases. The
table uses `rejections_by_key` in the compile report to group rejections by
javac's first key, even if the compilers disagree on that key.

| First javac error                    | Cases | Exact | First error matches | No decoded Jolt error | Multiple javac errors |
| ------------------------------------ | ----: | ----: | ------------------: | --------------------: | --------------------: |
| `compiler.err.prob.found.req`        |   105 |    38 |                  42 |                    44 |                    44 |
| `compiler.err.ref.ambiguous`         |    56 |    52 |                  55 |                     1 |                    20 |
| `compiler.err.cant.resolve.location` |    50 |    17 |                  30 |                    14 |                    33 |
| `compiler.err.cant.apply.symbol`     |    48 |    22 |                  24 |                     9 |                    17 |
| `compiler.err.cant.apply.symbols`    |     9 |     5 |                   5 |                     3 |                     4 |

Of the 56 actions where javac reports an ambiguous reference first, 55 match
through that error. Three of those differ in later diagnostics, including two
calls with invalid method references. In
`IgnoreLambdaBodyDuringResolutionTest2.java` Jolt checks a nested lambda before
finding the outer ambiguity.

Of the 48 actions led by `cant.apply.symbol`, both argument count errors match,
as do 15 of 30 ordinary conversion errors and five of seven conversion errors
during inference. The remaining nine actions involve conflicting bounds. None
match. In `T6638712d.java`, for example, both compilers identify the generic
method and the arguments. Javac reports that `U` must equal `String` and must
also be a supertype of `Integer`. Jolt reports a failed conversion from `int` to
`U`.

In `FlowCrashTest.java`, the compilers agree on all three rejected overloads of
`Collectors.toMap`. Two have the wrong number of arguments. The third needs a
function of one parameter and receives a lambda with two. The diagnostic
includes all three lambda positions, even though checking stops at the first
lambda.

In the main selection, the 70 nonmatching successful builds differ only in
classfile contents. All 25 isolated rejections in that selection correspond to
tests that expect to compile in their upstream environment.

## Independent checks

The independent checks used `066c01b8` unless otherwise indicated. The local
semantic oracle agrees on 692 accepted and 925 rejected cases with seed 2501 and
64 generated methods per family. Three executions of javac's output hit the
five-second timeout. All three passed when the assertion cases ran serially on
the same build with the same timeout. This count includes a separate run of all
14 serialization cases on `42fc4029`, counting each case once. All 46 library
builds pass JVM verification, API comparison and source order checks. All 33
library clients and the module-path checks pass with both compilers in each
producer and consumer role. The platform check agrees on 992 accessible and 959
inaccessible inputs.

The [OpenJDK compile sweep](langtools.md) selects 1,517 of 5,554 paths. It
excludes the 25 selected actions whose isolated javac results differ from the
upstream expectations. All 1,492 acceptance decisions agree. All 625 positive
programs pass verification and API comparison. Of 867 negative programs, 846
match on rejection, diagnostic file and line, and class paths. There are 17
diagnostic location differences. Four programs leave different class paths
because the shared parser rejects constructs that javac checks during
attribution.

The [OpenJDK execution suite](langtools-runtime.md) passes all 151 reviewed
programs. It excludes 5,403 paths, including helpers and programs outside the
reviewed set. These counts measure behavior separately from byte equality.

## What the differences mean

- The extended selection includes four rejected calls involving a shared result
  type variable. The first diagnostic differs in its key for one call and in its
  arguments for three. The fifth mismatch is `pattern-constant-local`, described
  below under javac and the Java specification.
- The `switch-jump-matrix` case checks 630 methods in a single classfile. They
  combine seven first cases, six second cases, five default clauses and three
  enclosing statements. The semantic oracle executes each method on eight
  inputs. Both the classfile and the output match.
- All six `flow-cleanup-*` cases agree on acceptance and observable behavior.
  The generated matrix executes 216 nesting combinations on five inputs each.
  Its classfile matches javac. In `flow-cleanup-pending-locals`, Jolt generates
  extra exception handlers around a nested empty `finally` block.
- In Guava's `SubscriberRegistry.getSubscribersForTesting`, both compilers check
  the erased map value against `AbstractCollection` before calling
  `firstNonNull`. They check the return value against `Set`. The
  `cast-polluted-inferred-bound` execution test uses a raw reference to put a
  value in a generic field that satisfies the interface but lacks the common
  base class. The inferred call throws before entering the method. An explicit
  interface type argument allows the call.
- The 33 clients use javac-built libraries. Their class paths, bytes and
  diagnostics all match. This selection measures client compilation separately
  from the libraries' own output.
- SLF4J API matches on all files and all nine warnings. Guava's 46 warnings and
  four notes match. All 13 Guava and 11 Spring switch mapping classes match
  javac. Both compilers emit two constant pool entries for the two lookups of
  `Function.hashCode` in Guava's `Converter.FunctionBasedConverter.hashCode`.
  The `interface-object-lookup` case checks that multiple copies of a call from
  the same `finally` block share one entry.

## Reproducing library decisions

The [classfile comparison](README.md#exact-javac-parity) checks the entire
output, including constant pool order, synthetic methods, local slots and line
numbers. Smaller cases exercise specific decisions independently.

- Guava's `ImmutableRangeSet` needs a common result type from several arguments.
  The `lower-*` cases cover shared bounds from lambdas, method references and
  ordinary values.
- In Spring's `AbstractBeanFactory.doResolveBeanClass`, the preserved binding
  `name` takes slot 8 and `clazz` takes slot 9. The `pattern-generated` case
  checks all 128 combinations of guard polarity and branch completion for three
  consecutive type tests and a final alternative.
- Spring's `DefaultSingletonBeanRegistry.getSingleton` uses 20 local slots. The
  nested finalizer cases check how pending transfers and handlers allocate slots
  across multiple copies of cleanup code.
- In Apache Commons Lang's `AnnotationUtils$1`, the constructor instruction at
  offset 59 maps to line 84. The `nest-constructor-positions` case checks the
  source position shared by anonymous classes after lowering bound method
  references.

## Clean build timings

The [benchmark](README.md#measuring-clean-builds) used the release CLI and warm
example on macOS 27.0.1 arm64 with 12 logical CPUs. The timings are median
milliseconds per full build. The CLI includes process startup. Warm builds reuse
the compiler's file manager or classpath. Every build writes to a fresh
directory. Generated inputs and SLF4J use 12 warmups and 11 measured runs. Guava
and Spring use three warmups and five measured runs.

| Input                       | javac CLI | Jolt CLI | javac warm | Jolt warm | Identical classes |
| --------------------------- | --------: | -------: | ---------: | --------: | ----------------: |
| `--files 100`               |   235.282 |    6.832 |     16.855 |     3.975 |           100/100 |
| `--library slf4j`           |   388.631 |   10.517 |     41.114 |     4.914 |             53/53 |
| `--library guava`           |  2378.354 |  188.611 |   1009.630 |   173.834 |       1,914/1,914 |
| `--library spring-combined` |  2173.573 |  162.176 |    821.729 |   135.496 |       1,758/1,758 |

JVM verification, API comparison, repeatability and Jolt's source-order checks
run outside the timed interval. Each compiler's warm outputs must match its own
CLI results byte for byte. These measurements cover clean builds only.

## Limits of constant and lambda lowering

A class declaration inside a dead branch can prevent javac from pruning the
condition. Jolt can omit a constant-pool dependency of that condition. Numeric
conditionals passed to overloaded methods can use an extra conversion. A
forwarding anonymous constructor can omit a superclass parameter's `final` flag.
All 14 `serialization-*` cases match, including the two rejections. The OpenJDK
cases `LambdaInnerTypeVarSerialize` and `LambdaInnerTypeVarArgsSerialize` check
that the name hash uses generic signatures for both the enclosing method and its
captured variables. The deserialization switch models ordinary hash buckets.
Ordering with tree-shaped collision buckets remains untested.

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
an enum. The first execution timed out after five seconds. The rerun on
`42fc4029` produced the same client and helper hashes and passed all four
variants. The local oracle also checks initializer order and dead branches. When
several switches use the same enum, the order in which Jolt checks bodies can
still differ from javac's traversal of the enclosing type. This can change
numeric keys and the assignment of tables to interface assertion holders.

The JVM can reject a class even when its bytes match javac. For example, two
enums named `a.b.E` and `a$b.E` in different packages both produce the field
name `$SwitchMap$a$b$E` in a shared helper. Both compilers emit duplicate fields
in that case. The JVM reports `ClassFormatError` under JVMS §4.5.
