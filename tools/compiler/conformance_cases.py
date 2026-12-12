"""Focused probes for disagreements found in the independent compiler sweeps."""

from cases import Case, invalid, program


def conformance():
    for name, kind, source in [
        (
            "lambda",
            "cant.ref.non.effectively.final.var",
            """
            void test(int x) {
                Runnable job = () -> System.out.println(x);
                x++;
            }
            """,
        ),
        (
            "anonymous",
            "cant.ref.non.effectively.final.var",
            """
            void test(int x) {
                x++;
                Runnable job = new Runnable() {
                    public void run() {
                        System.out.println(x);
                    }
                };
            }
            """,
        ),
        (
            "resource",
            "try.with.resources.expr.effectively.final.var",
            """
            void close(AutoCloseable c) throws Exception {
                try (c) {}
                c = null;
            }
            """,
        ),
        (
            "qualified",
            "cant.resolve.location.args",
            """
            void test() {
                "string".strip()
                    .missing();
            }
            """,
        ),
        (
            "dimensions",
            "limit.dimensions",
            "int " + "[]" * 255 + "\n        [] a;",
        ),
        (
            "mixed",
            "switch.mixing.case.types",
            """
            void test(int n) {
                switch (n) {
                    case 1 -> {}
                    default: break;
                }
            }
            """,
        ),
    ]:
        yield invalid(f"conformance-location-{name}", kind, source)
    methods = """
        static <T> T transform(java.util.function.Function<String, T> fn) {
            return fn.apply("abc");
        }
        static void log(Object x) { System.out.println("object " + x); }
        static void log(String x) { System.out.println("string " + x); }
        static void logNumber(int x) { System.out.println("int " + x); }
        static void logNumber(long x) { System.out.println("long " + x); }
    """
    yield program(
        "conformance-deferred-target",
        """
        log(transform(s -> s));
        log(transform((String s) -> s.length()));
        log(transform(String::length));
        log(Main.<Integer>transform(s -> s.length()));
        logNumber(transform(s -> s.length()));
        """,
        methods,
    )
    yield invalid(
        "conformance-deferred-implicit",
        "cant.apply.symbol",
        methods + "void test() { log(transform(s -> s.length())); }",
    )
    yield invalid(
        "conformance-deferred-ambiguous",
        "ref.ambiguous",
        methods
        + """
            static void log(Integer i) {}
            void test() { log(transform(s -> s)); }
        """,
    )
    projected = """
        interface Item<X> {}
        static <X> void consume(Item<X> x) { System.out.println(x == null); }
        static <X> X first(java.util.List<? extends X> xs) { return xs.get(0); }
        static <X> X only(java.util.List<X> xs) { return xs.get(0); }
    """
    yield program(
        "conformance-constraints-nested-capture",
        """
        java.util.List<Item<?>> items = java.util.Collections.singletonList(null);
        consume(first(items));
        consume(only(items));
        """,
        projected,
    )
    for method in ("first", "only"):
        yield invalid(
            f"conformance-constraints-fixed-{method}",
            "prob.found.req",
            projected
            + f"""
                void run(java.util.List<Item<?>> items) {{
                    Item<String> item = {method}(items);
                }}
            """,
        )
    constructor = """
        static class Failure<E extends Throwable> {}
        static class Fast extends Failure<RuntimeException> {}
        static class Checked extends Failure<Exception> {}
        interface Factory<R> { R get(); }
        static class Build<E extends Throwable> implements Factory<Failure<E>> {
            final Failure<E> failure;
            Build(Failure<E> value) throws E { failure = value; }
            public Failure<E> get() { return failure; }
        }
        static <T> T invoke(Factory<T> factory) { return factory.get(); }
    """
    yield program(
        "conformance-constraints-diamond",
        """
        Fast f = new Fast();
        System.out.println(invoke(new Build<>(f)) == f);
        System.out.println(invoke(new Build<>(f) {}) == f);
        """,
        constructor,
    )
    yield invalid(
        "conformance-constraints-diamond-throws",
        "unreported.exception.need.to.catch.or.throw",
        constructor + "void run(Checked f) { invoke(new Build<>(f)); }",
    )
    yield program(
        "conformance-throws-upper",
        """
        Throwable first = get();
        Exception second = get();
        java.io.Serializable third = get();
        narrow(Exception.class);
        narrow(Throwable.class);
        narrow(Object.class);
        narrow(java.io.Serializable.class);
        System.out.println(first == second && second == third);
        """,
        """
        static <E extends Throwable> E get() throws E { return null; }
        static <E extends Exception> void narrow(Class<? super E> t) throws E {}
        """,
    )
    for name, call in [
        ("checked", "java.io.IOException e = get();"),
        ("explicit", "Throwable e = Bad.<Exception>get();"),
        ("equal", "equal(Exception.class);"),
        ("lower", "lower(new Exception());"),
        ("narrow", "narrow(java.io.IOException.class);"),
        ("bounded", "java.util.List<Exception> xs = list();"),
    ]:
        yield invalid(
            f"conformance-throws-{name}",
            "unreported.exception.need.to.catch.or.throw",
            f"""
            static <E extends Throwable> E get() throws E {{ return null; }}
            static <E extends Throwable> void equal(Class<E> t) throws E {{}}
            static <E extends Throwable> void lower(E e) throws E {{}}
            static <E extends Throwable> void narrow(Class<? super E> t) throws E {{}}
            static <E extends Throwable> java.util.List<E> list() throws E {{ return null; }}
            void caller() {{ {call} }}
            """,
        )
    for base, code, ctor in [
        ("Enum", "enum.no.subclassing", 'super("value", 0);'),
        ("Record", "invalid.supertype.record", ""),
    ]:
        yield Case(
            f"conformance-rules-extends-{base}",
            {
                "Test.java": f"abstract class Test extends {base} {{ Test() {{ {ctor} }} }}"
            },
            None,
            code,
        )
    yield invalid(
        "conformance-rules-guard-shadow",
        "pattern.dominated",
        """
        int read(Object value, boolean test) {
            return switch (value) {
                case Number _, Integer _ when test -> 1;
                default -> 0;
            };
        }
        """,
    )
    yield program(
        "conformance-rules-guard-fallthrough",
        """
        System.out.println(read(42, false));
        System.out.println(read("abc", true));
        """,
        """
        static int read(Object value, boolean test) {
            return switch (value) {
                case Number _, CharSequence _ when test -> 1;
                case Integer _, String _ -> 2;
                default -> 0;
            };
        }
        """,
    )
    yield program(
        "conformance-rules-protected-object",
        """
        Factory make = () -> "ok";
        System.out.println(make.clone());
        """,
        """
        interface HasDefault {
            default Object clone() { return null; }
            void run();
        }
        interface Factory { Object clone(); }
        """,
    )
    yield invalid(
        "conformance-rules-protected-implementation",
        "override.weaker.access",
        """
        interface Task {
            default Object clone() { return null; }
            void run();
        }
        Task task = () -> {};
        """,
    )
    for name, members in [
        (
            "direct",
            """
            static void put(Bad receiver, Object x) {}
            void put(Bad receiver, String x) {}
            void put(String x) {}
        """,
        ),
        (
            "unbound",
            """
            static void put(Bad receiver, String x) {}
            void put(Object x) {}
            static void put(String x) {}
        """,
        ),
    ]:
        yield invalid(
            f"conformance-rules-mixed-{name}",
            "prob.found.req",
            members
            + "java.util.function.BiConsumer<Bad, String> fn = Bad::put;",
        )
    library = """
        class Service {
            private interface Job { void run(); }
            static void submit(Job j) { j.run(); }
            static void submit(java.util.List<Job> jobs) {
                System.out.println(jobs.size());
            }
        }
    """
    for name, arg in [
        ("lambda", "() -> {}"),
        ("reference", "Main::work"),
        ("anonymous", "new java.util.ArrayList<>() {}"),
    ]:
        yield Case(
            f"conformance-rules-access-{name}",
            {
                "Main.java": library
                + f"""
                class Main {{
                    static void work() {{}}
                    void send() {{ Service.submit({arg}); }}
                }}
            """
            },
            None,
            "report.access",
        )
    yield Case(
        "conformance-rules-access-diamond",
        {
            "Main.java": library
            + """
            class Main {
                public static void main(String[] args) {
                    Service.submit(new java.util.ArrayList<>());
                    Service.submit(java.util.Collections.emptyList());
                }
            }
        """
        },
    )
    yield program(
        "conformance-lookup-enclosing",
        """
        Owner<Item> owner = new Owner<>();
        System.out.println(owner.read(new Item()).name());
        var map = new Store<String, Integer>();
        map.add("row", 42);
        System.out.println(map.get("row"));
        """,
        """
        interface Link<T> { T next(); }
        static class Item implements Link<Item> {
            public Item next() { return this; }
            String name() { return "read"; }
        }
        static class Owner<T extends Link<T>> {
            abstract class Base implements java.util.function.Supplier<T> {
                T cursor;
                Base(T first) { cursor = first; }
                abstract T step();
                public T get() { return step(); }
            }
            T read(T t) {
                return new Base(t) {
                    T step() { return cursor.next(); }
                }.get();
            }
        }
        static class Store<K, V> extends java.util.HashMap<K, V> {
            class Entry extends java.util.AbstractMap.SimpleEntry<K, V> {
                Entry(K k, V v) { super(k, v); }
                void update(V v) { put(getKey(), v); }
            }
            void add(K key, V value) { new Entry(key, null).update(value); }
        }
        """,
    )
    yield program(
        "conformance-lookup-projection",
        """
        Class<? extends java.util.List<?>> type = Strings.class;
        System.out.println(nameOf(type));
        java.util.List<? extends Iterable<? extends Object>> rows =
            java.util.List.of(java.util.List.of("element"));
        iterate(rows.iterator().next());
        """,
        """
        static class Strings extends java.util.ArrayList<String> {}
        static <T> String nameOf(Class<T> c) { return c.getName(); }
        static <E> void iterate(Iterable<E> x) {
            System.out.println(x.iterator().next());
        }
        """,
    )
    yield invalid(
        "conformance-lookup-capture-write",
        "cant.apply.symbol",
        """
        <E> void write(java.util.List<E> x, E v) { x.add(v); }
        void use(java.util.List<? extends java.util.List<? extends Number>> rows) {
            write(rows.get(0), 1);
        }
        """,
    )
    yield program(
        "conformance-lookup-capture-method",
        """
        int value = 10;
        value++;
        Runnable r = new Runnable() {
            public void run() { System.out.println(value()); }
        };
        r.run();
        Runnable lambda = () -> System.out.println(value());
        lambda.run();
        """,
        "static int value() { return 42; }",
    )
    yield Case(
        "conformance-lookup-binary-bridge",
        {
            "Base.java": """
            abstract class Parent { abstract Object id(); }
            public abstract class Base extends Parent {
                @Override public abstract String id();
            }
            """
        },
        "Client",
        client="""
            abstract class Middle extends Base {}
            public class Client extends Middle {
                public String id() { return "bridge"; }
                public static void main(String[] args) {
                    Parent p = new Client();
                    System.out.println(p.id());
                }
            }
        """,
    )
    yield program(
        "conformance-result-later-lambda",
        """
        route(wrap(Main::log), n -> "text");
        route(wrap(Main::log), n -> 42);
        indirect(identity(Main::log), n -> "dependent");
        """,
        """
        static void log(Integer value) { System.out.println(value + 1); }
        static void log(String value) { System.out.println(value.toUpperCase()); }
        static <A> java.util.function.Consumer<A> wrap(java.util.function.Consumer<A> c) {
            return c;
        }
        static <A> A identity(A x) { return x; }
        static <T> void route(java.util.function.Consumer<T> c,
                              java.util.function.Function<Integer, T> make) {
            c.accept(make.apply(0));
        }
        static <R, S extends R> void indirect(java.util.function.Consumer<S> c,
                                              java.util.function.Function<Integer, R> make) {
            System.out.println(make.apply(1));
        }
        """,
    )
    yield invalid(
        "conformance-result-later-mismatch",
        "prob.found.req",
        """
        static void log(String x) {}
        static void log(Integer x) {}
        <T> T identity(T t) { return t; }
        <T> void use(java.util.function.Consumer<T> sink, java.util.function.Supplier<T> f) {}
        void probe() { use(identity(Bad::log), () -> true); }
        """,
    )
    yield program(
        "conformance-result-projected",
        """
        System.out.println(read(make(new Both())));
        try {
            Other result = make(new Marker() {});
            System.out.println(result);
        } catch (ClassCastException expected) {
            System.out.println("checked");
        }
        """,
        """
        interface Marker {}
        interface Other { int n(); }
        static class Both implements Marker, Other {
            public int n() { return 42; }
        }
        @SuppressWarnings("unchecked")
        static <T extends Marker> T make(Marker m) { return (T) m; }
        static int read(Other x) { return x.n(); }
        static int read(int x) { return x; }
        """,
    )
    yield program(
        "conformance-result-intersection",
        """
        Final target = value();
        System.out.println(target == null);
        consume(choose(new Box<Long>(), new Box<Integer>()));
        """,
        """
        interface Tag {}
        static final class Final {}
        static <S extends Tag> S value() { return null; }
        static class Box<T> {}
        static <S> S choose(S x, S y) { return x; }
        static <T extends Number & Comparable<?>,
                S extends Number & Comparable<? extends T>> void consume(Box<S> x) {
            System.out.println(x != null);
        }
        """,
    )
    yield invalid(
        "conformance-result-input",
        "ref.ambiguous",
        """
        interface Mapping<T> { T apply(T x); }
        <T> T infer(Mapping<T> op) { return null; }
        void use(String s) {}
        void use(Integer n) {}
        void test() { use(infer(x -> "value")); }
        """,
    )
    for name, body in (
        (
            "class",
            "static <T extends Number> T get() { return null; } String x = get();",
        ),
        (
            "inherited",
            """
            interface Key<T> {}
            interface A extends Key<String> {}
            interface B extends Key<Integer> {}
            <T extends A> T get() { return null; }
            B x = get();
            """,
        ),
        (
            "fixed",
            """
            interface A {}
            interface B {}
            <T extends A> T id(T t) { return t; }
            B x = id(new A() {});
            """,
        ),
        (
            "explicit",
            """
            interface A {}
            interface B {}
            <T extends A> T get() { return null; }
            B x = this.<A>get();
            """,
        ),
    ):
        yield invalid("conformance-result-" + name, "prob.found.req", body)
    yield program(
        "conformance-bridge-reordered-bounds",
        """
        Parent p = new Child();
        System.out.println(p.kind(new StringBuilder()));
        """,
        """
        static class Parent {
            <A extends Appendable & java.io.Serializable> String kind(A a) {
                return "parent";
            }
        }
        static class Child extends Parent {
            @Override <B extends java.io.Serializable & Appendable> String kind(B b) {
                return "child";
            }
        }
        """,
    )
    yield program(
        "conformance-bridge-enclosing-raw",
        """
        Sink s = Node.EMPTY;
        s.accept(new Node());
        """,
        """
        interface Sink<T> { void accept(T value); }
        static class Node<T extends Node> implements Sink<T> {
            static Node EMPTY = new Node() {};
            public void accept(T value) { System.out.println("accepted"); }
        }
        """,
    )
    yield program(
        "conformance-local-generic-owner",
        """
        new Outer<String>().run();
        """,
        """
        static class Outer<T> {
            void run() {
                class A {}
                class B extends A {}
                System.out.println(B.class.getGenericSuperclass().getTypeName());
            }
        }
        """,
    )
    yield program(
        "conformance-early-nested-capture",
        """
        new Main().new Outer();
        """,
        """
        void ping() { System.out.println("ping"); }
        class Outer {
            Outer(Runnable r) { r.run(); }
            Outer() {
                this(new Runnable() {
                    public void run() { new Inner(); }
                    void pong() { System.out.println("pong"); }
                    class Inner {
                        Inner(Runnable r) { r.run(); }
                        Inner() {
                            this(new Runnable() {
                                public void run() { ping(); pong(); }
                            });
                        }
                    }
                });
            }
        }
        """,
    )
    yield program(
        "conformance-bridge-return",
        """
        Read r = new Text();
        System.out.println(r.get());
        ReadArray a = new Array();
        System.out.println(a.get()[0]);
        """,
        """
        static class Value<T> {
            T value;
            public final T get() { return value; }
        }
        interface Read { String get(); }
        interface ReadArray { String[] get(); }
        static class Text extends Value<String> implements Read {
            Text() { value = "text"; }
        }
        static class Array extends Value<String[]> implements ReadArray {
            Array() { value = new String[] { "array" }; }
        }
        """,
    )
    yield program(
        "conformance-bridge-late-implementation",
        """
        Sink<Integer> sink = new Child();
        sink.accept(42);
        try {
            ((Sink) sink).accept("wrong");
        } catch (ClassCastException expected) {
            System.out.println("checked");
        }
        """,
        """
        interface Sink<T> { void accept(T item); }
        static class Base { public void accept(Integer i) { System.out.println(i); } }
        static abstract class Mid<T> extends Base implements Sink<T> {}
        static class Ints extends Mid<Integer> {}
        static class Child extends Ints {}
        """,
    )
    yield program(
        "conformance-raw-bridge",
        """
        Op value = new Raw();
        System.out.println(value.test(new Raw()));
        """,
        """
        static class Raw extends Generic {}
        static abstract class Generic<E extends Generic<E>> implements Op<E> {
            public int test(E other) { return 42; }
        }
        interface Op<T extends Op<T>> { int test(T other); }
        """,
    )
    yield invalid(
        "conformance-raw-bridge-missing",
        "does.not.override.abstract",
        """interface Op<T extends Op<T>> { int test(T other); }
        static abstract class Generic<E extends Generic<E>> implements Op<E> {
            public abstract int test(E other);
        }
        static class Raw extends Generic {}""",
    )
    hidden = """
        package base;
        public abstract class Base {
            abstract String value();
            public String read() { return value(); }
        }
    """
    yield Case(
        "conformance-hidden-abstract-direct",
        {
            "base/Base.java": hidden,
            "other/Child.java": """
                package other;
                public class Child extends base.Base {
                    String value() { return "unrelated"; }
                }
            """,
        },
        None,
        "does.not.override.abstract",
    )
    for suffix, package, method in [
        ("foreign", "other", 'public String value() { return "unrelated"; }'),
        ("overload", "base", 'String value(int i) { return "unrelated"; }'),
        ("redeclaration", "base", "abstract String value();"),
    ]:
        yield Case(
            f"conformance-hidden-abstract-{suffix}",
            {
                "base/Base.java": hidden,
                f"{package}/Mid.java": f"package {package}; public abstract class Mid extends base.Base {{ {method} }}",
                "Main.java": f'public class Main extends {package}.Mid {{ public String value() {{ return "main"; }} }}',
            },
            None,
            "does.not.override.abstract",
        )
    for suffix, method in [
        ("implemented", 'String value() { return "base"; }'),
        ("widened", "protected abstract String value();"),
    ]:
        yield Case(
            f"conformance-hidden-abstract-{suffix}",
            {
                "base/Base.java": hidden,
                "base/Mid.java": f"package base; public abstract class Mid extends Base {{ {method} }}",
                "Main.java": """
                    public class Main extends base.Mid {
                        public String value() { return "main"; }
                        public static void main(String[] args) {
                            System.out.println(new Main().read());
                        }
                    }
                """,
            },
        )
    generic_base = """
        package base;
        public abstract class Base<T> {
            abstract int length(T value);
            public int read(T value) { return length(value); }
        }
    """
    yield Case(
        "conformance-hidden-abstract-late-substitution",
        {
            "base/Base.java": generic_base,
            "base/Mid.java": """
                package base;
                public abstract class Mid<U> extends Base<U> {
                    int length(String value) { return value.length(); }
                }
            """,
            "Main.java": "public class Main extends base.Mid<String> {}",
        },
        None,
        "does.not.override.abstract",
    )
    yield Case(
        "conformance-hidden-abstract-specialized",
        {
            "base/Base.java": generic_base,
            "base/Mid.java": """
                package base;
                public class Mid extends Base<String> {
                    int length(String value) { return value.length(); }
                }
            """,
            "Main.java": """
                public class Main extends base.Mid {
                    public static void main(String[] args) {
                        System.out.println(new Main().read("abc"));
                    }
                }
            """,
        },
    )
    yield program(
        "conformance-loop-variable-bound",
        """
        Items items = new Items();
        items.add("value");
        first(items);
        second(items);
        """,
        """
        interface Marker {}
        static class Items extends java.util.ArrayList<String> implements Marker {}
        static <T extends java.util.ArrayList<String>> void first(T data) {
            for (String value : data) System.out.println(value);
        }
        static <T extends Marker & Iterable<String>> void second(T data) {
            for (String value : data) System.out.println(value);
        }
        """,
    )
    yield program(
        "conformance-conditional-boxes",
        """
        boolean b = args.length == 0;
        Comparable<?> value = b ? true : 1;
        System.out.println(value.getClass());
        Integer n = null;
        Comparable<?> other = b ? n : false;
        System.out.println(other);
        """,
    )
    yield program(
        "conformance-specialized-bridge",
        """
        Base<String> value = new Concrete();
        System.out.println(value.apply("hello"));
        System.out.println(invoke(value, "bridge"));
        Reverse<String> other = new Second();
        System.out.println(other.apply("world"));
        """,
        """
        static abstract class Base<T> {
            abstract String apply(T value);
            String apply(String value) { return value.toUpperCase(java.util.Locale.ROOT); }
        }
        static abstract class Reverse<T> {
            String apply(String value) { return value + "!"; }
            abstract String apply(T value);
        }
        static class Concrete extends Base<String> {}
        static class Second extends Reverse<String> {}
        static <T> String invoke(Base<T> base, T value) { return base.apply(value); }
        """,
    )
    yield program(
        "conformance-conditional-narrow",
        """
        boolean b = args.length == 0;
        char c = 'y';
        Character ch = 'x';
        byte small = -1;
        Short n = 17;
        System.out.println(b ? 32 : c);
        System.out.println(b ? ch : 65535);
        System.out.println(kind(b ? 8 * 16 - 1 : small));
        System.out.println(kind(b ? 128 : small));
        System.out.println(kind(b ? small : n));
        System.out.println(kind(b ? n : -32768));
        """,
        """
        static String kind(int i) { return "int"; }
        static String kind(short i) { return "short"; }
        static String kind(byte i) { return "byte"; }
        """,
    )
    yield invalid(
        "conformance-conditional-narrow-overflow",
        "prob.found.req",
        "char f(boolean b, char c) { return b ? 65536 : c; }",
    )
    chain = "+".join(['"x"'] * 1024)
    yield program(
        "conformance-constant-prefix",
        f"""
        String value = {chain};
        System.out.println(value == TEXT);
        String dynamic = args.length == 0 ? "tail" : "other";
        System.out.println(({chain} + dynamic).length());
        """,
        f"static final String TEXT = {chain};",
    )
    yield program(
        "conformance-interface-object",
        """
        Child value = new Copy();
        System.out.println(value.clone().toString());
        System.out.println(new Implementation().length());
        """,
        """
        interface Parent extends Cloneable { Object clone(); }
        interface Child extends Parent {}
        static class Copy implements Child {
            public Object clone() { return "copy"; }
        }
        interface Text { default String text() { return ""; } }
        static abstract class Source { public abstract Object text(); }
        static abstract class Base extends Source implements Text {
            int length() { return text().length(); }
        }
        static class Implementation extends Base {
            public String text() { return "Hello"; }
        }
        """,
    )
    yield program(
        "conformance-parenthesized-variable",
        """
        int[] values = {2};
        final int local;
        ((local)) = (values[0]) += 3;
        System.out.println(local + new Main().n + first);
        """,
        """
        static int first = ((next)) = 7;
        static int next;
        final int n;
        Main() { ((this.n)) = 11; }
        """,
    )
    yield invalid(
        "conformance-parenthesized-value",
        "unexpected.type",
        "void f(int x) { (x + 1) = 0; }",
    )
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
        "conformance-enum-member-scope",
        """
        System.out.println(Mode.FAST.worker().read());
        System.out.println(Mode.SLOW.worker().read());
        """,
        """
        enum Mode {
            FAST {
                Worker worker() {
                    return new Worker() { int read() { return step() + 1; } };
                }
            },
            SLOW {
                Worker worker() {
                    return new Worker() { int read() { return step(); } };
                }
            };
            abstract Worker worker();
            private abstract class Worker {
                int step() { return ordinal() * 10; }
                abstract int read();
            }
        }
        """,
    )
    yield program(
        "conformance-enum-local-scope",
        """
        enum Status {
            UP { Code code() { return new Code(42); } };
            abstract Code code();
            record Code(int number) {}
        }
        System.out.println(Status.UP.code().number());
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
    yield program(
        "conformance-super-defaults",
        """
        System.out.println(new Both().value());
        System.out.println(new Both().count());
        """,
        """
        interface Base<T> { default T id(T x) { return x; } }
        interface Left extends Base<String> { default String value() { return "left"; } }
        interface Right { default String value() { return "right"; } }
        static class Parent { int n = 6; }
        static class Both extends Parent implements Left, Right {
            int n;
            public String value() {
                return Left.super.id(Left.super.value()) + ":" + Right.super.value();
            }
            int count() { Both.super.n++; return super.n; }
        }
        """,
    )
    yield program(
        "conformance-super-lambda",
        """
        Worker w = new Worker();
        w.make().run();
        System.out.println(w.type() == Worker.class);
        """,
        """
        interface Base { default int n() { return 42; } }
        interface Child extends Base {
            default int n() { return 7; }
            default Runnable make() { return () -> System.out.println(Base.super.n()); }
            default Class<?> type() { return Base.super.getClass(); }
        }
        static class Worker implements Child {}
        """,
    )
    for suffix, code, decl in [
        (
            "field",
            "not.encl.class",
            "interface A { int n = 1; } static class B implements A { int x = A.super.n; }",
        ),
        (
            "static",
            "illegal.static.intf.meth.call",
            "interface A { static int n() { return 7; } } static class B implements A { int x = A.super.n(); }",
        ),
        (
            "redundant",
            "illegal.default.super.call",
            "interface A { default int n() { return 1; } } interface B extends A {} static class C implements A, B { int x = A.super.n(); }",
        ),
        (
            "overridden",
            "illegal.default.super.call",
            "interface A { default int n() { return 1; } } interface B extends A {} interface C extends A { default int n() { return 2; } } static class D implements B, C { int x = B.super.n(); }",
        ),
        (
            "abstract",
            "abstract.cant.be.accessed.directly",
            "interface A { int n(); } static abstract class B implements A { int x = A.super.n(); }",
        ),
    ]:
        yield invalid("conformance-super-" + suffix, code, decl)

    yield Case(
        "conformance-dollar-name",
        {
            "Main.java": "class Cash$Value { static int v = 2; } class Main { public static void main(String[] args) { System.out.println(Cash$Value.v); } }"
        },
    )
    for suffix, code, source in [
        (
            "instance",
            "cant.resolve.location",
            "package p; class Host { class Value {} } class Bad { p.Host$Value v; }",
        ),
        (
            "static",
            "cant.resolve.location",
            "class Host { static class Value {} } class Bad { Host$Value v; }",
        ),
        (
            "platform",
            "cant.resolve.location",
            "class Bad { java.util.Map$Entry e; }",
        ),
        (
            "private-field",
            "not.def.access.class.intf.cant.access",
            "class Host { private class Value { public int n; } Value v; } class Bad { int f(Host h){return h.v.n;} }",
        ),
        (
            "private-call",
            "not.def.access.class.intf.cant.access",
            "class Host { private class Value {} Value v; } class Bad { int f(Host h){return h.v.hashCode();} }",
        ),
    ]:
        yield Case(
            "conformance-access-" + suffix, {"Bad.java": source}, None, code
        )

    yield invalid(
        "conformance-conditional-assignment",
        "unexpected.type",
        "int f(boolean b, int i) { return b ? i = 1 : i = 2; }",
    )
    yield program(
        "conformance-conditional-parentheses",
        """
        int i;
        int result = args.length == 0 ? i = 3 : (i = 5);
        System.out.println(result + i);
        """,
    )
    yield program(
        "conformance-anonymous-type",
        """
        var point = new Object() { int x = 3; int twice() { return 2 * x; } };
        System.out.println(point.twice() + point.x);
        System.out.println(new Object() { String message() { return "hello"; } }.message());
        """,
    )
    yield invalid(
        "conformance-anonymous-private-reference",
        "invalid.mref",
        "interface I { private void m() {} } Runnable task = new I() {}::m;",
    )
    yield program(
        "conformance-varargs-override",
        """
        Parent base = new Child();
        base.show(1, 2);
        new Child().show(new int[]{3});
        new Grandchild().show(4);
        """,
        """
        static class Parent { void show(int... xs) {} }
        static class Child extends Parent {
            void show(int[] xs) { System.out.println(xs.length); }
        }
        static class Grandchild extends Child {
            void show(int... xs) { System.out.println(xs[0]); }
        }
        """,
    )
    yield invalid(
        "conformance-varargs-hidden",
        "cant.apply.symbol",
        "class A { void f(int... a) {} } class B extends A { void f(int[] a) {} } class C extends B { void test() { f(1); } }",
    )
    for suffix, code, stmt in [
        ("packed", "cant.apply.symbol", "Outer.pack(Outer.get());"),
        ("empty", "cant.apply.symbol", "Outer.pack();"),
        ("generic-cast", "report.access", "Outer.take(box.get());"),
    ]:
        yield Case(
            "conformance-hidden-type-" + suffix,
            {
                "Bad.java": f"""
                class Outer {{
                    private static class Hidden {{}}
                    static class Shown extends Hidden {{}}
                    static Hidden get() {{ return null; }}
                    static void pack(Hidden... args) {{}}
                    static void take(Hidden arg) {{}}
                }}
                class Box<T> {{ T get() {{return null;}} }}
                class Bad {{ void f(Box<Outer.Shown> box) {{ {stmt} }} }}
            """
            },
            None,
            code,
        )
    yield Case(
        "conformance-hidden-type-direct",
        {
            "Main.java": """
            class Outer {
                private static class Hidden {}
                static Hidden get() { return null; }
                static void take(Hidden h) { System.out.println(h == null); }
                static void pack(Hidden... args) { System.out.println(args == null); }
            }
            class Main {
                public static void main(String[] args) {
                    Outer.take(Outer.get());
                    Outer.pack(null);
                }
            }
        """
        },
    )
    yield invalid(
        "conformance-anonymous-diamond-invocation",
        "cant.resolve.location.args",
        "static class X<T> {} void f() { java.util.List.of(new X<>() { private int n() {return 1;} }).get(0).n(); }",
    )
    yield program(
        "conformance-anonymous-diamond-standalone",
        """
        var x = new X<>() { private int n() { return 3; } };
        System.out.println(x.n());
        System.out.println(java.util.List.of(new X<Integer>() {
            private int n() { return 7; }
        }).get(0).n());
        """,
        "static class X<T> {}",
    )
    for suffix, decl in [
        ("lambda", "final Runnable show = () -> System.out.println(value);"),
        (
            "nested",
            "java.util.function.Supplier<Runnable> f = () -> () -> System.out.println(value);",
        ),
        ("anonymous", "Object o = new Object() { int field = value; };"),
        (
            "static",
            "static final int a; static Runnable f = () -> System.out.println(a); static { a = 1; }",
        ),
    ]:
        yield invalid(
            "conformance-blank-final-" + suffix,
            "var.might.not.have.been.initialized",
            "final int value; " + decl + " { value = 1; }",
        )
    yield program(
        "conformance-blank-final-assigned",
        """
        Main m = new Main();
        m.r.run();
        System.out.println(m.get.getAsInt());
        """,
        """
        final int value;
        final java.util.function.IntSupplier get = new java.util.function.IntSupplier() {
            public int getAsInt() { return value; }
        };
        final Runnable r;
        Main() {
            value = 42;
            r = () -> System.out.println(value);
        }
        """,
    )
    yield invalid(
        "conformance-cast-conditional-lambda",
        "unexpected.lambda",
        "Runnable f(boolean b) { return (Runnable) (b ? () -> {} : () -> {}); }",
    )
    yield program(
        "conformance-cast-conditional-arms",
        """
        Runnable f = (Runnable) (args.length == 0 ?
            (Runnable) (() -> System.out.println(42)) :
            (Runnable) (() -> System.out.println(0)));
        f.run();
        """,
    )
    yield invalid(
        "conformance-outer-name-conflict",
        "cannot.generate.class",
        """
        class Base { Object o = Bad.this; }
        static class Child extends Base {
            Child(Bad b) { b.super(); }
            Bad this$0;
        }""",
    )
    yield program(
        "conformance-outer-name-distinct",
        """
        Main main = new Main();
        System.out.println(new Child(main).this$0);
        System.out.println(new Other(main).this$0 == null);
        """,
        """
        class Base { Object o = Main.this; }
        static class Child extends Base {
            Child(Main outer) { outer.super(); }
            int this$0 = 42;
        }
        class Empty {}
        static class Other extends Empty {
            Other(Main outer) { outer.super(); }
            Main this$0;
        }
        """,
    )
    yield invalid(
        "conformance-overload-collapsed",
        "ref.ambiguous",
        'interface Pick<T> { void pick(T arg); void pick(String arg); } void test(Pick<String> p) { p.pick("x"); }',
    )
    yield program(
        "conformance-overload-subtype",
        """
        Pick<Integer> p = new Pick<>();
        System.out.println(p.pick(1));
        System.out.println(p.pick(1.0));
        """,
        """
        static class Pick<T> {
            String pick(T x) { return "T"; }
            String pick(Number n) { return "Number"; }
        }
        """,
    )
    yield program(
        "conformance-covariant-inherited-order",
        """
        show(new Both());
        """,
        """
        interface A { Number value(); }
        interface B { Integer value(); }
        interface Left extends A, B {}
        interface Right extends B, A {}
        static class Both implements Left, Right { public Integer value() { return 21; } }
        static void show(Both value) {
            Left left = value;
            Right right = value;
            int a = left.value();
            int b = right.value();
            System.out.println(a + b);
        }
        """,
    )
    yield invalid(
        "conformance-inherited-raw-return",
        "prob.found.req",
        """
        interface A { java.util.List<Number> values(); }
        interface B { java.util.ArrayList values(); }
        interface AB extends A, B {}
        Number first(AB value) { return value.values().get(0); }
        """,
    )
    for suffix, bound, target in [
        ("different", "Box<String>", "Box<Integer>"),
        ("recursive", "Box<Box<? super T>>", "Box<? super T>"),
    ]:
        yield invalid(
            "conformance-bound-assignment-" + suffix,
            "prob.found.req",
            "interface Box<U> {} <T extends "
            + bound
            + "> void f(T t) { "
            + target
            + " box = t; }",
        )
    yield program(
        "conformance-recursive-invocation-target",
        """
        System.out.println(next(java.time.LocalTime.NOON).getNano());
        System.out.println(Main.<java.time.LocalTime, java.time.LocalTime>alias(
                java.time.LocalTime.NOON));
        """,
        """
        static <R extends java.time.temporal.Temporal & Comparable<? super R>>
                R same(R value) { return value; }
        static <R extends java.time.temporal.Temporal & Comparable<? super R>>
                R cast(java.time.temporal.Temporal value) { return (R) value; }
        static <T extends java.time.temporal.Temporal & Comparable<? super T>, U extends T>
                U alias(java.time.temporal.Temporal value) { return cast(value); }
        static <T extends java.time.temporal.Temporal & Comparable<? super T>>
                T next(T value) {
            T changed = cast(value.with(java.time.temporal.ChronoField.NANO_OF_SECOND, 10));
            return same(java.time.temporal.ChronoUnit.NANOS.addTo(changed, 1));
        }
        """,
    )
    for suffix, first, target in [
        ("intersection", "Base", "Base & Comparable<String>"),
        ("single", "Object", "Comparable<String>"),
    ]:
        yield invalid(
            "conformance-recursive-invocation-conflict-" + suffix,
            "prob.found.req",
            f"""
            interface Base {{}}
            static <R extends {first} & Comparable<? super R>> R make() {{ return null; }}
            static <T extends {target}> T test() {{
                return make();
            }}
            """,
        )
    yield program(
        "conformance-bound-assignment",
        """
        System.out.println(test("x"));
        """,
        """
        static <T extends Comparable<T>> int test(T t) {
            Comparable<? super T> c = t;
            return c.compareTo(t);
        }
        """,
    )
    yield program(
        "conformance-conditional-poly",
        """
        boolean pick = args.length == 0;
        Integer result = pick ? nullable() : 42;
        System.out.println(result);
        show(pick ? nullable() : 1);
        try {
            Object o = pick ? integer() : 1;
            System.out.println(o);
        } catch (NullPointerException e) {
            System.out.println("unboxed");
        }
        String[] input = {"a", "b"};
        java.util.List<String> items = pick
                ? java.util.Arrays.asList(input)
                : java.util.Collections.emptyList();
        System.out.println(items);
        Class<? extends Number> type = pick ? Double.class : Integer.class;
        System.out.println(type.getName());
        """,
        """
        static <T extends Integer> T nullable() {return null;}
        static Integer integer() {return null;}
        static void show(Object o) { System.out.println(o); }
        """,
    )
    yield program(
        "conformance-conditional-numeric",
        """
        java.util.List<Integer> list = java.util.List.of(42);
        System.out.println(pick(args.length == 0 ? list.get(0) : 1));
        System.out.println(pick(args.length != 0 ? 1 : list.get(0)));
        """,
        """
        static String pick(Object o) {return "Object";}
        static String pick(int x) {return "int";}
        """,
    )
    for suffix, args in [
        ("left", "b ? maybe() : 0"),
        ("right", "b ? 0 : maybe()"),
    ]:
        yield invalid(
            "conformance-conditional-ambiguous-" + suffix,
            "ref.ambiguous",
            "void f(Object o) {} void f(int i) {} <T extends Integer> T maybe() {return null;} void g(boolean b) {f("
            + args
            + ");}",
        )
    yield Case(
        "conformance-empty-trailing-comma",
        {
            "Main.java": """
                import java.lang.annotation.*;
                @Retention(RetentionPolicy.RUNTIME)
                @interface Tags { int[] value() default {,}; }
                @Tags({,})
                class Main {
                    enum NoValues {,}
                    enum WithMethod {,; int n() { return 0; }}
                    public static void main(String[] args) {
                        int[] xs = {,};
                        int[][] rows = { {,}, new int[] {,} };
                        System.out.println(xs.length + rows[0].length + rows[1].length);
                        System.out.println(NoValues.values().length + WithMethod.values().length);
                        System.out.println(Main.class.getAnnotation(Tags.class).value().length);
                    }
                }
            """
        },
    )
    for kind in ["class", "interface"]:
        yield Case(
            "conformance-self-cycle-" + kind,
            {
                "Cycles.java": (
                    f"{kind} First extends First {{}}\n"
                    "class Second implements Second.Inner { interface Inner {} }"
                )
            },
            None,
            "cyclic.inheritance",
        )

    # Check independent errors separately. A rejection in a later method
    # would otherwise hide a missed error in an earlier initializer.
    for name, key, members in [
        (
            "interface-no-body",
            "missing.meth.body.or.decl.abstract",
            "interface I { private void f(); }",
        ),
        (
            "interface-abstract",
            "illegal.combination.of.modifiers",
            "interface I { private abstract void f(); }",
        ),
        (
            "interface-visibility",
            "override.weaker.access",
            "interface A { default int f() { return 1; } }\n"
            "interface B extends A { private int f() { return 2; } }",
        ),
        (
            "private-sam",
            "bad.functional.intf.anno.1",
            "@FunctionalInterface interface I { private void f() {} }",
        ),
        (
            "private-sam-call",
            "prob.found.req",
            "interface I { private void f() {} }\nI i = () -> {};",
        ),
        (
            "lambda-static-this",
            "non-static.cant.be.ref",
            "static Runnable r = () -> System.out.println(this);",
        ),
        (
            "lambda-static-field",
            "non-static.cant.be.ref",
            "int x;\nstatic Runnable r = () -> System.out.println(x);",
        ),
        (
            "lambda-init-shadow",
            "already.defined.in.clinit",
            "{ int x = 0; java.util.function.IntConsumer c = x -> {}; }",
        ),
        (
            "lambda-init-recursive",
            "already.defined",
            "Runnable r = () -> { java.util.function.IntConsumer c = c -> {}; };",
        ),
        (
            "lambda-init-inside-shadow",
            "already.defined.in.clinit",
            "{ int x = 0; Runnable r = () -> { int x = 0; }; }",
        ),
        ("lambda-object", "prob.found.req", "Object c = () -> {};"),
        (
            "init-static-ref",
            "prob.found.req",
            "static void f(String x) {}\n"
            "java.util.function.Consumer<String> c = new Bad()::f;",
        ),
        (
            "init-type-ref",
            "invalid.mref",
            "static class Box<T> { static void f(String x) {} }\n"
            "java.util.function.Consumer<String> c = Box<Integer>::f;",
        ),
        (
            "init-constructor",
            "prob.found.req",
            "class Task {}\njava.util.function.Function<Bad, Task> f = Task::new;",
        ),
        (
            "init-parens",
            "illegal.parenthesized.expression",
            "String out = (Integer).toString(1);",
        ),
        (
            "switch-break",
            "break.outside.switch.expression",
            "int f() { return switch (2) { case 2 -> 42; default -> { break; } }; }",
        ),
        (
            "switch-break-label",
            "break.outside.switch.expression",
            """
            int f() {
                out: while (true) {
                    return switch (2) {
                        case 2 -> 42;
                        default -> { break out; }
                    };
                }
                return 0;
            }
            """,
        ),
        ("init-this", "call.must.only.appear.in.ctor", "{ this(); }"),
        ("init-super", "call.must.only.appear.in.ctor", "{ super(); }"),
        (
            "init-receiver",
            "cant.ref.before.ctor.called",
            "Bad() { hashCode(); super(); }",
        ),
        (
            "init-super-field-plus",
            "cant.ref.before.ctor.called",
            "int n;\nBad() { this.n++; super(); }",
        ),
        (
            "init-super-field-ref",
            "cant.ref.before.ctor.called",
            "int n;\nBad() { int m = this.n; super(); }",
        ),
        (
            "init-super-field-dup",
            "var.might.already.be.assigned",
            "final int n;\nBad() { this.n = 3; super(); n = 4; }",
        ),
    ]:
        yield invalid("conformance-isolated-" + name, key, members)
    for jump, error in [
        ("break", "break.outside.switch.loop"),
        ("continue", "cont.outside.loop"),
    ]:
        yield invalid(
            f"conformance-isolated-lambda-{jump}",
            error,
            f"Runnable go = () -> {{ {jump}; }};",
        )
        yield invalid(
            f"conformance-isolated-lambda-{jump}-loop",
            "undef.label",
            "void test() { out: for (;;) { "
            f"Runnable go = () -> {{ {jump} out; }};"
            " } }",
        )
    for name, expression in [
        ("sized", "new Row<>[1]"),
        ("empty", "new Row<>[] {}"),
        ("inner", "new Row<?>.Entry<>[1]"),
    ]:
        yield invalid(
            "conformance-isolated-array-diamond-" + name,
            "cannot.create.array.with.diamond",
            "class Row<K> { class Entry<T> {} }\n"
            f"Object entries = {expression};",
        )

    yield program(
        "conformance-isolated-interface-private-ref",
        "run.accept(new Task() {});",
        """
        interface Task { private void log() { System.out.println(42); } }
        static java.util.function.Consumer<Task> run = Task::log;
        """,
    )
    yield program(
        "conformance-isolated-init-wildcard",
        "System.out.println(new Main().entries.getClass().getComponentType());",
        """
        static class Row<K> {}
        Row<?>[] entries = new Row<?>[1];
        """,
    )
    yield program(
        "conformance-isolated-init-nested-generic",
        "System.out.println(new Main().entries.getClass().getComponentType());",
        """
        class Row<K> { class Entry<T> {} }
        Object entries = new Row<?>.Entry<?>[1];
        """,
    )
    yield program(
        "conformance-isolated-init-super-field",
        "System.out.println(new Main().n);",
        """
        int n;
        Main() { this.n = 1; super(); }
        """,
    )
