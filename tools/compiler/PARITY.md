# Java 25 compiler parity

The reference is Azul Zulu 25.34+17-CA, javac 25.0.3+9. The
[runner](README.md#exact-javac-parity) compares all paths and bytes, including
diagnostics. A case matches only if every check passes. Javac must reproduce its
output in two clean directories before the runner compares Jolt. JVM
verification and execution are independent checks.

## Measured coverage

These are separate, overlapping selections. The generated inputs use seed 2501
and 512 methods per family. All rows used the same native debug build on macOS
arm64. The OpenJDK selections reuse verified pairs of javac builds via
`--reference`. No reference changed between repeats. There were no extra output
paths or harness failures.

| Selection                          | Exact cases | Javac classes | Identical | Changed | Missing |
| ---------------------------------- | ----------: | ------------: | --------: | ------: | ------: |
| Default parity                     |     389/389 |           830 |       830 |       0 |       0 |
| Extended parity                    |     369/370 |           436 |       435 |       1 |       0 |
| Core                               |       20/20 |           395 |       395 |       0 |       0 |
| Local `flow-cleanup-*`             |         4/6 |             7 |         5 |       2 |       0 |
| OpenJDK compile actions            |   839/1,517 |         2,231 |     2,180 |      47 |       4 |
| OpenJDK main actions, compile only |     397/508 |         1,701 |     1,595 |     106 |       0 |
| OpenJDK multi-file compile actions |       19/30 |            80 |        80 |       0 |       0 |
| All library builds                 |       37/46 |         8,638 |     8,601 |      37 |       0 |
| SLF4J API 2.0.17, 47 sources       |         1/1 |            53 |        53 |       0 |       0 |
| Guava 33.4.8-jre, 615 sources      |         0/1 |         1,914 |     1,912 |       2 |       0 |
| Spring combined, 1,325 sources     |         0/1 |         1,758 |     1,743 |      15 |       0 |
| Library clients                    |       33/33 |            62 |        62 |       0 |       0 |

The library suite includes six Spring modules individually and together in
`spring-combined`. Counting only the 45 individual builds gives 6,858 identical
classfiles out of 6,880. All 46 builds agree on acceptance, output paths and
diagnostic streams, including 100 warnings and 34 notes. The remaining nine
builds differ only in classfile contents.

The default selection includes all of core and 162 rejected programs. The
diagnostic streams match on 408 displayed errors, 70 warnings and 42 notes. One
program triggers 103 errors and checks javac's summary at the display limit. CI
also runs the independent semantic oracle. Neither selection establishes Java
language conformance. The compiler checkpoint for comparison is `38f7f50c`.

## Isolated OpenJDK results

The selectors use the 5,554 Java files at tag `jdk-25+36`. Each selects test
descriptions, some of which use other paths as sources. Each report records the
excluded paths and reasons. The runner compares every selected action with the
pinned javac, including actions where javac in isolation disagrees with the
upstream expectation. The `main` row measures compilation only.

| Selection  | Excluded paths | Isolated disagreements | Exact javac successes | Exact javac rejections |
| ---------- | -------------: | ---------------------: | --------------------: | ---------------------: |
| Compile    |          4,037 |                     25 |               577/625 |                262/892 |
| Main       |          5,046 |                     25 |               396/483 |                   1/25 |
| Multi-file |          5,524 |                      0 |                 16/16 |                   3/14 |

All three selections agree on acceptance. Of the 48 nonmatching successful
compile actions, 45 have classfile differences and three have different warnings
or notes. Of the 630 nonmatching rejections, 486 have no decoded Jolt error. The
first decoded error differs in key for 63, in position for 16 and in arguments
for 28. The other 37 have matching first errors and differences elsewhere in
stderr. Four rejections also lack a classfile.

One source of different errors is the scope of switch labels. `T4704365.java`
uses a constant from an earlier switch arm in a later case label. Jolt checks
the labels before entering the preceding arm's declarations. It reports a
missing constant where javac reports a variable that might not have been
initialized.

The compile selection has 181 distinct first error keys. Of 892 rejections, 355
produce multiple javac errors. Jolt matches the first error in 299 cases. The
table uses `rejections_by_key` in the compile report to group rejections by
javac's first key, even if the compilers disagree on that key.

| First javac error                    | Cases | Exact | First error matches | No decoded Jolt error | Multiple javac errors |
| ------------------------------------ | ----: | ----: | ------------------: | --------------------: | --------------------: |
| `compiler.err.prob.found.req`        |   105 |    36 |                  40 |                    46 |                    44 |
| `compiler.err.ref.ambiguous`         |    56 |    52 |                  55 |                     1 |                    20 |
| `compiler.err.cant.resolve.location` |    50 |    17 |                  30 |                    14 |                    33 |
| `compiler.err.cant.apply.symbol`     |    48 |    22 |                  24 |                    11 |                    17 |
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

In the main selection, the 87 nonmatching successful builds differ only in
classfile contents. All 25 isolated rejections in that selection correspond to
tests that expect to compile in their upstream environment.

## Independent checks

The local semantic oracle agrees on 661 accepted and 925 rejected cases with
seed 2501 and 64 generated methods per family. This count includes one separate
run of `switch-jump-matrix` on the same build. All 46 library builds pass JVM
verification, API comparison and source order checks. All 33 library clients and
the module-path checks pass with both compilers in each producer and consumer
role. The platform check agrees on 992 accessible and 959 inaccessible inputs.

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

- The extended selection's only mismatch is `pattern-constant-local`, described
  below under javac and the Java specification.
- The `switch-jump-matrix` case checks 630 methods in a single classfile. They
  combine seven first cases, six second cases, five default clauses and three
  enclosing statements. The semantic oracle executes each method on eight
  inputs. Both the classfile and the output match.
- All six `flow-cleanup-*` cases agree on acceptance and observable behavior.
  The generated matrix executes 216 nesting combinations on five inputs each.
  Some methods use a different temporary slot count and different jump targets.
  The protected switch in `flow-cleanup-pending-locals` has wide jumps and extra
  handler code.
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

## Locating library differences

Running [ClassDifferences](README.md#exact-javac-parity) on the 45 individual
builds gives one hint per differing class. A hint identifies a place to inspect.
It cannot establish that the rest of the class matches. For example, a different
instruction length also changes subsequent line table offsets.

| First reported clue                          | Classes |
| -------------------------------------------- | ------: |
| Line table offset or line number             |       1 |
| Instruction opcode, type or member reference |       7 |
| Method signature or order                    |       0 |
| Local slot count                             |       1 |
| Type annotation in method code               |       0 |
| Branch target                                |       1 |
| Constant pool entry                          |       4 |
| Other byte difference in method code         |       6 |
| Other classfile difference                   |       2 |

In Guava's `ImmutableRangeSet`, constant pool entry 241 refers to
`KeyPresentBehavior.FIRST_PRESENT` in javac. In Jolt it describes a dynamic call
returning a `Function`. In Spring's `AbstractBeanFactory.doResolveBeanClass`,
javac stores the pattern variable `clazz` in slot 9 and `name` in slot 8. Jolt
assigns the slots in the opposite order.

Spring's `DefaultSingletonBeanRegistry.getSingleton` reserves 20 local slots in
javac and 17 in Jolt. In Apache Commons Lang's `AnnotationUtils$1`, the
constructor instruction at offset 59 maps to line 84 in javac and line 1 in
Jolt. The absence of a method signature hint does not establish that every
synthetic method matches. An earlier difference can hide a later one.

## Clean build timings

The [benchmark](README.md#measuring-clean-builds) used the release CLI and warm
example on macOS 27.0.1 arm64 with 12 logical CPUs. The timings are median
milliseconds per full build. The CLI includes process startup. Warm builds reuse
the compiler's file manager or classpath. Every build writes to a fresh
directory. Generated inputs and SLF4J use 12 warmups and 11 measured runs. Guava
and Spring use three warmups and five measured runs.

| Input                       | javac CLI | Jolt CLI | javac warm | Jolt warm | Identical classes |
| --------------------------- | --------: | -------: | ---------: | --------: | ----------------: |
| `--files 100`               |   237.302 |    6.909 |     18.241 |     3.656 |           100/100 |
| `--library slf4j`           |   403.716 |   10.767 |     42.686 |     5.517 |             53/53 |
| `--library guava`           |  2486.116 |  190.975 |    984.178 |   173.205 |       1,912/1,914 |
| `--library spring-combined` |  2214.224 |  163.263 |    937.304 |   138.811 |       1,743/1,758 |

JVM verification, API comparison, repeatability and Jolt's source-order checks
run outside the timed interval. Each compiler's warm outputs must match its own
CLI results byte for byte. The Guava and Spring differences count against
parity. These measurements cover clean builds only.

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
