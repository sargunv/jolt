# Java 25 compiler parity

The reference is Azul Zulu 25.34+17-CA, javac 25.0.3+9. The
[runner](README.md#exact-javac-parity) compares all paths and bytes, including
diagnostics. A case matches only if every check passes. Javac must reproduce its
output in two clean directories before the runner compares Jolt. JVM
verification and execution are independent checks.

## Measured coverage

These are separate, overlapping selections. The generated inputs use seed 2501
and 512 methods per family. The measurements used native debug builds on macOS
arm64. The combined run compared `4d49cc90` against two fresh javac builds for
every case. The default, extended, core and library rows select their case names
from that run. The OpenJDK selections reuse verified pairs of javac builds via
`--reference`. The separate client compilation run used two fresh javac builds
per input. No reference changed between repeats. There were no extra output
paths or harness failures.

| Selection                          | Exact cases | Javac classes | Identical | Changed | Missing |
| ---------------------------------- | ----------: | ------------: | --------: | ------: | ------: |
| Default parity                     |     519/519 |           964 |       964 |       0 |       0 |
| Extended parity                    |     499/505 |           572 |       570 |       2 |       0 |
| Combined `all` selection           | 1,555/2,114 |        11,397 |    11,341 |      56 |       0 |
| Core                               |       20/20 |           395 |       395 |       0 |       0 |
| Local `flow-cleanup-*`             |         6/6 |             7 |         7 |       0 |       0 |
| OpenJDK compile actions            |   927/1,517 |         2,231 |     2,192 |      35 |       4 |
| OpenJDK main actions, compile only |     419/508 |         1,701 |     1,623 |      78 |       0 |
| OpenJDK multi-file compile actions |       20/30 |            80 |        80 |       0 |       0 |
| All library builds                 |       46/46 |         8,638 |     8,638 |       0 |       0 |
| SLF4J API 2.0.17, 47 sources       |         1/1 |            53 |        53 |       0 |       0 |
| Guava 33.4.8-jre, 615 sources      |         1/1 |         1,914 |     1,914 |       0 |       0 |
| Spring combined, 1,325 sources     |         1/1 |         1,758 |     1,758 |       0 |       0 |
| Library clients                    |       33/33 |            62 |        62 |       0 |       0 |

The library suite includes six Spring modules individually and together in
`spring-combined`. Counting only the 45 individual builds gives 6,880 identical
classfiles out of 6,880. All 46 builds agree on acceptance, output paths and
diagnostic streams, including 100 warnings and 34 notes.

The default selection includes all of core and 225 rejected programs. The
diagnostic streams match on 532 displayed errors, 72 warnings and 66 notes. One
program triggers 103 errors and checks javac's summary at the display limit. CI
also runs the independent semantic oracle. Neither selection establishes Java
language conformance. The compiler checkpoint for comparison is `38f7f50c`.

### Combined selection

The `all` selection takes the union of the extended cases, the local semantic
cases, standalone Spring inputs and the library suite. It counts each case name
once. It excludes the separate OpenJDK actions and cross-compiler clients. Both
compilers agree on acceptance and output paths for all 2,114 cases.

| Javac outcome | Cases | Exact | Classfile differences | Diagnostic differences |
| ------------- | ----: | ----: | --------------------: | ---------------------: |
| Accepted      |   962 |   908 |                    54 |                      1 |
| Rejected      | 1,152 |   647 |                     0 |                    505 |

The one successful case with different diagnostics also has a different
classfile. In `reference-secondary-receiver`, javac emits two unchecked
operation notes for a program that casts an `Object` to an intersection
containing `Right<String>`. Jolt emits neither note.

Of the 505 nonmatching rejections, 430 lack a decoded Jolt error. The first
decoded error differs in key for 21, position for eight and arguments for 42.
Four have matching first errors and other differences in stderr. The largest
groups of nonmatching rejections start with `prob.found.req` (59),
`cant.apply.symbol` (32), `mod.not.allowed.here` (18) and `already.defined`
(18).

The `receiver-*` and `static-type-*` cases check 38 programs, including
overloads where only the less specific method is static, local records whose
enclosing parameters hide fields, and assignments to inherited fields before
`super()`. All 38 match. The five `flow-alive-*` cases match on all 19 errors,
including a program where an attribution error takes precedence over 101
unreachable statements. Across the combined selection, all 50 rejections led by
`non-static.cant.be.ref` and all 27 led by `cant.ref.before.ctor.called` match
in full.

In all 41 rejections led by `unreported.exception.need.to.catch.or.throw`, the
first error matches. The complete stream matches in 40. In
`flow-exception-inherited-variable` the lambda implements two inherited methods.
Javac emits unchecked notes for the override of the generic throws clause. Jolt
omits those notes. All 29 rejections led by `report.access` match in full.

## Isolated OpenJDK results

The selectors use the 5,554 Java files at tag `jdk-25+36`. Each selects test
descriptions, some of which use other paths as sources. Each report records the
excluded paths and reasons. The runner compares every selected action with the
pinned javac, including actions where javac in isolation disagrees with the
upstream expectation. The `main` row measures compilation only.

| Selection  | Excluded paths | Isolated disagreements | Exact javac successes | Exact javac rejections |
| ---------- | -------------: | ---------------------: | --------------------: | ---------------------: |
| Compile    |          4,037 |                     25 |               588/625 |                339/892 |
| Main       |          5,046 |                     25 |               418/483 |                   1/25 |
| Multi-file |          5,524 |                      0 |                 16/16 |                   4/14 |

All three selections agree on acceptance. Of the 37 nonmatching successful
compile actions, 34 have classfile differences and three have different warnings
or notes. Of the 553 nonmatching rejections, 398 have no decoded Jolt error. The
first decoded error differs in key for 64, in position for 17 and in arguments
for 33. The other 41 have matching first errors and differences elsewhere in
stderr. Four rejections also lack a classfile.

One source of different errors is the scope of switch labels. `T4704365.java`
uses a constant from an earlier switch arm in a later case label. Jolt checks
the labels before entering the preceding arm's declarations. It reports a
missing constant where javac reports a variable that might not have been
initialized.

The compile selection has 181 distinct first error keys. Of 892 rejections, 355
produce multiple javac errors. Jolt matches the first error in 380 cases. The
table uses `rejections_by_key` in the compile report to group rejections by
javac's first key, even if the compilers disagree on that key.

| First javac error                          | Cases | Exact | First error matches | No decoded Jolt error | Multiple javac errors |
| ------------------------------------------ | ----: | ----: | ------------------: | --------------------: | --------------------: |
| `compiler.err.prob.found.req`              |   105 |    40 |                  43 |                    41 |                    44 |
| `compiler.err.ref.ambiguous`               |    56 |    52 |                  55 |                     1 |                    20 |
| `compiler.err.cant.resolve.location`       |    50 |    18 |                  30 |                    14 |                    33 |
| `compiler.err.cant.apply.symbol`           |    48 |    22 |                  24 |                     9 |                    17 |
| `compiler.err.non-static.cant.be.ref`      |    17 |    16 |                  17 |                     0 |                     5 |
| `compiler.err.cant.ref.before.ctor.called` |    14 |    13 |                  13 |                     1 |                     4 |
| `compiler.err.cant.apply.symbols`          |     9 |     5 |                   5 |                     2 |                     4 |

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

In the main selection, the 65 nonmatching successful builds differ only in
classfile contents. All 25 isolated rejections in that selection correspond to
tests that expect to compile in their upstream environment.

## Independent checks

On `4d49cc90`, the independent oracle agrees on 30 accepted and 47 rejected
cases across `flow-type-switch-*`, `flow-unnamed-*`, `switch-enum-*`,
`switch-guarded-*`, `switch-null-*` and `deconstruct-*`. The 151 reviewed
OpenJDK programs pass, including `patterns/T8326404.java`, which exercises
fallthrough into record cases. All 33 library clients pass with both compilers
in each producer and consumer role.

On `0fbf9ded`, the independent oracle agrees on 14 accepted and 53 rejected
cases across `flow-alive-*`, `local-early-*`, `local-static-*`, `inner-deep-*`,
`binding-bad-class-*`, `functional-bad-early-*`, `adversarial-static-*` and
`conformance-isolated-lambda-*`.

On `0f5e4389`, the independent oracle agrees on 31 accepted and 29 rejected
cases across `flow-exception-*`, `flow-cleanup-*`, `empty-finally-*`,
`flow-protected-*`, `conformance-throws-*` and `conformance-access-*`.

The broader independent checks used `066c01b8` unless otherwise indicated. The
local semantic oracle agrees on 692 accepted and 925 rejected cases with seed
2501 and 64 generated methods per family. Three executions of javac's output hit
the five-second timeout. All three passed when the assertion cases ran serially
on the same build with the same timeout. This count includes a separate run of
all 14 serialization cases on `42fc4029`, counting each case once. All 46
library builds pass JVM verification, API comparison and source order checks.
The module-path checks pass with both compilers in each producer and consumer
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

- The extended selection includes four rejected calls involving a shared result
  type variable. The first diagnostic differs in its key for one call and in its
  arguments for three. The other differences are in `pattern-dispatch-record`
  and `pattern-constant-local`, described below.
- The `switch-jump-matrix` case checks 630 methods in a single classfile. They
  combine seven first cases, six second cases, five default clauses and three
  enclosing statements. The semantic oracle executes each method on eight
  inputs. Both the classfile and the output match.
- All six `flow-cleanup-*` cases agree on acceptance and observable behavior.
  The generated matrix executes 216 nesting combinations on five inputs each.
  All seven classfiles match javac. The four `empty-finally-*` cases exercise
  returns, throws, resource cleanup and yields from switch expressions. A catch
  on an empty try body can contribute a yield type even when it has no reachable
  bytecode.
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

## Pattern switch dispatch

The eleven default `pattern-dispatch-*` cases match on every byte, including the
ordered bootstrap arguments, guard restarts, branch targets, stack maps and
source lines. In `pattern-dispatch-qualified-enum`, the `typeSwitch` bootstrap
receives a dynamic constant for `DayOfWeek.MONDAY` that refers to another
dynamic constant for its declaring class.

The extended case `pattern-dispatch-record` matches on `Pair.class`. In
`Dispatch.class` javac reserves both bindings before reading the components. It
uses two temporary slots for the tests and emits the `MatchException` handler
after the return. Jolt stores the components directly into their bindings and
emits the handler inside the case.

The JDK classfile API finds `SwitchBootstraps` calls in seven of the 56
differing classfiles in the combined selection. Both compilers emit such calls
in each of the seven. In `deconstruct-product`, javac generates a nested switch
on a component. Jolt tests the component separately for each case.

In the OpenJDK main selection, 14 differing classfiles contain calls linked to
`SwitchBootstraps`. Of 129 javac methods with such calls in those files, 16
differ in the sequence of switch descriptors or bootstrap arguments. One cause
is `TransPatterns.processCases`, which combines adjacent record cases into a
nested switch on the first component.

A separate execution probe makes the difference observable. With this source,
both builds verify and select the second case. The javac build prints `v2` and
the Jolt build prints `vv2`. An intervening `case Long _ -> 4;` makes both
builds print `vv2`. This probe is outside the measured selections.

```java
record Box(Object value) {
    public Object value() {
        System.out.print("v");
        return value;
    }
}

class Example {
    public static void main(String[] args) {
        System.out.println(pick(new Box(1)));
    }

    static int pick(Object x) {
        return switch (x) {
            case Box(String s) -> 1;
            case Box(Integer i) -> 2;
            default -> 3;
        };
    }
}
```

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
example at `42fc4029` on macOS 27.0.1 arm64 with 12 logical CPUs. The timings
are median milliseconds per full build. The CLI includes process startup. Warm
builds reuse the compiler's file manager or classpath. Every build writes to a
fresh directory. Generated inputs and SLF4J use 12 warmups and 11 measured runs.
Guava and Spring use three warmups and five measured runs.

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
