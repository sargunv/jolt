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

Each diagnostic gives the file, one-based line and one-based UTF-16 column. The
CLI shows the surrounding source with a caret. It exits with status 1 for a
source error or an explicit `unsupported` diagnostic, 2 for an invocation or I/O
failure, and 0 on success. Warnings alone do not fail a build.

Use a clean output directory. An error during parsing or declaration entry
prevents all output. A later error can leave class files for completed top-level
types, even for an earlier type in the same file. The compiler keeps existing
files for types it does not generate. An I/O failure can also leave partial
output.

`--draw-diagnostics` renders supported errors and warnings with javac keys,
arguments and source positions. Unmapped errors retain their Jolt messages. The
report includes up to 100 errors and 100 warnings, deferred notes about
unchecked operations and deprecated APIs, and counts of suppressed messages.
Jolt reads deprecation metadata from source and binary declarations. It warns
about uses of APIs marked for removal, Javadoc `@deprecated` tags without a
matching annotation and redundant `strictfp` modifiers. It checks deprecated
overrides and unchecked results after source annotations are available. A
fixed-arity call to a varargs method can produce a warning when its last
argument can also stand for a single element of the array. The platform loader
identifies classes from `jdk.unsupported` by their defining module. Uses of
these internal APIs can produce mandatory warnings even on an import. Jolt
recognizes declaration-scoped `@SuppressWarnings`. After an unresolved name, the
compiler can still check independent operands in a binary expression and both
arms of a conditional. Short-circuit expressions keep the pattern bindings in
scope on each path. Independent field and local initializers can report separate
errors. A failed conversion points to the expression's preferred position, such
as the opening parenthesis of a method call. For casts the position belongs to
the operand. The diagnostic printer uses declaration metadata to distinguish
nested classes from identifiers containing `$`. It numbers wildcard captures by
first use across the types in a diagnostic, including the signatures of
competing overloads. A lambda return adds the enclosing return constraint to the
conversion error. An access error identifies the declaration and its owner. An
inaccessible varargs element type is checked after overload selection, so a less
specific accessible overload cannot replace the selected call. For a deferred
argument, the raw diagnostic can refer to the expression by its UTF-16 column,
with a line number if the argument starts on another line. Warning coverage and
recovery after errors are incomplete, especially during generic inference.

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

## Compile package annotations

Declare annotations on the package in `package-info.java`. The file's imports
apply to those annotations. For example, compile the following file alongside
`Main.java` to mark package `demo` as deprecated.

```java
@Deprecated
package demo;
```

An annotated package declaration produces a synthetic interface in
`demo/package-info.class`. Only annotations with class or runtime retention
appear on the interface. An annotation with source retention alone still causes
the compiler to write the file. An unannotated package produces no descriptor.

## Compile a named module

Include one `module-info.java` alongside the sources in their named packages.
For example, add this file to the `demo.Main` example.

```java
module example {
  exports demo;
}
```

```sh
mise run jolt compile -d out/module module-info.java Main.java
mise exec -- java -Xverify:all --module-path out/module -m example/demo.Main Java
```

To call this program from another module, save the following files as
`client/module-info.java` and `client/Run.java`.

```java
module client {
  requires example;
}
```

```java
package app;

import module example;

public class Run {
  public static void main(String[] args) {
    Main.main(args);
  }
}
```

```sh
mise run jolt compile -p out/module -d out/client client/module-info.java client/Run.java
mise exec -- java -Xverify:all -p out/module:out/client -m client/app.Run Java
```

Use `--module-path` or `-p` for modular JARs, exploded modules and directories
containing modules. On Windows the last command uses `"out/module;out/client"`.
An ordinary JAR on this path becomes an automatic module. Its name comes from
`Automatic-Module-Name` in its manifest or from its filename. A named module
cannot use libraries on the ordinary classpath. A build without a module
declaration uses the classpath and ignores application modules for type lookup.
In this unnamed module, Jolt checks the JDK's default exports. For example,
`java.util` is available and a source declaration cannot add a class to it. The
JDK's `jdk.internal.misc` classes are hidden. A library on the classpath can
still declare its own classes in that package.

Jolt reads platform modules from the JDK image or JMODs. A named module reads
`java.base`, its direct requirements and their transitive requirements. Reading
one automatic module also makes the other automatic modules readable. Each
visible package must have a single owner. Jolt keeps other dependencies
available to resolve inherited members. For example, if a public subclass
inherits a method from a hidden superclass, the JVM instruction refers to the
accessible subclass.

An explicit `import module` makes exported types available by simple name.
Ordinary on-demand imports take precedence. Compact source files implicitly
import `java.base`. In a compact source file, top-level type declarations become
members of the implicit class, including declarations before the first method.

Jolt emits `requires`, `exports`, `opens`, `uses` and `provides` directives. The
JVM uses the order of providers in a `provides` directive during service
discovery. An annotation on a module uses the imports in `module-info.java`. The
generated descriptor retains annotations with class or runtime retention.
Compile one source module at a time, starting with its dependencies. Jolt does
not support `--module-source-path`, `--add-modules` or overrides of module
readability and exports.

## How a batch compiles

1. **Parse.** `jolt_compiler::compile` keeps the source and parse buffers alive
   for the batch. Large batches use up to eight workers for file reads and
   parsing. Parsing workers split the inputs by source size and build line
   indexes alongside the syntax trees. The compiler collects parser diagnostics
   from all inputs in order before deciding whether to enter declarations. Names
   borrow their source spelling unless Unicode translation or Java's identifier
   comparison rules change it. The compiler asks the shared parser to retain
   declaration modifiers for symbol entry. During the lexical walk it reports
   repeated modifiers, checks parameter and record component modifiers, and
   rejects instance fields and instance initializers in records.
2. **Enter declarations.** Register every source type before resolving member
   types. Resolve imports and establish the superclass and interface graph for
   the batch before resolving fields and methods. This lets the first file refer
   to a member type inherited from the last. In a large batch, workers resolve
   field and method signatures in parallel. Each worker handles whole top-level
   types with their nested declarations so inner constructors can use the
   enclosing instance depth. Type and member entry select the permitted flags
   from the declaration kind and its owner. For example, a type declared in an
   interface gains `public static` before conflict checks. A field declared in
   an interface gains `public static final` after those checks. Entry reports
   each invalid field declarator at its name and keeps the permitted flags so
   attribution can check the body and issue deferred warnings. For a method,
   member entry checks type parameters, formal parameters, return type, receiver
   and thrown types in that order. A per-class index checks erased parameter
   lists and generic signatures with type variables renamed by position. This
   also detects generic constructors whose bounds have different orders and
   different first erasures. A method with a varargs or erasure clash stays
   visible to overload resolution. Later declarations still compare against the
   first method. An inaccessible type parameter still hides a class with the
   same name. After reporting the error, member entry can use `Object` as a
   temporary erasure to check the remaining declarations. The compiler merges
   the results in source order before checking bounds or resolving
   meta-annotations. A cycle in the source hierarchy breaks the invalid
   inheritance edges so the compiler can continue checking independent types.
   Source and binary symbols share the same member representation.
   `jolt_classpath` looks up platform types in the JDK runtime image or JMODs,
   then searches class directories and JARs in order. Workers share a loader
   that caches hits and misses. Each worker keeps local references to the binary
   classes it uses so repeated lookups need no lock. A breadth-first search for
   inherited members can borrow up to 16 names from these declarations on the
   stack. A cache miss or a larger hierarchy moves the pending names to a
   growable queue and preserves the set of visited types. Once headers are
   complete, this walk can rule out an inherited member type. If it finds the
   name, the compiler checks hiding, access and ambiguity along each inheritance
   path. Create a fresh classpath after changing a dependency.
3. **Check declarations.** Workers use the completed signatures to check
   inherited methods and overrides in parallel. Migration overrides can erase
   the entire inherited parameter list after substituting the receiver's type
   arguments. Each declaration retains its attribution errors until its
   top-level type reaches the compiler queue. The compiler resolves declaration
   annotations after evaluating constant fields. It groups repeated uses by
   annotation type, checks the container and reports duplicate and missing
   element values. It checks initializer annotations when the enclosing class
   reaches attribution. Constant folding and field reads use the same declarator
   positions for self-references and forward references. A simple assignment can
   write a later field. Updates and compound assignments read it, even when the
   field name is parenthesized. A failed constant-folding attempt cannot publish
   errors from an annotated cast ahead of that class. Bridges and the class
   writer share the resulting metadata. Type annotations on signatures carry a
   target and a path to the annotated part of the type, such as an array
   component or a wildcard bound. The compiler records annotations on the
   superclass and interfaces before those on type parameters and bounds. For a
   method, it visits the return type, type parameters, bounds and throws clause
   first. It then collects type annotations from declaration modifiers on the
   method, receiver and parameters. Annotations inside the receiver and
   parameter types come last. Evaluate constant fields across the batch so a
   client can inline a constant from a later file. Generate bridge methods where
   callers use a different erased descriptor from the implementation. A bridge
   can cast arguments and results. For example, a superclass method can return
   `Object` after erasure while its interface requires `String`. The compiler
   walks each superclass and its interfaces, then the direct interfaces, in
   javac's bridge order. The first matching contract supplies the checked
   exceptions. A bridge that calls a superclass implementation qualifies it
   through the direct superclass, except for methods of `Object`. Bridges copy
   method, parameter and type annotations from source implementations in the
   batch. Annotations on a bridge target in a binary dependency or a separate
   group of local classes may be missing.
4. **Check bodies and generate instructions.** After declaration checks and
   constant evaluation, workers can read the complete set of source symbols. A
   top-level type and all its nested classes stay on one worker. The compiler
   divides these groups into contiguous ranges by token count. This keeps large
   comments from skewing the division of work. Each worker tracks local classes,
   anonymous classes and enclosing-instance captures. A nested method may
   require an enclosing instance several levels up, so inner constructors are
   finalized after checking the entire nest. Workers return results in input
   order. Expression attribution determines types and emits symbolic JVM
   instructions. Local flow tracks definite assignment, reachability and pattern
   bindings. A constant condition can rule out one edge for assignment analysis
   and bytecode generation. Both branches of an `if` still undergo type
   checking. A loop records writes that depend on a variable being unassigned
   when the loop starts. The compiler checks these writes against the paths that
   can start another iteration. Captures, resource expressions and guards keep
   the identity of the original local through synthetic parameters and fields.
   Once all writes are known, `CaptureAnalyzer` checks each source use. A
   synthetic constructor argument does not count as a read. For a type that
   completes attribution, Flow checks reachability and missing returns, then
   definite assignment, checked exceptions and captures. After an unreachable
   statement, the compiler resumes checking the following statements. This
   recovery path cannot establish normal completion of a method. Pending Flow
   errors reserve neither a source position nor a place in the error limit until
   attribution succeeds. Argument fragments preserve evaluation order while
   overload resolution chooses conversions. Each fragment retains its source
   argument. Boxing and unboxing calls take the start of that operand as their
   line position. A qualifier's null check uses the position of the expression
   tree, which may point to a dot or opening parenthesis on a different line. A
   folded primitive retains its value until the target type determines which
   constant to load. For a boxed update such as `values[i++] += n`, lowering
   evaluates the array and index from left to right, saving unstable operands in
   temporaries. It can then repeat the address for the read and the write
   without repeating the increment. A postfix update saves the old wrapper so
   the expression returns the original object. Constant locals retain their
   lexical bindings without consuming JVM slots. Named transfers to an enclosing
   statement run intervening cleanup code. Generic signatures describe source
   types. Descriptors describe the types used at JVM linkage.
5. **Generate method code.** The compiler records references from static
   constant initializers in declaration order and from conditions removed by
   lowering in reverse translation order. Other folded expressions contribute
   their references when the method loads the value. In `Child.TAG.trim()`,
   folding the inherited constant `TAG` still records `Child` in the constant
   pool. A value qualifier such as `make().TAG` must execute `make()` even for a
   static field. `jolt_classfile` propagates stack and local types through each
   method, resolves branch targets and encodes the instructions. A pending
   branch to a second jump can target the second jump's destination directly.
   The writer processes forward targets in reverse instruction order so it
   visits each branch once. It preserves the points where javac fixes an offset,
   including the start of an empty switch case, local range ends and protected
   region boundaries. Generation saves the first free JVM slot at each block,
   loop and handler. Leaving a scope frees its slots, including temporaries. The
   largest allocation determines `max_locals` even when a declaration has no
   store. The exceptional copy of a `finally` block starts a fresh segment above
   previously allocated slots. A reference load pushes the declared local type
   even when the most recent store had a more specific type. A stack map keeps a
   value only if the defining store and the branch target belong to the same
   lifetime of that slot. Local type annotations use those same boundaries. The
   loop variable of an enhanced `for` ends before the step and back edge. A
   `continue` targets the update step even if that step is empty. When a jump
   goes through the loop's final branch, the assembler retains the original
   label until it knows which branches are live. A pending live jump fixes the
   bytecode offset where the chain resolves.

   When branches meet, identical reference types on the stack retain their type,
   even if the expression has a wider assignment target. For different reference
   types in the two arms of a conditional, the stack map can use the erasure of
   their least upper bound. For example, choosing between an `ArrayList` and a
   `LinkedList` can leave `AbstractList` on the stack even when the result goes
   into a `List`. A return through resource cleanup saves the value in a
   temporary with the declared return type. A comparison can branch directly or
   produce a boolean value. The constant pool assigns an index on first
   reference, then processes that entry's dependencies in FIFO order. Equal
   strings share one entry in modified UTF-8, including isolated UTF-16
   surrogates.
6. **Write class files.** The writer enters class headers, fields, methods and
   attributes after instruction references. It writes compressed stack maps and
   line numbers with the corresponding method. Generation order and declaration
   order can differ. For example, the implicit canonical constructor of a record
   generates code first, while source constructors precede it in the class file.
   Ordinary lambda methods share a counter per source method name, including
   overloads. Once attribution determines which method references need adapters,
   Jolt assigns ordinary lambda names in source order. Call sites refer to
   implementation handles by index until those names are available. Jolt orders
   the implementation methods by source end position, with an inner lambda first
   when it shares an end with its parent. It writes that sequence in reverse,
   then writes the static initializer. Constructors that run the same field
   initializer share its lambda method.
7. **Publish results.** The in-memory `Compilation` holds both class files and
   diagnostics. Workers can assemble classes ahead of the compiler queue. When
   there are diagnostics, Jolt follows javac's `BY_TODO` policy to decide which
   results to publish. Imports, supertypes, explicit permits and member
   signatures can bring another top-level type forward in the queue. Attribution
   visits a source superclass before its subclass. An error prevents publication
   of the failing type, its nest and all later types. Attribution can still
   report errors for those later types. The CLI writes the selected files.
   Batches of at least 32 class files use up to four writers. Each creates files
   exclusively. If an output already exists, the workers finish before the CLI
   writes the batch in order. This serializes writes through aliases on
   case-insensitive filesystems.

## Coverage and limits

The oracle exercises packages, inheritance, overloaded calls, generics, arrays,
boxing, varargs, annotations, records, enums, lambdas, method references, member
classes, local types, anonymous classes, labeled loops, switches, assertions,
synchronized blocks and exception handling.

A non-static member class constructor receives its immediate enclosing instance
as the first JVM argument. Class files retain the nesting chain, including
intermediate member types. A local type's simple name is visible from its
declaration to the end of its block. Local and anonymous classes can capture
effectively final variables from enclosing methods. The JVM receives captured
values as extra constructor arguments. Immediately before `super()`, a
constructor stores the captures. If it takes an enclosing instance, it also
checks that instance for null and stores it if needed. A delegating constructor
forwards the arguments instead. Class files record the enclosing method or
constructor for reflection. The `MethodParameters` attribute of an anonymous
constructor omits `final` on parameters it forwards to the superclass
constructor.

An anonymous class can declare member types. When multiple constructors run the
same field initializer, they allocate the same anonymous class and evaluate its
arguments and captures independently. Field initializer line numbers use the
name of each static field and the declaration start for instance fields. A
generated constructor for an inner class or one with captured locals can use the
class position again for its implicit return. Jolt holds the writers for local
and anonymous classes until it has lowered the whole nest. This keeps sibling
declarations available when encoding `InnerClasses` and lets the compiler assign
return positions after it knows about synthetic fields and bound method
references. In the absence of a field initializer, an instance initializer block
can inherit the position of a method reference's receiver from javac's shared
`TreeMaker`.

A constructor reference such as `Local::new` captures the values the local class
needs when the reference is created. The JVM passes bound values to a method
handle first. The local constructor expects its captured variables after its
explicit arguments. A generated method puts those arguments in constructor order
and packs any variable arguments into an array.

Receiver resolution follows lexical owners. A static boundary can make a
declaration unavailable even when lookup finds it. Overload resolution selects
the method before this check, so a less specific static overload cannot hide an
illegal instance call. A local class declared before `super()` can refer to the
surrounding class by name, but cannot capture its uninitialized receiver. The
synthetic enclosing-instance chain skips that receiver.

A Java 25 constructor can check arguments, declare locals and assign fields of
its own class before calling the superclass constructor. An instance field
assigned this way must have no initializer. A simple assignment such as
`this.x = 1` checks the declaration of `x`. A compound assignment such as
`this.x += 1` requires a read of the uninitialized receiver, so javac reports
the error at `this`. Jolt follows delegating constructors in declaration order.
When a chain revisits a constructor, the diagnostic points to the first `this`
call that targets that constructor. Each call participates in at most one
traversal.

An enum with constant-specific class bodies is implicitly sealed. Each body
supplies a final anonymous subclass. The class initializer calls a private
factory to build the array of constants. `values()` clones the array. Each enum
constructor receives the constant name and ordinal before its source parameters.
The descriptor includes those two synthetic arguments and the generic signature
omits them.

Assertions use the assertion status of the top-level type. The compiler
initializes a synthetic flag before user static initializers and skips both
expressions when assertions are disabled. For interface methods a synthetic
class in the top-level nest holds the flag so it stays out of the public
interface. This class can also hold enum switch tables.

Method resolution keeps the declaration for substitution and access checks.
Generation selects the binary qualifier and invocation opcode separately. For
example, a call through a subinterface can name that interface even if its
parent declares the method. When interface lookup finds no applicable
declaration, javac searches the public methods of `Object`. Each successful
fallback creates a distinct symbol. The constant pool preserves the identity of
each lookup, including when a `finally` block emits several copies of one call.
An intersection bound has a superclass, so a call to `Object.equals` through
`T extends I & J` can use `invokevirtual` even when `I` is an interface.

An enhanced `for` loop calls `iterator()` on the erased sequence type and uses
its return descriptor. An array loop saves the array and its length before the
first iteration. The synthetic loop takes its line number from the start of the
translated sequence expression. A cast inserted during erasure can move this
position to the opening parenthesis of a method call.

A call to `super.method()` generally names the direct superclass in its
`invokespecial` instruction. Methods declared by `Object` keep that owner on
class receivers. A superclass implementation takes precedence over an interface
default, even when an ancestor declares the implementation. Calls to a default
method through `Interface.super` name the direct superinterface in the JVM
instruction. A method inherited from an ancestor can therefore run without
dispatching back to the override. The compiler rejects a qualifier that would
bypass a more specific override. A nested class calls `Outer.super.method()`
through a synthetic static helper on `Outer`. This lets the JVM dispatch
directly to the superclass implementation. The same mechanism gives nested code
access to protected members inherited by `Outer` from a different package. The
compiler numbers helpers across the top-level nest. The final two digits of the
name encode the operation, including whether it uses a qualified `super`.
Generation visits these helpers first in reverse order. The class file lists
them in entry order after the source methods and bridges.

For an overloaded constructor call with `<>`, the compiler checks applicability
with the class type variables and the constructor's own type variables open. The
target of the assignment constrains the selected call. An explicit type such as
`new Box<Integer>(1)` fixes the class argument during overload resolution and
can select a different constructor. The same distinction applies to `Box::new`
and `Box<Integer>::new`.

Overload resolution tries strict invocation, loose invocation and variable arity
in order. It stops at the first phase with applicable methods. The receiver
determines the member type. For example, a raw receiver erases an instance
method's type parameters, so explicit type arguments on the call have no effect.
For a generic member, the resolver checks the explicit type arguments against
the bounds, checks the call against the substituted parameters and compares the
original declarations for specificity.

A nested constructor with inferred type arguments can share constraints with its
enclosing invocation. For example, given `<T> T get(Box<T> b, T fallback)`, the
string in `get(new Empty<>(), "a")` supplies a lower bound on `T`. If `Empty<K>`
implements `Box<K>`, that bound also applies to `K`. Arguments of the
constructor can add other lower bounds. In `get(new Empty<>(), null)` neither
argument supplies a lower bound. An enclosing overload can then supply the
target. The compiler checks the projected declaration bounds before using that
target. A class implementing `Box<Object>` fixes the argument to `Object`
regardless of the class's own type parameters.

Each rejected candidate retains the reason from its last attempted check,
including the index of a failed argument conversion. A variable-arity check
tests the available fixed arguments before reporting a missing argument. If
every candidate fails, the resolver removes overridden declarations. The
diagnostic lists the remaining signatures and explains why each failed. A lambda
return error can appear inside the reason for rejecting a method or, when
inference defers the check, as a failure of the enclosing call's type
constraint.

Within each declaring class, overload resolution visits candidates in reverse
declaration order. A method more specific than every competing method becomes
the unique choice. Otherwise the resolver keeps incomparable candidates and
reports the first conflicting pair with their original signatures and owners.
The comparison budget is 65,536 pairs per selection. A speculative lookup
returns the ambiguity to its caller. During attribution the compiler records the
error and can use the first reported declaration to check the arguments. This
lets a single call produce both an ambiguity and a conversion error.

Overload resolution considers functional arguments together. It uses lambda
arity, explicit parameter types, return expressions and the signatures of exact
method references to select a target before emitting code. A candidate check
cannot capture a local or evaluate a receiver. When one lambda returns another,
the overload check compares the inner function types as well. A bound on nested
checks limits the work spent trying overloads. The interface declaration must be
functional even if two different abstract method signatures would coincide for
the chosen type arguments. Each component of the grounded target must satisfy
its declared bounds. An unchecked conversion from a raw type cannot establish
that relationship. Array constructor references allocate the requested length
when called. A bound method reference evaluates its receiver once. The compiler
omits the null check for a direct `this`, a new instance or a constant string. A
reference to an enclosing instance can still need the check after lowering to a
field read. A method reference can link directly to a JVM method handle. When it
needs an adapter, for example to pack varargs or allocate an array, the
generated body performs the argument and result conversions required by the
functional interface. A void target discards a returned value. A reference to a
method inherited through a secondary bound can require a receiver cast. Adapter
selection compares the erased receiver and parameter types. A qualified `super`
reference in a constructor prologue can capture the enclosing instance from a
constructor parameter before the field is initialized.

When a single functional argument determines a method's result variable, its
inferred result contributes to both the lambda implementation signature and the
instantiated descriptor passed to the JVM. For example, mapping `String::length`
over a stream of strings can supply `Integer` as the result type. A fixed target
such as `Stream<Number>` constrains that choice. If a later functional argument
takes the earlier result as input, the compiler can use the inferred type when
checking that argument. For example, a supplier of `StringBuilder` allows a
following consumer to call `reverse()`. A method with `throws E` can also infer
`E` from a supplier's result. For example, `orElseThrow(IOException::new)`
instantiates the supplier with `IOException`. A supplier that only returns
`null` supplies no lower bound. An open throws variable with only the standard
exception bounds defaults to `RuntimeException` under JLS §18.4.

For an implicitly typed lambda, the compiler must determine the parameter types
before it can check the body. Consider this declaration and call.

```java
static <T> Supplier<T> pick(Function<T, Supplier<T>> fn) {
    return fn.apply(null);
}

void test(Supplier<String> src) {
    var a = pick(x -> src);                  // error
    var b = pick((String x) -> src);         // OK
    Supplier<String> c = pick(x -> src);     // OK
}
```

The first call has no constraint on the input, so `T` resolves to `Object`. The
return must then be a `Supplier<Object>`. The second call fixes `T` with the
written parameter type. The third fixes it with the assignment target. Direct
bounds such as `U extends T` can make two variables depend on each other. A
sibling lambda can supply a result bound if its own parameters can be resolved
independently. When a block returns both a value of known type and a nested
generic invocation, the known return can constrain the invocation in either
source order.

For a constructor reference such as `TreeMap::new` with a result bound of
`Map<K, V>`, another argument can determine `V`. The compiler keeps that
variable open until it incorporates the other argument's constraints.
Substitution of dependent arguments has a budget of 4,096 bytes of type
signatures per pass. When several arguments constrain the same result variable,
a functional result supplies a lower bound. For example, given
`<T> T choose(Supplier<T> s, T fallback)`, the call
`Object value = choose(String::new, 2);` supplies `String` and `Integer` as
lower bounds. An argument already typed as `Supplier<String>` fixes `T` to
`String` and makes the same integer fallback invalid. Inference remains
incomplete for implicitly typed inputs that depend on other arguments, spread
varargs and nested expressions whose types still depend on the target.

An intersection such as `(Runnable & Serializable)` combines the abstract
methods and defaults of all its bounds. The compiler checks the combined
contract and uses the interface that declares the functional method as the
erased factory result. It asks `LambdaMetafactory.altMetafactory` for additional
interfaces and bridge methods. When several inherited methods tie, the interface
traversal visits the rightmost superinterface first. This affects the order of
bridge signatures. A cast checks the other bounds in order and leaves the first
bound on the stack. For a primitive operand, the compiler checks the bounds
against the boxed class. A type annotation can mark a bytecode offset even when
the cast needs no instruction.

For serializable lambdas, the method name includes a hash of the enclosing
signature, descriptor owner, variable being initialized and ordered captures.
The hash includes generic signatures for the enclosing method and captured
variables. The generated method descriptor uses their erasures. The generated
`$deserializeLambda$` method switches on the implementation method name. Within
each group it checks the invocation kind, functional interface and its erased
method name and signature, then the implementation class and signature. A method
inherited from `Object` through an interface can use an interface handle at the
call site and `Object` in the serialized form. The first matching site restores
its arguments and calls its factory. The compiler reports a conflict with a
user-defined deserialization method as unsupported. The tests cover round trips
within a single build. Avoid using serialized lambdas as a persistent data
format.

A `MethodSearch` keeps the ordered declarations for a call. Deferred arguments,
overload selection and diagnostics use that order. Each worker decodes a generic
method signature into a symbolic `MethodType` on first use. The parameter types,
result, variable bounds and thrown types can be shared by declarations with
identical signatures. The declaring class and the receiver's projection onto
that class belong to the member lookup.

The signature reader leaves a formal like `T` symbolic. A source type parameter
is identified by its compilation unit and declaration node. The name is used to
resolve a reference and to write a classfile signature. Once resolved, the
declaration supplies the bounds even if a nearer declaration has the same name.
Wildcard captures have their own identities. Generic functional descriptors use
parameter positions to compare declarations that differ only in spelling.

Each attempt to instantiate a candidate has its own `InferenceContext`. Receiver
substitutions and explicit arguments enter that context. For an inherited member
of `Outer<T>.Inner`, the declaring type includes the enclosing instance's
argument for `T`, even when `Inner` declares no type parameters. A method type
parameter shadows a class parameter in the method signature. For example, in
`class Box<T> { <T> Box(T value) {} }` the argument to `new Box<>("s")`
constrains only the constructor's `T`. Without a target type the class argument
defaults to `Object`.

Argument and target types supply equality, lower and upper bounds. For example,
when a method returns `T[]`, assignment to `Number[]` constrains `T` from above.
An `Integer` argument can still fix `T` to `Integer`. In contrast, assigning
`List<T>` to `List<Number>` requires equality. A variable-arity call contributes
one constraint per supplied trailing argument. An empty tail contributes none.

A queue propagates lower bounds along direct dependencies and projects known
types onto parameterized bounds. For `C extends List<D>`, a value of type
`ArrayList<String>` fixes `D` to `String`. A changed binding schedules its
declaration again. Each incorporation pass allows 65,536 visits to declared
bounds and 4,096 bytes of projected substitutions in signature form. For a
candidate with several functional operands, the compiler uses one provisional
context to compute their descriptor results before substituting defaults. A
default for one operand cannot determine another operand's result. Checking the
completed argument list starts a fresh attempt.

A deferred operand can refer to an unsolved variable of the enclosing call.
`MethodSearch` assigns each candidate a scope. The scope and the formal's
position identify that variable across provisional targets and the completed
argument list. Only the corresponding candidate can substitute a solution for
it. Simultaneous substitution preserves variables belonging to other calls. The
scope carries no bounds or speculative solution. Bindings inside a decoded
signature still use the declaration's names.

For a generic call with one declaration, inferred type arguments and several
operands, a nested expression can need its target before an argument to its
right supplies a bound. `PartialInvocation` collects constraints before emitting
any argument. For example, in `show(relay(null), i)` with formal `T... items`
and an `Integer i`, the null argument supplies no lower bound. The second
argument lets the compiler instantiate the array as `Integer[]`. An
`ArgumentPlan` supplies provisional targets while the compiler evaluates the
arguments from left to right.

Nested calls contribute bounds through their result types. Equality between type
arguments transfers both lower and upper bounds. A subtype constraint transfers
bounds in one direction. For a nested diamond, the compiler treats the class and
constructor parameters as variables of a method returning the parameterized
class. Repeated links between the same variables count once. Each speculative
traversal allows 256 dependent operands and a budget of 65,536 signature bytes
for substitutions and propagated bounds.

The compiler still uses the preceding argument types when it cannot build a
plan. This includes overloaded outer calls, constructor calls at the root,
ambiguous fixed versus variable arity, and exhausted speculation budgets. Some
nested calls cannot supply a partial result, including diamonds where a
constructor parameter shadows a class type parameter. The compiler cannot yet
suspend arbitrary operands and resume them as their dependencies resolve.

Capture conversion keeps separate upper and lower bounds for wildcard arguments.
In an array component, matching `Rule<? super Number>` against `Rule<? super T>`
constrains `T` to be a subtype of `Number`. The compiler discards fresh captures
after each nest. For a common type of several arguments, it finds the minimal
shared supertypes and retains their intersection. It preserves identical type
arguments and computes upper wildcard bounds for differing arguments. Recursive
parameterizations can feed the same pair of arguments back through an interface
such as `Comparable<T>`. The compiler widens to `?` after two levels of nested
projections or sixteen branches in one join. Conditional expressions in an
assignment or invocation context can pass the target type to both branches. A
generic call returning a boxed number can then keep a null result without an
implicit unboxing step.

A wildcard stands for one unknown type at each use of a receiver. For
`Box<T extends Number>`, both `Box<?>` and `Box<? super Integer>` give `T` an
upper bound of `Number`. If the lower bound is also `Number`, the compiler
substitutes `Number` directly. It captures the arguments of an enclosing
instance before those of its member class.

An inferred local, enhanced `for` variable or record component binding uses
upward projection (JLS §4.10.5). For example, reading a field of type `T` from
`Box<?>` into a `var` gives the local type `Number`. A field of type `List<T>`
gives `List<? extends Number>`. Each use of that list captures its wildcard
separately, so `list.set(0, list.get(0))` fails type checking. Projection
reverses direction inside a `? super` bound. When a recursive bound revisits a
capture, the upward projection uses `Object` and the downward projection is
undefined. The compiler limits each projection to 64 levels and 65,536 visits,
including the search for captured variables.

For `<T> T choose(T a, T b)`, assigning the result to an interface type gives
`T` an upper bound. The arguments can imply a more precise type. If both extend
the same base class and implement the interface, the inferred intersection can
erase to the base class. A value read from a generic field can therefore need a
cast to the base class before the call. Supplying the interface as an explicit
type argument fixes `T` to that interface instead. For a declaration such as
`<T, S extends T>`, each lower bound on `S` also constrains `T`. The compiler
processes these dependencies from leaves to roots, joining bounds once per edge.

The type used for overload selection can differ from the type a JVM instruction
leaves on the stack. For `List<String> xs`, the source type of `xs.get(0)` is
`String` and the JVM descriptor returns `Object`. The compiler retains both
until the use is known. Assigning the result to `Object` needs no cast.
Assigning it to `CharSequence` checks for `CharSequence`. Calling `.length()` on
it checks for `String`. This distinction is observable when a raw reference has
allowed a different object into the list. An invocation uses the instantiated
parameter types for its argument conversions. A primitive destination first
checks the wrapper required for unboxing.

A type variable erases to its first bound. For `T extends Object & Runnable`,
passing a value of type `T` to a method expecting `Runnable` requires a
`checkcast`. A `yield` first converts its operand to the expression's own
erasure, then to the switch result type. Either step can require a cast. An
explicit cast from `String[]` to `Object[]` also emits a check, even though
ordinary assignment permits that conversion without an instruction.

A result target can also constrain a generic call through a supertype. For
example, assigning a call returning `ArrayList<T>` to a `List<String>` projects
the return type onto `List<T>` to infer `T`. A nested call can receive its
target from an enclosing invocation. The compiler evaluates a qualified receiver
once before the arguments. An unchecked conversion during invocation can erase
the result type, including when the conversion occurs in a lambda result.

For nested unqualified calls such as `f(x, g(y, h(z)))`, the compiler evaluates
the leading arguments in order and passes a target type down to the last
argument. It then selects overloads from the innermost call out. The pending
calls live in a vector. Each substitution can duplicate a type argument, so the
compiler bounds the expanded type at each step to 4,096 nodes and 64 levels of
generic nesting.

A chain of calls such as `f(() -> f(() -> g()))` can also nest method bodies.
From the ninth lambda onward, the compiler can queue the final zero-argument
lambda of an unqualified call and emit its body after its parent. This requires
a known or inferred result, no captured locals, and enough information to
determine the receiver and checked exceptions. Other bodies use recursive
lowering. Both paths limit lambda nesting to 32.

Flow keeps each potential throw site until it reaches a handler or escapes the
method, initializer or lambda. It visits all resource initializers before the
implicit closes, then visits the try body. The distinct thrown types determine
which catches are reachable and which types an effectively final catch parameter
can rethrow. For each distinct type, Flow charges one unit per previously
retained type and per handler against a limit of 65,536 units per try. Repeated
sites share the result of the handler lookup.

Catch diagnostics arise during the scan. Uncaught exceptions are reported when
the enclosing body finishes. A lambda has its own pending exits, so its errors
can precede those from earlier calls in the enclosing method. A normally
completing `finally` contributes its own pending exits before those of the try
and catches. An abrupt finalizer discards the earlier exits.

Flow holds an exit's assignment facts until it knows which finalizers complete.
Generation records the scopes each exit crosses. Lower drops a try with no
catches and an empty finalizer, retaining any resource cleanup. A `finally`
block is checked once, so each lambda or local class in it has a single
identity. Generation copies the block at each exit, relocating its labels, local
slots and source positions. An abrupt finalizer discards the rest of that exit.
A catch range excludes its own finalizer. A synchronized block protects the
monitor release itself. The exceptional path starts with the locals from entry
to the try, even when the exception table drops a zero-length range.

Each resource protects the declarations to its right and closes in reverse
order. If the body throws, a failure during close becomes a suppressed exception
on the original throwable. A failure on normal exit propagates to the enclosing
scope. A resource declaration can bring the number of active cleanup scopes to
256. This bounds the number of enclosing regions that scan its instructions.
Each region limits the copied code to 65,535 instructions and the copied labels,
line entries, frame hints and catch entries to 4,194,304 in total. The writer
enforces the JVM's 65,535-byte method limit.

A switch used as a condition keeps separate branches for true and false yields,
each with its own assignment facts. A switch expression inside a larger
expression may need to preserve operands while entering an exception handler.
For example, in a constructor call those operands can include an uninitialized
object and the arguments already evaluated. Gen saves the operands from the top
down, then reserves the result slot. String hash dispatch and pattern selector
setup execute outside that scope. A yield converts and stores its value before
cleanup. Each exit that survives cleanup reloads the operands in reverse order
and then loads the result. A conditional switch reserves the slot but branches
on the value directly.

Only methods with these saves need a preliminary frame pass. It finds the
operand kinds after the compiler assembles all argument fragments. The compiler
assigns slots in bytecode order alongside the catch-all temporaries and expands
the saves and restores into ordinary instructions. Branch sizing and the final
stack maps use those instructions. For a standalone switch, the compiler retains
immediate values until the yields determine the result type. It converts each
constant before loading it at its yield site.

A multi-catch variable retains the interfaces shared by all alternatives along
with their common superclass.

A checked exception thrown by a lambda or exact method reference can constrain
the parameter of another functional argument. For example, a task that throws
`IOException` can fix the input of a following handler to `IOException`. An
exact reference supplies its throws clause in either argument order. When the
handler comes first and the task is a lambda, the handler's descriptor can be
fixed before the compiler analyzes the task body. This can change the classfile.

When several inherited methods supply one functional descriptor, the compiler
intersects their declared throws clauses. It checks the synthetic implementation
against each substituted method after choosing the target. An override that
requires an unchecked conversion can produce notes at that point.

Records support implicit, compact and explicit canonical constructors. Other
constructors must delegate. A component type can refer to a nested type declared
in the record body or inherited from an interface. This scope excludes the
record's type parameter bounds and `implements` clause. A component's
declaration annotations propagate to generated fields, accessors and constructor
parameters according to their targets. Explicit members carry their own
annotations.

Type annotations in method bodies can describe casts, `instanceof` tests, object
and array creation, explicit method type arguments, catch parameters, local
variables, resources and method references. The compiler collects annotations on
expressions first, then those on variables in declaration order. A cast inserted
after erasure shares the invocation's source position, so annotations on its
type arguments follow the cast when one is needed. Assembly resolves instruction
offsets, handler indices and local variable ranges after laying out the code.
For an explicit constructor type argument in an anonymous class creation, Jolt
follows javac 25.0.3 and writes `CLASS_EXTENDS` on the enclosing method. This
placement conflicts with
[JVMS §4.7.20](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.20),
which reserves this target for a class. Some combinations of nested declarations
and annotation processing remain unsupported. Generic inference, overload
resolution and flow analysis are incomplete.

Sealed types, type and record patterns, guards and switch exhaustiveness work
for common cases. An `instanceof` pattern can reuse a local variable's slot for
its input. A captured local stays stable even when lowering turns it into a
synthetic field. The compiler saves an ordinary field read, call or array access
in a temporary so that the test and the binding use the same value. Only a
successful match stores the binding. For an `if` and its `else if` arms, the
compiler reserves slots for type patterns in the conditions before allocating
the first arm's locals. The slots are keyed by declaration so that disjoint arms
can reuse a name. A binding that survives the statement takes a slot outside the
other bindings. A boolean expression wraps declarations around each other, so
the last binding takes the first slot. Boolean and conditional expressions
release their temporary bindings when the result is on the stack. The same
binding context determines the order of slots for patterns in loops and nested
switches. A switch in an enclosing expression can reserve bindings before its
selector and restart index. In a record pattern, sibling component bindings
precede the nested tests.

In an assignment, each arm of a switch expression receives the target type, so
it can yield a lambda or a method reference. A standalone switch expression
computes a common result type from its arms.

For a switch with reference patterns or a `case null` label, the compiler saves
the selector and a restart index in local variables. It checks the selector for
null unless the switch handles null. An `invokedynamic` call links to
`SwitchBootstraps.enumSwitch` for an enum selector and
`SwitchBootstraps.typeSwitch` otherwise. Its bootstrap arguments list the
primary types and constants in source order. An enum label uses the constant's
name for an enum selector. Through an interface or `Object`, it uses an
`EnumDesc` dynamic constant that identifies both the enum and the constant.

The call returns −1 for null or the index of a matching argument. An integer
switch directs control to the selected label. There the compiler binds pattern
variables, tests record components and evaluates the guard. If a test fails,
dispatch resumes at the index after the label's last alternative. The selector
is evaluated only once. A final unconditional type pattern supplies the default
branch and keeps its bootstrap argument. Falling through from another case
enters the statements without repeating the label tests.

A record pattern in an `instanceof` expression or switch expands into a sequence
of component reads and tests. Each read names the earlier step that supplies its
receiver. Jolt checks the direct components in declaration order before
descending into nested records. It reserves slots for the bindings before it
allocates temporaries for the tests.

Adjacent record cases can share a component read. For example,
`case Box(String s)` and `case Box(Integer i)` can use one nested switch on
`Box.value()`. A failed guard retries that switch with the same value. If no
label matches, the outer switch resumes after the group. An unrelated case or a
test that accepts a null reference ends the group. A nested switch on a
primitive uses a dynamic constant linked to `ConstantBootstraps.primitiveClass`
for the type. Its final unconditional label also handles the null index.

Grouping depends on whether each arm can complete normally. Jolt examines the
ends of statements to a depth of 64. For loops it recognizes literal `true` and
omitted conditions and treats any nested `break` as a possible exit. Unresolved
cases can prevent sharing and cause extra accessor calls.

During code generation Jolt marks each synthetic accessor invocation. A method,
lambda, initializer block or `try` body can own a shared handler that wraps a
thrown exception in `MatchException`. Each protected range covers just one call.
Constructor code before and after the constructor invocation needs separate
handlers because the verifier tracks the initialization of `this`. When a
`finally` block is copied, the active handler scope at the exit determines which
calls it protects.

For an ordinary string switch, `Lower` saves the selector and initializes a
label index to −1. The first switch groups labels by the Java hash of their
UTF-16 code units. It checks colliding strings for equality in reverse source
order. A match sets the label index. The second switch uses that index to enter
the original arms, preserving fallthrough and the position of the default arm.
An empty switch still evaluates and null-checks the selector.

An ordinary switch on an enum declared in the same top-level nest uses the
constant ordinals directly, except inside a constant-specific subclass. For a
separately compiled enum, the compiler generates a shared `$SwitchMap$` array.
The synthetic class initializes one entry per referenced constant and catches
`NoSuchFieldError` at each store. Reordering or removing constants therefore
preserves the meaning of the other labels in a previously compiled client. New
constants select the default branch. In an exhaustive switch without a source
default, the compiler generates a branch that throws `MatchException`.

For record patterns, Jolt infers component types from the selector. It checks
dominance against individual unguarded patterns. To check exhaustiveness, it
groups patterns that agree on every component except one. If that component is
covered, the group covers its entire declared type in that position. The
compiler repeats this reduction for nested records. It limits dominance and
reduction to 65,536 component comparisons each per switch. Exhaustiveness is
incomplete for overlapping patterns and generic sealed hierarchies. Very deep
expressions can reach an explicit nesting limit. There is no fallback compiler.

## Verification and measurement

The port targets the javac sources in the pinned Zulu 25.0.3+9 JDK.
`mise run compiler:parity` compiles each selected case with javac twice, then
with Jolt. Both runs must reproduce every output path, file byte, exit status
and diagnostic stream. The reports under `target/compiler-parity/` include raw
output, input hashes and a decoded diff for the first changed class. This checks
javac compatibility on a limited sample. It cannot establish Java language
conformance.

`mise run compiler:oracle --suite local` runs the local differential suite. The
harness compiles the same sources with the pinned javac and with Jolt in
separate directories, verifies generated classes on the JVM, and compares class
metadata. It compares output bytes for local test programs, including clients
compiled against each compiler's output. Invalid inputs must fail at the
expected source location and leave the same class paths as javac.

`mise run compiler:oracle --suite all --count 512` includes pinned third-party
sources. The harness verifies imported classes without executing their
application code. A separate `mise run compiler:clients` suite runs local
clients against pinned third-party libraries built from source. Each compiler
builds the client against both versions of the library. All four combinations
must produce the same output as the javac-only build. The
[OpenJDK compiler test sweep](https://github.com/sargunv/jolt/blob/main/tools/compiler/langtools.md)
checks single-file and multi-file compile actions and main programs from the JDK
25 sources without invoking their entry points. It reports false acceptances,
false rejections, unsupported inputs, diagnostic locations, verification
failures and differences in the generated APIs separately.

`mise run compiler:bench --library spring-combined` times clean builds of the
Java sources of Spring Context, Beans, AOP, Expression, Instrument and Context
Indexer together. Spring Core and other dependencies are binary JARs. The
benchmark reports fresh CLI processes and warmed API calls for both compilers.
The
[compiler harness guide](https://github.com/sargunv/jolt/tree/main/tools/compiler)
describes the measurements, the Spring sweep and how to reproduce failures.
