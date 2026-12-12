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
    yield Case(
        "conformance-inherited-generic-dispatch",
        {
            "Main.java": """
                interface Sink<T> { void add(T t); }
                class Parent { public void add(String value) { System.out.println(value); } }
                class Adapter extends Parent implements Sink<String> {}
                class Child extends Adapter {}
                public class Main {
                    public static void main(String[] args) {
                        Sink<String> out = new Child();
                        out.add("inherited");
                    }
                }
            """
        },
    )
    yield program(
        "conformance-reinherited-generic-dispatch",
        """
        Action<String> f = new Child();
        System.out.println(f.run("hello"));
        """,
        """
        interface Action<T> { int run(T x); }
        static class Parent implements Action<String> {
            public int run(String x) { return x.length(); }
        }
        static class Child extends Parent {}
        """,
    )
    yield program(
        "conformance-assert-effects",
        """
        System.out.println(count);
        try {
            assert ++count == 10 : "failed at " + ++count;
        } catch (AssertionError ex) {
            System.out.println(ex.getMessage());
        }
        assert ++count > 0 : ++count;
        System.out.println(count);
        """,
        """
        static int count;
        static { assert ++count == 1; }
        """,
        assertions=True,
    )
    yield program(
        "conformance-assert-enclosing",
        """
        ClassLoader loader = Main.class.getClassLoader();
        loader.setClassAssertionStatus("Main$Inner", !Main.class.desiredAssertionStatus());
        Inner.check();
        """,
        """
        static class Inner {
            static void check() {
                try {
                    assert false;
                    System.out.println("off");
                } catch (AssertionError e) {
                    System.out.println("on");
                }
            }
        }
        """,
        assertions=True,
    )
    yield program(
        "conformance-assert-message",
        """
        try { assert false : 'a'; } catch (AssertionError e) { System.out.println(e.getMessage()); }
        try { assert false : 42L; } catch (AssertionError e) { System.out.println(e.getMessage()); }
        try { assert false : (short) 7; } catch (AssertionError e) { System.out.println(e.getMessage()); }
        try { assert false : 5.5; } catch (AssertionError e) { System.out.println(e.getMessage()); }
        try { assert false : 0.25f; } catch (AssertionError e) { System.out.println(e.getMessage()); }
        try { assert false : true; } catch (AssertionError e) { System.out.println(e.getMessage()); }
        try { assert false : new Exception("cause"); }
        catch (AssertionError e) { System.out.println(e.getCause().getMessage()); }
        System.out.println("done");
        """,
        assertions=True,
    )
    yield program(
        "conformance-assert-lambda",
        """
        int[] data = {0};
        Runnable run = () -> { assert ++data[0] > 0; };
        run.run();
        System.out.println(data[0]);
        """,
        assertions=True,
    )
    yield program(
        "conformance-assert-always-true",
        'assert true; System.out.println("ok");',
        assertions=True,
    )
    for suffix, code, stmt in [
        ("type", "prob.found.req", "assert 1;"),
        (
            "void",
            "void.not.allowed.here",
            "assert false : System.out.println();",
        ),
        (
            "assignment",
            "var.might.not.have.been.initialized",
            "int i; assert (i = 1) > 0; System.out.println(i);",
        ),
        (
            "unassignment",
            "var.might.already.be.assigned",
            "final int i; try { assert false : (i = 1); } catch (AssertionError err) {} i = 2;",
        ),
    ]:
        yield invalid(
            "conformance-assert-" + suffix, code, "void f() { " + stmt + " }"
        )
    yield program(
        "conformance-enum-bodies",
        """
        for (Op op : Op.values()) {
            System.out.println(op + "=" + op.apply(5) + "/" + op.ordinal());
            System.out.println(op.getClass().isAnonymousClass());
            System.out.println(op.getDeclaringClass() == Op.class);
        }
        System.out.println(Op.class.getPermittedSubclasses().length);
        """,
        """
        enum Op {
            PLUS(2) { @Override long apply(int x) { return x + n; } },
            TIMES(3) { @Override long apply(int x) { return x * n; } };
            final long n;
            Op(long value) { n = value; }
            abstract long apply(int x);
        }
        """,
    )
    yield program(
        "conformance-enum-interface",
        """
        for (Runnable task : Task.values()) task.run();
        """,
        """
        enum Task implements Runnable {
            A { public void run() { System.out.println(name()); } },
            B { public void run() { A.run(); System.out.println(ordinal()); } }
        }
        """,
    )
    yield program(
        "conformance-enum-partial",
        """
        System.out.println(Mode.A.score() + Mode.B.score());
        System.out.println(Mode.class.isSealed());
        """,
        """
        sealed interface Setting permits Mode {}
        enum Mode implements Setting {
            A, B { int extra = 5; int score() { return super.score() + extra; } };
            int score() { return 7; }
        }
        """,
    )
    for suffix, code, declaration in [
        (
            "abstract",
            "abstract.cant.be.instantiated",
            "A, B { void f() {} }; abstract void f();",
        ),
        ("missing", "does.not.override.abstract", "A {}; abstract void f();"),
        ("final", "override.meth", "A { void f() {} }; final void f() {}"),
        ("empty", "does.not.override.abstract", "; abstract void f();"),
    ]:
        yield invalid(
            "conformance-enum-" + suffix, code, "enum E { " + declaration + " }"
        )
    yield program(
        "conformance-assert-interface",
        """
        try { new Worker().check(); } catch (AssertionError ex) { System.out.println(ex.getMessage()); }
        try { Check.checkStatic(); } catch (AssertionError ex) { System.out.println(ex.getMessage()); }
        System.out.println(Check.class.getFields().length);
        """,
        """
        interface Check {
            default void check() { assert false : "default"; }
            static void checkStatic() { assert false : "static"; }
        }
        static class Worker implements Check {}
        """,
        assertions=True,
    )
    yield Case(
        "conformance-assert-conflict",
        {
            "Bad.java": "class Bad { boolean $assertionsDisabled; void f() { assert false; } }"
        },
        None,
        "cannot.generate.class",
    )
    yield program(
        "conformance-inherited-wildcard",
        """
        System.out.println(new Settings().getProperty("k", "v"));
        new Handler().handle(java.util.List.of(7));
        """,
        """
        static class Settings extends java.util.Properties {}
        interface Consumer { void handle(java.util.List<? extends Object> x); }
        static class Handler implements Consumer {
            @Override public void handle(java.util.List<?> x) { System.out.println(x); }
        }
        """,
    )
    yield invalid(
        "conformance-enum-body-abstract",
        "does.not.override.abstract",
        "enum E { A, B { abstract void missing(); } }",
    )
    for suffix, value in [("self", "B"), ("earlier", "A"), ("field", "E.x")]:
        yield invalid(
            "conformance-enum-ref-" + suffix,
            "illegal.enum.static.ref",
            "enum E { A, B { Object y = " + value + "; }; static int x = 1; }",
        )
    yield invalid(
        "conformance-outer-error-first",
        "already.defined",
        "void f(int i) { int i = 0; }\n    class Inner { int broken() {} }",
    )
