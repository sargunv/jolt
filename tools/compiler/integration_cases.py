"""Cross-feature and binary-linkage probes against the Java 25 platform."""

from pathlib import Path

from cases import Case, invalid, program


def lambda_cases():
    yield program(
        "lambda-captures",
        """
        Main obj = new Main();
        java.util.function.LongUnaryOperator add = obj.add(10L);
        obj.base = 7;
        System.out.println(add.applyAsLong(25L));
        """,
        """
        int base = 3;
        java.util.function.LongUnaryOperator add(long amount) {
            return (long n) -> n + this.base + amount;
        }
        """,
    )
    yield program(
        "lambda-targets",
        """
        Runnable r = (() -> System.out.println("parenthesized"));
        Object cast = (Runnable) () -> System.out.println("cast");
        Runnable selected = args.length == 0 ? () -> r.run() : ((Runnable) cast)::run;
        selected.run();
        ((Runnable) cast).run();
        new Main().show();
        """,
        """
        int base = 4;
        int add(int n) { return base + n; }
        void show() {
            java.util.function.IntUnaryOperator plus = n -> add(n);
            System.out.println(plus.applyAsInt(38));
        }
        """,
    )
    yield program(
        "lambda-nested",
        """
        int extra = 2;
        java.util.function.IntFunction<java.util.function.IntUnaryOperator> f =
                a -> b -> a + b + extra;
        System.out.println(f.apply(10).applyAsInt(30));
        """,
    )
    yield program(
        "lambda-functions",
        """
        java.util.function.UnaryOperator<String> trim = s -> s.trim();
        java.util.function.ToIntFunction<String> size = String::length;
        java.util.function.Supplier<StringBuilder> make = StringBuilder::new;
        StringBuilder receiver = make.get();
        java.util.function.Consumer<String> append = receiver::append;
        append.accept(trim.apply("  work  "));
        System.out.println(size.applyAsInt(receiver.toString()));
        """,
    )
    yield program(
        "lambda-check-null",
        """
        String text = null;
        try {
            java.util.function.IntSupplier length = text::length;
            System.out.println("missed null");
        } catch (NullPointerException ex) {
            System.out.println("null");
        }
        """,
    )
    yield program(
        "lambda-runnable",
        """
        int[] a = {0};
        Runnable task = () -> a[0]++;
        task.run();
        System.out.println(a[0]);
        """,
    )
    yield Case(
        "lambda-source",
        {
            "Main.java": """
            interface Action {
                boolean equals(Object other);
                int run(int value);
            }
            public class Main {
                public static void main(String[] args) {
                    Action f = (var n) -> n * n;
                    System.out.println(f.run(9));
                }
            }"""
        },
    )
    for name, reason, source in (
        (
            "modified",
            "cant.ref.non.effectively.final.var",
            "int x = 1; x++; Runnable r = () -> System.out.println(x);",
        ),
        (
            "modified-after",
            "cant.ref.non.effectively.final.var",
            "int x = 1; Runnable r = () -> System.out.println(x); x++;",
        ),
        (
            "shadow",
            "already.defined",
            "int x = 1; java.util.function.IntSupplier f = () -> { int x = 2; return x; };",
        ),
        (
            "value-in-void",
            "prob.found.req",
            "Runnable r = () -> 3;",
        ),
        (
            "bad-method-ref",
            "prob.found.req",
            "java.util.function.IntSupplier f = Math::abs;",
        ),
    ):
        yield invalid(
            "lambda-" + name, reason, "void test() { " + source + " }"
        )


def integration():
    from annotation_cases import annotations
    from binding_cases import binding_cases
    from cast_cases import cast_cases
    from conformance_cases import conformance
    from flow_cases import flow
    from functional_cases import functional_cases
    from generic_cases import generic_cases
    from import_cases import import_cases
    from inner_cases import inner_cases
    from intersection_cases import intersection_cases
    from local_cases import local_cases
    from module_cases import module_cases
    from record_cases import record_cases
    from sealed_cases import sealed_cases
    from switch_cases import switch_cases

    # The independent inspector in observe() is always built by javac.
    # Exercise a second copy from the candidate output on the same sources.
    helpers = {
        name: Path(__file__).with_name(name).read_text(encoding="utf-8")
        for name in (
            "Inspect.java",
            "Langtools.java",
            "PlatformScope.java",
            "Sweep.java",
            "Warm.java",
        )
    }
    helpers["Main.java"] = """
        public class Main {
            public static void main(String[] args) throws Exception {
                var location = Main.class.getProtectionDomain().getCodeSource().getLocation();
                Inspect.main(new String[] {java.nio.file.Path.of(location.toURI()).toString()});
            }
        }
    """
    yield Case("compiler-tools", helpers)
    yield from annotations()
    yield from binding_cases()
    yield from cast_cases()
    yield from flow()
    yield from conformance()
    yield from inner_cases()
    yield from intersection_cases()
    yield from local_cases()
    yield from import_cases()
    yield from generic_cases()
    yield from module_cases()
    yield from record_cases()
    yield from sealed_cases()
    yield from switch_cases()
    yield from deconstruction()
    yield from lambda_cases()
    yield from functional_cases()
    yield Case(
        "binary-generic-raw-owner",
        {
            "lib/Box.java": """
                package lib;
                public class Box<T> {
                    public static class Text extends Box<String> {}
                    public class Item extends java.util.ArrayList<String> {
                        public java.util.List<String> labels = java.util.List.of("field");
                        public <V> V choose(V value) { return value; }
                        public static <V> V select(V value) { return value; }
                        public class Child {
                            public java.util.List<String> names() { return labels; }
                        }
                    }
                }
            """
        },
        "Client",
        client="""
        import lib.Box;
        public class Client {
            static String kind(String value) { return "String"; }
            static String kind(Object value) { return "Object"; }
            public static void main(String[] args) {
                Box<String> box = new Box<>();
                Box<String>.Item item = box.new Item();
                item.add("parent");
                Box.Item raw = item;
                Box.Text.Item inherited = new Box.Text().new Item();
                System.out.println(inherited.labels.get(0).length());
                System.out.println(kind(item.labels.get(0)));
                System.out.println(kind(raw.labels.get(0)));
                System.out.println(kind(raw.get(0)));
                System.out.println(kind(raw.choose("method")));
                System.out.println(kind(raw.new Child().names().get(0)));
                System.out.println(kind(Box.Item.select("static")));
            }
        }
        """,
    )
    for kind, expression in [
        ("field", "item.labels.get(0)"),
        ("method", 'item.choose("text")'),
        ("supertype", "item.get(0)"),
    ]:
        yield invalid(
            "raw-owner-" + kind,
            "prob.found.req",
            f"""
            static class Box<T> {{
                class Item extends java.util.ArrayList<String> {{
                    java.util.List<String> labels;
                    <V> V choose(V value) {{ return value; }}
                }}
            }}
            String read(Box.Item item) {{ return {expression}; }}
            """,
        )
    yield Case(
        "binary-generic-owners",
        {
            "lib/Outer.java": """
                package lib;
                public class Outer<A> {
                    private final A key;
                    public Outer(A key) { this.key = key; }
                    public class Pair<B> {
                        private final B value;
                        public Pair(B value) { this.value = value; }
                        public A key() { return key; }
                        public class End<C> {
                            public final C data;
                            public End(C data) { this.data = data; }
                            public A first() { return key; }
                            public B second() { return value; }
                        }
                    }
                    public static Outer<String>.Pair<Integer>.End<Double> triple() {
                        Outer<String> outer = new Outer<>("total");
                        return outer.new Pair<Integer>(42).new End<Double>(0.5);
                    }
                }
            """
        },
        "Client",
        client="""
        import lib.Outer;
        public class Client {
            public static void main(String[] args) {
                var triple = Outer.triple();
                String key = triple.first();
                Integer value = triple.second();
                Double data = triple.data;
                System.out.println(key + (value + data));
                Outer<String> outer = new Outer<>("raw");
                Outer<String>.Pair<?> pair = outer.new Pair<>(1);
                System.out.println(pair.key().length());
                Outer raw = outer;
                Outer.Pair erased = raw.new Pair(2);
                Object result = erased.key();
                System.out.println(result);
            }
        }
        """,
    )
    yield program(
        "jdk-buffer",
        """
        java.nio.ByteBuffer bytes = java.nio.ByteBuffer.allocate(16);
        bytes.order(java.nio.ByteOrder.LITTLE_ENDIAN);
        bytes.putLong(0x1122334455667788L).flip();
        System.out.println(Integer.toHexString(bytes.getInt()));
        System.out.println(bytes.remaining());
        """,
    )
    yield program(
        "jdk-time",
        """
        java.time.LocalDate day = java.time.LocalDate.of(2024, 2, 29);
        System.out.println(day.plusYears(1));
        System.out.println(java.time.temporal.ChronoUnit.DAYS.between(day, day.plusYears(1)));
        """,
    )
    yield program(
        "jdk-module",
        'System.out.println(java.sql.Date.valueOf("2026-01-31").toLocalDate());',
    )
    yield program(
        "jdk-map",
        """
        java.util.Map<String, Integer> counts = new java.util.HashMap<>();
        counts.put("x", 3);
        int value = counts.get("x");
        System.out.println(value + counts.getOrDefault("missing", 2));
        """,
    )
    yield program(
        "jdk-list",
        """
        java.util.List<String> names = new java.util.ArrayList<>();
        names.add("delta");
        names.add("beta");
        for (String s : names) System.out.println(s.substring(1));
        System.out.println(names.get(0).length());
        """,
    )
    yield program(
        "jdk-stream",
        """
        int total = java.util.stream.IntStream.range(1, 10)
                .filter(n -> n % 2 != 0)
                .map(n -> n * n)
                .sum();
        System.out.println(total);
        """,
    )
    yield program(
        "generic-class",
        'Box<String> b = new Box<>("ok"); System.out.println(b.get().length());',
        "static class Box<T> { final T v; Box(T v) { this.v = v; } T get() { return v; } }",
    )
    yield program(
        "generic-method",
        'System.out.println(id("java").length());',
        "static <T> T id(T value) { return value; }",
    )
    yield program(
        "default-method",
        "Greet g = new Child(); System.out.println(g.hello());",
        """
        interface Greet { default String hello() { return "hello"; } }
        static class Child implements Greet {}
        """,
    )
    yield program(
        "covariant",
        "Base b = new Child(); System.out.println(b.f());",
        """
        static class Base { Object f() { return null; } }
        static class Child extends Base { String f() { return "bridge"; } }
        """,
    )
    yield program(
        "boxed",
        """
        Integer n = 10;
        Long m = 15L;
        Number x = 23;
        System.out.println(n + m + x.intValue());
        System.out.println(n == 10);
        """,
    )
    yield program(
        "boxing-choice",
        """
        Integer a = 10;
        System.out.println(select(a));
        System.out.println(select(10));
        """,
        """
        static int select(long n) { return 1; }
        static int select(Integer n) { return 2; }
        """,
    )
    yield program(
        "varargs",
        """
        System.out.println(sum());
        System.out.println(sum(1, 2, 3));
        System.out.println(sum(new int[]{4, 5}));
        """,
        "static int sum(int... xs) { int n = 0; for (int x : xs) n += x; return n; }",
    )
    yield program(
        "jdk-varargs",
        'System.out.println(String.join("/", "usr", "local", "bin"));',
    )
    yield program(
        "catch-finally",
        """
        System.out.println(read("14"));
        System.out.println(read("bad"));
        """,
        """
        static int read(String s) {
            try { return Integer.parseInt(s); }
            catch (NumberFormatException e) { return -1; }
            finally { System.out.println("done"); }
        }
        """,
    )
    yield program(
        "finally-return",
        "System.out.println(read());",
        "static int read() { try { return 1; } finally { return 2; } }",
    )
    yield program(
        "finally-jump",
        """
        int n = 0;
        for (int i = 0; i < 4; i++) {
            try {
                if (i == 1) continue;
                if (i == 2) break;
                n += i;
            } finally { n += 10; }
        }
        System.out.println(n);
        """,
    )
    yield program(
        "checked-catch",
        """
        try { fail(); }
        catch (java.io.IOException e) { System.out.println(e.getMessage()); }
        """,
        'static void fail() throws java.io.IOException { throw new java.io.IOException("bad"); }',
    )
    yield program(
        "multi-catch",
        """
        try { System.out.println(Integer.parseInt("bad")); }
        catch (IllegalArgumentException | IllegalStateException e) {
            System.out.println(e.getClass().getSimpleName());
        }
        """,
    )
    yield program(
        "resources",
        """
        try (java.io.StringReader r = new java.io.StringReader("ok")) {
            System.out.println(r.read());
        } catch (java.io.IOException e) { System.out.println(e); }
        """,
    )
    yield program(
        "lambda-block",
        """
        int base = 4;
        java.util.function.IntBinaryOperator f = (x,y) -> {
            int sum = x + y;
            return sum * base;
        };
        System.out.println(f.applyAsInt(2, 3));
        """,
    )
    yield program(
        "lambda-box",
        """
        java.util.function.Function<String, Integer> size = s -> s.length();
        System.out.println(size.apply("four") + 1);
        """,
    )
    yield program(
        "method-ref",
        """
        java.util.function.IntUnaryOperator abs = Math::abs;
        System.out.println(abs.applyAsInt(-40));
        """,
    )
    yield program(
        "record-values",
        """
        Item a = new Item("sku", 7L, false);
        Item b = new Item(new String("sku"), 7L, false);
        System.out.println(a.equals(b));
        System.out.println(a.hashCode());
        System.out.println(a);
        System.out.println(a.name());
        """,
        "record Item(String name, long n, boolean flag) {}",
    )
    yield program(
        "record-ctor",
        "System.out.println(new Point(-4));",
        "record Point(int n) { Point { n = Math.abs(n); } }",
    )
    yield program(
        "record-generic-compact",
        """
        Pair<String> pair = new Pair<>(null, "second");
        String first = pair.first();
        System.out.println(first.length());
        System.out.println(pair.second().toUpperCase());
        System.out.println(pair);
        """,
        """
        record Pair<T>(T first, T second) {
            Pair { if (first == null) first = second; }
            public T second() { return this.second; }
        }
        """,
    )
    yield program(
        "record-generic-bounds",
        """
        Amount<Integer> a = new Amount<>(42);
        System.out.println(a.value().intValue());
        java.util.function.Supplier<Integer> s = a;
        System.out.println(s.get());
        """,
        """
        record Amount<T extends Number & Comparable<T>>(T value)
                implements java.util.function.Supplier<T> {
            Amount { if (value.intValue() < 0) throw new IllegalArgumentException(); }
            public T get() { return value; }
        }
        """,
    )
    yield program(
        "record-generic-dependent",
        """
        Sum<Number, Integer> pair = new Sum<>(40L, 2);
        System.out.println(pair.sum());
        """,
        """
        record Sum<T extends Number, U extends T>(T first, U second) {
            int sum() { return first.intValue() + second.intValue(); }
        }
        """,
    )
    yield program(
        "record-generic-recursive",
        """
        Range<String> r = new Range<>("z", "a");
        System.out.println(r.low() + r.high());
        """,
        """
        record Range<T extends Comparable<T>>(T low, T high) {
            Range {
                if (low.compareTo(high) > 0) {
                    T tmp = low;
                    low = high;
                    high = tmp;
                }
            }
        }
        """,
    )
    yield Case(
        "record-generic-outer",
        {"Outer.java": "class Outer<T> { record Box<V>(T value) {} }"},
        None,
        "non-static.cant.be.ref",
    )
    yield Case(
        "record-generic-client",
        {
            "api/Entry.java": """
            package api;
            public record Entry<K extends CharSequence, V>(K key, java.util.List<? extends V> items, V[] values) {
                public Entry { if (key.length() == 0) throw new IllegalArgumentException(); }
            }
            """
        },
        "Client",
        client="""
        import api.Entry;
        public class Client {
            public static void main(String[] args) {
                Entry<String, Integer> entry = new Entry<>("key", java.util.List.of(3), new Integer[]{7});
                System.out.println(entry.key().toUpperCase());
                System.out.println(entry.items().get(0) + entry.values()[0]);
                for (var c : Entry.class.getRecordComponents())
                    System.out.println(c.getName() + " " + c.getGenericType());
                for (var p : Entry.class.getDeclaredConstructors()[0].getParameters())
                    System.out.println(p.getName() + " " + p.getParameterizedType());
            }
        }
        """,
    )
    yield Case(
        "protected",
        {
            "p/Base.java": "package p; public class Base { protected int value() { return 42; } }",
            "q/Main.java": """
            package q;
            public class Main extends p.Base {
                public static void main(String[] args) { System.out.println(new Main().value()); }
            }""",
        },
        "q.Main",
    )
    yield Case(
        "javac-client",
        {
            "api/Words.java": """
            package api;
            public class Words {
                public static final String TAG = "java" + 25;
                public static java.util.List<String> all() throws java.io.IOException {
                    return java.util.List.of("one", "two");
                }
            }"""
        },
        "Client",
        client="""
        import api.Words;
        public class Client {
            public static void main(String[] args) {
                switch ("java25") {
                    case Words.TAG -> System.out.println(Words.TAG);
                }
                try { System.out.println(Words.all().get(0).length()); }
                catch (java.io.IOException e) { throw new AssertionError(e); }
            }
        }
        """,
    )
    yield Case(
        "javac-record-client",
        {"api/Pair.java": "package api; public record Pair(int x, int y) {}"},
        "Client",
        client="""
        import api.Pair;
        public class Client {
            public static void main(String[] args) {
                Object point = new Pair(3, 4);
                if (point instanceof Pair(int x, int y)) System.out.println(x + y);
                System.out.println(Pair.class.getRecordComponents().length);
            }
        }
        """,
    )

    for name, reason, members in [
        ("bad-box", "prob.found.req", "Long f() { return 42; }"),
        ("bad-varargs", "varargs.must.be.last", "void f(int... x, int y) {}"),
        (
            "bad-list",
            "cant.apply.symbols",
            "void f(java.util.List<String> xs) { xs.add(3); }",
        ),
        (
            "bad-generic",
            "prob.found.req",
            "void f(java.util.List<String> xs) { java.util.List<Object> ys = xs; }",
        ),
        (
            "bad-throws",
            "unreported.exception.need.to.catch.or.throw",
            "void f() { throw new java.io.IOException(); }",
        ),
        (
            "bad-catch",
            "except.never.thrown.in.try",
            "void f() { try {} catch (java.io.IOException e) {} }",
        ),
        (
            "catch-order",
            "except.already.caught",
            "void f() { try {} catch (Exception e) {} catch (RuntimeException e) {} }",
        ),
        (
            "capture",
            "cant.ref.non.effectively.final.var",
            "void f() { int x = 1; Runnable r = () -> System.out.println(x); x++; }",
        ),
        (
            "bad-lambda",
            "prob.found.req",
            "java.util.function.IntUnaryOperator f = n -> true;",
        ),
        (
            "record-generic-argument",
            "not.within.bounds",
            "record Box<T extends Number>(T value) {} Box<String> bad;",
        ),
        (
            "record-generic-static",
            "non-static.cant.be.ref",
            "record Box<T>(T value) { static T bad; }",
        ),
        (
            "record-generic-duplicate",
            "already.defined",
            "record Box<T, T>(T value) {}",
        ),
        (
            "record-generic-accessor",
            "invalid.accessor.method.in.record",
            "record Box<T>(T value) { public Object value() { return value; } }",
        ),
        (
            "record-generic-accessor-shadow",
            "invalid.accessor.method.in.record",
            "record Box<T>(T value) { public <T> T value() { return null; } }",
        ),
        (
            "record-generic-diamond",
            "cant.apply.diamond.1",
            'record Box<T extends Number>(T value) {} Object x = new Box<>("oops");',
        ),
        (
            "record-generic-read",
            "var.might.not.have.been.initialized",
            "record Box<T>(T value) { Box { value = (this).value; } }",
        ),
        (
            "record-generic-write",
            "cant.assign.val.to.var",
            "record Box<T>(T value) { Box { this.value = value; } }",
        ),
        (
            "record-field",
            "record.cannot.declare.instance.fields",
            "record Point(int x) { int extra; }",
        ),
    ]:
        yield invalid(name, reason, members)
    for name, reason, base, derived in [
        (
            "inaccessible",
            "not.def.public.cant.access",
            "class Base {}",
            "class Sub extends p.Base {}",
        ),
        (
            "package-private",
            "not.def.public.cant.access",
            "public class Base { int n; }",
            "class Sub { int f(p.Base b) { return b.n; } }",
        ),
        (
            "protected-receiver",
            "report.access",
            "public class Base { protected int n; }",
            "class Sub extends p.Base { int f(p.Base b) { return b.n; } }",
        ),
        (
            "final-override",
            "override.meth",
            "public class Base { public final void f() {} }",
            "class Sub extends p.Base { public void f() {} }",
        ),
        (
            "weak-access",
            "override.weaker.access",
            "public class Base { public void f() {} }",
            "class Sub extends p.Base { protected void f() {} }",
        ),
    ]:
        yield Case(
            name,
            {
                "p/Base.java": "package p; " + base,
                "q/Sub.java": "package q; " + derived,
            },
            None,
            reason,
        )
    yield program(
        "switch-tables",
        """
        for (int i : new int[]{-1, 0, 1, 2, 3, 4, 1000000}) {
            System.out.println(dense(i));
            System.out.println(sparse(i));
        }
        """,
        """
        static int dense(int i) {
            int n = 0;
            switch (i) {
                case -1: case 0: n += 1;
                case 1: n += 2; break;
                case 3, 4: n += 4; break;
                default: n = -1;
            }
            return n;
        }
        static long sparse(int i) {
            return 8L + switch (i) {
                case 1000000 -> 9000L;
                case 0, -1 -> { if (i == 0) yield 12; yield 5; }
                default -> 1;
            };
        }
        """,
    )
    yield program(
        "finally-local",
        "System.out.println(f(false)); System.out.println(f(true));",
        """
        static int f(boolean b) {
            int x;
            try { x = 3; if (b) return x + 1; }
            finally { System.out.println("cleanup"); }
            return x;
        }
        """,
    )
    yield program(
        "resources-suppressed",
        "run(true); run(false);",
        """
        static class Resource implements AutoCloseable {
            final String id;
            Resource(String id) { this.id = id; }
            public void close() { throw new IllegalStateException(id); }
        }
        static void run(boolean fail) {
            try (Resource a = new Resource("first"); Resource b = new Resource("second")) {
                if (fail) throw new IllegalArgumentException("body");
            } catch (RuntimeException e) {
                System.out.println(e.getMessage());
                for (Throwable t : e.getSuppressed()) System.out.println(t.getMessage());
            }
        }
        """,
    )
    yield program(
        "enum-initialization",
        """
        Color[] first = Color.values();
        first[1] = null;
        for (Color c : Color.values()) {
            System.out.println(c.name() + c.ordinal() + "=" + c.value);
        }
        System.out.println(Color.valueOf("BLUE") == Color.BLUE);
        System.out.println(Color.count);
        System.out.println(Color.class.getSimpleName());
        System.out.println(int.class.getName());
        System.out.println(int[].class.getName());
        """,
        """
        enum Color {
            RED(10), BLUE, GREEN(20);
            final int base = ordinal() * 2;
            final long value;
            static final int count = values().length;
            Color(long n) { value = base + n; }
            Color() { this(7); }
        }
        """,
    )
    yield invalid(
        "enum-creation",
        "enum.cant.be.instantiated",
        "enum E { A } E e = new E();",
    )
    yield invalid(
        "enum-public", "mod.not.allowed.here", "enum E { A; public E() {} }"
    )
    yield program(
        "anonymous-capture",
        """
        Main m = new Main();
        Runnable r = m.make(42L);
        m.value = 11;
        r.run();
        System.out.println(r.getClass().isAnonymousClass());
        System.out.println(r.getClass().getEnclosingMethod().getName());
        System.out.println(r.getClass().getNestHost().getName());
        """,
        """
        private int value;
        Runnable make(long number) {
            return new Runnable() {
                public void run() { System.out.println(number + Main.this.value); }
            };
        }
        """,
    )
    yield program(
        "anonymous-suppliers",
        """
        java.util.function.Supplier<String> x = new java.util.function.Supplier<>() {
            public String get() { return "one"; }
        };
        java.util.function.Supplier<String> y = new java.util.function.Supplier<String>() {
            public String get() { return "two"; }
        };
        System.out.println(x.get() + y.get());
        """,
    )
    yield Case(
        "bridge-arguments",
        {
            "Length.java": """
            public class Length implements java.util.Comparator<String> {
                @Override public int compare(String a, String b) {
                    return a.length() - b.length();
                }
            }
            """,
        },
        main="Client",
        client="""
        public class Client {
            public static void main(String[] args) {
                java.util.Comparator<String> c = new Length();
                System.out.println(c.compare("Java", "25"));
                java.util.Comparator raw = c;
                try { raw.compare(1, 2); }
                catch (ClassCastException expected) { System.out.println("checked"); }
            }
        }
        """,
    )
    yield program(
        "bridge-default",
        """
        Op op = () -> "bridge";
        java.util.function.Supplier<String> s = op;
        System.out.println(s.get());
        """,
        """
        @FunctionalInterface interface Op extends java.util.function.Supplier<String> {
            String text();
            @Override default String get() { return text(); }
        }
        """,
    )
    yield Case(
        "visibility-bridge",
        {
            "p/Facade.java": """
            package p;
            class Hidden { public int read() { return 35; } }
            public class Facade extends Hidden {}
            """,
        },
        main="Client",
        client="""
        public class Client {
            public static void main(String[] args) throws Exception {
                p.Facade f = new p.Facade();
                System.out.println(f.read());
                System.out.println(f.getClass().getMethod("read").invoke(f));
            }
        }
        """,
    )
    yield Case(
        "static-imports",
        {
            "Main.java": """
            import static java.lang.Math.*;
            import static p.Codes.SUCCESS;
            import static java.lang.System.out;
            public class Main {
                public static void main(String[] args) {
                    switch (max(41, SUCCESS)) {
                        case SUCCESS: out.println("yes"); break;
                        default: out.println("no");
                    }
                }
            }
            """,
            "p/Codes.java": "package p; public class Codes { public static final int SUCCESS = 42; }",
        },
    )
    yield Case(
        "bad-static-import",
        {"Bad.java": "import static java.lang.String.substring; class Bad {}"},
        None,
        "cant.resolve.location",
    )
    yield Case(
        "inaccessible-declaring-class",
        {
            "p/Exposed.java": """
            package p;
            class Hidden {
                public int n = 2;
                public final int f() { return 40; }
                public static int read() { return 7; }
            }
            public class Exposed extends Hidden {}
            """,
            "Main.java": """
            public class Main {
                public static void main(String[] args) {
                    p.Exposed e = new p.Exposed();
                    java.util.function.IntSupplier f = e::f;
                    java.util.function.IntSupplier read = p.Exposed::read;
                    java.util.function.ToIntFunction<p.Exposed> unbound = p.Exposed::f;
                    System.out.println(e.n + e.f() + p.Exposed.read() + f.getAsInt());
                    System.out.println(read.getAsInt() + unbound.applyAsInt(e));
                }
            }
            """,
        },
    )


def deconstruction():
    yield from bounded_record_patterns()
    yield program(
        "deconstruct-nested",
        """
        show(new Row(new Point(3, 4), "ok"));
        show(new Row(new Point(5, 6), 42));
        show(new Row(null, "no"));
        show(null);
        """,
        """
        record Point(long x, long y) {}
        record Row(Point p, Object tag) {}
        static void show(Object value) {
            if (value instanceof Row(Point(var x, long y), String s) && y > x) {
                System.out.println(s + (x + y));
            } else if (value instanceof Row(_, Object tag)) {
                System.out.println(tag);
            } else {
                System.out.println("none");
            }
        }
        """,
    )
    yield program(
        "deconstruct-accessors",
        """
        System.out.println(match(new Item("x", 5)));
        System.out.println(match(new Item("x", -1)));
        System.out.println(match(new Item(3, -1)));
        System.out.println(match(new Item(null, -1)));
        """,
        """
        record Item(Object tag, int n) {
            public Object tag() { System.out.print("tag "); return tag; }
            public int n() {
                System.out.print("n ");
                if (n < 0) throw new IllegalStateException("negative");
                return n + 1;
            }
        }
        static int match(Item v) {
            try {
                if (v instanceof Item(String s, int n)) return s.length() + n;
                return 0;
            } catch (MatchException e) {
                System.out.println(e.getCause());
                return -1;
            }
        }
        """,
    )
    # JLS §14.30.2 requires MatchException for a throwing accessor.
    # javac 25.0.3 propagates the cause directly from the copy of finally
    # emitted at a return inside a try with its own pattern handler.
    # The copies after the try and catch run under the outer handler.
    yield program(
        "deconstruct-handler-regions",
        """
        Object ok = new Item(4);
        Object bad = new Item(-1);
        check(() -> new Main(bad, ok));
        check(() -> new Main(ok, bad));
        check(() -> finish(ok, bad));
        check(() -> finish(bad, ok));
        check(() -> finish(null, bad));
        check(() -> { if (bad instanceof Item(int n)) System.out.println(n); });
        """,
        """
        record Item(int n) {
            public int n() {
                if (n < 0) throw new IllegalStateException("negative");
                return n;
            }
        }
        Main(boolean matched) { System.out.println(matched); }
        Main(Object before, Object after) {
            this(before instanceof Item(int n));
            if (after instanceof Item(int m)) System.out.println(m);
        }
        static void finish(Object first, Object last) {
            try {
                if (first instanceof Item(int n)) {
                    System.out.println(n);
                    return;
                }
            } catch (MatchException e) {
                System.out.println("inner " + e.getCause());
            } finally {
                if (last instanceof Item(int m)) System.out.println(m);
            }
        }
        static void check(Runnable action) {
            try { action.run(); }
            catch (MatchException e) { System.out.println("outer " + e.getCause()); }
            catch (IllegalStateException e) { System.out.println("direct " + e); }
        }
        """,
    )
    yield program(
        "deconstruct-generic",
        """
        System.out.println(upper(new Box<>("ok")));
        System.out.println(upper(new Box<>(null)));
        System.out.println(upper(null));
        """,
        """
        record Box<T>(T item) {}
        static String upper(Box<String> box) {
            if (!(box instanceof Box(var value))) return "empty";
            return value == null ? "null" : value.toUpperCase();
        }
        """,
    )
    yield program(
        "deconstruct-switch",
        """
        System.out.println(score(new Data("abc")));
        System.out.println(score(new Data("")));
        System.out.println(score(new Data(null)));
        System.out.println(score(null));
        """,
        """
        record Data(Object v) {}
        static int score(Data d) {
            return switch (d) {
                case null -> -1;
                case Data(String s) when !s.isEmpty() -> s.length();
                case Data(Object o) -> o == null ? 1 : 0;
                default -> 2;
            };
        }
        """,
    )
    # javac shares a read across adjacent non-null component tests. A guard
    # can restart that inner switch. A nullable or unrelated case ends it.
    yield program(
        "deconstruct-switch-sharing",
        """
        System.out.println(adjacent(new Box("first")));
        System.out.println(adjacent(new Box(1)));
        System.out.println(adjacent(new Box(-1)));
        System.out.println(adjacent(new Box(null)));
        System.out.println(adjacent(0));
        System.out.println(separated(new Box(1)));
        """,
        """
        record Box(Object value) {
            public Object value() { System.out.print("v"); return value; }
        }
        static int adjacent(Object x) {
            return switch (x) {
                case Box(String s) -> 1;
                case Box(Integer i) when i > 0 -> 2;
                case Box(Number n) -> 3;
                case Box(var any) -> 4;
                default -> 5;
            };
        }
        static int separated(Object x) {
            return switch (x) {
                case Box(String s) -> 1;
                case Long _ -> 2;
                case Box(Integer i) -> 3;
                default -> 4;
            };
        }
        """,
    )
    # The last exact primitive binding joins the null label, ending a
    # second level of sharing. Exercise all primitive bootstrap descriptors.
    probes, records = [], []
    for kind, value in (
        ("boolean", "true"),
        ("byte", "(byte) 1"),
        ("short", "(short) 2"),
        ("char", "'a'"),
        ("int", "3"),
        ("long", "4L"),
        ("float", "5f"),
        ("double", "6d"),
    ):
        name = kind.title() + "Box"
        probes.append(
            f'for (Object x : new Object[] {{"text", 1, 2L, null}}) '
            f"System.out.println(pick{name}(new {name}({value}, x)));"
        )
        records.append(f"""
        record {name}({kind} key, Object value) {{
            public {kind} key() {{ System.out.print("k"); return key; }}
            public Object value() {{ System.out.print("v"); return value; }}
        }}
        static int pick{name}(Object o) {{
            return switch (o) {{
                case {name}({kind} n, String s) -> 1;
                case {name}({kind} n, Integer i) -> 2;
                case {name}({kind} n, Number d) -> 3;
                default -> 0;
            }};
        }}
        """)
    yield program(
        "deconstruct-switch-primitives", "\n".join(probes), "".join(records)
    )
    yield program(
        "deconstruct-switch-order",
        """
        System.out.println(read(new Row(new Box("abc"), 2)));
        System.out.println(read(new Row(new Box(1), 2)));
        System.out.println(read(new Row(new Box("abc"), null)));
        System.out.println(read(new Row(null, 2)));
        """,
        """
        record Box(Object value) {
            public Object value() { System.out.print("v"); return value; }
        }
        record Row(Box box, Object tag) {
            public Box box() { System.out.print("b"); return box; }
            public Object tag() { System.out.print("t"); return tag; }
        }
        static int read(Object row) {
            return switch (row) {
                case Row(Box(String s), Integer tag) -> s.length() + tag;
                default -> -1;
            };
        }
        """,
    )
    yield program(
        "deconstruct-switch-failures",
        """
        check(new Box(null));
        check(new Box("guard"));
        check(new Box(3));
        """,
        """
        record Box(Object value) {
            public Object value() {
                if (value == null) throw new IllegalStateException("accessor");
                return value;
            }
        }
        static boolean fail(String s) { throw new IllegalStateException(s); }
        static void check(Object x) {
            try {
                int result = switch (x) {
                    case Box(String s) when fail(s) -> 0;
                    case Box(Integer n) -> n;
                    default -> -1;
                };
                System.out.println(result);
            } catch (MatchException e) {
                System.out.println("wrapped " + e.getCause());
            } catch (IllegalStateException e) {
                System.out.println("direct " + e);
            }
        }
        """,
    )
    variants = """
        sealed interface Bit permits On, Off {}
        record On() implements Bit {}
        record Off() implements Bit {}
        record Pair(Bit a, Bit b) {}
        record Packet(Pair bits) {}
    """
    yield program(
        "deconstruct-product",
        """
        for (Bit a : new Bit[]{new On(), new Off(), null}) {
            for (Bit b : new Bit[]{new On(), new Off()}) {
                System.out.println(decode(new Packet(new Pair(a, b))));
            }
        }
        System.out.println(decode(new Packet(null)));
        """,
        variants
        + """
        static int decode(Packet packet) {
            try {
                return switch (packet) {
                    case Packet(Pair(On a, On b)) -> 3;
                    case Packet(Pair(On a, Off b)) -> 2;
                    case Packet(Pair(Off a, On b)) -> 1;
                    case Packet(Pair(Off a, Off b)) -> 0;
                };
            } catch (MatchException e) { return -1; }
        }
        """,
    )
    for name, last in [
        ("missing", ""),
        ("guard", "case Packet(Pair(Off a, Off b)) when flag -> 0;"),
    ]:
        yield invalid(
            "deconstruct-incomplete-" + name,
            "not.exhaustive",
            variants
            + """
            int decode(Packet packet, boolean flag) {
                return switch (packet) {
                    case Packet(Pair(On a, On b)) -> 3;
                    case Packet(Pair(On a, Off b)) -> 2;
                    case Packet(Pair(Off a, On b)) -> 1;
            """
            + last
            + "}; }",
        )
    yield invalid(
        "deconstruct-dominated-nested",
        "pattern.dominated",
        """
        record Data(Object value) {}
        record Row(Data item) {}
        int read(Row row) {
            return switch (row) {
                case Row(Data(CharSequence s)) -> 1;
                case Row(Data(String s)) -> 2;
                default -> 3;
            };
        }
        """,
    )
    yield program(
        "deconstruct-sealed-generic",
        """
        System.out.println(value(new Some<>("present"), "missing"));
        System.out.println(value(new None<>(), "missing"));
        System.out.println(length(new Some<>(new Some<>("nested"))));
        inspect(new Some<>(new StringBuilder("builder")));
        inspect(new Some<>(42));
        """,
        """
        sealed interface Option<E> permits Some, None {}
        record Some<V>(V element) implements Option<V> {}
        record None<V>() implements Option<V> {}
        static <T> T value(Option<T> input, T fallback) {
            return switch (input) {
                case Some(T v) -> v;
                case None<T> _ -> fallback;
            };
        }
        static int length(Option<Option<String>> input) {
            return input instanceof Some(Some(var s)) ? s.length() : 0;
        }
        static void inspect(Option<? super String> input) {
            if (input instanceof Some(var v)) System.out.println(v);
        }
        """,
    )
    yield invalid(
        "deconstruct-diamond-equality",
        "prob.found.req",
        "record Box<E>(java.util.List<E> xs) {} void test(java.util.List<Integer> xs) { Box<? super String> x = new Box<>(xs); }",
    )
    for name, pattern, code in [
        ("arity", "P(int x)", "incorrect.number.of.nested.patterns"),
        ("excess", "P(_, _, _)", "incorrect.number.of.nested.patterns"),
        ("duplicate", "P(int x, int x)", "match.binding.exists"),
        ("type", "P(String x, int y)", "prob.found.req"),
        ("not-record", "String(var s)", "deconstruction.pattern.only.records"),
        (
            "scope",
            "P(int x, int y) && x > 0 || y == 0",
            "cant.resolve.location",
        ),
        ("final", "P(int x, final int y) && ++y > 0", "cant.assign.val.to.var"),
        ("unsafe", "Box<String>(var x)", "instanceof.reifiable.not.safe"),
    ]:
        yield invalid(
            f"deconstruct-bad-{name}",
            code,
            "record P(int x, int y) {} record Box<T>(T t) {}\n"
            f"    boolean f(Object v) {{ return v instanceof {pattern}; }}",
        )


def bounded_record_patterns():
    # The component pattern for Base also matches null (JLS §14.30.1),
    # even after the two narrower patterns share an accessor read.
    yield Case(
        "deconstruct-bounds-dispatch",
        {
            "DispatchBounds.java": """public class DispatchBounds {
    static class Base {}
    static class Left extends Base {}
    static class Right extends Base {}
    record Box<T extends Base>(T value) {}

    static String pick(Box<?> box) {
        return switch (box) {
            case Box(Left left) -> "left";
            case Box(Right right) -> "right";
            case Box(Base value) -> value == null ? "null" : "base";
            default -> "miss";
        };
    }
    public static void main(String[] args) {
        System.out.println(pick(new Box<Left>(new Left())));
        System.out.println(pick(new Box<Base>(new Right())));
        System.out.println(pick(new Box<Base>(new Base())));
        System.out.println(pick(new Box<Base>(null)));
    }
}
"""
        },
        "DispatchBounds",
    )
    # Overloads expose the inferred static types even though all three
    # selectors refer to one record (JLS §§14.4.1, 14.30.1).
    yield Case(
        "deconstruct-bounds-locals",
        {
            "LocalBounds.java": """public class LocalBounds {
    record Sample<T extends CharSequence>(T text) {}
    static String kind(Object x) { return "object"; }
    static String kind(CharSequence x) { return "sequence"; }
    static String kind(String x) { return "string"; }

    public static void main(String[] args) {
        Sample<String> sample = new Sample<>("text");
        Sample<?> any = sample;
        Sample<? extends String> upper = sample;
        Sample<? super String> lower = sample;
        var a = any.text();
        var b = upper.text();
        var c = lower.text();
        if (any instanceof Sample(var text))
            System.out.println(kind(a) + ":" + kind(text));
        if (upper instanceof Sample(var text))
            System.out.println(kind(b) + ":" + kind(text));
        if (lower instanceof Sample(var text))
            System.out.println(kind(c) + ":" + kind(text));
    }
}
"""
        },
        "LocalBounds",
    )
    yield Case(
        "deconstruct-bounds-nested",
        {
            "ProjectedBounds.java": """import java.util.List;
public class ProjectedBounds {
    record Cell<T>(T item) {}
    record Pack<T extends Number>(Cell<T> cell, List<T> items) {}
    static String kind(Object x) { return "object"; }
    static String kind(Number x) { return "number"; }
    static String kind(Integer x) { return "integer"; }

    static String read(Pack<? super Integer> pack) {
        return switch (pack) {
            case Pack(Cell(var item), var items) -> kind(item) + ":" + kind(items.get(0));
            default -> "miss";
        };
    }
    public static void main(String[] args) {
        System.out.println(read(new Pack<Integer>(new Cell<>(1), List.of(2))));
        System.out.println(read(new Pack<Number>(new Cell<>(2.5), List.of(3))));
    }
}
"""
        },
        "ProjectedBounds",
    )
