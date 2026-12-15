# Java 25 compiler parity

The reference is Azul Zulu 25.34+17-CA, javac 25.0.3+9. The
[runner](README.md#exact-javac-parity) compares all paths and bytes, including
diagnostics. A case matches only if every check passes. Javac must reproduce its
output in two clean directories before the runner compares Jolt. JVM
verification and execution are independent checks.

## Measured coverage

These are separate, overlapping selections. The generated inputs use seed 2501
and 512 methods per family. The measurements used native debug builds on macOS
arm64. The runner checked `c503e5af` against recorded, verified pairs of javac
builds. The combined row replays 2,207 inputs from one report, two
`infer-incorporation-*` inputs from a second report, three `infer-identity-*`
inputs from a third and five `infer-deferred-*` inputs from a fourth. The
default, extended, core and library rows select their case names from the
combined selection. No reference changed between repeats. There were no extra
output paths or harness failures in the parity runs.

| Selection                          | Exact cases | Javac classes | Identical | Changed | Missing |
| ---------------------------------- | ----------: | ------------: | --------: | ------: | ------: |
| Default parity                     |     630/630 |         1,077 |     1,077 |       0 |       0 |
| Extended parity                    |     610/615 |           683 |       682 |       1 |       0 |
| Combined `all` selection           | 1,815/2,217 |        11,522 |    11,521 |       1 |       0 |
| Core                               |       20/20 |           395 |       395 |       0 |       0 |
| Local `flow-cleanup-*`             |         6/6 |             7 |         7 |       0 |       0 |
| OpenJDK compile actions            | 1,017/1,517 |         2,231 |     2,210 |      17 |       4 |
| OpenJDK main actions, compile only |     456/508 |         1,701 |     1,670 |      31 |       0 |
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

The default selection includes all of core and 275 rejected programs. The
diagnostic streams match on 621 displayed errors, 75 warnings and 70 notes. One
program triggers 103 errors and checks javac's summary at the display limit. CI
also runs the independent semantic oracle. Neither selection establishes Java
language conformance. The compiler checkpoint for comparison is `38f7f50c`.

### Combined selection

The `all` selection takes the union of the extended cases, the local semantic
cases, standalone Spring inputs and the library suite. It counts each case name
once. It excludes the separate OpenJDK actions and cross-compiler clients. Both
compilers agree on acceptance and output paths for all 2,217 cases.

| Javac outcome | Cases | Exact | Classfile differences | Diagnostic differences |
| ------------- | ----: | ----: | --------------------: | ---------------------: |
| Accepted      | 1,018 | 1,017 |                     1 |                      0 |
| Rejected      | 1,199 |   798 |                     0 |                    401 |

The one differing classfile is `Main.class` in `pattern-constant-local`. The
pinned javac's output fails JVM verification. The
[specification notes](#javac-and-the-java-specification) describe the conflict.
This case counts against exact parity.

Of the 401 nonmatching rejections, 331 lack a decoded Jolt error. The first
decoded error differs in key for 16, position for six and arguments for 44. Four
have matching first errors and other differences in stderr. The largest groups
of nonmatching rejections start with `prob.found.req` (60), `cant.apply.symbol`
(33) and `cant.resolve.location` (13).

The `receiver-*` and `static-type-*` cases check 38 programs, including
overloads where only the less specific method is static, local records whose
enclosing parameters hide fields, and assignments to inherited fields before
`super()`. All 38 match. The five `flow-alive-*` cases match on all 19 errors,
including a program where an attribution error takes precedence over 101
unreachable statements. Across the combined selection, all 50 rejections led by
`non-static.cant.be.ref` and all 27 led by `cant.ref.before.ctor.called` match
in full.

All 41 rejections led by `unreported.exception.need.to.catch.or.throw` match in
full. In `flow-exception-inherited-variable` both compilers also emit unchecked
notes for the override of a generic throws clause. All 29 rejections led by
`report.access` match in full.

## Isolated OpenJDK results

The selectors use the 5,554 Java files at tag `jdk-25+36`. Each selects test
descriptions, some of which use other paths as sources. Each report records the
excluded paths and reasons. The runner compares every selected action with the
pinned javac, including actions where javac in isolation disagrees with the
upstream expectation. The `main` row measures compilation only.

| Selection  | Excluded paths | Isolated disagreements | Exact javac successes | Exact javac rejections |
| ---------- | -------------: | ---------------------: | --------------------: | ---------------------: |
| Compile    |          4,037 |                     25 |               606/625 |                411/892 |
| Main       |          5,046 |                     25 |               455/483 |                   1/25 |
| Multi-file |          5,524 |                      0 |                 16/16 |                   4/14 |

All three selections agree on acceptance. Of the 19 nonmatching successful
compile actions, 17 have classfile differences and two have different warnings
or notes. Of the 481 nonmatching rejections, 329 have no decoded Jolt error. The
first decoded error differs in key for 60, in position for 11 and in arguments
for 36. The other 45 have matching first errors and differences elsewhere in
stderr. Four rejections also lack a classfile.

One source of different errors is the scope of switch labels. `T4704365.java`
uses a constant from an earlier switch arm in a later case label. Jolt checks
the labels before entering the preceding arm's declarations. It reports a
missing constant where javac reports a variable that might not have been
initialized.

The compile selection has 181 distinct first error keys. Of 892 rejections, 355
produce multiple javac errors. Jolt matches the first error in 456 cases. The
table uses `rejections_by_key` in the compile report to group rejections by
javac's first key, even if the compilers disagree on that key.

| First javac error                          | Cases | Exact | First error matches | No decoded Jolt error | Multiple javac errors |
| ------------------------------------------ | ----: | ----: | ------------------: | --------------------: | --------------------: |
| `compiler.err.prob.found.req`              |   105 |    40 |                  43 |                    40 |                    44 |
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

In the main selection, the 28 nonmatching successful builds differ only in
classfile contents. All 25 isolated rejections in that selection correspond to
tests that expect to compile in their upstream environment.

## Independent checks

On `c503e5af`, the semantic oracle agrees on 83 accepted and 82 rejected cases
across `infer-deferred-*`, `infer-identity-*`, `infer-diamond-*`,
`infer-incorporation-*`, `reference-*`, `flow-exception-*`, `flow-pattern-*`,
`flow-constant-*`, `intersection-*`, `functional-input-*`, `deconstruct-*`,
`conformance-conditional-*` and `conformance-super-*`. The 151 reviewed OpenJDK
main programs pass verification and execution. The runtime selector excludes the
other 5,403 paths. The enum replacement check agrees on the original, reordered,
shortened and extended definitions.

The two `infer-incorporation-*` programs check all 24 declaration orders of a
four-variable dependency graph and the runtime array types of homogeneous, mixed
and empty varargs calls. Both match javac on all classfile bytes and execution.

The `infer-identity-diamond` program checks overload selection on a value read
from a generic class. It includes constructors with an independent type
parameter, a shadowing type parameter and a parameter of the class type. All
four classfiles and the program's output match. Both `infer-identity-field-*`
programs are rejected at the same position with `prob.found.req`. Jolt reports
inconvertible types where javac lists incompatible inference bounds.

The four successful `infer-deferred-*` programs match on all seven classfiles
and execution. They exercise runtime varargs array types, sibling expressions in
both orders, projections through arrays and diamond constructors, and repeated
dependencies in a chain of 24 nested calls. For the rejection, both compilers
report `cant.apply.symbol` at the same position. Javac describes conflicting
bounds and Jolt reports a conversion failure in the lambda.

Across the five replay selections, `c503e5af` preserved every matching exit
status, output file and diagnostic stream measured at `5cbc9278`.
`MethodReferenceIntersectionInducedTest.class` gained an exact match in the
OpenJDK main selection.

Five independent, uncommitted probe sets measured invocation inference. All
1,208 programs ran outside the suite totals. Of those, 627 match exactly, 39
more than at `5cbc9278`. No program lost an exact match. Jolt rejects 13 valid
programs and accepts none of the invalid ones.

| Probe set                                       | Exact programs | False rejections | False acceptances | First error key matches |
| ----------------------------------------------- | -------------: | ---------------: | ----------------: | ----------------------: |
| Bounds, inheritance, arrays and wildcards       |        122/256 |                5 |                 0 |                 125/157 |
| Recursive bounds, variable renaming and varargs |         71/120 |                0 |                 0 |                   53/57 |
| Invocation order, scope and overloads           |        133/256 |                8 |                 0 |                  88/112 |
| Type parameter identity and shadowing           |        146/288 |                0 |                 0 |                 112/148 |
| Nested calls and argument order                 |        155/288 |                0 |                 0 |                 120/130 |

The third set contains 128 pairs, each with a javac reference for each order.
The compilers agree on the effect of swapping the arguments in every pair. For
`<T> T merge(T left, T right)`, both accept
`merge(List.of(i), identity(strings))` in either order. Two rejections lost a
matching first error key. Given a method taking `Collection<T>` and
`Function<T,R>`, both orders of `List.of(i)` and `String::length` with an
`Integer i` fail. Javac reports `cant.apply.symbol` on the outer call. Jolt
reports a failed method lookup for `String.length(Integer)` without a key.

The fourth set contains 144 pairs across 12 families. Renaming a type parameter
preserves acceptance in every pair. Of 140 successful compilations, 136 match
exactly and four differ in classfiles. Of 148 rejections, ten match exactly and
138 differ in diagnostics.

The fifth set contains 144 more pairs. The compilers agree on acceptance in both
orders for all pairs. At `5cbc9278`, ten valid programs were rejected and eight
pairs disagreed on the effect of reversing the arguments. Of the 158 successful
builds, three differ in cast placement for calls with dependent type parameters.
For example, in `Object value = relay(combine(s, relay(null)))` Jolt inserts a
cast to `String` before the outer call. All 130 rejections differ in
diagnostics. Twenty gained a matching first error key.

Separate probes outside the selections above check the following decisions.

- All 48 conditional programs, 48 loop programs and 60 nested diamond programs
  match on stderr and classfiles. In 24 additional diamond programs with fixed
  or bounded type arguments, all decisions agree. Four rejected calls differ in
  diagnostics.
- In 182 probes of functional arguments and inherited throws clauses, all
  decisions and diagnostic streams agree. All eight rejections match. Of 174
  accepted programs, 162 match on classfiles. The 12 differences occur when an
  exception handler precedes the lambda that supplies its input type. For
  example, with a task that throws `IOException`, the pinned
  `JavacTask.analyze()` reports `Handler<IOException>` in either argument order.
  When the handler comes first, Jolt emits `Exception` in its method descriptor.
  Both orders of exact method references match.
- Six method reference programs and two programs with loop and record bindings
  match on diagnostics, bytes and execution under `-Xverify:all`.

On `23ac4840`, the independent oracle agrees on 186 accepted and 172 rejected
cases across `infer-lambda-chain-*`, `infer-supplier-*`, `functional-*`,
`intersection-*`, `inner-*`, `local-*`, `flow-protected-*`, `flow-type-switch-*`
and `lower-*`. One execution of `inner-deep-private-inheritance` timed out after
five seconds. The saved classfiles were identical. Both direct runs under
`-Xverify:all` printed `42` and the isolated oracle rerun passed.

All 62 separate probes of generic receivers, functional arguments and exception
suppliers match on exit status, stderr and classfiles. Given
`<T> Supplier<T> pick(Function<T, Supplier<T>> fn)` and a
`Supplier<String> src`, both compilers reject `var actual = pick(s -> src)` and
two block variants. The implicit input resolves to `Object` before the body is
checked, so the required return is `Supplier<Object>`. The explicit parameter
`(String s) -> src` is valid. The default suite checks 29 `deferred-input-*`
cases, including cyclic dependencies and both orders of sibling operands.

A separate 220-case probe of lambda inputs and method references compares
acceptance and diagnostics only. All decisions agree and 196 diagnostic streams
match. The 24 differences include conflicting equality bounds, nested invocation
positions and inexact references. For example, with
`<T extends CharSequence, U extends T>` the diagnostic can show `Object` where
javac uses `CharSequence`.

On `e291f6ae`, the independent oracle agrees on 76 accepted and 94 rejected
cases across `flow-protected-*`, `switch-*`, `infer-supplier-*`,
`infer-lambda-chain-*`, `functional-conditional-*`, `functional-input-*`,
`annotation-*`, `inner-deep-*` and `infer-common-*`.

On `b6819b97`, the independent oracle agrees on 60 accepted and 231 rejected
cases across `adversarial-*`, `binding-*`, `local-*` and `record-*`. The oracle
checks the classfiles left after a rejected compilation. It verifies the classes
and compares the API in all 60 successful builds. It also compares execution in
the 58 cases with an entry point, including two with separate clients.

On `25d99658`, the independent oracle agrees on 63 accepted and 252 rejected
cases across `enum-*`, `sealed-*`, `record-*`, `local-*` and `adversarial-*`.
The first execution of `local-anonymous-member-generic` timed out after five
seconds. The saved output files were identical to javac's. Both direct execution
of the saved classes with verification enabled and a fresh run of the case
passed.

On `be7f4859` the independent oracle agrees on 23 accepted and 26 rejected cases
across `projection-var-*`, `deconstruct-*` and `flow-unnamed-*`. All 151
reviewed OpenJDK programs and 33 clients pass. The client checks run all four
combinations of compilers for the library and client.

Two separate generated probes check acceptance of 602 and 776 programs using
fields, methods, arrays, nested lists and enhanced loops. Each uses the same
generic declarations as source and as javac-built classes. All 1,378 decisions
agree in each configuration, including 705 rejections. These probes are outside
the exact selections above.

On `2b6c4e7d`, the independent oracle agrees on 35 accepted and 47 rejected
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

- `qualified-super-assignment` checks synthetic accessors for promoted
  arithmetic and updates in the right operand. Javac checks whether both updates
  refer to the same field symbol. Jolt compares selected names before
  attributing the right operand. Distinct fields with the same name can cause
  Jolt to split a read and write that javac combines.
- All 11 successful `flow-protected-*` cases match. In
  `flow-protected-constructor`, Gen saves two arguments, two references to the
  same uninitialized allocation and the output stream before generating the
  selector. Each surviving yield reloads them after cleanup. The
  `switch-spill-slots` case also checks that string hash dispatch and pattern
  selector setup run before the saves. In a separate probe, replacing
  `case null -> 7` with `case String s -> s.length()` changes slot order. Both
  compilers reserve `s` outside the enclosing addition and emit identical
  classes. This probe remains outside the measured selections.
- The extended selection includes four rejected calls involving a shared result
  type variable. The first diagnostic differs in its key for one call and in its
  arguments for three. The fifth difference is in `pattern-constant-local`,
  described below.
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

## Declaration identity and initialization

All 15 `entry-*` cases match, including 32 errors and six classfiles. In
`entry-constructor-bounds`, the first bounds of the two constructors differ.
Javac compares the full bounds after renaming the type variables. It reports the
clash at the second constructor and names the first in the diagnostic. In
`entry-override-raw` and `entry-override-migration`, the direction of erasure
determines whether the declaration overrides its inherited method. In
`entry-update`, the operands of `++` and `*=` are field reads even when enclosed
in parentheses.

A separate generated sweep compared exit status and raw diagnostics for 1,531
distinct inputs. Both compilers accepted 336 and rejected 1,195. The diagnostic
streams match on 1,460 inputs. The other 71 include unresolved types, duplicate
members inside local classes, invalid annotation elements and record accessors.
All 65 additional override probes match, including parameter lists that erase
only some arguments and clashes with a second error at `@Override`. These sweeps
do not measure classfile identity.

## Declaration modifiers

All 13 `modifiers-*` cases match. They include 31 errors, three warnings and
four classfiles. In `modifiers-repeat`, repeated keywords in a method, its
parameter and a field prevent the compiler from entering the enclosing
`abstract final` class. In `modifiers-disjoint`, each field name gets its own
error. Javac checks pairs of conflicting sets in a fixed order. Within each set
it reports the lowest flag bit present, regardless of source order.

A separate generated sweep varied the modifiers and declaration context in 8,362
distinct sources. It compared acceptance and raw diagnostics. Both compilers
accepted 983 and rejected 7,379. The diagnostic streams match on 6,503 inputs.
The other 1,859 include recovery after an illegal local class modifier,
contextual uses of `sealed` and errors on initializer blocks. For example, both
report an illegal start of expression at `public` in
`void f() { public class Item {} }`. Javac also reports an error at the closing
brace of the enclosing class.

A separate set of 34 `strictfp` probes matches in 30 cases. The differences
involve an unresolved return type, duplicate methods, a malformed field and the
order of a local class's warning relative to a member error.

## Wildcard projection

The eleven `projection-var-*` cases and three `deconstruct-bounds-*` cases match
exactly. In `projection-var-field`, a `var` inferred from a field of type
`List<T>` on `Box<T extends Number>` through a `Box<?>` has type
`List<? extends Number>`. The two uses in `n.set(0, n.get(0))` capture different
types. The rejected call lists both captures. Its nested conversion error gives
`Number` as the source type.

In `deconstruct-bounds-dispatch`, the component of a `Box<?>` has declared upper
bound `Base`. After testing two subtypes, the pattern `Box(Base value)` matches
a null component. In `deconstruct-bounds-locals`, the accessor and the record
pattern select the same overload through each of `Sample<?>`,
`Sample<? extends String>` and `Sample<? super String>`.

## Pattern switch dispatch

The twelve `pattern-dispatch-*` and three `pattern-record-*` cases in the
default suite match on every byte. These include the ordered bootstrap
arguments, guard restarts, branch targets, stack maps and source lines. In
`pattern-dispatch-record`, both compilers reserve two bindings before reading
the components, use two temporaries for the tests and emit a shared
`MatchException` handler after the return.

The `deconstruct-switch-sharing` program prints `v` each time a record accessor
runs. For a box containing the integer 1, consecutive cases testing `String` and
`Integer` print `v2`. With an intervening `Long` case, the accessor runs twice
and the program prints `vv3`. Both compilers agree on the output and classfiles,
including the guard that retries a nested switch. The
`deconstruct-switch-primitives` case checks all eight primitive types with four
inputs each. A separate generated probe combines 64 switches with 16 pairs of
component values. All classfiles and all 1,024 output lines match. This probe is
outside the measured selections.

In `deconstruct-generic` the handler for accessor failures shares the source
line of a later reference to a preserved pattern binding. Both classfiles match.
In `deconstruct-nested`, both compilers reserve 14 local slots.

OpenJDK main cases show gaps in dispatch. In `patterns/Unnamed.java`, both
compilers use `Base` for the nested switch on a component of `Box<?>`. In
`testMultiValuesNestedUnnamedVarAndPattern` Jolt emits a jump to the next
instruction after the final alternative. In `patterns/T8326404.java`, Jolt
branches over pattern checks on fallthrough where javac copies statements. These
programs pass their execution checks.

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

The release build of `5cbc9278` used the same inputs, options and iteration
counts as the reference measurements below. All 53 SLF4J and 1,914 Guava
classfiles matched javac. Median times are milliseconds per build.

| Input | javac CLI | Jolt CLI | javac warm | Jolt warm |
| ----- | --------: | -------: | ---------: | --------: |
| SLF4J |   442.668 |   11.090 |     42.798 |     6.266 |
| Guava |  2408.976 |  190.015 |    977.824 |   177.298 |

Two comparisons alternated warm native Guava builds of `5cbc9278` and
`c503e5af`, reversing the order after each pair. The first started with
`5cbc9278` and the second with `c503e5af`. Each batch used two warmups and five
measured builds. All 140 outputs matched the pinned javac classfiles. The median
differences changed direction between comparisons and were smaller than the
variation between batches.

| Measured builds per revision | `5cbc9278` | `c503e5af` |
| ---------------------------: | ---------: | ---------: |
|                           20 |    172.927 |    171.752 |
|                           30 |    172.968 |    176.028 |

On the third Guava build in each instrumented process, allocator calls rose from
7,368,645 to 7,396,350. Requested bytes rose from 971,137,986 to 973,497,258.
These counts include reallocations at their full requested size. They measure
allocation traffic. Peak memory use is unknown.

### Signature decoding at `6659ee7a`

Instrumented builds of `3470cd61` and `6659ee7a` counted entries on one Guava
compilation. Calls to `MethodType::decode` fell from 21,609 to 3,826, with no
repeated full signature on the same worker. The decoder at `6659ee7a` also reads
declared bounds and thrown types and serves more consumers. Deferred
`infer_candidate` calls fell from 3,901 to 3,733. Complete attempts stayed at
17,708. These counts measure work at those functions only. The instrumented
outputs matched on all 1,914 classfiles.

### Reference workloads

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

One standalone probe has no reference classfile. Both clean compilations with
the pinned javac exit with status 4. When a two-slot value is on top of the
operand stack, `Gen.doHandleSwitchExpression` passes a null type to
`Code.newLocal`. Jolt compiles the following program. Under `java -Xverify:all`
it prints `7` with no arguments and `14` with one. This counts as a reference
compiler crash outside the measured selections.

```java
class Wide {
    public static void main(String[] args) {
        int i = args.length;
        System.out.println(5L + switch (i) {
            default -> {
                try { yield 9L / i; }
                catch (ArithmeticException e) { yield 2L; }
            }
        });
    }
}
```

[JLS §14.3](https://docs.oracle.com/javase/specs/jls/se25/html/jls-14.html#jls-14.3)
forbids an explicit `static` modifier on a local class. The pinned javac rejects
`static class Item {}` at the start of a block statement but accepts
`final static class Item {}`. Both compilers also accept `default` on an
initializer block, outside the grammar in
[JLS §§8.6 and 8.7](https://docs.oracle.com/javase/specs/jls/se25/html/jls-8.html#jls-8.6).
A probe with the local class, two static initializers and an instance
initializer produced two identical classfiles and the same output under
`java -Xverify:all`. These behaviors are javac compatibility quirks.

[JLS §14.30.2](https://docs.oracle.com/javase/specs/jls/se25/html/jls-14.html#jls-14.30.2)
requires a `MatchException` when a record component accessor throws during
pattern matching. In `deconstruct-handler-regions`, a `try` body contains a
record pattern and an early return. A second record pattern in `finally` calls
an accessor that throws `IllegalStateException`. The copy of `finally` on the
early return propagates this exception directly. The copy on normal completion
wraps it in `MatchException`. Both compilers produce the same exception table
and behavior.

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
