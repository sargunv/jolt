"""Overload resolution at functional arguments (JLS §§15.12, 15.13, 15.27)."""

from cases import invalid, program
from method_reference_cases import method_reference_cases
from serialization_cases import serialization_cases


def functional_cases():
    yield from method_reference_cases()
    yield from serialization_cases()
    yield from generic_sam_cases()
    yield invalid(
        "functional-coincident-instantiation",
        "prob.found.req",
        """interface Left<T> { void run(T v); }
    interface Right<U extends Number> { void run(U v); }
    interface Both<T, U extends Number> extends Left<T>, Right<U> {}
    Both<Integer, Integer> fn = (Integer v) -> {};""",
    )
    yield program(
        "functional-shared-parameter",
        """
        Both<Integer> fn = v -> System.out.println(v);
        Left<Integer> a = fn;
        Right<Integer> b = fn;
        a.run(21);
        b.run(42);
        """,
        """
        interface Left<T> { void run(T v); }
        interface Right<U extends Number> { void run(U v); }
        interface Both<T extends Number> extends Left<T>, Right<T> {}
        """,
    )
    yield from early_capture_cases()
    yield from conditional_cases()
    yield from input_inference_cases()
    yield from collector_cases()
    yield from nested_function_cases()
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


def nested_function_cases():
    calls = "step(null, () -> " * 30
    ends = ")" * 30
    yield program(
        "functional-nested-supplier-generic",
        """
        Main m = new Main();
        m.walk();
        System.out.println(m.visits);
        """,
        f"""
        interface Task<T> {{ T run(); }}
        int visits;
        <T extends Number> T step(Number key, Task<T> t) {{ throw new AssertionError(); }}
        <T extends Thread> T step(Thread key, Task<T> t) {{ throw new AssertionError(); }}
        <T> T step(Object key, Task<T> t) {{
            visits++;
            return t == null ? null : t.run();
        }}
        void walk() {{ {calls}step(null, (Task<String>) null){ends}; }}
        """,
    )
    closed = """
        interface Task<T> { T run(); }
        static String step(Number key, Task<Number> t) { throw new AssertionError(); }
        static String step(Thread key, Task<Thread> t) { throw new AssertionError(); }
        static String step(Object key, Task<String> t) { return "." + t.run(); }
    """
    yield program(
        "functional-nested-supplier-closed",
        f'String result = {calls}"leaf"{ends}; System.out.println(result);',
        closed,
    )
    yield invalid(
        "functional-nested-supplier-throws",
        "unreported.exception.need.to.catch.or.throw",
        closed
        + f"""
        static String read() throws java.io.IOException {{ return ""; }}
        static void walk() {{ {calls}read(){ends}; }}
        """,
    )
    factories = """
        interface Make<T> { T get(); }
        interface Numeric { Number get(); }
        interface Build { Numeric get(); }
        static Integer number() { return 42; }
    """
    yield program(
        "functional-nested-specificity",
        """
        wider(() -> () -> 1);
        wider(() -> Main::number);
        narrower(() -> () -> 2);
        narrower(() -> Main::number);
        narrower(() -> { if (args.length == 0) return Main::number; return () -> 0; });
        """,
        factories
        + """
        static void wider(Make<Make<Object>> f) { System.out.println("object"); }
        static void wider(Build f) { System.out.println("number " + f.get().get()); }
        static void narrower(Build f) { System.out.println("number"); }
        static void narrower(Make<Make<Integer>> f) { System.out.println("integer " + f.get().get()); }
        """,
    )
    for name, body in [("lambda", "() -> 1"), ("reference", "Bad::number")]:
        yield invalid(
            "functional-nested-ambiguous-" + name,
            "ref.ambiguous",
            factories
            + """
            void pick(Build b) {}
            void pick(Make<Make<Number>> f) {}
            """
            + f"void test() {{ pick(() -> {body}); }}",
        )
    functions = """
        interface Code { java.util.function.IntUnaryOperator get(int x); }
        interface Text { String get(int x); }
        static void pick(Code c) { System.out.println(c.get(5).applyAsInt(42)); }
        static void pick(Text s) { System.out.println(s.get(0)); }
    """
    yield program(
        "functional-nested-explicit",
        """
        pick((int x) -> (int y) -> y);
        pick((int x) -> "abc");
        """,
        functions,
    )
    yield invalid(
        "functional-nested-implicit",
        "ref.ambiguous",
        functions
        + """
        void test() {
            pick((int x) -> {
                if (x > 0) return y -> 1;
                return y -> 2;
            });
        }
        """,
    )
    calls = """
        interface F<A, B> { B apply(A a); }
        interface Sub<A, B> extends F<A, B> {}
        static class Box<T> {
            boolean test(F<T, Boolean> op) { return op.apply(null); }
            String test(Sub<T, String> op) { return op.apply(null); }
        }
    """
    yield program(
        "functional-nested-call",
        """
        Box<String> a = new Box<>();
        Box<Integer> b = new Box<>();
        boolean result = a.test((String s) -> b.test((Integer n) -> true));
        String text = a.test((String s) -> b.test((Integer n) -> "text"));
        System.out.println(text + result);
        """,
        calls,
    )
    yield invalid(
        "functional-nested-call-ambiguous",
        "ref.ambiguous",
        calls
        + """
        void run(Box<String> a, Box<Integer> b) {
            a.test((String s) -> b.test(n -> true));
        }
        """,
    )
    yield program(
        "functional-nested-multi-argument",
        """
        System.out.println(pick(null, () -> pick(null, () -> "value")));
        """,
        """
        static String pick(Integer n, java.util.function.Supplier<Integer> s) { return "wrong"; }
        static String pick(Object n, java.util.function.Supplier<String> s) { return s.get(); }
        """,
    )


def collector_cases():
    yield program(
        "functional-collector-characteristic",
        """
        java.util.stream.Collector<String, ?, String> join = java.util.stream.Collector.of(
            StringBuilder::new, StringBuilder::append, StringBuilder::append,
            StringBuilder::toString, java.util.stream.Collector.Characteristics.UNORDERED);
        System.out.println(java.util.stream.Stream.of("a", "b").collect(join));
        var count = java.util.stream.Collector.<String, StringBuilder, Integer>of(
            StringBuilder::new, StringBuilder::append, StringBuilder::append,
            StringBuilder::length, java.util.stream.Collector.Characteristics.UNORDERED);
        System.out.println(java.util.stream.Stream.of("a", "bc").collect(count));
        """,
    )
    yield program(
        "functional-collector-invariant",
        """
        java.util.stream.Collector<String, ?, Integer> sizes = java.util.stream.Collector.of(
            java.util.ArrayList::new, (items, s) -> items.add(s),
            (a, b) -> { a.addAll(b); return a; },
            (java.util.List<String> values) -> values.size());
        System.out.println(java.util.stream.Stream.of("a", "b").collect(sizes));
        """,
    )
    yield program(
        "functional-collector-bounded-producer",
        """
        var map = make(() -> new java.util.TreeMap<String, String>());
        map.put("a", "b");
        System.out.println(map.firstKey());
        """,
        """
        static <M extends java.util.Map<String, String>> M make(java.util.function.Supplier<M> s) {
            return s.get();
        }
        """,
    )
    yield program(
        "functional-collector-reference-overload",
        "System.out.println(filter(String::isEmpty));",
        """
        static <T> boolean filter(Class<T> type) { return false; }
        static boolean filter(java.util.function.Predicate<String> p) { return p.test(""); }
        """,
    )
    yield program(
        "functional-collector-nested-cast",
        """
        System.out.println(stream(java.util.List.of("ok").spliterator()).findFirst().get().length());
        """,
        """
        static <I, O> java.util.Spliterator<O> map(I in,
                java.util.function.Function<? super I, java.util.Spliterator<O>> fn) {
            return fn.apply(in);
        }
        static <T> java.util.stream.Stream<T> stream(java.util.Spliterator<? extends T> input) {
            return java.util.stream.StreamSupport.stream(
                map(input, x -> (java.util.Spliterator<T>) x), false).onClose(() -> {});
        }
        """,
    )
    yield invalid(
        "functional-collector-incompatible-input",
        "cant.apply.symbol",
        """
        static <T> void use(java.util.function.Supplier<T> source, java.util.function.Consumer<T> sink) {}
        void test() { use(() -> 1, (String text) -> {}); }
        """,
    )


def input_inference_cases():
    yield program(
        "functional-input-constructor",
        """
        build(Tree.Node::new, "x", new Tree.Leaf());
        """,
        """
        interface Tree {
            record Node(String label, Tree child) implements Tree {}
            record Leaf() implements Tree {}
        }
        static <A, T> void build(java.util.function.BiFunction<A, T, T> fn, A a, T t) {
            System.out.println(fn.apply(a, t));
        }
        """,
    )
    yield program(
        "functional-input-cycle",
        """
        apply(s -> s, s -> s, "abc");
        apply(s -> s, s -> s, 42);
        """,
        """
        static <T, R> void apply(java.util.function.Function<T, R> f,
                                 java.util.function.Function<R, T> g, R r) {
            System.out.println(f.apply(g.apply(r)));
        }
        """,
    )
    yield invalid(
        "functional-input-cycle-implicit",
        "cant.resolve.location.args",
        """
        <T, R> void apply(java.util.function.Function<T, R> f,
                          java.util.function.Function<R, T> g, R r) {}
        void test() { apply(x -> x.trim(), x -> x, "abc"); }
        """,
    )
    yield program(
        "functional-input-boxing",
        """
        use(Main::print, 42L);
        Main.<Integer>use(Main::print, 42);
        use(i -> print(i), 42);
        """,
        """
        static void print(long i) { System.out.println(i); }
        static <T> void use(java.util.function.Consumer<T> f, T n) { f.accept(n); }
        """,
    )
    for order, args in [("first", "Bad::print, 1"), ("last", "1, Bad::print")]:
        params = (
            "java.util.function.Consumer<T> f, T n"
            if order == "first"
            else "T n, java.util.function.Consumer<T> f"
        )
        yield invalid(
            "functional-input-boxing-" + order,
            "cant.apply.symbol",
            f"""
            static void print(long i) {{}}
            <T> void use({params}) {{}}
            void test() {{ use({args}); }}
            """,
        )


def conditional_cases():
    yield program(
        "functional-conditional-specificity",
        """
        boolean b = args.length == 0;
        pick((b ? receiver()::length : b ? (() -> 1) : ("abc"::length)));
        pick(!b ? receiver()::length : () -> 42);
        pick(b ? Main::boxed : () -> boxed());
        """,
        """
        static String receiver() { System.out.println("receiver"); return "abcd"; }
        static Integer boxed() { return 12; }
        static void pick(java.util.function.Supplier<Integer> s) {
            System.out.println("boxed " + s.get());
        }
        static void pick(java.util.function.IntSupplier s) {
            System.out.println("primitive " + s.getAsInt());
        }
        """,
    )
    yield program(
        "functional-conditional-applicability",
        """
        boolean b = args.length == 0;
        pick(b ? () -> 7 : "abc"::length);
        pick(b ? Main::new : () -> new Main());
        pick(switch (args.length) {
            case 0 -> () -> 42;
            default -> { yield "abc"::length; }
        });
        """,
        """
        interface Get<T> { T get(); }
        interface Text<T> extends Get<T> {}
        static <T> void pick(Get<T> s) { System.out.println(s.get().getClass().getName()); }
        static <T extends String> void pick(Text<T> s) { System.out.println("text"); }
        """,
    )
    yield program(
        "functional-conditional-later-argument",
        """
        boolean b = args.length == 0;
        use(b ? Main::print : Main::print, "text");
        use(b ? id(b ? Main::print : Main::print) : Main::print, 42);
        use(b ? s -> print(s) : Main::print, "inferred");
        """,
        """
        static void print(String s) { System.out.println("String " + s); }
        static void print(Integer i) { System.out.println("Integer " + i); }
        static <T> T id(T value) { return value; }
        static <T> void use(java.util.function.Consumer<T> action, T arg) { action.accept(arg); }
        """,
    )
    for name, expr in [
        ("mixed", "b ? () -> 1 : Bad::boxed"),
        ("inexact", "b ? () -> 1 : Bad::overloaded"),
        ("null", "b ? () -> 1 : null"),
        ("switch", "switch (n) { case 0 -> () -> 1; default -> () -> 2; }"),
    ]:
        yield invalid(
            "functional-conditional-ambiguous-" + name,
            "ref.ambiguous",
            """
            static Integer boxed() { return 1; }
            static int overloaded() { return 1; }
            static int overloaded(String s) { return 2; }
            void pick(java.util.function.Supplier<Integer> s) {}
            void pick(java.util.function.IntSupplier s) {}
            """
            + f"void test(boolean b, int n) {{ pick({expr}); }}",
        )
    yield invalid(
        "functional-conditional-arity",
        "cant.apply.symbols",
        """
        void pick(Runnable r) {}
        void pick(java.util.function.Consumer<String> c) {}
        void test(boolean b) { pick(b ? () -> {} : x -> {}); }
        """,
    )


def generic_sam_cases():
    yield program(
        "functional-generic-renaming",
        """
        System.out.println(winner(Main::describe));
        System.out.println(swapped(Main::describe));
        System.out.println(recursive(Main::describe));
        System.out.println(reordered(Main::describe));
        System.out.println(nested(Main::make));
        """,
        """
        interface A { <X extends Number> Object visit(X value); }
        interface B { <Y extends Number> String visit(Y value); }
        interface Left { <X extends Iterable<X>> Object visit(X value); }
        interface Right { <Y extends Iterable<Y>> String visit(Y value); }
        interface First { <X extends Runnable & AutoCloseable> Object visit(X n); }
        interface Second { <Y extends AutoCloseable & Runnable> String visit(Y n); }
        interface Parent<T> {}
        interface Child<T> extends Parent<T> {}
        interface Broad { <X> Parent<? super X> visit(Object value); }
        interface Narrow { <Y> Child<? super Y> visit(Object value); }
        static String describe(Object n) { return "answer " + n; }
        static Child<Object> make(Object n) { return null; }
        static String winner(A a) { return "wide"; }
        static String winner(B b) { return b.visit(42); }
        static String swapped(B b) { return b.visit(43); }
        static String swapped(A a) { return "wide"; }
        static String recursive(Left a) { return "wide"; }
        static String recursive(Right b) { return "recursive"; }
        static String reordered(First a) { return "wide"; }
        static String reordered(Second b) { return "reordered"; }
        static String nested(Broad a) { return "wide"; }
        static String nested(Narrow b) { return "narrow"; }
        """,
    )
    yield program(
        "functional-generic-inferred-bounds",
        """
        choose(Main::describe);
        select(Main::describe);
        """,
        """
        interface A<T> { <X extends T> Object apply(T n); }
        interface B { <Y extends Number> String apply(Number n); }
        interface C<T> { <X extends Iterable<T> & Runnable> Object apply(T n); }
        interface D { <Y extends Iterable<Number> & Runnable> String apply(Number n); }
        static String describe(Object n) { return "number " + n; }
        static <T> T choose(A<T> f) { throw new AssertionError(); }
        static Object choose(B f) { System.out.println(f.apply(1)); return null; }
        static <T> T select(C<T> f) { throw new AssertionError(); }
        static Object select(D f) { System.out.println(f.apply(2)); return null; }
        """,
    )
    yield program(
        "functional-explicit-ground",
        """
        System.out.println(choose((Integer n) -> true));
        System.out.println(apply((Number n) -> n.intValue()));
        """,
        """
        interface Test<T> { boolean test(T n); }
        interface Convert<T> { Integer apply(T n); }
        static String choose(Test<? super Integer> f) { return "primitive"; }
        static String choose(java.util.function.Function<Integer, Boolean> f) { return "wrapper"; }
        static int apply(Convert<? super Integer> f) { return f.apply(42); }
        static int apply(java.util.function.ToIntFunction<String> f) { return -1; }
        """,
    )
    yield invalid(
        "functional-bad-explicit-ground",
        "ref.ambiguous",
        """
        interface Test<T> { boolean test(T n); }
        void choose(Test<? super Integer> f) {}
        void choose(java.util.function.Function<Number, Boolean> f) {}
        void test() { choose((Number n) -> true); }
        """,
    )
    for name, left, right in (
        ("arity", "<X> Object apply(Object n)", "String apply(Object n)"),
        (
            "upper",
            "<X extends Number> Object apply(X n)",
            "<Y extends Integer> String apply(Y n)",
        ),
        (
            "extra",
            "<X extends Number & Runnable> Object apply(Object n)",
            "<Y extends Number> String apply(Object n)",
        ),
    ):
        yield invalid(
            "functional-bad-generic-" + name,
            "ref.ambiguous",
            f"""
            interface A {{ {left}; }}
            interface B {{ {right}; }}
            void choose(A a) {{}} void choose(B b) {{}}
            static String describe(Object n) {{ return ""; }}
            void bad() {{ choose(Bad::describe); }}
            """,
        )
    for name, left, right in (
        (
            "incompatible",
            "<X extends T> Object apply(T n)",
            "<Y extends Number> String apply(Integer n)",
        ),
        (
            "intersection",
            "<X extends Iterable<T> & Runnable> Object apply(T n)",
            "<Y extends Iterable<Number> & Runnable> String apply(Integer n)",
        ),
        (
            "bound-escape",
            "<X extends T> Object apply(Integer n)",
            "<Y extends Class<Y>> String apply(Integer n)",
        ),
        (
            "input-escape",
            "<X> Object apply(Class<T> n)",
            "<Y> String apply(Class<Y> n)",
        ),
        (
            "result-escape",
            "<X> T apply(Integer n)",
            "<Y> Class<? super Y> apply(Integer n)",
        ),
    ):
        yield invalid(
            "functional-bad-generic-" + name,
            "ref.ambiguous",
            f"""
            interface A<T> {{ {left}; }}
            interface B {{ {right}; }}
            <T> T choose(A<T> a) {{ return null; }}
            Object choose(B b) {{ return null; }}
            static Class<Object> describe(Object n) {{ return Object.class; }}
            static String text(Object n) {{ return ""; }}
            void bad() {{ choose(Bad::{"describe" if name == "result-escape" else "text"}); }}
            """,
        )
    yield program(
        "functional-exact-type-arguments",
        """
        Box<String> b = new Box<>();
        System.out.println(choose(b::echo));
        System.out.println(read(Box<String>::echo));
        System.out.println(construct(Box<String>::new));
        """,
        """
        static class Box<T> { T echo(T t) { return t; } }
        interface Text { String apply(String s); }
        interface Count { Integer apply(Integer i); }
        interface TextBox { String apply(Box<String> b, String s); }
        interface CountBox { Integer apply(Box<Integer> b, Integer i); }
        interface TextCtor { Box<String> make(); }
        interface CountCtor { Box<Integer> make(); }
        static String choose(Text t) { return t.apply("selected"); }
        static String choose(Count c) { return "number " + c.apply(23); }
        static String read(TextBox t) { return t.apply(new Box<>(), "unbound"); }
        static String read(CountBox c) { return "integer"; }
        static String construct(TextCtor c) { return "text"; }
        static String construct(CountCtor c) { return "count"; }
        """,
    )
    yield invalid(
        "functional-bad-inexact-type-arguments",
        "ref.ambiguous",
        """
        static <T> T identity(T value) { return value; }
        interface Text { String apply(String s); }
        interface Count { Integer apply(Integer i); }
        void choose(Text t) {} void choose(Count c) {}
        void test() { choose(Bad::identity); }
        """,
    )
    yield invalid(
        "functional-bad-generic-input-bound",
        "prob.found.req",
        """
        interface Measure { <X extends Iterable<String>> int apply(X x); }
        static int measure(Iterable<Integer> x) { return 0; }
        Measure m = Bad::measure;
        """,
    )
    yield program(
        "functional-generic-input-bound",
        """
        Measure m = Main::measure;
        System.out.println(m.apply(java.util.List.of("ok")));
        """,
        """
        interface Measure { <X extends Iterable<String>> int apply(X x); }
        static int measure(Iterable<String> x) { return x.iterator().next().length(); }
        """,
    )


def early_capture_cases():
    yield program(
        "functional-early-outer",
        """
        Main m = new Main();
        m.new Child(21L).run();
        m.new Child(7).run();
        """,
        """
        int counter;
        void add(long n) { counter += n; }
        static class Parent {
            Runnable action;
            Parent(Runnable r) { action = r; }
            void run() { action.run(); }
        }
        class Child extends Parent {
            Child(long n) {
                super(() -> {
                    Main.this.add(n);
                    if (counter == 0) return;
                    System.out.println(counter);
                });
            }
            Child(int n) {
                Runnable r = () -> {
                    Runnable nested = () -> add(n);
                    nested.run();
                    System.out.println(Main.this.counter);
                };
                this(r);
            }
            Child(Runnable r) { super(r); }
        }
        """,
    )
    yield program(
        "functional-early-local",
        """
        Main m = new Main();
        m.new Child(2);
        m.new Child(0);
        """,
        """
        int value = 40;
        static class Parent {
            Parent() {}
            Parent(Runnable r) { r.run(); }
        }
        class Child extends Parent {
            Child(int n) {
                super(switch (n) {
                    case 0 -> () -> System.out.println("zero");
                    default -> {
                        class Local { int read() { return Main.this.value; } }
                        yield () -> new Local() { { System.out.println(read() + n); } };
                    }
                });
            }
        }
        """,
    )
    yield program(
        "functional-early-multilevel",
        """
        new Main().new Middle().new Child(3);
        """,
        """
        int a = 32;
        class Middle {
            int b = 7;
            void publish(int x) { System.out.println(x); }
            class Child {
                Child(Runnable action) { action.run(); }
                Child(int n) { this(() -> publish(Main.this.a + b + n)); }
            }
        }
        """,
    )
    yield program(
        "functional-early-forwarded",
        """
        new Main().new Child(40L, 2);
        """,
        """
        class Child {
            Child(long n, int increment) {
                class Local { long read() { return n + increment; } }
                Runnable action = () -> {
                    java.util.function.LongSupplier s = () -> new Local().read();
                    System.out.println(s.getAsLong() + increment);
                };
                super();
                action.run();
            }
        }
        """,
    )
    yield program(
        "functional-early-enclosing",
        """
        run(21L);
        """,
        """
        static void run(long n) {
            class Local { long read() { return n; } }
            class Worker {
                Worker(Runnable r) { r.run(); }
                Worker() { this(() -> System.out.println(new Local().read())); }
            }
            new Worker();
        }
        """,
    )
    yield program(
        "functional-forwarded-anonymous",
        """
        run(42);
        """,
        """
        static void run(int n) {
            class Local { int read() { return n; } }
            java.util.function.IntUnaryOperator op = k -> new Local() {
                int answer() { return read() + k; }
            }.answer();
            System.out.println(op.applyAsInt(3));
        }
        """,
    )
    yield program(
        "functional-forwarded-order",
        """
        run("result", 2.0, 7, 4L);
        """,
        """
        static void run(String text, double d, int i, long x) {
            class Local { String read() { return text + d + i; } }
            class Child extends Local { String more() { return read() + x; } }
            Runnable action = () -> {
                System.out.println(new Local() { String more() { return read() + x; } }.more());
                System.out.println(new Child().more());
                new Object() { { System.out.println(x); System.out.println(new Local().read()); } };
                new Object() { { System.out.println(new Local().read()); System.out.println(x); } };
            };
            action.run();
        }
        """,
    )
    for name, expr in [
        ("this", "System.out.println(this)"),
        ("qualified", "System.out.println(Child.this)"),
        ("read", "System.out.println(value)"),
        ("write", "value = 7"),
        ("method", "touch()"),
        ("nested", "{ Runnable inner = () -> touch(); inner.run(); }"),
        ("creation", "new Inside()"),
    ]:
        yield invalid(
            "functional-bad-early-" + name,
            "cant.ref.before.ctor.called",
            f"""
            class Child {{
                int value;
                void touch() {{}}
                class Inside {{}}
                Child() {{ this(() -> {expr}); }}
                Child(Runnable action) {{ action.run(); }}
            }}
            """,
        )
