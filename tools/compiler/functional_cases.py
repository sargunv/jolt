"""Overload resolution at functional arguments (JLS §§15.12, 15.13, 15.27)."""

from cases import invalid, program
from method_reference_cases import method_reference_cases
from serialization_cases import serialization_cases


def functional_cases():
    yield from method_reference_cases()
    yield from serialization_cases()
    yield program(
        "functional-typed-parameters",
        """
        System.out.println(f((int n) -> n + 1));
        System.out.println(f((String text) -> text.length()));
        """,
        """
        static int f(java.util.function.IntUnaryOperator op) { return op.applyAsInt(41); }
        static int f(java.util.function.ToIntFunction<String> op) { return op.applyAsInt("abc"); }
        """,
    )
    yield program(
        "functional-shape",
        """
        f(() -> { System.out.println("void"); });
        f(() -> 42);
        f(() -> { return 7; });
        f(() -> { Runnable nested = () -> { return; }; return 9; });
        f(() -> print());
        f(() -> value());
        """,
        """
        static void print() { System.out.println("print"); }
        static int value() { return 11; }
        static void f(Runnable r) { r.run(); }
        static void f(java.util.function.IntSupplier s) { System.out.println(s.getAsInt()); }
        """,
    )
    yield program(
        "functional-exact-reference",
        """
        System.out.println(f(String::length));
        System.out.println(f(Main::size));
        System.out.println(g(new Main()::number));
        System.out.println(g(Main::answer));
        """,
        """
        static Integer size(String s) { return s.length(); }
        long number() { return 2L; }
        static int answer() { return 42; }
        static int f(java.util.function.ToIntFunction<String> op) {
            return op.applyAsInt("primitive");
        }
        static int f(java.util.function.Function<String, Integer> op) {
            return op.apply("boxed");
        }
        static long g(java.util.function.IntSupplier op) { return op.getAsInt(); }
        static long g(java.util.function.LongSupplier op) { return op.getAsLong(); }
        """,
    )
    yield program(
        "functional-multivariate",
        """
        f(() -> 1, s -> s.length());
        f(() -> 2L, () -> 3);
        g(() -> 4, "tag");
        g(() -> 5, 6);
        """,
        """
        static void f(java.util.function.IntSupplier first, java.util.function.ToIntFunction<String> second) {
            System.out.println(first.getAsInt() + second.applyAsInt("x"));
        }
        static void f(java.util.function.LongSupplier first, java.util.function.IntSupplier second) {
            System.out.println(first.getAsLong() + second.getAsInt());
        }
        static void g(java.util.function.LongSupplier f, String t) { System.out.println(t + f.getAsLong()); }
        static void g(java.util.function.IntSupplier f, int n) { System.out.println(n + f.getAsInt()); }
        """,
    )
    yield program(
        "functional-varargs",
        """
        f(() -> 20, () -> 22);
        f(() -> 1);
        """,
        """
        static void f(java.util.function.IntSupplier... args) {
            int sum = 0;
            for (java.util.function.IntSupplier arg : args) sum += arg.getAsInt();
            System.out.println(sum);
        }
        """,
    )
    for name, code, source in [
        (
            "implicit",
            "ref.ambiguous",
            """
            interface A { Object apply(String s); }
            interface B { String apply(String s); }
            void f(A a) {} void f(B b) {}
            void test() { f(x -> "x"); }
            """,
        ),
        (
            "inexact",
            "ref.ambiguous",
            """
            interface A { int get(String s); }
            interface B { Integer get(String s); }
            void f(A a) {} void f(B b) {}
            int size(String s) { return 1; }
            int size(Object o) { return 2; }
            void test() { f(this::size); }
            """,
        ),
        (
            "crossed",
            "ref.ambiguous",
            """
            interface I { int get(); }
            interface L { long get(); }
            void f(I a, L b) {} void f(L a, I b) {}
            void test() { f(() -> 1, () -> 1); }
            """,
        ),
        (
            "arity",
            "cant.apply.symbols",
            """
            void f(Runnable r) {}
            void f(java.util.function.Consumer<String> c) {}
            void test() { f((x, y) -> {}); }
            """,
        ),
        (
            "missing",
            "cant.resolve.location.args",
            "void test() { absent(() -> 1); }",
        ),
    ]:
        yield invalid("functional-bad-" + name, code, source)
    yield program(
        "functional-method-inputs",
        """
        Main m = new Main();
        m.accept(m::print);
        m.accept((String text) -> m.print(text));
        System.out.println(m.call(Main::increment));
        """,
        """
        void print(String text) { System.out.println(text); }
        static int increment(int value) { return value + 1; }
        <T> void accept(java.util.function.Consumer<T> c) { c.accept(null); }
        <T> void accept(java.util.function.Function<T, Integer> f) {}
        int call(java.util.function.IntUnaryOperator f) { return f.applyAsInt(41); }
        int call(java.util.function.IntSupplier f) { return f.getAsInt(); }
        """,
    )
    yield program(
        "functional-result-preference",
        """
        System.out.println(pick(() -> "value"));
        System.out.println(pick(() -> new Object()));
        System.out.println(pick(() -> null));
        """,
        """
        interface A { String get(); }
        interface B { Object get(); }
        static String pick(B b) { return "object"; }
        static String pick(A a) { return "string"; }
        """,
    )
    yield invalid(
        "functional-bad-capture",
        "ref.ambiguous",
        """
        interface Test<T> { boolean apply(T t); }
        interface Map<T> { Boolean apply(T t); }
        void choose(Test<? extends Integer> f) {}
        void choose(Map<Integer> f) {}
        void bad() { choose((Integer i) -> true); }
        """,
    )
    yield invalid(
        "functional-bad-inferred",
        "ref.ambiguous",
        """
        interface Operation<T> { T apply(T value); }
        interface ToNumber { Number apply(Integer value); }
        <T> void test(Operation<T> a) {}
        void test(ToNumber b) {}
        void bad() { test((Integer i) -> i); }
        """,
    )
    yield invalid(
        "functional-bad-narrow",
        "ref.ambiguous",
        """
        interface ByteValue { byte get(); }
        interface CharValue { char get(); }
        void f(ByteValue b) {}
        void f(CharValue c) {}
        void bad() { f(() -> 1); }
        """,
    )
    yield program(
        "functional-ground-bounds",
        """
        Size<?> size = n -> n == null ? 1 : n.intValue();
        Size<? extends Object> broad = n -> n == null ? 1 : n.intValue();
        Strings<?> strings = ts -> ts == null ? 2 : ts.get(0).length();
        Action<? extends Comparable<String>> action = Main::hello;
        action.run();
        System.out.println(size.size(null) + broad.size(null) + strings.size(null));
        """,
        """
        interface Size<T extends Number> { int size(T n); }
        interface Parent<V> { int size(V values); }
        interface Strings<S extends CharSequence> extends Parent<java.util.List<S>> {}
        interface Action<R extends Runnable> { void run(); }
        static void hello() { System.out.println("hello"); }
        """,
    )
    yield invalid(
        "functional-bad-dependent-bound",
        "cant.apply.symbol",
        """
        interface Read<T, V extends java.util.List<T>> { T apply(V list); }
        void use(Read<? extends Number, ? extends java.util.ArrayList<? extends Number>> fn) {}
        void test() { use(list -> list.get(0)); }
        """,
    )
    for kind, ref in [("constructor", "Box::new"), ("static", "Bad::make")]:
        yield invalid(
            "functional-bad-" + kind + "-bound",
            "cant.apply.symbol",
            """
            static class Base<X> {}
            static class Box<X extends Number> extends Base<X> {}
            static <T extends Number> Box<T> make() { return null; }
            interface Factory { Base<String> make(); }
            void use(Factory f) {}
            void bad() { use("""
            + ref
            + """); }
            """,
        )
