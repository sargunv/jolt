"""Declaration, use-site, retention and reflection checks for JLS §§9.6–9.7."""

from cases import Case


def annotations():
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
    for name, reason, src in [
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
