# Porting javac method bodies

The next milestone is to finish attributing a method and its nested expressions
without creating JVM instructions. The first consumer of that result is Flow.
The first producer to migrate is invocation attribution. The
[parity ledger](../../tools/compiler/PARITY.md) measures compatibility. Use it
to detect regressions and locate the earliest divergent decision. Choose work by
which javac responsibility is missing and which duplicate logic it replaces.

## Why start here

At the [compiler checkpoint](../../tools/compiler/PARITY.md#measured-coverage),
`Declaration::lower_class` starts a class writer before checking the methods.
`Body::compile` owns scopes, flow state, local slots and instructions.
`evaluate_arguments` builds code fragments while choosing an overload.
`Body::lambda` builds a synthetic method, compiles its body to discover result
and exception constraints, then edits the descriptor. A decision made for an
earlier argument can be final by the time a later one supplies its type.

For example, consider these signatures and a call with the matching order of
arguments for each signature.

```java
interface Task<E extends Exception> { void run() throws E; }
interface Handler<E> { void accept(E e); }
static <E extends Exception> void run(Task<E> t, Handler<E> h) {}
static <E extends Exception> void run(Handler<E> h, Task<E> t) {}
```

If the task throws `IOException`, an implicitly typed handler depends on the
task's checked exceptions. The pinned javac can analyze the task first in either
source order. Both lambda targets are known at the end of attribution. At run
time the arguments must still evaluate from left to right. The same distinction
applies to nested constructors, method references, overloads and target typing.
Moving the task's code ahead of the handler would change evaluation order and
synthetic method numbering.

## What to keep

Keep the borrowed syntax tree, source positions, batch entry, classpath reader,
per-nest ownership, ordered publication, JVM frame analysis and binary writer.
Use the [pinned source](../../licenses/openjdk/README.md) for the algorithms and
the [current design](../../docs/internals/compiler.md) for the implementation
map. In `main/JavaCompiler.java`, follow `BY_TODO` and `desugar`. The boundaries
apply within each environment. They do not require a global barrier or a full
tree copy per pass.

## Migration order

1. **Scope inference to one instantiation attempt.** `MethodSearch` retains
   ordered declarations for an invocation. Each worker shares immutable
   `MethodType` values by full signature. `PartialInvocation` collects bounds
   from sibling arguments and nested calls before lowering. `ArgumentPlan`
   projects provisional targets for a single generic declaration.
   `specialize_to` checks the completed argument types in a fresh context. The
   remaining work is to keep constraints alive as deferred expressions are
   attributed.

   Follow `Resolve.selectBest`, `rawInstantiate` and `checkMethod`.
   Applicability, specificity and checking the selected method can all
   instantiate the same declaration with fresh variables. Within one
   `Infer.instantiateMethod`, carry one context through argument constraints,
   incorporation, target constraints when applicable, deferred completion and
   solving. For `anyPoly`, follow `PartiallyInferredMethodType` and restore the
   saved context after testing each target. Never cache a solved substitution by
   signature or source position.

   `TypeVar` distinguishes syntax in a signature, source declarations, captures,
   descriptor parameters, projections and free inference variables. The latter
   carry a candidate scope and a formal position through deferred operands. A
   scope identifies references across attempts. The bounds and solutions belong
   to the attempt.

   Replace the remaining name tables inside the solver with slots for the
   declaring class and method. Follow `Resolve.findDiamond` so a synthetic
   constructor can quantify both sets of variables even when one shadows the
   other. Keep equality, lower, upper and throws bounds on those variables,
   including conflicting bounds needed for diagnostics. A Java wildcard, a
   missing constraint and the null type have different meanings. Retire the use
   of `Ty::Super` to carry internal constructor bounds as its callers migrate.

2. **Make attribution able to suspend work.** Follow `Resolve`,
   `Infer.instantiateMethod`, `InferenceContext` and
   `DeferredAttrContext.complete`. Distinguish applicability from checking the
   selected invocation against its target. Keep candidate state and speculative
   diagnostics local. Propagate the bounds of nested poly expressions. Record
   which variables an argument needs and which it can constrain. Resume it as
   those inputs become available. Solve dependency cycles using javac's
   inference steps. Bound work by the constraint graph and explicit expansion
   limits. Move partial invocation analysis into the instantiation attempt for
   each candidate. Retain links to open variables across nested calls as in
   `InferenceContext.min` and `dupTo`. Use the resulting dependencies to retire
   prefix-based projection, `open_result_bounds`, `later_inputs` and
   `shared_throws`. Avoid a second implementation for a particular arity,
   operand order or syntax shape.

3. **Commit one attributed body.** Key source facts by syntax identity within
   the body. Preserve declaration identity for each use, including shadowed
   locals. Record selected members, instantiated types, constants, conversion
   targets, thrown types and functional descriptors. Retain source order and
   positions independently of the order of inference. Recovery can record an
   error type. Only the chosen candidate can commit facts. Use those bindings
   for captures, including constants and enclosing receivers. Remove name
   rescans and the need to infer a receiver from accesses to JVM slot zero.

4. **Run Flow on those facts.** During attribution, `Attr.visitLambda` calls
   `Flow.analyzeLambda` and, where needed, `Flow.analyzeLambdaThrownTypes`. Feed
   the resulting constraints to `Attr.checkExConstraints` for lambdas and
   references. The enclosing environment's full `Flow.analyzeTree` then runs
   reachability, assignment, exception and capture analysis in javac order.
   Publish diagnostics at their phase boundary. Retire the reconstruction of
   phase order from error kinds in `Diagnostics::finish_attr` as the passes take
   ownership.

5. **Lower resolved bodies and generate once.** Preserve the order `TransTypes`,
   `TransPatterns`, `Lower`, `LambdaToMethod`, `Gen`, `ClassWriter`. Carry a
   source origin for synthesized operations. Allocate storage in Gen after
   lowering has fixed declaration order. Remove argument code buffering for
   overload selection, descriptor repair after generation and local slot
   permutations used to rediscover pattern scope. Branch chaining, offset
   resolution and stack maps remain backend responsibilities.

## How to judge a change

Migrate a complete responsibility on the production path and delete the
superseded path. Keep the checkpoint executable separate for comparison. A
wrapper around `Body::compile` that discards emitted code still runs Gen. The
attribution API should have no code buffer, slot allocator, constant pool or
synthetic method writer available to it.

Check the first semantic decision against the pinned compiler. For example, use
`JavacTask.analyze()` and `Trees.getTypeMirror` to inspect lambda targets and
selected invocation types before generation. Check declaration bindings,
conversion targets and diagnostics where they originate. Keep byte-for-byte,
runtime, binary replacement and cross-compiler checks independent. Exercise
combinations of features and held-out programs. Record exclusions, losses and
specification conflicts. Measure time and memory on equivalent clean and warm
builds. A commit that removes competing implementations while preserving all
observations is progress even if no additional test passes.
