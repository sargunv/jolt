# Java style

Jolt formats Java with one fixed style and three options: line width (default
80), indent width (default 2), and spaces or tabs (default spaces). See
[Configuration](./configuration) to change them.

Examples on this page use 80 columns and two spaces per indent. Use the Try in
playground link under any example to see how it wraps at other widths.

```java
record Playlist(
  String title,
  String author,
  List<Track> tracks,
  Duration totalLength
) {}
```

## Principles

A construct stays on one line when it fits within the line width. When it does
not fit, it breaks by its own rule, and its children decide whether they fit on
their lines.

Lists break all or nothing. When a parameter list, argument list, array
initializer, or similar list overflows, every item goes on its own line and the
closing delimiter goes on its own line. Jolt never packs multiple items onto a
continuation line.

Continuation lines indent by one level beyond the line they continue. Nothing
aligns to an arbitrary column and nothing indents twice.

Blank lines come from the source. Jolt keeps at most one blank line where the
source has one between members or statements, and adds blank lines only where a
rule below calls for one.

Beyond whitespace and line breaks, Jolt makes only a small set of safe changes:
it sorts imports, module directives, and modifiers; adds braces around
single-statement control-flow bodies; removes redundant semicolons and
parentheses; adds parentheses around nested bitwise and shift operations; adds
trailing commas to broken array initializers and enum constants; and drops
parentheses around a single untyped lambda parameter. It never removes unused
imports or changes literals.

Every comment is emitted once and stays next to the code it describes.

## Compared with google-java-format

If you are used to
[google-java-format](https://github.com/google/google-java-format), these are
the differences you will notice first:

- google-java-format fixes line width at 100 and indents continuations by 4.
  Jolt defaults to 80 and indents continuations by one indent unit (2 spaces by
  default), and both are [configurable](./configuration).
- google-java-format fills continuation lines with as many arguments or
  parameters as fit and leaves `)` on the last item's line. Jolt puts each item
  on its own line and `)` on its own line so adding or removing an item touches
  one line of a diff.
- Jolt adds trailing commas to broken array initializers and enum constants
  without members. google-java-format does not.
- Jolt adds braces around single-statement `if`, `else`, `for`, `while`, and
  `do` bodies. google-java-format leaves `if (ready) run();` as written.
- Jolt puts declaration annotations on their own lines for every declaration,
  including fields. google-java-format puts field annotations inline
  (`@Inject private Foo foo;`).
- Jolt puts static imports after regular imports and leaves unused imports
  alone. google-java-format puts static imports first and removes unused ones.
- When a value overflows after `=`, google-java-format moves it to the next line
  even when it still breaks there, such as a block lambda. Jolt moves the value
  to the next line only when that lets it fit; otherwise it starts after `=` and
  breaks in place (`Runnable task = () -> {`).
- After a simple receiver such as a variable or class name, Jolt keeps the first
  call on the receiver's line (`builder.withName(name)`), and keeps a single
  trailing call attached to a multi-line receiver when moving it would not make
  it fit (`assertThat(\n  ...\n).isEqualTo(3);`).
- Jolt drops parentheses around a single untyped lambda parameter (`x -> x`).
  When a call's last argument has a block body and the arguments before it fit
  on the call's line, Jolt keeps the call open there (`run(() -> {`).
- Both reflow Javadoc paragraphs, but Jolt keeps every token and leaves `<pre>`,
  tables, ASCII art, and multi-line `{@code ...}` intact without adding or
  removing tags like `<p>` or `</li>`. Jolt also reflows `///` Markdown doc
  comments as `///` lines, whereas google-java-format wraps long `///` lines
  into `//` comments.

## Whitespace

Indentation is two spaces per level by default, or one tab per level with
`use-tabs = true`. Line endings normalize to `\n`, trailing whitespace is
removed except inside text blocks and verbatim comment regions, and every file
ends with a single newline. At most one blank line in a row is kept, and blank
lines directly after `{` or before `}` are removed. A leading UTF-8 BOM stays
first, and a trailing SUB (`\u001a`) stays after the final newline.

## Compilation unit

Header comments, `package`, imports, and top-level types stay in order with a
blank line between sections. Package annotations go one per line before
`package`. Stray semicolons between top-level declarations are removed while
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
and static imports. Each group is sorted case-sensitively by name, with `.*`
sorting after `.`, and no blank lines inside a group. Duplicate imports stay.

An import with a leading comment starts a new sorted run so the comment stays
with the import it describes. An import with an interior comment or a syntax
error stays in place and splits sorting on either side. End-of-line comments
stay on their import.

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

Module directives group in the order `requires`, `exports`, `opens`, `uses`,
`provides`, separated by blank lines and sorted by name within each group.
`requires` modifiers print as `static transitive` unless one carries a comment.
A directive with a leading comment or a syntax error stays in place and splits
sorting around it. Name lists after `to` and `with` break all or nothing.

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
one per line before it, including on local variables. Annotations after a
modifier keyword annotate the type and stay inline. Variables declared in a
header (method, lambda, and `catch` parameters, `try` resources, enhanced `for`
variables, and type patterns) keep their annotations inline.

Declaration modifier keywords sort into standard Java order:

```text
public protected private abstract default static final transient volatile
synchronized native sealed non-sealed strictfp
```

Annotations keep their order among themselves. A modifier with a comment stays
in place, and keywords on each side sort separately.

Element-value arrays have spaces inside the braces (`{ 1, 2 }`). Annotation
arguments break like call arguments, and long named arguments can break after
`=` like an [assignment](#assignment).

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
clause's types still overflow, the keyword stands alone and each type goes on
its own line one level deeper. The opening `{` ends the header's last line.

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

Members go one per line with a blank line between them, except consecutive field
declarations, which keep the source's blank line or its absence. Empty bodies
print as `{}` unless they hold comments. Redundant semicolons between members
are removed without losing comments.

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

Enum constants go one per line. Without members, every constant ends with a
comma (including the last) and a trailing semicolon is removed. With members,
the last constant ends with `;`, followed by a blank line and the members. If a
comment sits on the trailing comma or semicolon, both stay as written.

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
next line one level deeper, and if its types overflow, each type goes on its own
line one level deeper.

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
first moves to its own line one level deeper.

```java
final @Nullable String shortName =
  computeCreationUserAgentForTheCurrentRequestAndSession(request, session);

int firstFieldVariable = 1,
  secondFieldVariable = 2,
  thirdFieldVariable = provider();
```

## Statements

### Blocks

Statements go one per line, keeping existing blank lines (at most one). Empty
semicolons inside blocks and switch groups are removed along with their tokens
while preserving comments, except a switch group's sole semicolon.

### Control flow

Single-statement bodies of `if`, `else`, `while`, `do`, `for`, and enhanced
`for` are wrapped in braces. `else if` chains stay flat. `} else {`,
`} while (...);`, `} catch (...) {`, and `} finally {` share the line with the
closing brace.

Overflowing conditions break inside their parentheses (`(` ends the line and `)`
returns to the statement's indentation). Overflowing `for` headers put each of
the three parts on its own line (`for (;;)` when empty). Labels go on their own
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

Switch statements and switch expressions format the same way. Labels indent one
level inside `switch`, and statements of a `case ...:` group indent one level
further (a sole block stays on the label line: `case 1: {`).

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

`try` resources stay on one line if they fit, or break like a list with a
trailing semicolon removed. Resource initializers wrap like
[assignments](#assignment). Multi-catch types break inside the parentheses
before each `|`.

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
expressions.

If the whole expression fits on one line, it stays there. Otherwise, if the
value fits flat on the next line indented one level, it moves there. Otherwise,
if the value starts with a construct whose outer part would break on the next
line anyway (such as a call's argument list, a block lambda, an anonymous class,
or an array initializer), it stays on the operator's line and breaks in place.
Operator chains (`a && b`, `a + b`) and conditionals always move to the next
line when they break so their operands line up.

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
nested bitwise and shift operations get parentheses (`(a & b) | c`).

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
preceding arguments fit on the call's line without forcing breaks, the call
stays open on its line: the body breaks at the call's indentation and `)`
follows the body's closing line (`});`). Explicit type arguments print without
spaces (`this.<String>convert(x)`).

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
line only when that lets it fit, and otherwise stays attached and breaks its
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
(`x -> x`). Multi-parameter lists break like a list, and `()` never breaks.
Method references print without spaces (`String::length`, `int[]::new`).

```java
Function<String, Integer> length = text -> text.length();
BinaryOperator<Integer> sum = (left, right) -> left + right;
Runnable task = () -> {};
Supplier<String> name = User::name;
```

### Arrays

Single-line array initializers have spaces inside the braces (`{ "a", "b" }`),
and empty ones print as `{}`. Broken initializers put one element per line with
a trailing comma and `}` on its own line. A trailing comma in the source keeps
the initializer broken.

```java
String[] pair = new String[] { "a", "b" };
int[] empty = new int[] {};
String[] labels = {
  "a very long label that forces the initializer to break across lines",
  "another very long label that keeps each item on its own line",
};
```

### Other expressions

Casts print as `(String) value` or `(Runnable & AutoCloseable) value`, with
overflowing values following the [assignment](#assignment) rule. Unary operators
attach to their operand (`!ready`, `-x`, `i++`), inserting a space only where
two operators would merge (`- -x`). Literals and text blocks print byte for byte
as written, and the line holding a text block always breaks around it.

### Types

Type annotations stay inline (`java.util.@Marker List<@Marker String>`). Type
arguments have no spaces inside `<>` and break like a list. Wildcards print as
`? extends Number` and `? super T`, and intersection bounds break before `&`.

## Comments

Comments stay next to the code they describe and keep their text unchanged,
aside from leading `*` alignment in block comments, trailing whitespace removal,
and [doc-comment reflow](#doc-comments).

- Own-line comments stay on their own line at the indentation of the code below
  them, preserving a trailing blank line.
- End-of-line comments stay at the end of their line. A `,` or `;` after an
  end-of-line comment moves before it so punctuation never starts a line.
- Inline block comments stay inline with spaces around them, except directly
  inside brackets or next to `.`, `::`, `@`, `,`, or `;`.
- A non-inline comment between a declaration or control-flow header and `{`
  moves to the first line inside the body (except a `/**` comment before a type
  body with members, which stays before `{` so it does not document the first
  member).
- An end-of-line comment after an operator, keyword, or `->` stays on that line
  while the value continues one level deeper on the next line.
- Comments inside an otherwise empty body or list go inside the delimiters one
  per line, one level deeper.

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

When Jolt moves a `///` comment next to another `///` comment (such as from
before `{` into a class body), it adds a blank line so they do not merge into
one Markdown doc comment:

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

Jolt reflows Javadoc (`/** ... */`) and Markdown (`///`) doc comments that stand
on their own lines, filling paragraphs to the line width while keeping what
javadoc reads unchanged.

Paragraphs fill to the line width, counting the comment's indentation and the
`*` prefix. A single-paragraph comment with no block tags prints on one line
(`/** Text. */`) when it fits; otherwise `/**` and `*/` get their own lines.

Block tags (`@param`, `@return`, `@throws`, and so on) start on their own lines
after a blank line before the first tag, with wrapped continuation lines
indented by 4 spaces.

Blank lines separate `<p>`, lists (`<ul>`, `<ol>`, `<dl>`), headings, `<pre>`,
and `<table>`. `<p>` joins the text after it, while `</p>` and `</li>` join the
text before them. List items indent by 2 spaces with wrapped lines indented 4
more.

`<pre>`, `<table>`, raw-text HTML elements (`<script>`, `<style>`, `<textarea>`,
`<title>`), `{@code ...}`, `{@literal ...}`, `{@snippet ...}`, `{@value ...}`,
HTML comments, plain-text lists, and aligned ASCII art keep their exact text and
line breaks. Multi-line references like `{@link Map#put(Object, Object)}` join
onto one line.

Jolt leaves a doc comment's text as written (realigning only its `*` margin)
when it shares a line with code, is a banner (`/***`), is a file header before
`package` or imports, sits inside `@formatter:off`, or contains constructs whose
javadoc reading depends on raw whitespace (such as `\uXXXX` escapes or malformed
tags).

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
as ordinary line comments and left as written.

Jolt preserves the shared prefix (`///` or `///` when written with no space,
such as `///CLOVER:OFF`). Paragraphs fill to the line width while avoiding line
breaks that would start a Markdown block (`#`, `-`, `>`, fences, tables) or
split inline code, links, or `{@code ...}` tags. Hard breaks (two trailing
spaces or `\`) are kept.

Lists, headings, fenced and indented code blocks, block quotes, tables, HTML
blocks, and thematic breaks keep their lines as written. Block tags start after
a blank line, with wrapped lines flush with the `///` frame so they cannot
become indented code blocks.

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

Ignored items print byte for byte as written, shifted only to match the
surrounding indentation (text blocks are never shifted). Markers only apply
between sibling items in the same body or at the top level; a marker inside an
expression or mismatched across bodies has no effect. An `off` marker with no
matching `on` lasts to the end of its body or file.

```java
// @formatter:off
int x=       1+2;
int[] identity = {1,0,
                  0,1};
// @formatter:on
int y = 3;
```

## Code with syntax errors

By default, the CLI and dprint plugin refuse files with syntax errors. With
`--format-with-errors`, Jolt formats every cleanly parsed part using the rules
above and prints malformed regions as written, without synthesizing tokens or
dropping source text.
