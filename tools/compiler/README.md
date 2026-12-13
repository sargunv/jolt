# Checking the Java compiler

Run from the repository root. The scripts use the JDK pinned in `mise.toml`,
clear ambient JVM and classpath options, and disable annotation processing.

## Exact javac parity

```sh
mise run compiler:parity --count 512
mise exec -- python tools/compiler/parity.py --self-test --suite extended
mise run compiler:parity --suite core --count 512
mise run compiler:parity --suite local --case 'flow-cleanup-*'
mise run compiler:parity --suite langtools-compile
mise run compiler:parity --suite langtools-main
mise run compiler:parity --suite langtools-multi
mise run compiler:parity --suite library
mise run compiler:parity --suite library --case slf4j
mise run compiler:parity --suite library --case guava
mise run compiler:parity --suite library --case spring-combined
mise run compiler:parity --suite clients
```

The default CI suite includes the `parity()` cases in `parity_cases.py` and the
full `core` suite. It checks multiple errors, warning suppression, unchecked
notes, diagnostic limits and partial output. The `entry-*` cases cover duplicate
declarations, generic constructors with reordered bounds, raw overrides, field
initialization, local scope and recovery after a name clash. The `modifiers-*`
cases check parser errors, implicit member flags, the order of conflicting
modifier pairs, method bodies and deferred `strictfp` warnings. The
`assignment-*` cases check definite assignment of locals and fields, constructor
exits, loops, and the order and positions of errors in lambdas, inner classes,
guards and resources. The `receiver-*` cases check static and enclosing
instances, constructor prologues, captured locals and the signatures of selected
overloads. The `static-type-*` cases cover shadowing, inaccessible type
parameters and member types. In the local suite, `flow-alive-*` checks
unreachable statements, recovery at control-flow joins, resource finality and
error ordering. The `checked-*` cases cover pending exceptions, unreachable
catches, precise rethrow, implicit resource closes, constructor calls and
generic method references. The `access-*` cases cover visibility through
qualified names, overload selection with inaccessible varargs types and sealed
class permits. The `constructor-delegation-*` cases check which call javac
identifies when constructors form a cycle, including multiple cycles in the same
class. The `ambiguity-*` cases check the order of competing declarations, the
signatures and owners printed for them, and further errors after resolution.
They include positive cases where a later candidate wins or two imports refer to
the same member. The `apply-*` cases check rejected overloads, argument
conversions, varargs, explicit type arguments, receiver and enclosing types, and
the positions of deferred lambdas. Valid calls check which overload wins when
explicit type arguments rule out a candidate. The `deferred-input-*` cases check
when a lambda parameter becomes fixed, including target types, nested returns,
bounds between variables and cycles between sibling lambdas. They compare both
orders of arguments and both orders of return statements. The `conversion-*`
cases cover casts, wildcard captures and lambda returns. The `diamond-*` cases
check constructor overloads with inferred and explicit class arguments, wildcard
targets, local and member classes, anonymous subclasses and constructor
references. `infer-diamond-sibling-bounds` checks overloads selected through a
nested constructor in either argument order. The semantic oracle also executes
it. The `functional-throws-*` cases cover exception bounds shared between a task
and a handler, inherited throws clauses and unchecked notes.
`reference-secondary-inherited` checks receiver casts and varargs adapters.
`reference-super-constructor` checks enclosing instance captures on both sides
of `super()`. `string-switch-lowering` and `switch-primitive-dispatch` cover
collisions, label indices, empty switches and nullable selectors. The `slots-*`
cases check slot reuse across nested blocks, loops and handlers, including stack
maps and annotated locals. The `gen-finally-*` and `lower-resources-*` cases
check cleanup instructions, handler ranges, line numbers and stack maps. Other
cases cover inherited method qualifiers, enhanced loops, line numbers and
warnings for deprecated and internal APIs. The `bridge-*` cases check synthetic
method order, invocation targets, exceptions and annotations. The
`signature-annotation-order` case uses numbered annotations to check their order
and paths across class, field and method signatures, including arrays and
varargs. The `retype-*` cases check cast placement after erasure, including
secondary bounds and switch expressions. The `projection-var-*` and
`deconstruct-bounds-*` cases check the types inferred for bounded wildcards,
including recursive bounds, enclosing instances, overloads and writes through
projected lists. The semantic oracle also runs these cases. The `pattern-*`
cases check local slots, side effects and erased operands. The
`pattern-dispatch-*` cases check the switch bootstrap, qualified enum constants,
guard restarts, fallthrough and the default target for a group of alternatives.
The `pattern-record-*` cases check how adjacent cases share component reads. The
semantic oracle executes `deconstruct-*` programs to observe accessor order,
guard retries, primitive components and exception handling across constructors
and copied finalizers. `interface-object-lookup` checks constant pool identity
across repeated calls, generic bounds and copies of a `finally` block. The
semantic oracle also executes that case, the pattern lifetime cases,
`dependent-sam-results` and `constructor-reference-receivers`. The `sam-*` cases
check inferred and fixed functional descriptors, including constructor
references with dependent bounds. The semantic oracle executes the
`sam-result-*` programs. The `constant-selector-chain` case checks constant pool
references, receiver side effects and null checks. `method-reference-*` checks
the choice of method handle and the code in adapters. `branch-*` checks jump
resolution at loop, switch and handler boundaries. `loop-back-edge-chains`
distinguishes dead branches from pending continues.
`conditional-standalone-boxing` checks how boxed arms and null affect the type
at a branch join. The `switch-empty-targets` and `switch-break-chain` cases
check which jumps survive when the last case has no instructions.
`conditional-operand-frames` and `conditional-interface-rank` check the stack
map at a conditional join. `resource-return-frames` checks the return value
saved across cleanup. The `annotation-error-*` cases compare the order and
positions of errors for repeated annotations, receivers, initializers and
package and module descriptors. The position probes distinguish operand starts
from operator tokens in synthetic calls. The warning cases include inherited
deprecations, unchecked overrides and ambiguous uses of an array in a varargs
call. Run the `cast-polluted-*` semantic cases to observe the corresponding
reads, writes and exceptions on the JVM.

CI generates 512 methods per family. A separate CI step downloads the pinned
SLF4J API sources and checks the complete library with the same byte comparison.
The default suite also checks expression recovery, type annotations on generic
calls and nested locals, lambda numbering across initializers and constructors,
and synthetic accessors for protected members. The `type-annotation-traversal`
case numbers type uses to expose ordering across constructors, references and
local declarations. The `infer-supplier-*` cases compare lambda descriptors and
diagnostics for inferred exception types. The successful `flow-protected-*`
cases and `switch-spill-slots` check operand saves, result conversions and stack
maps across handlers, including nested switches and constructor calls.

The 14 `serialization-*` cases check synthetic names, bootstrap arguments,
deserialization dispatch and diagnostics. The semantic oracle independently runs
the round trips and checks invalid streams. `pattern-generated` combines 128
patterns of control flow in three-branch ladders. The shared execution cases
also cover nested finalizers, boxed updates, captured bindings, constructor
positions and inference from several arguments. `extended` combines `parity()`
with four rejected calls involving shared result variables and a constant-local
pattern that fails verification with javac. `core` combines handwritten cases
with seeded integer arithmetic, mixed numeric and lexical binding generators.
`local` and `all` use the semantic suite selections below. `all` also includes
the extended parity cases. `langtools-compile`, `langtools-main` and
`langtools-multi` use the [OpenJDK source selectors](langtools.md) separately
and record every excluded path and reason. For these three selections the runner
compares every selected compilation against isolated javac. It also checks
whether isolated javac agrees with the upstream expectation, including the first
error's file, line, column and key. The `isolated_disagreement` count and each
affected `case.json` record discrepancies separately. A match on an isolated
input establishes only that both compilers produced the same results under these
options.

The separate `clients` suite selects [local clients](clients/) by library name
or glob. Two fresh javac builds of each pinned library must match. Both
compilers then compile the client against the first build with the same
dependencies on the classpath. Each `client/<library>` report includes both
library builds. The totals count only client outputs. All parity suites are
compile-only. Run the [client execution suite](#running-library-clients) for JVM
verification and execution across all four combinations of library and client
compilers.

The [source and license inventory](../../licenses/openjdk/README.md) identifies
the compiler source. The runner checks the JDK release fields and a digest over
every file in the `jdk.compiler/` subtree of `lib/src.zip`. It records the
environment settings, executable hashes, inputs, options, paths and output
hashes. The compiler sees an empty executable search path. Each case uses fresh
output directories. Two independent javac builds must agree. The candidate is
Jolt, or a third javac process with `--self-test`.

For another native run on the same selection or a subset of it, pass the
original report to `--reference`.

```sh
mise run compiler:parity --suite langtools-compile --reference BEFORE/summary.json
mise run compiler:parity --suite all --count 512 --reference ALL/summary.json --case 'deconstruct-*'
```

This option reuses the two javac builds from a fresh run. It checks the JDK,
platform, environment, working directory, suite, selected sources, ordered
classpath and module path, and javac commands. The runner checks the OpenJDK
archive digest for the langtools suites. It rebuilds local dependencies and
compares their bytes with the originals. Client runs also verify the pair of
library builds. The candidate reads the same paths as javac. The runner verifies
both saved output trees and streams against their digests and compares the two
builds again. A missing case or changed input fails the run. A replay report
identifies the original case directory in `reference_root` and includes copies
of both reference outputs. Only fresh reports can serve as references.

Every difference in exit code, stdout, stderr, output paths or file bytes fails
the run. Each directory under `target/compiler-parity/` contains a
`summary.json` and numbered cases. Open the corresponding `case.json` for
diagnostic keys and positions, changed paths and first byte offsets. The raw
files determine the verdict. The summary splits exact cases by javac acceptance.
For rejections, `rejection_stderr` counts identical streams and classifies other
streams by the first error. It checks whether both errors could be decoded, then
compares the key, position and arguments in order. `other stderr` includes
differences in subsequent errors, warnings and summaries. `rejections_by_key`
groups rejected programs by javac's first error. For each key it counts exact
cases, matching first errors, programs with multiple javac errors and programs
without a decoded Jolt error. A first error matches only when the key, file,
line, column and arguments agree. For the first changed class, compare the two
full `javap.txt` files or read the bounded `candidate.javap.diff`. The
[parity ledger](PARITY.md) reports the wider gaps.

To inspect all changed classes from one case, pass its numbered directory to the
JDK source launcher.

```sh
mise exec -- java tools/compiler/ClassDifferences.java target/compiler-parity/RUN/0
```

The tool lists missing and extra classes, and gives the first differing byte and
a decoded clue for each changed class. It compares method signatures in order,
opcodes, field and method references, dynamic call descriptors, type checks,
branch targets, line tables and local slot counts. It also compares type
annotation locations and paths in classes, fields, methods and code. When these
agree, it compares the decoded constant pool entries in order. Each pool hint
gives the slot, tags and values, with javac on the left. Use `javap -v -p` for
the full classfile, including the raw reference indices. It exits with 1 on any
class difference. It does not execute the inputs or compare diagnostics.

Use two report paths to check whether a change loses previously exact results,
even when the total number of matches goes up.

```sh
mise exec -- python tools/compiler/parity_diff.py BEFORE/summary.json AFTER/summary.json
```

The comparison checks the JDK, javac commands, input digests and reference
observations for each shared case. Only the scratch directory in command
arguments can vary. The generated dependency JAR uses a fixed entry date. The
report lists added and removed cases and changes in agreement on each output
file, exit code and raw stream. It exits with 1 for a regression or removed case
and 2 for an invalid or incomparable report. A successful comparison can still
contain unresolved differences with javac.

## Enum switches and binary compatibility

```sh
mise run compiler:parity --case 'enum-switch-*'
mise run compiler:enum-switch
mise exec -- python tools/compiler/enum_switch.py --self-test
```

The default parity suite checks direct ordinals for an enum declared in the same
top-level class, shared mapping tables for separately compiled enums, empty
switches, default-only switches, nullable selectors and switch expressions. The
shared case uses both `DayOfWeek` and the nested `Thread.State` enum.

CI also runs `enum_switch.py`. It builds `api.Color` with javac, then compiles
an independent client with javac and Jolt. Both `app/Client.class` and the
synthetic `app/Client$1.class` must match javac byte for byte. Two switches
reuse one mapping table. Removing its first constant tests whether the remaining
entries still initialize.

The runner keeps the client and driver binaries unchanged and starts a fresh JVM
with `-Xverify:all` for each enum version. It tests the original order,
reordered constants, a removed constant and an added constant. A null selector
must throw `NullPointerException` in each run. The runner compares the API and
output streams and checks the client hashes after execution. Find `case.json`,
source files, class files and runtime observations under
`target/compiler-enum-switch/`. Use `--self-test` for a javac-only control.

## Verification and runtime behavior

```sh
mise run compiler:oracle
mise exec -- cargo build --release -p jolt_cli -p jolt_compiler --bin jolt --example warm
mise exec -- python tools/compiler/oracle.py --suite all
mise exec -- python tools/compiler/oracle.py --case 'generated*' --seed 15 --count 512
mise exec -- python tools/compiler/oracle.py --suite library --case '*slf4j*' --jolt target/debug/jolt
```

CI runs `--suite local`, combining `core`, `semantics`, `frontier` and
`integration` without downloads after tool installation. The default `core`
suite exercises ordinary classes, control flow, calls, arrays, packages, class
directories and JARs, and checks invalid programs. The first two seeded
generators build expression trees over runtime parameters. One checks integer
overflow, masked shift distances and signed division. The other mixes casts,
shifts, conditionals, and floating-point arithmetic. It compares the bits of the
resulting doubles, including signed zeros and canonicalized NaNs. Each method
runs on four pairs of inputs. A third generator combines lexical bindings, local
classes, lambdas and switches. A failing run preserves the Java source,
available class files and failure report under `target/compiler-oracle/`.

- `semantics` checks evaluation order, definite assignment, constant
  expressions, Java literals, overload resolution, inheritance and invalid
  programs.
- `frontier` probes features including lambdas, records, exceptions, generics
  and compact source files.
- `integration` combines JDK calls with generics, access checks, dispatch,
  boxing, varargs, exception handling, lambdas, records and annotations. It runs
  `flow-cleanup-matrix` over all ordered triples of six block forms, including
  resource close, monitor exit, nested catches and overriding returns. The
  program records the order of effects, returned values, escaping exceptions and
  the number of suppressed failures. It also exercises serialized lambdas and
  method references, including capture restoration and dispatch through multiple
  interfaces. The oracle compiles each separate client with both compilers
  against each library build, checks the client API, and runs all four
  combinations. The calculator under `demo/` exercises this in the `frontier`
  suite with a sealed hierarchy, a guarded switch and record patterns. The
  `compiler-tools` case compiles the Java helpers in this directory and runs the
  resulting `Inspect` on their class files. The oracle uses its own copy built
  by javac for every comparison.
- `spring` uses ten files in eight independently compilable groups from the
  pinned Spring Framework import under `tools/import/.imports`.
- `library` compiles and verifies complete Java source sets without running
  upstream programs, tests or build scripts. They include
  [fnv-java](https://github.com/jakedouglas/fnv-java/tree/0b2cb5506d94e6dc3a7dc6ca311785dd3bc78143)
  (MIT),
  [Murmur 1.0.0](https://repo.maven.apache.org/maven2/com/sangupta/murmur/1.0.0/)
  (Apache-2.0),
  [ANTLR runtime 4.13.2](https://repo.maven.apache.org/maven2/org/antlr/antlr4-runtime/4.13.2/)
  (BSD-3-Clause),
  [JavaPoet 1.13.0](https://repo.maven.apache.org/maven2/com/squareup/javapoet/1.13.0/)
  (Apache-2.0),
  [SnakeYAML 2.4](https://repo.maven.apache.org/maven2/org/yaml/snakeyaml/2.4/)
  (Apache-2.0),
  [Gson 2.10.1](https://repo.maven.apache.org/maven2/com/google/code/gson/gson/2.10.1/)
  (Apache-2.0),
  [Jackson 2.18.3](https://repo.maven.apache.org/maven2/com/fasterxml/jackson/)
  (Apache-2.0),
  [jopt-simple 5.0.4](https://repo.maven.apache.org/maven2/net/sf/jopt-simple/jopt-simple/5.0.4/)
  (MIT),
  [lz4-java 1.8.0](https://repo.maven.apache.org/maven2/org/lz4/lz4-java/1.8.0/)
  (Apache-2.0),
  [Checker Framework qualifiers 3.49.2](https://repo.maven.apache.org/maven2/org/checkerframework/checker-qual/3.49.2/)
  (MIT),
  [RE2/J 1.8](https://repo.maven.apache.org/maven2/com/google/re2j/re2j/1.8/)
  (BSD-3-Clause),
  [minimal-json 0.9.5](https://repo.maven.apache.org/maven2/com/eclipsesource/minimal-json/minimal-json/0.9.5/)
  (MIT),
  [JSON-java 20250517](https://repo.maven.apache.org/maven2/org/json/json/20250517/)
  (Public Domain),
  [Apache Commons CLI 1.9.0](https://repo.maven.apache.org/maven2/commons-cli/commons-cli/1.9.0/)
  (Apache-2.0),
  [Apache Commons Codec 1.18.0](https://repo.maven.apache.org/maven2/commons-codec/commons-codec/1.18.0/)
  (Apache-2.0),
  [Apache Commons CSV 1.9.0](https://repo.maven.apache.org/maven2/org/apache/commons/commons-csv/1.9.0/)
  (Apache-2.0),
  [Apache Commons Lang 3.17.0](https://repo.maven.apache.org/maven2/org/apache/commons/commons-lang3/3.17.0/)
  (Apache-2.0) and
  [SLF4J 2.0.17](https://repo.maven.apache.org/maven2/org/slf4j/) (MIT). The
  `slf4j` case builds the API. The `slf4j-simple`, `slf4j-jdk14`, `slf4j-nop`,
  `slf4j-ext`, `slf4j-reload4j`, `jcl-over-slf4j`, `jul-to-slf4j` and
  `log4j-over-slf4j` cases each build against its published binary JAR.
  `slf4j-reload4j` also uses reload4j 1.2.22. `slf4j-ext` uses cal10n-api 0.8.1
  and Javassist 3.4.GA. The lz4-java sources JAR omits generated compressors.
  Its case covers the published sources only.

  The Jackson cases build each module independently. Core compiles against
  FastDoubleParser 1.0.90, which Jackson bundles after compilation. Databind
  uses the published Annotations and Core JARs. The six data formats, three data
  types and Parameter Names module use all three published JARs. YAML also needs
  SnakeYAML 2.3, XML needs Stax2 API 4.2.2 and Woodstox 7.0.0, and JSR 353 uses
  GlassFish JSON-P 1.1.4. Each module's own binary stays off its classpath.

  [Spring Framework 7.0.8](https://repo.maven.apache.org/maven2/org/springframework/)
  (Apache-2.0) supplies six Java source sets. The individual builds use pinned
  binary dependencies. For example, `spring-context` uses the published AOP,
  Beans, Expression and Instrument JARs. The `spring-combined` case builds all
  six sets together, including Context Indexer. It removes every binary of those
  six artifacts from the classpath. The 27 remaining dependencies include Spring
  Core, JSpecify and the Kotlin standard library. The harness includes every
  Java file in the six sources JARs, including 98 `package-info.java` files. It
  excludes the ten Kotlin files. It compiles the indexer without running it as
  an annotation processor.
- `all` runs all suites, including `library`. Add `--self-test` to use javac on
  both sides to check the fixtures and environment. The oracle runs up to four
  cases concurrently by default. Use `--jobs 1` to serialize them.

Source and dependency downloads are selected by case name. The harness checks
each SHA-256 pin on download and on each reuse of
`target/compiler-oracle/library`. To add a Maven Central artifact, register its
coordinate and sources JAR digest in `libraries.py`. List the binary `Jar`
dependencies in classpath order, including any transitive dependencies needed
for compilation and verification. The oracle and benchmark use this same list
for both compilers and the JVM verifier.

## Independent compiler tests

The [OpenJDK sweep](langtools.md) checks isolated positive and negative tests
from the JDK 25 compiler suite. Use `langtools.py --suite multi` for compile
actions listing several sources, or `langtools.py --suite main` to compile
self-contained main tests. The sweeps never run the upstream programs. See the
[measured results](RESULTS.md) for outstanding differences.

## What passes

Each positive case must compile with both compilers in separate clean output
directories. For the primary candidate build, the harness points `PATH` at a
nonexistent directory and supplies the JDK via `JAVA_HOME`. It rebuilds each
successful multi-file case with reversed and shuffled source paths (seed 2501).
Every class file name and byte must be identical across these three Jolt builds.

`Inspect.java` loads every emitted class without initializing it, resolves
declared members with `java -Xverify:all`, and compares sorted Java 25 class
signatures. The output and its dependencies use a separate class loader with the
platform loader as its parent. This keeps the verifier's own classes out of the
program. The JVM may defer linking instructions and dynamic call sites until
execution. The library clients exercise a selection of these paths.

The API comparison covers version, hierarchy, flags, ordered record components
and permitted subclasses, generic signatures, non-private method and field
descriptors, constant values, declared exceptions, deprecation, and visible and
invisible declaration and parameter annotations with their values and defaults.
The inspector compares string constants by UTF-16 code unit so that lone
surrogates remain distinct. Synthetic helper classes such as javac’s enum switch
maps are verified but excluded from API comparison. The synthetic interface in
`package-info.class` carries package annotations and stays in the comparison.
The inspector also omits package-private synthetic static accessors named
`access$` followed by digits. For example, javac can generate one for a
qualified superclass field update. Bridge methods and source-declared methods
with similar names remain in the comparison. The inspector compares type
annotation targets and paths in class, field and method signatures. Debug
tables, private implementation details, type annotations inside code and
bytecode identity are outside the general comparison. The `annotation-code` case
uses a separate Java Class-File API client to check code annotations, including
retention, type paths, opcodes, catch targets and local ranges.

The inspector reads `module-info.class` with `ModuleDescriptor.read`. It
compares the module name and flags, versions, dependencies, exports, opens, uses
and ordered service providers. A local main specified as `module/class` runs on
the module path with full JVM verification. The `module-service` case exercises
discovery through both a constructor and a provider factory. The
`module-annotations` case uses reflection on the running module to check
repeated annotations, element values and runtime retention.

Only local and generated test programs run a main method. Both runs must exit
successfully and produce identical stdout and stderr bytes. Assertion probes run
twice, once with the JVM defaults and once with `-ea`.

Negative cases pin javac's first diagnostic code. Jolt must exit with status 1,
identify the same source file and line, provide a positive column and an error
message, and leave the same relative class file paths as javac. A rejected batch
can include classes for earlier top-level declarations. Wording and exact
columns can differ. The parity runner also compares the contents of these files
and the complete diagnostic stream. Unsupported features, crashes, timeouts, and
mismatches all fail the run. Passing a suite establishes agreement on these
observations for these programs. It does not establish Java conformance.

## Testing the module path

```sh
mise run compiler:modules
mise run compiler:module-libraries
```

The first command runs in CI with local Java sources. It builds an API, a bridge
with a transitive dependency, a service provider and an unrelated module that
exports a conflicting package. Both compilers build clients of each library
graph. The JVM runs the client with exploded modules, modular JARs and a
directory containing both forms. The checks include qualified exports, an
inherited method reference through a public subclass, automatic modules, service
discovery and classpath isolation. The negative cases check the file and line of
the first error and require an empty output directory.

The second command downloads and **runs pinned third-party code**. It builds
Gson with its module descriptor and uses published Jackson and SLF4J JARs. Three
named clients exercise record serialization, JSON binding and logging under all
four compiler pairings. The client module opens its package to the two
serializers for reflection.

Both scripts check class APIs and module descriptors, reverse unique module path
entries and source order independently, and run with `-Xverify:all`. For a
javac-only control, run `tools/compiler/module_path.py --self-test` or
`tools/compiler/module_libraries.py --self-test` with the pinned toolchain.
Failed builds remain under `target/compiler-module-path/` or
`target/compiler-module-libraries/`.

## Testing default JDK visibility

Run `mise run compiler:platform` to check every module and package from the
pinned JDK. `PlatformScope.java` enumerates them with `ModuleFinder.ofSystem()`.
It generates a module import for each module, then a wildcard import and a
package declaration for each package. Each probe compiles separately with an
empty classpath. A single JVM runs the reference compilations through
`Sweep.java`.

The sweep compares acceptance and class output paths for these empty classes.
For rejections it checks the diagnostic file and line and the absence of class
files. It does not load classes in the JDK's packages. Failures retain the
inputs, commands and javac results under `target/compiler-platform/`.

## Running library clients

```sh
mise run compiler:clients
mise exec -- python tools/compiler/clients.py --case 'commons-*' --jolt target/release/jolt
mise exec -- python tools/compiler/clients.py --case 'jackson-*' --jolt target/release/jolt
mise exec -- python tools/compiler/clients.py --case 'spring-*' --jolt target/release/jolt
```

This separate suite **runs code from pinned third-party libraries**. Each
[local client](clients/) exercises one or more libraries built from source. The
harness builds and runs the client with all four pairings of javac and Jolt as
the library and client compilers. The same pinned dependencies are on the
classpath for each pairing. It checks class APIs, JVM verification, exit status,
stdout and stderr against the javac-only pairing. Failures retain their sources,
classes and report under `target/compiler-clients/`.

The clients cover JavaPoet source generation, Gson record serialization,
SnakeYAML aliases and round trips, ANTLR token streams, parse trees and
rewriting, JSON-java and minimal-json parsing, RE2/J matching, Murmur hashing,
Commons Codec, CSV and CLI, Commons Lang string normalization, object diffs,
stream collectors and reflective varargs, jopt-simple and SLF4J message
formatting.

Jackson clients exercise annotation reflection, streaming JSON, record binding,
generic types and parameter names. The format clients read and write CBOR, CSV,
Java properties, Smile, XML and YAML. The data type clients cover Java optionals
and streams, dates and times, and JSON-P values.

The Spring clients exercise SpEL compilation, bean scopes and lifecycle, JDK and
CGLIB proxies, and exception handling. The Context client runs against both
`spring-context` and `spring-combined`. It checks dependency injection into a
record, conditional event delivery and leap-day scheduling. It also checks that
the cache retries failed loads and reuses successful results for both
`CompletableFuture` and Reactor's `Flux`.

No upstream test suites or build scripts run. The `library` and `all` oracle
suites keep third-party classes uninitialized.

## Sweeping Spring sources

```sh
mise exec -- python tools/compiler/sweep.py
```

The sweep selects every `*/src/main/java/**/*.java` file in the pinned Spring
import except `package-info.java`. That includes the documentation examples and
build tools that use the same source layout. It gives each file its own javac
task and output directory. One JVM and file manager serve the batch. The source
path and classpath are empty, so a file requiring another Spring class or an
external dependency normally fails here.

The denominator for the Jolt comparison is the set **javac accepts in
isolation**. Jolt compiles each of those files independently. The inspector
checks emitted classes against javac without running application code. This
measures coverage of standalone sources only. It cannot tell you whether a
Spring module will build.

Each report under `target/compiler-sweep/` contains a summary with the Spring
commit and Jolt binary hash. `reference.tsv` lists every input, including the
first javac diagnostic for each exclusion. `jolt.tsv` lists the input index,
relative path, result and a short diagnostic for each javac success. Use the
index to find the class files and any `failure.txt`. Rerun with
`--reference <report-directory>` to reuse the javac outputs after checking the
sources, compiler helper, JDK release and modules, diagnostic manifest and javac
class files against the recorded fingerprint. Use `--jolt <binary>` to test a
different compiler build.

The sweep exits 1 for a compiler failure, timeout, verification error or API
difference. It exits 2 if Jolt rejects valid programs and there are no more
severe failures. The report distinguishes explicit unsupported diagnostics from
other rejections.

## Measuring clean builds

See the [measured results](RESULTS.md) for one run with the exact inputs and
machine.

```sh
mise run compiler:bench --files 1
mise run compiler:bench --library spring-combined --warmups 12 --runs 11
mise exec -- python tools/compiler/bench.py --library slf4j-reload4j
mise exec -- python tools/compiler/bench.py --spring-reference target/compiler-sweep/REPORT
mise exec -- python tools/compiler/bench.py --files 1000 --warmups 5 --runs 10
```

Each build reads identical sources and writes every class to an empty directory.
`--files` generates short classes in one package with an entry point that
exercises every method. `--library` selects any library case by name or the ten
`spring` sources from the oracle. Fetching and checking the dependencies happen
before timing. The CLI and warm API builds use the same ordered classpath. To
measure the standalone Spring batch, replace `REPORT` with the directory printed
by `sweep.py`. This builds all the sources accepted by javac in isolation
together in one invocation. Selection uses the javac reference only, even if
Jolt failed on some inputs. The first round compares APIs and verifies all
classes. Generated programs also run and must produce identical output.
Subsequent class files must match that compiler's validated output byte for
byte. Final Jolt builds reverse and shuffle the source order and check every
class name and byte again. Generation and validation are outside the timed
interval. The benchmark checks the same JDK build and source digest as the
parity runner. It reports identical, changed, missing and extra output files
alongside timings. Use the parity runner for diagnostic comparisons and decoded
class file differences.

With a custom `--jolt` path, pass the corresponding `--warm-jolt` binary from
the same build. The benchmark prints both executable digests and checks that
neither binary changed during the run.

The two CLI rows include process startup and shutdown. Their order alternates.
The API rows exclude startup. Each process runs full compilations, sharing a
standard file manager for javac and a binary classpath for Jolt across rounds.
Each API must emit the same bytes as its CLI. Results are medians after warmup
on the current machine with a warm file cache. These small workloads measure
clean builds only. They cannot predict incremental build speed or performance on
a full application.
