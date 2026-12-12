"""Focused probes for disagreements found in the independent compiler sweeps."""

from cases import Case, invalid, program


def conformance():
    yield program(
        "conformance-labels",
        """
        int sum = 0;
        outer: for (int i = 0; i < 5; i++) {
            try {
                for (int n : new int[] {1, 2, 3}) {
                    switch (i) {
                        case 1: continue outer;
                        case 4: break outer;
                        default: sum += n;
                    }
                }
            } finally { sum++; }
        }
        final int value;
        done: {
            if (sum == 23) { value = 1; break done; }
            value = 2;
        }
        System.out.println(sum + value);
        """,
    )
    for suffix, code, stmt in [
        ("duplicate", "label.already.in.use", "a: { a: ; }"),
        ("continue", "not.loop.label", "a: { continue a; }"),
        ("unknown", "undef.label", "break missing;"),
        ("scope", "break.outside.switch.loop", "a: { break; }"),
    ]:
        yield invalid(
            "conformance-label-" + suffix,
            code,
            "void test() { " + stmt + " }",
        )
    yield Case(
        "conformance-covariant-inherited",
        {
            "Main.java": """
                interface Left { Left next(); }
                interface Right { Right next(); }
                class Parent { public Main next() { return new Main(); } }
                public class Main extends Parent implements Left, Right {}
                class Child extends Main {}
            """
        },
        main="Client",
        client="""
            public class Client {
                public static void main(String[] args) {
                    Left l = new Main();
                    Right r = new Child();
                    System.out.println(l.next().getClass().getName());
                    System.out.println(r.next().getClass().getName());
                }
            }
        """,
    )
    yield invalid(
        "conformance-bridge-clash",
        "name.clash.same.erasure.no.override.1",
        "static class P { public final int compareTo(Object x){return 1;} } "
        "static class C extends P implements Comparable<C> { "
        "public int compareTo(C x){return 2;} }",
    )
    yield program(
        "conformance-array-clone",
        """
        @SuppressWarnings("unused") String[] a = {"ok"};
        String[] b = a.clone();
        b[0] = "copy";
        int[][] cells = {{30, 12}};
        int[][] copy = cells.clone();
        (copy[0][1])++;
        System.out.println(a[0] + b[0] + cells[0][1]);
        Object klass = cells.getClass();
        System.out.println(klass instanceof Class<?>);
        """,
    )
    yield Case(
        "conformance-member-type",
        {
            "Main.java": """
                public class Main extends Base {
                    static Main.Entry entry() { return new Entry(); }
                    public static void main(String[] args) {
                        System.out.println(entry().value());
                    }
                }
            """,
            "Base.java": """
                class Base extends Root {}
                class Root {
                    static class Entry { int value() { return 42; } }
                }
            """,
        },
    )
    yield program(
        "conformance-inherited-jdk-type",
        """
        java.util.Map.Entry<String, String> pair = new Pair("left", "right");
        System.out.println(pair.getValue());
        """,
        """
        static class Pair extends java.util.AbstractMap.SimpleEntry<String, String> {
            Pair(String a, String b) { super(a, b); }
        }
        """,
    )
    yield program(
        "conformance-wildcard-lambda",
        """
        java.util.stream.Stream<? extends Main> items = java.util.stream.Stream.of(new Main());
        java.util.stream.Stream<Runnable> actions = items.map(item -> item::run);
        actions.forEach(Runnable::run);
        new Thread(() -> System.out.println("thread")).run();
        """,
        'void run() { System.out.println("item"); }',
    )
    yield program(
        "conformance-method-reference-spread",
        """
        java.util.function.Function<String, java.nio.file.Path> path = java.nio.file.Paths::get;
        java.util.function.LongBinaryOperator op = new Main()::sum;
        java.util.function.BiFunction<Integer, Integer, Main> make = Main::new;
        java.util.function.ToLongFunction<Main> empty = Main::sum;
        System.out.println(path.apply("demo"));
        System.out.println(op.applyAsLong(19, 23));
        System.out.println(empty.applyAsLong(make.apply(10, 20)));
        """,
        """
        long base;
        Main(long... values) { base = sum(values); }
        long sum(long... values) {
            long total = base;
            for (long v : values) total += v;
            return total;
        }
        """,
    )
    yield program(
        "conformance-target-conditional",
        """
        java.util.List<String> list = args.length == 0 ?
            new java.util.ArrayList<>() : java.util.Collections.emptyList();
        list.add("added");
        System.out.println(list.get(0));
        """,
    )
    yield program(
        "conformance-vararg-choice",
        "System.out.println(call());",
        """
        static int call(CharSequence... a) { return 1; }
        static int call(String... a) { return 2; }
        """,
    )
    yield invalid(
        "conformance-vararg-ambiguous",
        "ref.ambiguous",
        "void call(String... a) {} void call(String s, String... rest) {} "
        'void probe() { call("one"); }',
    )
    yield invalid(
        "conformance-instanceof-variable",
        "instanceof.reifiable.not.safe",
        "<T> boolean test(Object obj) {return obj instanceof T;}",
    )
    yield invalid(
        "conformance-inherit-variable",
        "type.found.req",
        "static class Child<T> extends T {}",
    )
    yield invalid(
        "conformance-dims-after-varargs",
        "varargs.and.old.array.syntax",
        "void test(int... cells[]) {}",
    )
    yield invalid(
        "conformance-dims-limit",
        "limit.dimensions",
        "int" + "[]" * 200 + " cells" + "[]" * 56 + ";",
    )
    yield program(
        "conformance-typed-map",
        """
        var best = java.util.stream.Stream.of("hi", "there")
                .map(s -> s.length()).max(Integer::compareTo);
        System.out.println(best.orElse(0));
        var result = java.util.stream.Stream.of("a", "b")
                .map(String::toUpperCase).collect(java.util.stream.Collectors.joining("/"));
        System.out.println(result);
        """,
    )
    yield program(
        "conformance-anonymous-varargs",
        """
        Base b = new Base("a", "b") {};
        System.out.println(b.count);
        """,
        """
        static class Base {
            final int count;
            Base(String... keys) throws IllegalStateException, Error { count = keys.length; }
        }
        """,
    )
    yield program(
        "conformance-enum-init",
        "System.out.println(Choice.TWO.number);",
        """
        enum Choice {
            ONE(null), TWO(Choice.ONE);
            static final int STEP = 5;
            final int number;
            Choice(Choice prior) { number = prior == null ? 1 : STEP + prior.number; }
        }
        """,
    )
    for suffix, code, source in [
        (
            "enum-field",
            "illegal.enum.static.ref",
            "enum E { A; static int total; int number = E.total; }",
        ),
        (
            "enum-constructor",
            "illegal.enum.static.ref",
            "enum E { A; static int total; E() { total++; } }",
        ),
        (
            "enum-self",
            "illegal.self.ref",
            "enum E { A(E.A); E(E previous) {} }",
        ),
        (
            "inherited-parameters",
            "name.clash.same.erasure.no.override",
            "interface A {void f(java.util.List<Integer> x);} "
            "interface B {void f(java.util.List<String> x);} interface C extends A, B {}",
        ),
        (
            "inherited-returns",
            "types.incompatible",
            "interface A {java.util.List<Integer> f();} "
            "interface B {java.util.List<String> f();} interface C extends A, B {}",
        ),
        (
            "generic-exception",
            "generic.throwable",
            "static class Failure<T> extends IllegalArgumentException {}",
        ),
        (
            "type-variable-catch",
            "type.found.req",
            "<T extends Error> void test() { try {} catch (T err) {} }",
        ),
        (
            "instanceof-capture",
            "instanceof.reifiable.not.safe",
            "boolean test() { return getClass() instanceof Class<Bad>; }",
        ),
    ]:
        yield invalid("conformance-" + suffix, code, source)
    yield invalid(
        "conformance-anonymous-diamond",
        "anonymous.diamond.method.does.not.override.superclass",
        "java.util.List<String> items = new java.util.ArrayList<>() { void extra() {} };",
    )
    yield invalid(
        "conformance-overload-substitution",
        "concrete.inheritance.conflict",
        "static abstract class Base<T> { abstract void apply(T t); int apply(String s) { return 0; } } "
        "static abstract class Child extends Base<String> {}",
    )
    yield program(
        "conformance-inherited-qualified",
        """
        Child.SimpleEntry<String, Integer> pair = new Child.SimpleEntry<>("count", 42);
        System.out.println(pair.getValue());
        """,
        """
        static class Child extends java.util.HashMap<String, Integer> {}
        """,
    )
    yield program(
        "conformance-raw-subsignature",
        """
        Both f = values -> values.size();
        System.out.println(f.count(java.util.List.of(1, 2)));
        """,
        """
        interface Text { int count(java.util.List<String> xs); }
        interface Numbers { int count(java.util.List<Integer> xs); }
        interface Both extends Text, Numbers { int count(java.util.List xs); }
        """,
    )
