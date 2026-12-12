"""Java intersection casts and functional descriptors (JLS §§4.9, 9.8, 15.16)."""

from cases import invalid, program


def intersection_cases():
    yield program(
        "intersection-cast",
        """
        Object source = new Both();
        var value = (@Use(1) Left & @Use(2) Right) read(source);
        System.out.println(value.left() + value.right());
        System.out.println(count);
        try {
            Object wrong = (Left & Right) read(new LeftOnly());
            System.out.println(wrong);
        } catch (ClassCastException expected) {
            System.out.println(count);
        }
        Object boxed = (java.io.Serializable & Comparable<Integer>) 42;
        System.out.println(boxed);
        """,
        """
        @java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE)
        @interface Use { int value(); }
        interface Left { default int left() { return 20; } }
        interface Right { default int right() { return 22; } }
        static class Both implements Left, Right {}
        static class LeftOnly implements Left {}
        static int count;
        static Object read(Object value) { count++; return value; }
        """,
    )
    yield program(
        "intersection-markers",
        """
        int base = 40;
        var f = (Object & Tagged & Op & Flag) (n -> base + n);
        System.out.println(f.tag() + f.apply(2));
        System.out.println(f instanceof Flag);
        Op g = (Flag & Op) Math::abs;
        System.out.println(g.apply(-42));
        System.out.println(g instanceof Flag);
        """,
        """
        interface Flag {}
        interface Tagged { default String tag() { return "tag="; } }
        interface Op { int apply(int n); }
        """,
    )
    yield program(
        "intersection-bridge",
        """
        Object f = (Strings & Text) String::trim;
        Generic<String> a = (Generic<String>) f;
        Text b = (Text) f;
        System.out.println(a.apply("  a"));
        System.out.println(b.apply("b  "));
        Object g = (Wide & Narrow) () -> "answer";
        System.out.println(((Wide) g).get());
        System.out.println(((Narrow) g).get());
        """,
        """
        interface Generic<T> { T apply(T t); }
        interface Strings extends Generic<String> {}
        interface Text { String apply(String s); }
        interface Wide { Object get(); }
        interface Narrow { String get(); }
        """,
    )
    yield program(
        "intersection-inherited",
        """
        Combined f = String::strip;
        Generic<String> a = f;
        Text b = f;
        System.out.println(a.apply(" x "));
        System.out.println(b.apply(" y "));
        """,
        """
        interface Generic<T> { T apply(T x); }
        interface Text { String apply(String x); }
        @FunctionalInterface interface Combined extends Generic<String>, Text {}
        """,
    )
    yield program(
        "intersection-generic-bound",
        """
        call(Main::print);
        consume(Main::echo);
        """,
        """
        interface Parent { void show(); }
        interface Left extends Parent { void apply(); }
        interface Right extends Parent { default void show() { System.out.println(2); } }
        static <T extends Object & Left & Right> void call(T value) {
            value.apply();
            value.show();
        }
        static void print() { System.out.println(1); }
        static void echo(String value) { System.out.println(value); }
        static <T extends Object & java.io.Serializable & java.util.function.Consumer<String>>
        void consume(T callback) {
            callback.accept("three");
            System.out.println(callback instanceof java.io.Serializable);
        }
        """,
    )
    yield program(
        "intersection-serializable",
        """
        String prefix = "value=";
        var f = (java.io.Serializable & Marker & Printer) n -> prefix + n;
        try {
            java.io.ByteArrayOutputStream bytes = new java.io.ByteArrayOutputStream();
            new java.io.ObjectOutputStream(bytes).writeObject(f);
            Object copy = new java.io.ObjectInputStream(
                new java.io.ByteArrayInputStream(bytes.toByteArray())).readObject();
            System.out.println(copy instanceof Marker);
            System.out.println(((Printer) copy).print(42));
        } catch (Exception ex) {
            throw new AssertionError(ex);
        }
        """,
        """
        interface Marker {}
        interface Printer { String print(int n); }
        """,
    )
    yield program(
        "intersection-block-inference",
        """
        java.util.List.of("x", "y").stream().map(s -> {
            if (s.length() == 0) return "empty";
            return s.toUpperCase();
        }).forEach(Main::show);
        """,
        "static void show(String text) { System.out.println(text); }",
    )
    yield program(
        "intersection-explicit",
        """
        Sink<? extends Number> action = (Sink<? extends Number> & Marker) (Integer n) -> System.out.println(n);
        ((Sink<Integer>) action).accept(42);
        Sink<? super Integer> wide = (Number n) -> System.out.println(n.intValue());
        wide.accept(3);
        """,
        "interface Sink<T> { void accept(T value); } interface Marker {}",
    )
    for name, code, body in (
        (
            "specialization",
            "prob.found.req",
            "interface G<T> { T m(T t); } interface S { String m(String s); } Object o = (G<String> & S) String::strip;",
        ),
        (
            "incompatible-bound",
            "prob.found.req",
            "interface G<T> { void m(T t); } Object o = (G<? extends Number> & A) (String s) -> {};",
        ),
        ("repeat", "repeated.interface", "Object o = (A & A) null;"),
        ("class", "intf.expected.here", "Object o = (A & Bad) null;"),
        (
            "non-interface",
            "prob.found.req",
            "Object o = (Bad & Runnable) () -> {};",
        ),
        ("no-function", "prob.found.req", "Object o = (A & B) () -> {};"),
        ("multiple", "prob.found.req", "Object o = (Runnable & F) () -> {};"),
        (
            "wrong-input",
            "prob.found.req",
            "Object o = (A & F) (String s) -> {};",
        ),
        (
            "conflict",
            "types.incompatible",
            "interface X { default void x() {} } interface Y { default void x() {} } Object o = (X & Y) null;",
        ),
        (
            "throws",
            "unreported.exception.need.to.catch.or.throw",
            "interface X { void run() throws java.io.IOException; } Object o = (X & Runnable) () -> { throw new java.io.IOException(); };",
        ),
    ):
        yield invalid(
            "intersection-bad-" + name,
            code,
            "interface A {} interface B {} interface F { void f(int x); } "
            + body,
        )
