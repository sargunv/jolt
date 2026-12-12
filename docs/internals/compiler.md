# Experimental Java compiler

`jolt compile` reads UTF-8 Java sources and produces Java 25 class files. It
uses the same parser as the formatter. Compilation runs in Rust and reads
platform classes directly from a local JDK 25 installation. Only running the
program requires starting a JVM.

This compiler implements a subset of Java. Use javac as the authority for
production builds. Jolt can still reject valid programs, accept invalid ones, or
emit code that behaves differently.

## Compile a program

Save this as `Main.java`.

```java
package demo;

public class Main {
  public static void main(String[] args) {
    System.out.println("Hello, " + String.join(" ", args));
  }
}
```

From a checkout with the pinned toolchain installed, run these commands.

```sh
mise run jolt compile -d out Main.java
mise exec -- java -Xverify:all -cp out demo.Main Java
```

The compiler writes `out/demo/Main.class`. The second command prints
`Hello, Java`. The CLI uses `JAVA_HOME` unless you pass `--java-home DIR`. Pass
every source file in the batch as an argument. Use `--classpath` for directories
and JARs, separated by `:` on Unix or `;` on Windows.

The first source diagnostic gives the file, one-based line, and one-based UTF-16
column. The CLI shows the surrounding source with a caret under the error. It
exits with status 1 for a source error or an explicit `unsupported` diagnostic,
2 for an invocation or I/O failure, and 0 on success. A source diagnostic leaves
the output directory untouched. Existing class files remain there, so use a
clean directory when checking a build. An I/O failure during writing can leave
partial output.

## Compile a library and its client

The
[calculator example](https://github.com/sargunv/jolt/tree/main/tools/compiler/demo)
defines a sealed expression interface and three record types in `Expr.java`. A
separate client evaluates expressions with a guarded pattern switch. Compile the
two parts independently to exercise binary symbol resolution.

```sh
mise run jolt compile -d out/lib tools/compiler/demo/Expr.java
mise run jolt compile --classpath out/lib -d out/app tools/compiler/demo/Client.java
mise exec -- java -Xverify:all -cp out/app:out/lib Client
```

The client prints `42` and `0`. The zero multiplier guard returns before
evaluating a null operand. On Windows use `"out/app;out/lib"` for the classpath.

## How a batch compiles

1. **Parse.** `jolt_compiler::compile` keeps the source and parse buffers alive
   for the batch. Large batches use up to eight workers for file reads and
   parsing. Diagnostics stay in input order within each phase. The compiler
   rejects parser diagnostics and recovered syntax. Names borrow their source
   spelling unless Unicode translation or Java's identifier comparison rules
   change it.
2. **Enter declarations.** Register every source type before resolving member
   types. Resolve imports and establish the superclass and interface graph for
   the batch before resolving fields and methods. This lets the first file refer
   to a member type inherited from the last. Source and binary symbols share the
   same member representation. `jolt_classpath` looks up platform types in the
   JDK runtime image or JMODs, then searches class directories and JARs in
   order. Workers share a loader that caches hits and misses. Each worker keeps
   local references to the binary classes it uses so repeated lookups need no
   lock. Create a fresh classpath after changing a dependency.
3. **Check declarations.** Resolve bounds, inheritance, overrides and
   declaration annotations. Type annotations on signatures carry a target and a
   path to the annotated part of the type, such as an array component or a
   wildcard bound. Evaluate constant fields across the batch so a client can
   inline a constant from a later file. Generate bridge methods where callers
   use a different erased descriptor from the implementation.
4. **Check bodies and generate instructions.** After declaration checks and
   constant evaluation, workers can read the complete set of source symbols. A
   top-level type and all its nested classes stay on one worker. Each worker
   tracks anonymous classes and enclosing-instance captures locally. A nested
   method may require an enclosing instance several levels up, so inner
   constructors are finalized after checking the entire nest. Workers return
   results in input order. Expression attribution determines types and emits
   symbolic JVM instructions. Local flow tracks definite assignment,
   reachability and pattern bindings. Argument fragments preserve evaluation
   order while overload resolution chooses conversions. Named transfers to an
   enclosing statement run intervening cleanup code. Generic signatures describe
   source types. Descriptors describe the types used at JVM linkage.
5. **Assemble.** `jolt_classfile` owns each constant pool and encodes modified
   UTF-8, including isolated surrogate code units. It resolves branch targets,
   propagates stack and local types through the control flow graph, and writes
   stack maps, exception tables and class metadata. The CLI starts writing only
   after every class has assembled successfully. Batches of at least 32 class
   files use up to four writers. Each creates files exclusively. If an output
   already exists, the workers finish before the CLI writes the batch in order.
   This serializes writes through aliases on case-insensitive filesystems.

## Coverage and limits

The oracle exercises packages, inheritance, overloaded calls, generics, arrays,
boxing, varargs, annotations, records, enums, lambdas, method references, member
and anonymous classes, labeled loops, switches, assertions, synchronized blocks
and exception handling.

A non-static member class constructor receives its immediate enclosing instance
as the first JVM argument. Class files retain the nesting chain, including
intermediate member types. Anonymous classes can also capture effectively final
locals. An enum with constant-specific class bodies is implicitly sealed. Each
body supplies a final anonymous subclass.

Assertions use the assertion status of the top-level type. The compiler
initializes a synthetic flag before user static initializers and skips both
expressions when assertions are disabled. For interface methods a synthetic
class holds the flag so it stays out of the public interface.

Calls to a default method through `Interface.super` name the direct
superinterface in the JVM instruction. A method inherited from an ancestor can
therefore run without dispatching back to the override. The compiler rejects a
qualifier that would bypass a more specific override.

Overload resolution considers functional arguments together. It uses lambda
arity, explicit parameter types, return expressions and the signatures of exact
method references to select a target before emitting code. A candidate check
cannot capture a local or evaluate a receiver. Some combinations of inexact
references and generic methods still lack a unique inferred target.

Checked exceptions flow through each try body and its resource cleanup. Catch
clauses consume matching exceptions in order. Rethrowing an effectively final
catch parameter preserves the set of exceptions that can reach that handler. An
abrupt exit from a finally block can supersede an earlier throw, return or jump.
Inference for generic throws clauses is incomplete when several functional
arguments constrain the same type variables.

Anonymous subclasses of inner classes, some combinations of enclosing generic
types and deeply nested declarations remain unsupported.

Generic records support implicit and compact constructors. Explicit canonical
constructors and annotated components are unsupported. Other gaps include module
declarations, annotation processing, type annotations inside method bodies, and
parts of generic inference, overload resolution and flow analysis.

Sealed types, type and record patterns, guards and switch exhaustiveness work
for common cases. Exhaustiveness is incomplete for nested record patterns and
generic sealed hierarchies. Constant labels after pattern labels are
unsupported. Very deep expressions can reach an explicit nesting limit. There is
no fallback compiler.

## Verification and measurement

`mise run compiler:oracle --suite local` runs the local differential suite. The
harness compiles the same sources with the pinned javac and with Jolt in
separate directories, verifies generated classes on the JVM, and compares class
metadata. It compares output bytes for local test programs, including clients
compiled against each compiler's output. Invalid inputs must fail at the
expected source location without writing classes.

`mise run compiler:oracle --suite all --count 512` includes pinned third-party
sources. The harness verifies imported classes without executing their
application code. A separate `mise run compiler:clients` suite runs local
clients against ten pinned third-party libraries built from source. Each
compiler builds the client against both versions of the library. All four
combinations must produce the same output as the javac-only build. The
[OpenJDK compiler test sweep](https://github.com/sargunv/jolt/blob/main/tools/compiler/langtools.md)
checks isolated compiler tests from the JDK 25 sources. It reports false
acceptances, false rejections, unsupported inputs, diagnostic locations,
verification failures and differences in the generated APIs separately.

`mise run compiler:bench --library slf4j` times clean builds of the SLF4J API.
It reports fresh CLI processes and warmed API calls for both compilers. The
[compiler harness guide](https://github.com/sargunv/jolt/tree/main/tools/compiler)
describes the measurements, the Spring sweep and how to reproduce failures.
