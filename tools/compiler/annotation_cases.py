"""Declaration, use-site, retention and reflection checks for JLS §§9.6–9.7."""

from cases import Case


def annotations():
    yield from annotation_resolution()
    yield from package_annotations()
    yield Case(
        "annotation-bridge-visibility",
        {
            "Main.java": """
                public class Main extends Hidden {
                    public static void main(String[] args) throws Exception {
                        var method = Main.class.getDeclaredMethod("read", String.class);
                        System.out.println(method.isBridge());
                        System.out.println(method.getAnnotation(Deprecated.class).since());
                        System.out.println(method.getParameters()[0].isSynthetic());
                        System.out.println(method.getParameters()[0].getModifiers());
                        System.out.println(method.invoke(new Main(), "bridge"));
                    }
                }
            """,
            "Hidden.java": """
                import java.lang.annotation.*;
                @Retention(RetentionPolicy.RUNTIME)
                @Target({ElementType.METHOD, ElementType.PARAMETER, ElementType.TYPE_USE})
                @interface Mark { String value(); }
                @Target({ElementType.METHOD, ElementType.PARAMETER})
                @interface Invisible {}
                class Hidden {
                    static final String VERSION = "2" + ".0";
                    @Deprecated(since = VERSION) @Mark("method") @Invisible
                    public String read(@Mark("param") @Invisible final String s) { return s; }
                    /** @deprecated use read */
                    public String legacy() { return ""; }
                }
            """,
        },
    )
    yield Case(
        "annotation-bridge-override",
        {
            "Main.java": """
                import java.lang.annotation.*;
                @Retention(RetentionPolicy.RUNTIME)
                @Target({ElementType.METHOD, ElementType.TYPE_USE, ElementType.PARAMETER})
                @interface Tag { String value(); }
                interface Op<T> { @Tag("base") T copy(T s); }
                interface Read<T> { T text(); }
                record Entry(@Tag("component") String text) implements Read<String> {}
                public class Main implements Op<String> {
                    @Override @Deprecated @Tag("child")
                    public String copy(@Tag("arg") String s) { return s; }
                    public static void main(String[] args) throws Exception {
                        class Local implements Op<String> {
                            @Tag("local") public String copy(String s) { return s; }
                        }
                        System.out.println(Main.class.getDeclaredMethod("copy", Object.class)
                            .getAnnotation(Tag.class).value());
                        System.out.println(Local.class.getDeclaredMethod("copy", Object.class)
                            .getAnnotation(Tag.class).value());
                        Main inherited = new Main() {};
                        System.out.println(inherited.getClass().getDeclaredMethod("copy", Object.class)
                            .getAnnotation(Tag.class).value());
                        Read<String> r = new Entry("value");
                        System.out.println(r.text());
                    }
                }
            """,
        },
    )
    yield Case(
        "annotation-lambda",
        {
            "Example.java": """
                import java.lang.annotation.*;
                import java.util.List;
                import java.util.function.*;
                @Target(ElementType.PARAMETER)
                @Retention(RetentionPolicy.RUNTIME)
                @interface P {}
                @Target(ElementType.TYPE_USE)
                @Retention(RetentionPolicy.RUNTIME)
                @interface T {}
                @Target({ElementType.PARAMETER, ElementType.TYPE_USE})
                @interface Both {}
                public class Example {
                    public static Function<String, String> f(int capture) {
                        return (@P @T @Both final String s) -> s + capture;
                    }
                    public static Function<String, String> g() {
                        return (@P @Both var s) -> s;
                    }
                    public static BiFunction<String, List<String>, String> h(long capture) {
                        return (@P @Both String x, @T List<@T String> y) -> x + capture;
                    }
                    public static Function<int[], Integer> i() {
                        return (@T int @Both ... nums) -> nums.length;
                    }
                }
            """
        },
        main="Client",
        client="""
            import java.lang.classfile.*;
            import java.util.*;
            public class Client {
                static String describe(MethodModel m, TypeAnnotation a) {
                    var target = (TypeAnnotation.FormalParameterTarget) a.targetInfo();
                    String text = m.methodType().stringValue() + a.annotation().className().stringValue()
                            + target.formalParameterIndex();
                    for (var step : a.targetPath()) {
                        text += "/" + step.typePathKind().name() + ":" + step.typeArgumentIndex();
                    }
                    return text;
                }
                public static void main(String[] args) throws Exception {
                    var file = ClassFile.of().parse(Example.class.getResourceAsStream("Example.class").readAllBytes());
                    var rows = new ArrayList<String>();
                    for (var m : file.methods()) {
                        if (!m.methodName().stringValue().startsWith("lambda$")) continue;
                        if (m.findAttribute(Attributes.runtimeVisibleParameterAnnotations()).isPresent()
                                || m.findAttribute(Attributes.runtimeInvisibleParameterAnnotations()).isPresent()) {
                            throw new IllegalStateException();
                        }
                        var runtime = m.findAttribute(Attributes.runtimeVisibleTypeAnnotations());
                        if (runtime.isPresent()) {
                            for (var a : runtime.get().annotations()) rows.add("runtime " + describe(m, a));
                        }
                        var hidden = m.findAttribute(Attributes.runtimeInvisibleTypeAnnotations());
                        if (hidden.isPresent()) {
                            for (var a : hidden.get().annotations()) rows.add("class " + describe(m, a));
                        }
                    }
                    Collections.sort(rows);
                    System.out.println(rows);
                    System.out.println(Example.f(5).apply("x"));
                    System.out.println(Example.i().apply(new int[]{1, 2, 3}));
                }
            }
        """,
    )
    # Compare Code annotations separately from the API. Branch widths and
    # constant pool indices can differ, so resolve labels to opcodes and
    # exception indices to caught types before comparing sorted entries.
    yield Case(
        "annotation-code",
        {
            "Example.java": """
                import java.lang.annotation.*;
                import java.util.function.*;
                import java.util.List;
                @Target(ElementType.TYPE_USE)
                @Retention(RetentionPolicy.RUNTIME)
                @interface Visible {}
                @Target(ElementType.TYPE_USE)
                @interface Hidden {}
                @Target(ElementType.TYPE_USE)
                @Retention(RetentionPolicy.SOURCE)
                @interface Source {}
                @Target({ElementType.TYPE_USE, ElementType.LOCAL_VARIABLE})
                @interface Local {}
                public class Example {
                    <T> Example(T t) {}
                    Example() { <@Visible String>this("ok"); }
                    static Example run(long x) { return new <@Hidden Long>Example(x); }
                    static <T> void pass() {}
                    static Object consume(Object obj) { return obj; }
                    class Inner<T> {}
                    void run(float x) {
                        Supplier<Inner<String>> make = @Visible Example.Inner<@Hidden String>::new;
                        Object anonymous = new @Visible Inner<@Hidden String>() {};
                    }
                    static void run(String value) {
                        Runnable f = @Visible Example::<@Hidden List<@Visible String>>pass;
                        Function<String, Example> g = @Hidden Example::<@Visible String>new;
                        Function<List<String>, Integer> size = @Hidden List<@Visible String>::size;
                        IntFunction<int[]> h = int @Visible []::new;
                        Supplier<String> name = value::<@Hidden String>toString;
                    }
                    static void run(int x) {
                        @Local var inferred = x;
                        @Hidden int last = inferred;
                    }
                    static int run(double x) {
                        return (@Visible int) x;
                    }
                    static String run() {
                        return (@Visible String) null;
                    }
                    static int run(boolean flag) {
                        @Hidden int delayed;
                        if (flag) delayed = 1;
                        else delayed = 2;
                        return (@Visible int) delayed;
                    }
                    static Object run(Object obj) throws java.io.IOException {
                        @Visible String @Hidden [] items = new @Hidden String @Visible [2];
                        @Hidden String text = (@Visible String) obj;
                        Example.<java.util.List<@Visible String @Hidden []>>pass();
                        try (java.io.@Visible ByteArrayInputStream in =
                                new java.io.@Hidden ByteArrayInputStream(new byte[1])) {
                            if (in.read() < 0) return consume(new @Hidden Object());
                        }
                        try {} catch (@Visible RuntimeException unused) {}
                        try {
                            if (obj instanceof @Visible String) {
                                items[0] = new @Hidden String(text);
                                return new @Source Object();
                            }
                        } catch (@Hidden NullPointerException | @Visible IllegalArgumentException ex) {
                            return ex;
                        }
                        return new java.lang.@Visible String[1];
                    }
                }
            """
        },
        main="Client",
        client="""
            import java.lang.classfile.*;
            import java.lang.classfile.attribute.*;
            import java.util.*;
            public class Client {
                static String describe(CodeAttribute code, TypeAnnotation a) {
                    TypeAnnotation.TargetInfo target = a.targetInfo();
                    String text = a.annotation().className().stringValue() + target.targetType().name();
                    if (target instanceof TypeAnnotation.OffsetTarget t) {
                        text += ":" + (code.codeArray()[code.labelToBci(t.target())] & 255);
                    } else if (target instanceof TypeAnnotation.TypeArgumentTarget t) {
                        text += ":" + (code.codeArray()[code.labelToBci(t.target())] & 255) + ":" + t.typeArgumentIndex();
                    } else if (target instanceof TypeAnnotation.CatchTarget t) {
                        text += ":" + code.exceptionHandlers().get(t.exceptionTableIndex()).catchType().get().asInternalName();
                    } else if (target instanceof TypeAnnotation.LocalVarTarget t) {
                        for (var range : t.table()) {
                            if (code.labelToBci(range.startLabel()) >= code.labelToBci(range.endLabel())) {
                                throw new IllegalArgumentException();
                            }
                            text += ":" + range.index();
                        }
                    }
                    for (var step : a.targetPath()) {
                        text += "/" + step.typePathKind().name() + ":" + step.typeArgumentIndex();
                    }
                    return text;
                }
                public static void main(String[] args) throws Exception {
                    var file = ClassFile.of().parse(Example.class.getResourceAsStream("Example.class").readAllBytes());
                    for (var m : file.methods()) {
                        if (!m.methodName().stringValue().equals("run")
                                && !m.methodName().stringValue().equals("<init>")) continue;
                        CodeAttribute code = m.findAttribute(Attributes.code()).get();
                        var rows = new ArrayList<String>();
                        var runtime = code.findAttribute(Attributes.runtimeVisibleTypeAnnotations());
                        if (runtime.isPresent()) {
                            for (var a : runtime.get().annotations()) rows.add("runtime " + describe(code, a));
                        }
                        var hidden = code.findAttribute(Attributes.runtimeInvisibleTypeAnnotations());
                        if (hidden.isPresent()) {
                            for (var a : hidden.get().annotations()) rows.add("class " + describe(code, a));
                        }
                        Collections.sort(rows);
                        System.out.println(rows);
                    }
                }
            }
        """,
    )
    yield Case(
        "annotation-created-types",
        {
            "Factory.java": """
                import java.lang.annotation.*;
                @Target(ElementType.TYPE_USE) @interface Mark {}
                class Outer {
                    class Member<E> {}
                }
                class Factory {
                    Object anonymous = new @Mark Runnable() {
                        public void run() {}
                    };
                    Object member(Outer outer) {
                        return outer.new @Mark Member<@Mark String>();
                    }
                }
            """
        },
        main=None,
    )
    yield Case(
        "annotation-type-signatures",
        {
            "Example.java": """
                import java.lang.annotation.*;
                import java.util.List;
                @Target(ElementType.TYPE_USE)
                @Retention(RetentionPolicy.RUNTIME)
                @interface Mark { int value(); }
                @Target({ElementType.TYPE_USE, ElementType.PARAMETER, ElementType.FIELD})
                @interface Both {}
                @Target(ElementType.TYPE_PARAMETER) @interface Variable {}
                @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.SOURCE)
                @interface Erased {}
                class Parent<T> {}
                public class Example<@Variable X extends @Mark(1) Number & @Mark(2) Runnable>
                    extends @Mark(3) Parent<@Mark(4) X> implements @Mark(5) Runnable {
                    @Both @Mark(6) String @Mark(7) [] first, alias;
                    @Both @Mark(6) String @Mark(7) [] second @Mark(8) [];
                    List<@Mark(9) ? extends @Mark(10) String @Mark(11) []> names;
                    java.lang.@Mark(12) String qualified;
                    @Mark(13) Example() {}
                    public void run(@Mark(14) Example<@Mark(15) X> this) {}
                    <@Mark(16) T extends @Mark(17) Runnable> @Mark(18) T result(
                        @Both @Erased @Mark(19) T value, Object @Mark(20) ... rest)
                        throws @Mark(21) Exception { return value; }
                }
            """
        },
        main="Client",
        client="""
            public class Client {
                public static void main(String[] args) throws Exception {
                    var c = Example.class;
                    System.out.println(c.getAnnotatedSuperclass().getAnnotation(Mark.class).value());
                    System.out.println(c.getDeclaredField("first").getAnnotatedType()
                        .getAnnotation(Mark.class).value());
                    System.out.println(c.getDeclaredMethod("run").getAnnotatedReceiverType()
                        .getAnnotation(Mark.class).value());
                    var method = c.getDeclaredMethod("result", Runnable.class, Object[].class);
                    System.out.println(method.getAnnotatedReturnType().getAnnotation(Mark.class).value());
                    System.out.println(method.getAnnotatedExceptionTypes()[0]
                        .getAnnotation(Mark.class).value());
                }
            }
        """,
    )
    yield Case(
        "annotation-type-nested",
        {
            "Main.java": """
                import java.lang.annotation.*;
                @Target(ElementType.TYPE_USE) @Repeatable(Tags.class)
                @interface Tag { int value(); }
                @Target(ElementType.TYPE_USE) @interface Tags { Tag[] value(); }
                enum Color { @Tag(15) RED, BLUE }
                class Outer<T> { class Member<U> {} }
                class Main {
                    class Nested {
                        @Tag(8) Nested(@Tag(9) Main Main.this) {}
                        void run(@Tag(10) Main.@Tag(11) Nested this) {}
                    }
                    Outer<@Tag(12) String>.@Tag(13) Member<@Tag(14) String> member;
                    @Tag(1) Main.@Tag(2) Nested qualified;
                    @Tag(3) Nested simple;
                    java.util.List<@Tag(4) @Tag(5) String> repeat;
                    @Tag(6) String result() @Tag(7) [] { return null; }
                    <T> @Deprecated T identity(T x) { return x; }
                }
            """
        },
        main=None,
    )
    yield Case(
        "annotation-reflection",
        {
            "Example.java": """
                @Tag(value = "type", number = 6 * 7, nested = @Note("edited"),
                    classes = {String.class, int[][].class, void.class})
                @Deprecated(since = "25", forRemoval = true)
                public class Example {
                    @Tag("field") public int first, second;
                    @Tag("constructor") public Example() {}
                    @Tag("method") public void run(int n, @Tag("parameter") String text) {}
                }
            """,
            "Tag.java": """
                import java.lang.annotation.*;
                @Retention(RetentionPolicy.RUNTIME)
                @Target({ElementType.TYPE, ElementType.FIELD, ElementType.PARAMETER,
                         ElementType.CONSTRUCTOR, ElementType.METHOD})
                @Documented @Inherited
                public @interface Tag {
                    String value();
                    int number() default 1 + 2;
                    Note nested() default @Note("original");
                    Class<?>[] classes() default String.class;
                    Class<? extends Number> bound() default Integer.class;
                    ElementType kind() default ElementType.METHOD;
                }
            """,
            "Note.java": """
                import java.lang.annotation.*;
                @Retention(RetentionPolicy.RUNTIME)
                @Target({})
                public @interface Note { String value(); }
            """,
        },
        main="Client",
        client="""
            import java.util.Arrays;
            public class Client {
                public static void main(String[] args) throws Exception {
                    var cls = Example.class;
                    var tag = cls.getAnnotation(Tag.class);
                    System.out.println(tag.value() + tag.number() + tag.nested().value());
                    System.out.println(Arrays.toString(tag.classes()));
                    System.out.println(tag.bound() + " " + tag.kind());
                    var dep = cls.getAnnotation(Deprecated.class);
                    System.out.println(dep.since() + dep.forRemoval());
                    System.out.println(Tag.class.getMethod("number").getDefaultValue());
                    System.out.println(cls.getConstructor().getAnnotation(Tag.class).value());
                    System.out.println(cls.getField("first").getAnnotation(Tag.class).value());
                    System.out.println(cls.getField("second").getAnnotation(Tag.class).nested().value());
                    var method = cls.getMethod("run", int.class, String.class);
                    System.out.println(method.getAnnotation(Tag.class).value());
                    System.out.println(method.getParameters()[1].getAnnotation(Tag.class).value());
                }
            }
        """,
    )
    yield Case(
        "annotation-retention",
        {
            "Main.java": r"""
                import java.lang.annotation.*;
                @Retention(RetentionPolicy.SOURCE) @interface Gone {}
                @interface Kept {
                    boolean flag() default false;
                    byte b() default -128;
                    char c() default '\uD800';
                    short s() default 32767;
                    int[] nums() default {1,2};
                    long l() default 9000000000L;
                    float f() default -0.0f;
                    double d() default 0.125;
                    String text() default "a\0b\uD800";
                }
                @Gone @Kept(nums=4) @SuppressWarnings({"unused", "deprecation"})
                class Main {
                    @Kept @Deprecated(since="1" + "2") String field;
                    @Kept @Gone void run(@Kept int a) {}
                }
            """
        },
        main=None,
    )
    yield Case(
        "annotation-enum",
        {
            "Main.java": """
                @Level(Severity.MEDIUM) class Main {}
                @interface Level { Severity value() default Severity.LOW; }
                enum Severity { LOW, @Deprecated(since="24") MEDIUM, HIGH }
            """
        },
        main=None,
    )
    yield Case(
        "annotation-repeatable",
        {
            "Main.java": """
                import java.lang.annotation.*;
                @Retention(RetentionPolicy.RUNTIME)
                @Repeatable(Tags.class)
                @interface Tag { String value(); }
                @Retention(RetentionPolicy.RUNTIME)
                @interface Tags { Tag[] value(); String owner() default "tags"; }
                @Tag("first") @Deprecated @Tag("second") @Tag("third")
                class Main {}
            """
        },
        main="Client",
        client="""
            public class Client {
                public static void main(String[] args) {
                    for (var t : Main.class.getAnnotationsByType(Tag.class)) {
                        System.out.println(t.value());
                    }
                    System.out.println(Main.class.getAnnotation(Tags.class).owner());
                }
            }
        """,
    )
    yield Case(
        "annotation-binary",
        {
            "Main.java": """
                @library.Label @library.Label("jar")
                public class Main {}
            """
        },
        main="Client",
        dependency="jar",
        client="""
            public class Client {
                public static void main(String[] args) {
                    for (var t : Main.class.getAnnotationsByType(library.Label.class)) {
                        System.out.println(t.value());
                    }
                }
            }
        """,
    )
    # Include the private backing field, which isn't part of the public API.
    yield Case(
        "annotation-record-propagation",
        {
            "Implicit.java": """
                import java.lang.annotation.*;
                import static java.lang.annotation.ElementType.*;
                @Retention(RetentionPolicy.RUNTIME)
                @Target({FIELD,METHOD,PARAMETER,RECORD_COMPONENT,TYPE_USE})
                @interface Mark { int value(); }
                @Retention(RetentionPolicy.RUNTIME) @Target(FIELD) @interface F {}
                @Retention(RetentionPolicy.RUNTIME) @Target(METHOD) @interface M {}
                @Retention(RetentionPolicy.RUNTIME) @Target(PARAMETER) @interface P {}
                @Retention(RetentionPolicy.RUNTIME) @Target(RECORD_COMPONENT) @interface R {}
                @Retention(RetentionPolicy.RUNTIME) @Target(TYPE_USE) @interface T {}
                @Retention(RetentionPolicy.RUNTIME) @interface Plain {}
                record Implicit(@Mark(1) @F @M @P @R @T @Plain @Deprecated String s) {}
                record Compact(@Mark(2) @F @M @P @R @T @Plain String s) {
                    @Plain Compact {}
                }
                record Explicit(@Mark(3) @F @M @P @R @T @Plain String s) {
                    Explicit(@Mark(4) String s) { this.s = s; }
                    @Override @Mark(5) public String s() { return s; }
                }
            """
        },
        main="Client",
        client="""
            import java.lang.reflect.*;
            import java.util.*;
            public class Client {
                static void dump(AnnotatedElement e) {
                    var labels = new ArrayList<String>();
                    for (var a : e.getDeclaredAnnotations()) labels.add(a.annotationType().getName());
                    Collections.sort(labels);
                    System.out.println(labels);
                    System.out.println(e.getAnnotation(Mark.class).value());
                }
                static void inspect(Class<?> type) throws Exception {
                    var component = type.getRecordComponents()[0];
                    var field = type.getDeclaredField("s");
                    var accessor = type.getDeclaredMethod("s");
                    var parameter = type.getDeclaredConstructor(String.class).getParameters()[0];
                    dump(component);
                    dump(component.getAnnotatedType());
                    dump(field);
                    dump(field.getAnnotatedType());
                    dump(accessor);
                    dump(accessor.getAnnotatedReturnType());
                    dump(parameter);
                    dump(parameter.getAnnotatedType());
                }
                public static void main(String[] args) throws Exception {
                    inspect(Implicit.class);
                    inspect(Compact.class);
                    inspect(Explicit.class);
                }
            }
        """,
    )
    yield Case(
        "annotation-record-paths",
        {
            "Row.java": """
                import java.lang.annotation.*;
                @Target(ElementType.TYPE_USE) @interface T {}
                @Retention(RetentionPolicy.SOURCE) @interface Gone {}
                @Repeatable(Tags.class) @interface Tag { int value(); }
                @interface Tags { Tag[] value(); }
                record Row<E>(int id, @Tag(1) @Tag(2) @Gone java.util.@T List<@T E @T []> names,
                              @Tag(3) @T int @T ... tail) {}
                @Target({ElementType.RECORD_COMPONENT, ElementType.TYPE_USE})
                @interface Prefix {}
                record Qualified(@Prefix java.lang.String text) {
                    Qualified(String text) { this.text = text; }
                    public String text() { return text; }
                }
            """
        },
        main=None,
    )
    for name, reason, src in [
        (
            "lambda-target",
            "annotation.type.not.applicable",
            "import java.lang.annotation.*; @Target(ElementType.FIELD) @interface F {} class C { java.util.function.IntConsumer c = (@F int value) -> {}; }",
        ),
        (
            "record-target",
            "annotation.type.not.applicable",
            "import java.lang.annotation.*; @Target(ElementType.TYPE) @interface A {} record R(@A int n) {}",
        ),
        (
            "record-scope",
            "type.annotation.inadmissible",
            "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A {} record R(@A java.lang.String s) {}",
        ),
        (
            "record-varargs",
            "varargs.invalid.trustme.anno",
            "record R(@SafeVarargs int... n) {}",
        ),
        (
            "inferred-local",
            "annotation.type.not.applicable",
            "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A {} class C { void f() { @A var n = 1; } }",
        ),
        (
            "local-dimension",
            "duplicate.annotation.missing.container",
            "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A {} class C { void f() { String @A @A [] s; } }",
        ),
        (
            "new-target",
            "annotation.type.not.applicable.to.type",
            "@interface A {} class C { Object o = new @A int[1]; }",
        ),
        (
            "folded-cast",
            "annotation.type.not.applicable.to.type",
            "@interface A {} class C { static final int I = (@A int) 1.5; }",
        ),
        (
            "invocation-target",
            "annotation.type.not.applicable.to.type",
            "@interface A {} class C { <T> void f() {} void g() { this.<@A String>f(); } }",
        ),
        (
            "catch-target",
            "annotation.type.not.applicable",
            "import java.lang.annotation.*; @Target(ElementType.FIELD) @interface A {} class C { void f() { try {} catch (@A RuntimeException ex) {} } }",
        ),
        (
            "package-file",
            "pkg.annotations.sb.in.package-info.java",
            "@Deprecated package example;",
        ),
        (
            "void-return",
            "annotation.type.not.applicable",
            "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A {} class C { @A void m() {} }",
        ),
        (
            "source-scope",
            "type.annotation.inadmissible",
            "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.SOURCE) @interface A {} class C { @A java.lang.String value; }",
        ),
        (
            "unrestricted-type",
            "annotation.type.not.applicable.to.type",
            "@interface A {} class C { java.util.List<@A String> values; }",
        ),
        (
            "enum-scope",
            "cant.resolve",
            "@interface A { E value(); } @A(RED) enum E { RED }",
        ),
        (
            "receiver-shadow",
            "incorrect.receiver.type",
            "class C<T> { <T> void m(C<T> this) {} }",
        ),
        (
            "receiver",
            "incorrect.receiver.type",
            "class C { void m(Object this) {} }",
        ),
        (
            "container",
            "invalid.repeatable.annotation.value.return",
            "import java.lang.annotation.*; @Repeatable(B.class) @interface A {} @interface B { A value(); }",
        ),
        (
            "functional",
            "bad.functional.intf.anno.1",
            "@FunctionalInterface class Bad {}",
        ),
        (
            "clash",
            "intf.annotation.member.clash",
            "@interface A { String clone(); }",
        ),
        (
            "parameters",
            "intf.annotation.members.cant.have.params",
            "@interface A { int f(int x); }",
        ),
        (
            "required",
            "annotation.missing.default.value",
            "@interface A { int n(); } @A class C {}",
        ),
        (
            "duplicate",
            "duplicate.annotation.member.value",
            '@Deprecated(since="a", since="b") class C {}',
        ),
        ("target", "annotation.type.not.applicable", "@Override class C {}"),
        ("default", "prob.found.req", "@interface A { byte n() default 128; }"),
        (
            "type",
            "invalid.annotation.member.type",
            "@interface A { Object n(); }",
        ),
        (
            "dimension",
            "invalid.annotation.member.type",
            "@interface A { int[][] n(); }",
        ),
        (
            "cycle",
            "cyclic.annotation.element",
            "@interface A { B b(); } @interface B { A a(); }",
        ),
        (
            "enum-value",
            "enum.annotation.must.be.enum.constant",
            "import java.lang.annotation.*; @Retention(null) @interface A {}",
        ),
        (
            "nonconstant",
            "expression.not.allowable.as.annotation.value",
            '@interface A { int n() default Integer.parseInt("1"); }',
        ),
        (
            "bad-class",
            "prob.found.req",
            "@interface A { Class<? extends Number> n() default String.class; }",
        ),
    ]:
        yield Case("annotation-" + name, {"Bad.java": src}, None, reason)


def package_annotations():
    yield Case(
        "annotation-package-runtime",
        {
            "app/package-info.java": """
                @Tag(PREFIX + "one")
                @Tag("two")
                @Deprecated(since = "3")
                @Invisible
                package app;

                import meta.Tag;
                import static meta.Tag.PREFIX;
                @interface Invisible {}
            """,
            "meta/Tag.java": """
                package meta;
                import java.lang.annotation.*;
                @Retention(RetentionPolicy.RUNTIME)
                @Target(ElementType.PACKAGE)
                @Repeatable(Tags.class)
                public @interface Tag {
                    String PREFIX = "test-";
                    String value();
                }
            """,
            "meta/Tags.java": """
                package meta;
                import java.lang.annotation.*;
                @Retention(RetentionPolicy.RUNTIME)
                @Target(ElementType.PACKAGE)
                public @interface Tags { Tag[] value(); }
            """,
            "app/Main.java": """
                package app;
                public class Main {
                    public static void main(String[] args) {
                        Package p = Main.class.getPackage();
                        for (meta.Tag tag : p.getAnnotationsByType(meta.Tag.class)) {
                            System.out.println(tag.value());
                        }
                        System.out.println(p.getAnnotation(Deprecated.class).since());
                        System.out.println(p.isAnnotationPresent(Invisible.class));
                    }
                }
            """,
        },
        "app.Main",
    )
    yield Case(
        "annotation-package-source",
        {
            "p/package-info.java": """
                @Mark package p;
                import java.lang.annotation.*;
                @Target(ElementType.PACKAGE)
                @Retention(RetentionPolicy.SOURCE)
                @interface Mark {}
            """,
            "q/package-info.java": "/** Documentation only. */ package q;",
            "Main.java": """
                public class Main {
                    public static void main(String[] args) throws Exception {
                        Class<?> info = Class.forName("p.package-info");
                        System.out.println(info.isInterface() && info.isSynthetic());
                        System.out.println(info.getDeclaredAnnotations().length);
                        try { Class.forName("q.package-info"); }
                        catch (ClassNotFoundException e) { System.out.println("absent"); }
                    }
                }
            """,
        },
    )
    for label, source, code in [
        ("target", "@Override", "annotation.type.not.applicable"),
        ("unknown", "@Missing", "cant.resolve"),
        (
            "duplicate",
            "@Deprecated\n@Deprecated",
            "duplicate.annotation.missing.container",
        ),
        ("element", "@Deprecated(value = 2)", "cant.resolve.location.args"),
    ]:
        yield Case(
            f"annotation-package-{label}",
            {"p/package-info.java": source + "\npackage p;"},
            None,
            code,
        )
    yield Case(
        "annotation-package-conflict",
        {
            "one/package-info.java": "@Deprecated package p;",
            "two/package-info.java": "@Deprecated package p;",
        },
        None,
        "already.annotated",
    )
    yield Case(
        "annotation-package-type",
        {
            "p/nested/api/package-info.java": "@Deprecated\npackage p.nested.api;",
            "p/nested.java": "package p;\npublic class nested {}",
        },
        None,
        "clash.with.pkg.of.same.name",
    )
    yield Case(
        "annotation-package-unnamed",
        {
            "p/package-info.java": "@Deprecated package p;",
            "p.java": "public class p {}",
        },
        None,
    )


def annotation_resolution():
    yield Case(
        "annotation-static-application",
        {
            "Main.java": """
                import java.lang.annotation.*;
                import java.util.Map;
                @Target(ElementType.TYPE_USE)
                @Retention(RetentionPolicy.RUNTIME)
                @interface Tag { int value(); }
                @Target({ElementType.FIELD, ElementType.TYPE_USE})
                @interface Both {}
                class Outer<T> {
                    static class Member<U> { class Child {} }
                }
                class Main {
                    @Both Map<String, String>.@Tag(1) Entry<@Tag(2) String, Integer> entry;
                    Outer<String>.@Tag(3) Member<Long>.@Tag(4) Child child;
                }
            """
        },
        main="Client",
        client="""
            import java.lang.reflect.*;
            public class Client {
                public static void main(String[] args) throws Exception {
                    var entry = (AnnotatedParameterizedType)
                        Main.class.getDeclaredField("entry").getAnnotatedType();
                    System.out.println(entry.getAnnotation(Tag.class).value());
                    var key = entry.getAnnotatedActualTypeArguments()[0];
                    System.out.println(key.getAnnotation(Tag.class).value());
                    var child = Main.class.getDeclaredField("child").getAnnotatedType();
                    System.out.println(child.getAnnotatedOwnerType().getAnnotation(Tag.class).value());
                    System.out.println(child.getAnnotation(Tag.class).value());
                }
            }
        """,
    )
    for name, reason, annotation, members in [
        (
            "empty",
            "invalid.repeatable.annotation",
            "@Repeatable",
            "Tag[] value();",
        ),
        (
            "no-value",
            "invalid.repeatable.annotation.no.value",
            "@Repeatable(Tags.class)",
            "Tag[] tags();",
        ),
        (
            "missing-default",
            "duplicate.annotation.invalid.repeated",
            "@Repeatable(Tags.class)",
            "Tag[] value(); int n();",
        ),
        (
            "scalar",
            "invalid.repeatable.annotation.value.return",
            "@Repeatable(Tags.class)",
            "Tag value();",
        ),
    ]:
        yield Case(
            "annotation-repeated-" + name,
            {
                "Bad.java": f"""
                    import java.lang.annotation.*;
                    {annotation}
                    @interface Tag {{}}
                    @interface Tags {{ {members} }}
                    @Tag
                    @Deprecated
                    @Tag
                    class Bad {{}}
                """
            },
            None,
            reason,
        )
    for name, reason, body in [
        (
            "unannotated-static",
            "cant.select.static.class.from.param.type",
            "Map<String, Integer>.Entry<String, Integer> value;",
        ),
        (
            "raw-static",
            "cant.select.static.class.from.param.type",
            "Map<String, Integer>.@Use Entry value;",
        ),
        (
            "annotated-qualifier",
            "type.annotation.inadmissible",
            "@Use Map<String, String>.@Use Entry<String, String> value;",
        ),
        (
            "source-qualifier",
            "type.annotation.inadmissible",
            """@Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.SOURCE) @interface Gone {}
                    @Gone Map<String, String>.@Use Entry<String, String> value;""",
        ),
        (
            "annotated-package",
            "cant.resolve.location",
            "java.@Use lang.String value;",
        ),
        (
            "package-in-argument",
            "cant.resolve.location",
            """@Use java.lang.String field;
                    java.util.List<@Use java.lang.String> values;""",
        ),
        (
            "anonymous-supertype",
            "annotation.type.not.applicable.to.type",
            """Object array = new @Declaration int[1];
                    Object anonymous = new @Declaration Object() {};""",
        ),
        (
            "instance-before-method",
            "duplicate.annotation.missing.container",
            """Object first = new @Use @Use Object();
                    Object method() { return new @Use @Use Object(); }""",
        ),
        (
            "literal",
            "no.annotations.on.dot.class",
            """Object first = @Use String.class;
                    Object second = @Use int.class;""",
        ),
        (
            "literal-array",
            "no.annotations.on.dot.class",
            "Object value = String @Use [].class;",
        ),
    ]:
        yield Case(
            "annotation-" + name,
            {
                "Bad.java": f"""
                    import java.lang.annotation.*;
                    import java.util.Map;
                    @Target(ElementType.TYPE_USE) @interface Use {{}}
                    @interface Declaration {{}}
                    class Bad {{
                        {body}
                    }}
                """
            },
            None,
            reason,
        )
