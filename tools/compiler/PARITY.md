# Java 25 compiler parity

The reference is Azul Zulu 25.34+17-CA, javac 25.0.3+9. The
[runner](README.md#exact-javac-parity) compares all paths and bytes, including
diagnostics. A case matches only if every check passes. Javac must reproduce its
output in two clean directories before the runner compares Jolt. JVM
verification and execution are independent checks.

## Measured coverage

The measurements below used native release builds on macOS 27.0.1 arm64 (12
logical CPUs) against the pinned Zulu 25.0.3+9 JDK. No reference changed between
repeats, and there were no extra output paths or harness failures in the parity
runs.

| Selection                                  | Exact cases | Javac classes | Identical | Changed | Missing |
| ------------------------------------------ | ----------: | ------------: | --------: | ------: | ------: |
| Default parity (`parity --count 512`)      |     630/630 |         1,077 |     1,077 |       0 |       0 |
| Extended parity (`extended`)               |     614/615 |           683 |       682 |       1 |       0 |
| Core (`core`)                              |       20/20 |            62 |        62 |       0 |       0 |
| OpenJDK multi-file (`langtools-multi`)     |       30/30 |            80 |        80 |       0 |       0 |
| All library builds (`library`)             |       52/52 |        16,570 |    16,570 |       0 |       0 |
| SLF4J API 2.0.17, 47 sources               |         1/1 |            53 |        53 |       0 |       0 |
| Guava 33.4.8-jre, 615 sources              |         1/1 |         1,914 |     1,914 |       0 |       0 |
| Spring combined, 1,325 sources             |         1/1 |         1,758 |     1,758 |       0 |       0 |
| OpenJDK `jdk.compiler` 25.0.3, 368 sources |         1/1 |         1,597 |     1,597 |       0 |       0 |
| Apache Lucene Core 10.6.1, 1,224 sources   |         1/1 |         2,693 |     2,693 |       0 |       0 |
| Caffeine 3.3.1, 643 sources                |         1/1 |           802 |       802 |       0 |       0 |
| RxJava 3.1.10, 856 sources                 |         1/1 |         1,757 |     1,757 |       0 |       0 |
| AssertJ Core 3.27.7, 792 sources           |         1/1 |           836 |       836 |       0 |       0 |
| JUnit Jupiter API 6.1.3, 194 sources       |         1/1 |           247 |       247 |       0 |       0 |
| Library clients (`clients`)                |       33/33 |            62 |        62 |       0 |       0 |

The library suite includes six Spring modules individually and together in
`spring-combined`. Counting only the 51 individual builds gives 14,812 identical
classfiles out of 14,812. All 52 builds agree on acceptance, output paths and
diagnostic streams, including 106 warnings and 42 notes.

The `langtools-multi` suite includes 16 accepted and 14 rejected multi-file
OpenJDK langtools tests, matching on all 80 classfiles and 25 errors.

The default `parity` selection includes 355 accepted programs and 275 rejected
programs. The diagnostic streams match on 621 displayed errors, 75 warnings and
70 notes, including javac's 100-error display summary limit.

In `extended`, 614 of 615 cases match on every byte and diagnostic stream (340
of 341 accepted programs and all 274 rejected programs, covering 620 errors, 75
warnings and 70 notes). The one differing classfile is `Main.class` in
`pattern-constant-local`, where pinned javac 25.0.3 emits unverified bytecode
that fails `java -Xverify:all`. See
[Javac and the Java specification](#javac-and-the-java-specification) below.

## Independent verification suites

| Suite                                                               | Result                                                       |
| ------------------------------------------------------------------- | ------------------------------------------------------------ |
| Local semantic oracle (`oracle --suite local`, seed 2501, count 64) | 1,656/1,656 pass (717 accepted, 939 rejected, 0 mismatches)  |
| OpenJDK runtime (`langtools_runtime`)                               | 151/151 pass (`-Xverify:all`, default assertions and `-ea`)  |
| Platform visibility (`platform_scope`)                              | 1,951/1,951 match (992 accepted, 959 rejected)               |
| Module path (`module_path`)                                         | Pass across all four compiler pairings and 11 negative cases |
| Module libraries (`module_libraries`)                               | Pass across all four pairings (Gson, Jackson, SLF4J clients) |
| Enum evolution (`enum_switch`)                                      | Exact client/helper bytes + all four runtime enum versions   |

## Clean build timings

The [benchmark](README.md#measuring-clean-builds) uses the release CLI and warm
API example on macOS 27.0.1 arm64 (12 logical CPUs), with 3 warmups and 7 timed
builds per workload. Timings are median wall time in milliseconds per full clean
build. Every build writes to a fresh directory; JVM verification, API
comparison, repeatability and reversed/shuffled source-order checks run outside
the timed interval.

| Input                       | javac CLI | Jolt CLI | javac warm | Jolt warm | Identical classes |
| --------------------------- | --------: | -------: | ---------: | --------: | ----------------: |
| `--library slf4j`           |   385.708 |   28.321 |     59.424 |    22.606 |             53/53 |
| `--library guava`           |  2499.389 |  835.317 |   1032.584 |   897.280 |       1,914/1,914 |
| `--library spring-combined` |  4169.632 |  988.349 |   1037.223 |   753.689 |       1,758/1,758 |

All three benchmarks verify 100% of emitted classes under `java -Xverify:all`
and match javac byte for byte on every classfile in a single-threaded build.

## Javac and the Java specification

One standalone probe has no reference classfile. Both clean compilations with
the pinned javac exit with status 4. When a two-slot value is on top of the
operand stack, `Gen.doHandleSwitchExpression` passes a null type to
`Code.newLocal`. Jolt compiles the following program. Under `java -Xverify:all`
it prints `7` with no arguments and `14` with one.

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
passes verification and prints `3`. This counts as a byte mismatch in
`extended`.

In `new <@Tag String> Build() {}`, javac's `TypeAnnotations.resolveFrame` checks
for an anonymous class before it checks explicit constructor arguments. Both
compilers emit `CLASS_EXTENDS` on the enclosing method, as measured by
`anonymous-constructor-annotations`.
[JVMS §4.7.20, tables B and C](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.20)
reserve this target for `ClassFile` and assign constructor arguments to
`CONSTRUCTOR_INVOCATION_TYPE_ARGUMENT` under `Code`. Both compilers use that
target for the same invocation without an anonymous class body.

Two numeric examples in `numeric-coercions` illustrate why exact output and
language conformance need separate checks:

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
an enum. The JVM can reject a class even when its bytes match javac. For
example, two enums named `a.b.E` and `a$b.E` in different packages both produce
the field name `$SwitchMap$a$b$E` in a shared helper. Both compilers emit
duplicate fields in that case, and the JVM reports `ClassFormatError` under JVMS
§4.5.
