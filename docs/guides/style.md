# Java style

Jolt applies one consistent Java style with only three configurable options:
line width (default `80`), indent width (default `2`), and spaces vs. tabs
(default spaces). See [Configuration](./configuration) to change them.

Every example on this page uses the default settings (`80` columns, `2` spaces).
Select **Try in playground** under any example to test how it wraps at different
widths.

```java
record Playlist(
  String title,
  String author,
  List<Track> tracks,
  Duration totalLength
) {}
```

## Principles

- **Fit or break.** A construct stays on one line if it fits within the line
  width. Otherwise it breaks according to its rule, and its children decide
  independently whether they fit.
- **Lists break all or nothing.** When a list of parameters, arguments, array
  elements, or similar items overflows, each item moves to its own line and the
  closing delimiter gets its own line. Jolt never bin-packs multiple items onto
  continuation lines.
- **One indentation unit.** Every continuation line is indented by one level
  beyond the line it continues. Nothing aligns to an arbitrary column, and
  nothing indents twice.
- **Blank lines come from source.** Jolt keeps at most one blank line where the
  source has one between statements or members, and adds blank lines only where
  a rule below requires one.
- **Code keeps its meaning.** Beyond whitespace and line breaks, Jolt makes only
  a fixed set of safe normalizations: sorting imports, module directives, and
  modifiers; adding braces around single-statement control-flow bodies; removing
  redundant `;` and parentheses; adding parentheses around nested bitwise and
  shift operations; adding trailing commas to broken array initializers and enum
  constants; and dropping parentheses around a single untyped lambda parameter.
  Jolt never removes unused imports or rewrites literals.
- **Comments are never lost.** Every comment is emitted once and stays next to
  the code it describes.

## Compared with google-java-format

If you are coming from
[google-java-format](https://github.com/google/google-java-format), these are
the main differences:

- **Line width and indentation.** google-java-format fixes line width at `100`
  and indents continuations by `4`. Jolt defaults to `80` and indents
  continuations by one indent unit (`2` spaces by default), both
  [configurable](./configuration).
- **Broken lists.** google-java-format packs as many arguments or parameters as
  fit per line and keeps `)` on the last item's line. Jolt puts one item per
  line and `)` on its own line so edits produce single-line diffs.
- **Trailing commas.** Jolt adds trailing commas to broken array initializers
  and enum constant lists without members; google-java-format does not.
- **Control-flow braces.** Jolt adds braces around single-statement `if`,
  `else`, `for`, `while`, and `do` bodies; google-java-format leaves
  `if (ready) run();` unbraced.
- **Field annotations.** Jolt places declaration annotations on their own lines
  for every declaration, including fields. google-java-format places field
  annotations inline (`@Inject private Foo foo;`).
- **Imports.** Jolt places static imports after regular imports and keeps unused
  imports. google-java-format puts static imports first and removes unused ones.
- **Assignments.** When a value overflows after `=`, google-java-format moves it
  to the next line even if it still breaks there (such as a block lambda). Jolt
  moves a value to the next line only when doing so lets it fit; otherwise it
  starts after `=` and breaks in place (`Runnable task = () -> {`).
- **Member chains.** After a simple receiver (`builder`, `Foo`), Jolt keeps the
  first call on the receiver's line (`builder.withName(name)`), and keeps a
  single trailing call attached to a multi-line receiver when moving it would
  not make it fit (`assertThat(\n  ...\n).isEqualTo(3);`).
- **Lambdas.** Jolt drops parentheses around a single untyped lambda parameter
  (`x -> x`). When a call's last argument has a block body and the preceding
  arguments fit on the call's opening line, Jolt keeps the call open on that
  line (`run(() -> {`).
- **Javadoc and Markdown doc comments.** Both reflow Javadoc paragraphs, but
  Jolt preserves every token and keeps `<pre>`, tables, ASCII art, and
  multi-line `{@code ...}` intact without adding or removing HTML tags like
  `<p>` or `</li>`. Jolt also reflows `///` Markdown doc comments as `///`
  lines, whereas google-java-format wraps long `///` lines into `//` comments.

## Whitespace

- Indentation is `2` spaces per level by default, or one tab per level with
  `use-tabs = true`.
- Line endings are normalized to `\n`, with no trailing whitespace except inside
  text blocks and verbatim comment regions. Every file ends with a single `\n`.
- At most one consecutive blank line is kept. Blank lines immediately after `{`
  or before `}` are removed.
- A leading UTF-8 BOM stays first, and a trailing SUB (`\u001a`) stays after the
  final newline.

## Compilation unit

Header comments, `package`, imports, and top-level declarations keep their order
with one blank line between sections. Package annotations go one per line before
`package`. Stray `;` tokens between top-level declarations are removed while
keeping any comments on them. In compact source files (`void main() { ... }`),
top-level members format like class members at column 0.

```java
// file header comment

package com.example.demo;

import a.Alpha;
import z.Zed;

class A {}
```

### Imports

Regular imports (including `import module`) come first, followed by a blank line
and static imports. Each group is sorted case-sensitively by name (with `.*`
sorting after `.`), with no blank lines inside a group. Duplicate imports are
kept.

An import with a leading comment starts a new sorted run so the comment stays
attached to the import it describes. An import with an interior comment or a
syntax error acts as a barrier and stays in place. End-of-line comments stay
with their import.

::: code-group

```java [Input]
import static z.Zed.z;
import b.Beta;
import static a.Alpha.alpha;

import module java.base;
import a.Alpha;
```

```java [Output]
import a.Alpha;
import b.Beta;
import module java.base;

import static a.Alpha.alpha;
import static z.Zed.z;
```

:::

```java
import a.Alpha; // alpha
import z.Zed; // zed
```

### Modules

Module directives are grouped in the order `requires`, `exports`, `opens`,
`uses`, `provides`, separated by a blank line, and sorted by name within each
group. `requires` modifiers normalize to `static transitive` unless they carry a
comment. A directive with a leading comment or syntax error stays in place and
splits sorting around it. `to` and `with` name lists break all or nothing.

```java
module demo {
  requires static transitive com.example.lib;
  requires java.sql;

  exports com.example.api;

  opens com.example.internal;

  uses com.example.Plugin;

  provides com.example.Plugin with com.example.impl.PluginImpl;
}
```

## Declarations

### Annotations and modifiers

Annotations before the first modifier keyword annotate the declaration and go
one per line before it (including on local variables). Annotations after a
modifier keyword annotate the type and stay inline. Header variables (method,
lambda, and `catch` parameters, `try` resources, enhanced `for` variables, and
type patterns) always keep annotations inline.

Declaration modifier keywords sort into standard Java order:

```text
public protected private abstract default static final transient volatile
synchronized native sealed non-sealed strictfp
```

Annotations keep their original order, and any modifier carrying a comment stays
in place while keywords on each side sort independently.

Element-value arrays have spaces inside `{ 1, 2 }`. Annotation arguments break
like a call's, and long named arguments can break after `=` like an
[assignment](#assignment).

```java
@Generated("tool")
@Deprecated
public final class User {
  @FieldAnno(name = "id", values = { 1, 2 })
  private final String id;

  public @Nonnull String name(@Nonnull String prefix) {
    for (@Nonnull String part : parts) {
      use(part);
    }
    return id;
  }
}
```

```java
@ImportConfig(
  configurationClass =
    TransactionalAnnotatedConfigClassesWithoutAtConfigurationTests.Config.class
)
class ServiceTest {}
```

### Type declarations

A type header stays on one line if it fits. Otherwise each `extends`,
`implements`, and `permits` clause moves to its own line one level deeper. If a
clause's type list still overflows, its keyword stands alone and each type goes
on its own line one level deeper. The opening `{` ends the last line of the
header.

```java
class Derived<T>
  extends base.Parent<String>
  implements
    First, // first
    pkg.Second
  permits
    Child, // child
    other.Child {}

interface Shape extends Drawable, Scalable permits Circle, Square {}
```

### Members

Members go one per line with a blank line between them, except consecutive
fields, which preserve the source's blank line or its absence. Empty bodies
print as `{}` unless they contain comments. Redundant `;` members are removed
without losing comments.

```java
class Groups {
  int first;

  int second;
  int third;

  Groups() {}

  static {
    initialize();
  }

  void a() {}
}
```

### Enums

Enum constants go one per line. Without class members, every constant ends with
a comma (including the last) and a trailing `;` is removed. With members, the
last constant ends with `;` followed by a blank line and the members. If a
comment sits on the trailing comma or `;`, both tokens stay as written.

```java
enum Mode {
  BASIC,
  @Marker
  SPECIAL(helper(1), new Box()) {
    void run() {}
  },
}

enum Color {
  RED,
  GREEN,
  BLUE;

  private final int code;
}
```

::: code-group

```java [Input]
enum E {
  A,
  B // last
}

enum F {
  B // last
  ;
  int code;
}

enum G {
  B, // last
  ;
  int code;
}
```

```java [Output]
enum E {
  A,
  B, // last
}

enum F {
  B; // last

  int code;
}

enum G {
  B, // last
  ;

  int code;
}
```

:::

### Records

Record components break like a list, and `implements` clauses follow the type
declaration rules.

```java
record CustomerProfile(
  String displayName,
  CustomerIdentifier primaryIdentifier,
  CommunicationPreferences communicationPreferences
) {}

record Range(int low, int high) {
  public Range {
    check(low, high);
  }
}
```

### Methods and constructors

A signature stays on one line if it fits. Otherwise parameters (and type
parameters, if needed) break like a list with `)` at the declaration's
indentation. A `throws` clause follows `)` if it fits; otherwise it moves to the
next line one level deeper, and if its types still overflow, each type goes on
its own line one level deeper.

```java
class Service {
  public Result compute(
    Request request,
    ExecutionContext executionContext,
    RetryPolicy retryPolicy
  ) throws IOException, TimeoutException {}

  public void run(Request request, ExecutionContext executionContext)
    throws IOException, TimeoutException {}
}
```

### Fields and variables

Variable initializers follow the [assignment](#assignment) rules. Multiple
declarators stay on one line if they fit; otherwise each declarator after the
first starts a new line one level deeper.

```java
final @Nullable String shortName =
  computeCreationUserAgentForTheCurrentRequestAndSession(request, session);

int firstFieldVariable = 1,
  secondFieldVariable = 2,
  thirdFieldVariable = provider();
```

## Statements

### Blocks

Statements go one per line, preserving existing blank lines (at most one). Empty
`;` statements inside blocks and switch groups are removed while preserving
their comments, except a switch group's sole `;`.

### Control flow

Single-statement bodies of `if`, `else`, `while`, `do`, `for`, and enhanced
`for` are wrapped in braces. `else if` chains stay flat. `} else {`,
`} while (...);`, `} catch (...) {`, and `} finally {` stay on the closing
brace's line.

Overflowing conditions break inside their parentheses (`(` ends the line, `)`
returns to the statement's indent). Overflowing `for` headers put each of the
three clauses on its own line (`for (;;)` when empty). Labels go on their own
line before the labeled statement.

::: code-group

```java [Input]
if (ready) run();
else if (waiting) pause();
else stop();
```

```java [Output]
if (ready) {
  run();
} else if (waiting) {
  pause();
} else {
  stop();
}
```

:::

```java
if (
  user.isActive()
    && account.hasPermission("write")
    && featureFlags.isEnabled("collaborative-editing")
) {
  run();
}
```

### Switch

Switch statements and switch expressions share the same layout. Labels indent
one level inside `switch`, and statements of a `case ...:` group indent one
level further (a sole block stays on the label line: `case 1: {`).

Multi-item labels (`case A, B`) stay on one line if they fit; otherwise `case`
stands alone and each item goes on its own line one level deeper. Redundant
parentheses around a `when` guard are removed unless they carry a comment.
Overflowing `->` expression bodies follow the [assignment](#assignment) rules.

```java
switch (value) {
  case 1:
  case 2:
    handleNumber();
    break;
  case String s when s.isEmpty() -> handleEmpty(s);
  case String s -> {
    handleString(s);
  }
  default -> throw new IllegalArgumentException();
}
```

```java
switch (shape) {
  case Point(
    int xCoordinateValue,
    int yCoordinateValue,
    int zCoordinateValue
  ) when xCoordinateValue > 0 -> describePoint(
    xCoordinateValue,
    yCoordinateValue,
    "first quadrant",
    moreArguments
  );
  case Point(int x, int y) when x > 0
    && someVeryLongConditionName(x, y)
    && another(y) -> 1;
  case
    FirstVeryLongTypeName,
    SecondVeryLongTypeName,
    ThirdVeryLongTypeName,
    FourthType ->
    handleTheseFourTypes(shape, firstOptionValue, secondOptionValue, third);
  default -> {}
}
```

### Try

`try` resources stay on one line if they fit, or break like a list with trailing
`;` removed. Resource initializers wrap like [assignments](#assignment).
Multi-catch types break inside the parentheses before each `|`.

```java
try (var input = open()) {
  use(input);
} catch (java.io.IOException | RuntimeException ex) {
  return 1;
} finally {
  cleanup();
}
try (
  var input = openTheInputStreamWithALongName();
  var output = createTheOutputStream()
) {
  copy(input, output);
}
try (
  AnnotationConfigApplicationContext context =
    new AnnotationConfigApplicationContext(Config.class)
) {
  use(context);
}
```

## Expressions

### Assignment

These rules apply to `=`, compound assignments (`+=`, etc.), variable and
resource initializers, named annotation arguments, casts, and switch rule `->`
expressions:

- If the whole expression fits on one line, it stays on one line.
- Otherwise, if the right-hand side fits flat on the next line (indented one
  level), it moves there.
- Otherwise, if the right-hand side starts with a breakable construct whose
  outer part would break on the next line anyway (a call's argument list, a
  block lambda, an anonymous class, or an array initializer), it stays on the
  operator's line and breaks in place.
- Operator chains (`a && b`, `a + b`) and conditionals always move to the next
  line when they break so their operands line up cleanly.

```java
T factory = instantiateFactory(
  implementationName,
  factoryType,
  argumentResolver,
  failureHandler
);
Supplier<String> greeting =
  () -> greetingService.greetingFor(currentUser.preferredLocale());
Runnable task = () -> {
  run();
};
allowed =
  user.isActive()
    && account.hasPermission("write")
    && featureFlags.isEnabled("collaborative-editing");
CompletableFuture<ServerResponse> responseFuture =
  CompletableFuture.supplyAsync(() -> {
    return render();
  });
SomeHandlerType handler =
  new SomeHandlerType(firstArgumentValue, secondArgument) {
    public void run() {}
  };
```

### Binary operators

Chains of equal-precedence binary operators break before every operator, one
level deeper than the start of the chain. Redundant parentheses in a
same-precedence chain are removed (`((a + b) - c)` becomes `a + b - c`), while
nested bitwise and shift operations gain readability parentheses
(`(a & b) | c`).

```java
return user.isActive()
  && account.hasPermission("write")
  && featureFlags.enabled()
  && auditPolicy.allows(user);
```

### Conditional

Overflowing ternary expressions place `?` and `:` at the start of continuation
lines one level deeper. Chained conditionals in the `:` branch nest one level
further.

```java
int j =
  i == 0
    ? 0
    : i == 1
      ? 1
      : i;
```

### Calls

Call arguments break like a list. When the last argument has a block body (a
block lambda, anonymous class, switch expression, or text block) and the
preceding arguments fit on the call's line without forcing breaks, the call hugs
that last argument: its body breaks at the call's indentation and `)` follows
the body's closing line (`});`). Explicit type arguments have no spaces
(`this.<String>convert(x)`).

```java
return create(
  user.profile().displayName(),
  account.permissions().primaryRole(),
  settings.region().identifier()
);
tasks.register(taskName(sourceSet), ArchitectureCheck.class, task -> {
  task.setClasses(sourceSet.getOutput().getClassesDirs());
});
template.execute(
  first -> {
    first.run();
  },
  second -> {
    second.run();
  }
);
```

### Member chains

A call chain stays on one line if it fits; otherwise each `.call(...)` starts a
new line one level deeper. After a simple receiver (an identifier, `this`, or
`super`), the first call stays on the receiver's line
(`builder.withFirst(...)`). After a qualified receiver (`com.example.Factory`),
the first call breaks too.

When only one call follows a receiver (or follows the first call that joined the
receiver), it uses the [assignment](#assignment) rule: it breaks onto the next
line only if that lets it fit; otherwise it stays attached and breaks its own
arguments.

```java
builder.withFirstValue(first.reallyLongDisplayName())
  .withSecondValue(second.reallyLongDisplayName())
  .build();
return com.example.deep.config.ConflictResolutionFactory
  .newBuilder()
  .withStrategy(strategy)
  .build();
```

```java
this.endpointRegistry.registerListenerContainer(
  endpoint,
  this.containerFactory,
  this.startImmediately
);
assertThat(
  registry.getListenerContainer("firstListenerName").getConcurrencyLimit()
).isEqualTo(3);
return Mono.fromCallable(() -> {
  return compute();
}).subscribeOn(Schedulers.boundedElastic());
```

### Lambdas and method references

Parentheses around a single untyped, unannotated lambda parameter are removed
(`x -> x`). Multi-parameter lists break like a list; `()` never breaks. Method
references have no spaces (`String::length`, `int[]::new`).

```java
Function<String, Integer> length = text -> text.length();
BinaryOperator<Integer> sum = (left, right) -> left + right;
Runnable task = () -> {};
Supplier<String> name = User::name;
```

### Arrays

Single-line array initializers have spaces inside the braces (`{ "a", "b" }`),
and empty ones print as `{}`. Broken initializers put one element per line with
a trailing comma and `}` on its own line. A trailing comma in the source forces
the initializer to break.

```java
String[] pair = new String[] { "a", "b" };
int[] empty = new int[] {};
String[] labels = {
  "a very long label that forces the initializer to break across lines",
  "another very long label that keeps each item on its own line",
};
```

### Other expressions

- **Casts**: `(String) value`, `(Runnable & AutoCloseable) value`. Overflowing
  values follow the [assignment](#assignment) rule.
- **Unary operators**: attach to their operand (`!ready`, `-x`, `i++`), with a
  space only where two operators would merge (`- -x`).
- **Literals and text blocks**: print byte for byte as written. The line holding
  a text block always breaks around it.

### Types

Type annotations stay inline (`java.util.@Marker List<@Marker String>`). Type
arguments have no spaces inside `<>` and break like a list. Wildcards print as
`? extends Number` and `? super T`, and intersection bounds break before `&`.

## Comments

Comments stay next to the code they describe and keep their text unchanged
(except leading `*` alignment in block comments, trailing whitespace removal,
and [doc-comment reflow](#doc-comments)):

- **Own-line comments** stay on their own line at the indentation of the code
  below them, preserving a trailing blank line.
- **End-of-line comments** stay at the end of their line. A `,` or `;` after an
  end-of-line comment moves before it so punctuation never starts a line.
- **Inline block comments** stay inline with spaces around them, except directly
  inside brackets or adjacent to `.`, `::`, `@`, `,`, or `;`.
- **Between a header and its body**: a non-inline comment between a declaration
  or control-flow header and `{` moves to the first line inside the body (except
  a `/**` comment before a class body with members, which stays before `{` so it
  does not attach to the first member).
- **After an operator, keyword, or `->`**: an end-of-line comment stays on that
  line and the value continues one level deeper on the next line.
- **Inside empty bodies or lists**: comments go inside the delimiters one per
  line, one level deeper.

::: code-group

```java [Input]
class Example extends Base // base
{
  void call(String name /* the name */) {
    if (ready) // fast path
      run(
        name, // first
        other /* second */);
  }
}
```

```java [Output]
class Example extends Base {
  // base
  void call(String name /* the name */) {
    if (ready) {
      // fast path
      run(
        name, // first
        other /* second */
      );
    }
  }
}
```

:::

```java
int field = // a comment ends the line after the operator
  1;
return // a comment ends the line after the keyword
  someLongMethodCall(firstArgumentName, secondArgumentName)
    + anotherMethodCall(thirdArgumentName);
run(
  () -> // a comment ends the line after the arrow
    task.run()
);
```

```java
log(
  // no arguments
);
```

When Jolt moves a `///` comment next to another `///` comment (for instance from
before `{` into a class body), it inserts a blank line so they do not merge into
a single Markdown doc comment:

::: code-group

```java [Input]
class Example
/// Not documentation: no declaration follows.
{
  /// Runs it.
  void run() {}
}
```

```java [Output]
class Example {
  /// Not documentation: no declaration follows.

  /// Runs it.
  void run() {}
}
```

:::

## Doc comments

Jolt reflows Javadoc (`/** ... */`) and Markdown (`///`) doc comments that sit
on their own lines, filling paragraphs to the line width while guaranteeing that
`javadoc` reads the exact same content before and after formatting.

- **Paragraphs** fill to the line width (counting indentation and the `*`
  prefix). A single-paragraph comment with no block tags prints as
  `/** Text. */` when it fits; otherwise `/**` and `*/` get their own lines.
- **Block tags** (`@param`, `@return`, `@throws`, ...) start on their own line
  after a blank line before the first tag, with wrapped continuation lines
  indented by 4 spaces.
- **HTML structure**: blank lines separate `<p>`, lists (`<ul>`, `<ol>`,
  `<dl>`), headings, `<pre>`, and `<table>`. `<p>` joins the text after it;
  `</p>` and `</li>` join the text before them. List items indent by 2 spaces
  with wrapped lines indented 4 more.
- **Verbatim regions** keep their exact text and line breaks: `<pre>`,
  `<table>`, raw-text HTML elements (`<script>`, `<style>`, `<textarea>`,
  `<title>`), `{@code ...}`, `{@literal ...}`, `{@snippet ...}`, `{@value ...}`,
  HTML comments, plain-text lists, and aligned ASCII art. Multi-line references
  like `{@link Map#put(Object, Object)}` join onto one line.
- **Kept as written**: Jolt leaves a doc comment's text untouched (realigning
  only its `*` margin) when it shares a line with code, is a banner (`/***`), is
  a file header before `package` or imports, sits inside `@formatter:off`, or
  contains constructs whose `javadoc` meaning depends on raw whitespace (such as
  `\uXXXX` escapes or malformed tags).

::: code-group

```java [Input]
class Resolver {
  /**
   * Resolve the given placeholder using the properties of this resolver, which may be long.
   * <p>
   * Delegates to the helper, see {@link PropertyPlaceholderHelper#replacePlaceholders}
   * for the syntax of nested placeholders.
   * <ul>
   * <li>first</li>
   * <li>second item, which is long enough that it does not fit on one line of the comment</li>
   * </ul>
   * <pre class="code">
   *     resolver.resolve("${a}");
   * </pre>
   * @param placeholder    the placeholder to resolve, which may contain
   *        nested placeholders
   * @return the value
   */
  String resolve(String placeholder);

  /**
   * Returns the name.
   */
  String name();
}
```

```java [Output]
class Resolver {
  /**
   * Resolve the given placeholder using the properties of this resolver, which
   * may be long.
   *
   * <p>Delegates to the helper, see
   * {@link PropertyPlaceholderHelper#replacePlaceholders} for the syntax of
   * nested placeholders.
   *
   * <ul>
   *   <li>first</li>
   *   <li>second item, which is long enough that it does not fit on one line of
   *       the comment</li>
   * </ul>
   *
   * <pre class="code">
   *     resolver.resolve("${a}");
   * </pre>
   *
   * @param placeholder the placeholder to resolve, which may contain nested
   *     placeholders
   * @return the value
   */
  String resolve(String placeholder);

  /** Returns the name. */
  String name();
}
```

:::

### Markdown doc comments

A contiguous run of `///` lines immediately before a documented declaration
(JEP 467) is reflowed as a Markdown doc comment. Other `///` lines are treated
as ordinary line comments and kept as written.

- **Frame**: Jolt keeps the shared prefix (`///` or `///` when written with no
  space, such as `///CLOVER:OFF`).
- **Paragraphs** fill to the line width while avoiding line breaks that would
  accidentally start a Markdown block (`#`, `-`, `>`, fences, tables) or split
  inline code, links, or `{@code ...}` tags. Hard breaks (two trailing spaces or
  `\`) are preserved.
- **Other Markdown blocks**—lists, headings, fenced and indented code blocks,
  block quotes, tables, HTML blocks, and thematic breaks—keep their lines as
  written.
- **Block tags** start after a blank line, with wrapped lines flush with the
  `///` frame so they cannot turn into indented code blocks.

::: code-group

````java [Input]
class Splitter {
  /// Splits the text at each comma and trims each part. Empty parts are dropped - except the last one, which is kept.
  ///
  /// ```java
  ///   split("a, b,", 0); // ["a", "b", ""]
  /// ```
  /// @param text the text to split, which may be empty or contain only commas and spaces
  /// @return the parts,
  ///     in order
  String[] split(String text, int limit);

  /// Joins the parts:
  /// - with a comma between two parts, which is long enough to cross the line width;
  /// - with nothing after the last one.
  String join(String[] parts);

  ///CLOVER:OFF
  void generated() {}
}
````

````java [Output]
class Splitter {
  /// Splits the text at each comma and trims each part. Empty parts are
  /// dropped - except the last one, which is kept.
  ///
  /// ```java
  ///   split("a, b,", 0); // ["a", "b", ""]
  /// ```
  ///
  /// @param text the text to split, which may be empty or contain only commas
  /// and spaces
  /// @return the parts, in order
  String[] split(String text, int limit);

  /// Joins the parts:
  /// - with a comma between two parts, which is long enough to cross the line width;
  /// - with nothing after the last one.
  String join(String[] parts);

  ///CLOVER:OFF
  void generated() {}
}
````

:::

## Formatter-ignore

`// @formatter:off` and `// @formatter:on` (or the same text inside `/* ... */`)
disable and re-enable formatting for whole top-level declarations, class
members, statements, or module directives whose first token falls between the
markers.

- Ignored items print byte for byte as written, shifted only to match the
  surrounding indentation (text blocks are never shifted).
- Markers only take effect between sibling items in the same body or at the top
  level; a marker inside an expression or mismatched across bodies has no
  effect.
- An `off` marker without a matching `on` applies to the rest of its enclosing
  body (or file).

```java
// @formatter:off
int x=       1+2;
int[] identity = {1,0,
                  0,1};
// @formatter:on
int y = 3;
```

## Code with syntax errors

By default, the CLI and dprint plugin refuse files with syntax errors. When run
with `--format-with-errors`, Jolt formats every cleanly parsed part using the
rules above and prints malformed regions exactly as written—never synthesizing
tokens to repair syntax and never dropping source text.
