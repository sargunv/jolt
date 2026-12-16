"""Java intersection casts and functional descriptors (JLS §§4.9, 9.8, 15.16)."""

from cases import invalid, program


def intersection_cases():
    yield from nested_invocations()
    yield program(
        "intersection-inferred-recursive",
        """
        System.out.println(box().get());
        System.out.println(new Queue<>().isEmpty());
        System.out.println(alternate() == null);
        """,
        """
        interface Tag {}
        static class Box<T extends Comparable<?>> {
            T get() { return null; }
        }
        static <T extends Comparable<T> & Tag> Box<T> box() { return new Box<>(); }
        static <T extends Tag & Comparable<T>> T alternate() { return null; }
        static class Queue<T extends Comparable<T> & Tag> {
            T first;
            boolean isEmpty() { return first == null; }
        }
        """,
    )
    yield invalid(
        "intersection-inferred-write",
        "cant.apply.symbol",
        """
        interface Tag {}
        static class Box<T> { void put(T v) {} }
        static <T extends Comparable<T> & Tag> Box<T> box() { return null; }
        void test() { box().put("unrelated"); }
        """,
    )
    yield program(
        "intersection-collector-equality",
        """
        java.util.List<Number> values = java.util.List.of(1, 2, 3).stream()
            .collect(java.util.stream.Collectors.toList());
        values.add(0.5);
        System.out.println(values);
        Pair<? super Integer, java.util.List<Number>> pair = make();
        System.out.println(pair);
        """,
        """
        static class Pair<X, Y> {}
        static <T> Pair<T, java.util.List<T>> make() { return null; }
        """,
    )
    yield invalid(
        "intersection-collector-conflict",
        "prob.found.req",
        """
        static class Pair<X, Y> {}
        static <T> Pair<T, java.util.List<T>> make() { return null; }
        Pair<? super String, java.util.List<Number>> value = make();
        """,
    )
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


def nested_invocations():
    typed = """
    static <T> T first(java.util.List<T> list, Class<T> type, T fallback) {
        return list.isEmpty() ? fallback : list.get(0);
    }
    """
    yield program(
        "intersection-nested-class-literal",
        """
        boolean flag = args.length == 0;
        System.out.println(first(flag ? new java.util.ArrayList<>() : new java.util.LinkedList<>(),
            CharSequence.class, "hello").charAt(2));
        System.out.println(first(switch (args.length) {
            case 0 -> new java.util.ArrayList<>();
            default -> new java.util.LinkedList<>();
        }, int.class, 42).intValue());
        System.out.println(first(new java.util.ArrayList<>(), String[].class, args).length);
        System.out.println(first(new java.util.ArrayList<>(), void.class, null) == null);
        """,
        typed,
    )
    yield invalid(
        "intersection-nested-class-conflict",
        "cant.apply.symbol",
        typed
        + """
        void bad() { first(new java.util.ArrayList<String>(), CharSequence.class, "hello"); }
        """,
    )
    declarations = """
    static class Box<T> {
        T value;
        Box() {}
        Box(T v) { value = v; }
    }
    static <T> Box<T> copy(Box<T> x) { System.out.print("c"); return x; }
    static <T extends Number> T copy() { return null; }
    static <T> T choose(Box<T> a, Box<T> b) { return b.value; }
    """
    yield program(
        "intersection-nested-invariant",
        """
        System.out.println(choose(copy(copy(new Box<>())),
            copy(copy(new Box<String>("yes")))).length());
        Box<String> later = new Box<>("later");
        System.out.println(choose(copy(new Box<>()), later).toUpperCase());
        """,
        declarations,
    )
    yield program(
        "intersection-nested-projection",
        """
        System.out.println(join(keep(new java.util.ArrayList<>()),
            keep(new java.util.ArrayList<String>(java.util.List.of("x")))).length());
        """,
        """
        static <T> java.util.List<T> keep(java.util.List<T> value) { return value; }
        static <T> T join(java.util.List<T> a, java.util.List<T> b) { return b.get(0); }
        """,
    )
    yield invalid(
        "intersection-nested-conflict",
        "cant.apply.symbol",
        declarations
        + """
        Object bad() { return choose(copy(new Box<Integer>(1)), copy(new Box<String>("s"))); }
        """,
    )
    chain = "combine(mark(), " * 50 + "leaf()" + ")" * 50
    yield program(
        "intersection-nested-order",
        "System.out.println(new Main().test());",
        f"""
        int count;
        Integer mark() {{ return ++count; }}
        Integer leaf() {{ return count; }}
        <T> T combine(T first, T second) {{ System.out.println(first); return second; }}
        Integer test() {{ return {chain}; }}
        """,
    )
    yield invalid(
        "intersection-nested-throws",
        "unreported.exception.need.to.catch.or.throw",
        """
        int read() throws Exception { return 1; }
        int wrap(int n) { return n; }
        int bad() { return wrap(wrap(read())); }
        """,
    )
    yield invalid(
        "intersection-nested-uninitialized",
        "var.might.not.have.been.initialized",
        """
        int combine(int a, int b) { return b; }
        int wrap(int n) { return n; }
        int bad() { int n; return combine(n, wrap(n = 1)); }
        """,
    )
