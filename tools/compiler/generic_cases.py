"""Generic signatures, type argument inference and JVM erasure."""

from itertools import permutations

from cases import Case, invalid, program


def nested_diamonds():
    yield program(
        "infer-diamond-sibling-bounds",
        """
        System.out.println(pick(get(new Empty<>(), null)));
        System.out.println(pick(reverse(null, new Empty<>())));
        System.out.println(pick(get(new Text<>(), null)));
        System.out.println(pick(reverse(null, new Fixed<>())));
        System.out.println(pick(get(new Empty<>(), "a")));
        System.out.println(pick(get(new Full<>("b"), "c")));
        System.out.println(pick(get(new Full<>(42), "d")));
        System.out.println(pick(reverse("a", new Empty<>())));
        System.out.println(pick(reverse("a", new Full<>(new StringBuilder()))));
        """,
        """
        interface Box<T> {}
        record Full<T>(T value) implements Box<T> {}
        record Empty<T>() implements Box<T> {}
        static class Text<T extends CharSequence> implements Box<T> {}
        static class Fixed<T> implements Box<Object> {}
        static <T> T get(Box<T> box, T fallback) { return fallback; }
        static <T> T reverse(T fallback, Box<T> box) { return fallback; }
        static String pick(String s) { return "String"; }
        static String pick(CharSequence s) { return "CharSequence"; }
        static String pick(Object s) { return "Object"; }
        """,
    )


def invocation_targets():
    yield program(
        "infer-bounded-method-reference",
        """
        var small = bind(Small::size);
        var wide = bind(Object::toString);
        System.out.println(small.apply(new Small()));
        System.out.println(wide.apply(new Small()));
        System.out.println(bind((Small s) -> s.size()).apply(new Small()));
        """,
        """
        interface Item {}
        static class Small implements Item {
            int size() { return 7; }
            public String toString() { return "small"; }
        }
        static <B extends Item, T> java.util.function.Function<B,T> bind(
                java.util.function.Function<B,T> getter) {
            return getter;
        }
        """,
    )
    yield invalid(
        "infer-bounded-reference-unrelated",
        "cant.apply.symbol",
        """
        static <T extends Number> void use(java.util.function.Function<T,Integer> f) {}
        void test() { use(String::length); }
        """,
    )
    yield invalid(
        "infer-bounded-reference-conflict",
        "cant.apply.symbol",
        """
        static <T extends Number> void use(T n, java.util.function.Function<T,Integer> f) {}
        void test(Number n) { use(n, Integer::intValue); }
        """,
    )
    yield program(
        "infer-overloaded-chain-target",
        """
        collect(java.util.Arrays.stream(words()).map(String::length));
        collect((java.util.Arrays.stream(words()).map(w -> w.length())));
        System.out.println(count);
        """,
        """
        static int count;
        static String[] words() { count++; return new String[]{"one", "four"}; }
        static void collect(Number... numbers) { throw new AssertionError(); }
        static void collect(java.util.stream.Stream<Number> numbers) {
            System.out.println(numbers.toList());
        }
        """,
    )
    yield invalid(
        "infer-overloaded-chain-incompatible",
        "cant.apply.symbols",
        """
        static void collect(java.util.stream.Stream<Number> numbers) {}
        static void collect(Number... numbers) {}
        void test(String[] xs) { collect(java.util.Arrays.stream(xs).map(String::trim)); }
        """,
    )
    yield program(
        "infer-diamond-variable-target",
        """
        Holder<String> value = make("text");
        System.out.println(value.item.length());
        """,
        """
        static class Holder<T> {
            final T item;
            Holder(T item) { this.item = item; }
        }
        @SuppressWarnings("unchecked")
        static <V> V adapt(Object item) { return (V) item; }
        static <T> Holder<T> make(Object item) { return new Holder<>(adapt(item)); }
        """,
    )
    yield invalid(
        "infer-diamond-variable-constraint",
        "prob.found.req",
        """
        static class Holder<T> { Holder(T item) {} }
        static <V> V identity(V item) { return item; }
        static <T> Holder<T> make(Object item) { return new Holder<>(identity(item)); }
        """,
    )


def nested_inference():
    yield invalid(
        "infer-conditional-explicit-sibling",
        "prob.found.req",
        """
        interface Action<T> { int run(T input); }
        <T> void submit(Action<T> task) {}
        void bad(boolean flag) {
            submit(flag ? (String s) -> s.length() : input -> 0);
        }
        """,
    )
    yield program(
        "infer-switch-lambda-input",
        """
        System.out.println(apply("text", switch (args.length) {
            case 0 -> text -> text.length();
            default -> (String s) -> 0;
        }));
        """,
        """
        interface Action<T> { int run(T input); }
        static <T> int apply(T value, Action<T> task) { return task.run(value); }
        """,
    )
    yield invalid(
        "infer-implicit-conditional-input",
        "prob.found.req",
        """
        interface Task<T, R> { R run(T input); }
        <T, R> void submit(Task<T, R> task) {}
        void bad(boolean flag, Task<String, Integer> task) {
            submit(flag ? task : input -> 0);
        }
        """,
    )
    yield program(
        "infer-nested-anonymous-signature",
        """
        Box<String> box = new Box<>(new Box<>(new Box<>() {}) {}) {};
        System.out.println(box.child.child.getClass().getGenericSuperclass());
        """,
        """
        static class Box<T> {
            Box<T> child;
            Box() {}
            Box(Box<T> child) { this.child = child; }
        }
        """,
    )
    yield invalid(
        "infer-dependent-result-bound",
        "prob.found.req",
        """
        <U extends T, T> T read(java.util.Set<? super U> values) { return null; }
        <V> V pass(V value) { return value; }
        String bad(java.util.Set<Integer> values) { return pass(read(values)); }
        """,
    )
    yield program(
        "infer-context-boxed-target",
        "show(number()); widen(identity(17));",
        """
        @SuppressWarnings("unchecked")
        static <N extends Number> N number() { return (N) Integer.valueOf(12); }
        static <N extends Number> N identity(N value) { return value; }
        static void show(int n) { System.out.println(n); }
        static void widen(long n) { System.out.println(n); }
        """,
    )
    yield program(
        "infer-context-typed-handler",
        "handle(IllegalArgumentException.class, ex -> ex.getMessage());",
        """
        static <E extends Throwable> void handle(Class<E> type,
                java.util.function.Function<? super E, String> fn) {
            System.out.println(fn.apply(type.cast(new IllegalArgumentException("caught"))));
        }
        static void handle(java.util.function.Predicate<Throwable> test,
                java.util.function.Function<Throwable, String> fn) { throw new AssertionError(); }
        """,
    )
    yield program(
        "infer-context-predicate-capture",
        "run(String.class);",
        """
        interface Message<A extends CharSequence> { int index(); }
        static <A extends CharSequence> java.util.function.Predicate<Message<A>> first(
                java.util.function.Function<? super Message<A>, ?> key) {
            return m -> key.apply(m).equals(1);
        }
        static <T extends CharSequence> java.util.stream.Stream<Message<T>> of(Class<T> type) {
            return java.util.stream.Stream.of(() -> 1, () -> 2);
        }
        static void run(Class<? extends CharSequence> type) {
            System.out.println(of(type).filter(first(Message::index)).count());
        }
        """,
    )
    yield program(
        "infer-context-completion-stage",
        """
        java.util.concurrent.CompletableFuture<?> value =
                java.util.concurrent.CompletableFuture.completedFuture("done");
        var chain = value.thenCompose(x -> (java.util.concurrent.CompletableFuture<?>) value);
        System.out.println(chain.join());
        """,
    )
    yield program(
        "infer-context-captured-result",
        """
        Async<?> value = new Async<String>();
        System.out.println(value.resume(ex -> failed(ex)) == value);
        """,
        """
        static class Async<T> {
            Async<T> resume(java.util.function.Function<Throwable,
                    ? extends Async<? extends T>> f) { return this; }
        }
        static <U> Async<U> failed(Throwable ex) { return null; }
        """,
    )
    yield program(
        "infer-context-raw-chain",
        """
        Box<?> box = new Box<String>();
        Object raw = box;
        var next = box.or(defer(() -> (Box) raw));
        System.out.println(next.map(v -> raw) == raw);
        """,
        """
        interface Source<T> {}
        static class Box<T> implements Source<T> {
            Box<T> or(Source<? extends T> other) { return this; }
            <R> Source<? extends R> map(java.util.function.Function<? super T,
                    ? extends Source<? extends R>> f) { return f.apply(null); }
        }
        static <T> Box<T> defer(java.util.function.Supplier<? extends Source<? extends T>> f) {
            return (Box<T>) f.get();
        }
        """,
    )
    yield invalid(
        "infer-context-raw-lambda-erases",
        "prob.found.req",
        """
        static java.util.List<String> run(java.util.function.Supplier<java.util.List<String>> s) {
            return s.get();
        }
        String read(java.util.List raw) { return run(() -> { return raw; }).get(0); }
        """,
    )
    yield program(
        "infer-context-raw-reifiable",
        """
        java.util.List raw = java.util.List.of("first");
        String result = run(() -> raw).get(0);
        System.out.println(result);
        """,
        """
        static java.util.List<String> run(java.util.function.Supplier<java.util.List<?>> s) {
            return java.util.List.of(s.get().get(0).toString());
        }
        """,
    )
    yield program(
        "infer-context-constructor-bound",
        'emit(Word::new, new StringBuilder("hello"));',
        """
        interface Build<R extends Text<T>, T> { R make(T value); }
        static class Text<T> { T value; Text(T v) { value = v; } }
        static class Word<T> extends Text<T> { Word(T v) { super(v); } }
        static <T extends CharSequence> void emit(Build<? extends Text<T>, T> b, T value) {
            System.out.println(b.make(value).value.length());
        }
        """,
    )


def invocation_constraints():
    yield Case(
        "infer-capture-constraints",
        {
            "Main.java": """
            import java.util.*;
            import java.util.concurrent.Callable;
            import java.util.function.*;
            import java.util.stream.Collectors;
            public class Main {
                static <T> T read(Collection<? extends Callable<T>> inputs) throws Exception {
                    return inputs.iterator().next().call();
                }
                static <T> T relay(Collection<? extends Callable<T>> inputs) throws Exception {
                    return read(inputs);
                }
                static <T> Predicate<T> member(Collection<? extends T> items) {
                    return items::contains;
                }
                static <T> Predicate<T> invert(Predicate<T> p) { return p.negate(); }
                static <K> Predicate<? super K> absent(Collection<?> values) {
                    return invert(member(values));
                }
                static <T> List<T> all(T first, T... more) {
                    var values = new ArrayList<T>();
                    values.add(first);
                    values.addAll(Arrays.asList(more));
                    return values;
                }
                static <K,V> Map<K,V> index(List<V> items, Comparator<? super K> order,
                                             Function<? super V,? extends K> key) {
                    var collector = Collectors.toMap(key, Function.<V>identity(),
                            (a,b) -> a, () -> new TreeMap<K,V>(order));
                    return items.stream().collect(collector);
                }
                public static void main(String[] args) throws Exception {
                    Collection<Callable<String>> input = List.of(() -> "ok");
                    System.out.println(relay(input).length());
                    Predicate<? super String> test = absent(List.of(1));
                    System.out.println(test.test("1"));
                    List<?> a = List.of(1), b = List.of("two");
                    var lists = all(a, b, a);
                    System.out.println(lists);
                    System.out.println(index(List.of("bb", "a"), Integer::compareTo, String::length));
                }
            }
            """
        },
    )
    yield invalid(
        "infer-capture-invariance",
        "cant.apply.symbol",
        """
        static <T> void pair(java.util.List<? extends java.util.List<T>> lists,
                             java.util.List<T> items) {}
        void test(java.util.List<? extends java.util.List<String>> lists,
                  java.util.List<Object> objects) {
            pair(lists, objects);
        }
        """,
    )
    yield invalid(
        "infer-capture-super-target",
        "prob.found.req",
        """
        static <T> java.util.List<T> same(java.util.List<T> xs) { return xs; }
        java.util.List<? super Number> test(java.util.List<Integer> ints) {
            return same(ints);
        }
        """,
    )
    yield program(
        "infer-capture-nested-wildcards",
        """
        java.util.List<Class<?>> types = java.util.List.of(String.class);
        java.util.List<Class<? extends Object>> values = types;
        types = values;
        System.out.println(types.get(0).getName());
        System.out.println(new Box<>(java.util.Comparator.naturalOrder()).order != null);
        """,
        """
        static class Box<E> {
            final java.util.Comparator<? super E> order;
            Box(java.util.Comparator<? super E> order) { this.order = order; }
        }
        """,
    )
    yield Case(
        "invoke-signature-polymorphic",
        {
            "Main.java": """
            import java.lang.invoke.*;
            public class Main {
                static void emit(int i, Void v) { System.out.println(i + ":" + v); }
                public static void main(String[] args) throws Throwable {
                    var lookup = MethodHandles.lookup();
                    MethodHandle emit = lookup.findStatic(Main.class, "emit",
                            MethodType.methodType(void.class, int.class, Void.class));
                    emit.invokeExact(42, null);
                    var twice = MethodHandles.identity(long.class);
                    long value = (long)(twice.invokeExact(30L));
                    System.out.println(value);
                    Object result = twice.invoke(4);
                    System.out.println(result.getClass().getName());
                    var identity = MethodHandles.identity(Object[].class);
                    Object[] data = (Object[])identity.invokeExact(new Object[] { "ok" });
                    System.out.println(data[0]);
                    VarHandle h = MethodHandles.arrayElementVarHandle(int[].class);
                    int[] items = {7};
                    h.setRelease(items, 0, 8);
                    System.out.println(h.compareAndSet(items, 0, 8, 12));
                    System.out.println((int)h.getAndAdd(items, 0, 3));
                    System.out.println((int)h.getAcquire(items, 0));
                }
            }
            """
        },
    )
    yield invalid(
        "invoke-signature-polymorphic-throws",
        "unreported.exception.need.to.catch.or.throw",
        "void test(java.lang.invoke.MethodHandle h) { h.invokeExact(3); }",
    )


def deferred_arguments():
    # A target-free argument like nil() supplies no lower bound. The
    # component of the synthetic array exposes premature instantiation.
    yield program(
        "infer-deferred-spread",
        """
        Integer i = 2;
        Long l = 3L;
        show(i, relay(null));
        show(relay(null), i);
        bounded(l, nil());
        bounded(nil(), l);
        arrays((Number[]) null, nil());
        arrays(nil(), (Number[]) null);
        """,
        """
        static <U> U relay(U x) { return x; }
        static <U> U nil() { return null; }
        @SafeVarargs static <T> void show(T... items) {
            System.out.println(items.getClass().getName());
        }
        @SafeVarargs static <T extends Number> void bounded(T... items) {
            System.out.println(items.getClass().getName());
        }
        @SafeVarargs static <T> void arrays(T[]... items) {
            System.out.println(items.getClass().getName());
        }
        """,
    )
    yield program(
        "infer-deferred-order",
        """
        var strings = java.util.List.of("s");
        var i = Integer.valueOf(1);
        Object a = merge(java.util.List.of(i), relay(strings));
        Object b = merge(relay(strings), java.util.List.of(i));
        use(0, empty(), () -> "text", Object.class);
        use(1, empty(), () -> 2, Number.class);
        System.out.println(a);
        System.out.println(b);
        """,
        """
        static <T> T merge(T x, T y) { return x; }
        static <T> T relay(T x) { return x; }
        static <T> java.util.List<T> empty() { return java.util.List.of(); }
        static <T> void use(int i, java.util.List<T> list,
                java.util.function.Supplier<T> supplier, Class<T> type) {
            System.out.println(type.cast(supplier.get()));
        }
        """,
    )
    yield program(
        "infer-deferred-projection",
        """
        use(strings(), empty(), 1);
        use(new java.util.ArrayList<>(strings()), empty(), 2);
        use(empty(), new java.util.ArrayList<>(strings()), 3);
        resolve(swapped(), empty(), empty());
        """,
        """
        static class Pair<A,B> {}
        static class Swap<A,B> extends Pair<B,A> {}
        static java.util.List<String> strings() { return java.util.List.of("s"); }
        static Swap<String,Integer>[] swapped() { return null; }
        static <T> java.util.List<T> empty() { return java.util.List.of(); }
        static <T,U> void use(java.util.List<T> a, java.util.List<T> b, U c) {
            System.out.println(a.size() + b.size());
        }
        static <T,U> void resolve(Pair<T,U>[] pairs, java.util.List<T> a, java.util.List<U> b) {}
        """,
    )
    yield invalid(
        "infer-deferred-conflict",
        "cant.apply.symbol",
        """
        static <T> void use(int n, java.util.List<T> items,
                java.util.function.Supplier<T> make, Class<T> type) {}
        static void test() { use(0, java.util.List.of(), () -> "x", Integer.class); }
        """,
    )
    # A duplicate edge in a nested return type must not double the number
    # of lower bounds propagated at every level (JLS §§18.2.3 and 18.3).
    nested = "new Pair<String, String>()"
    for _ in range(24):
        nested = f"copy({nested})"
    yield program(
        "infer-deferred-repeated-edge",
        f'System.out.println(value({nested}, "text").length());',
        """
        static class Pair<A, B> {}
        static <X> Pair<X, X> copy(Pair<? extends X, ? extends X> p) { return null; }
        static <T> T value(Pair<? extends T, ? extends T> p, T x) { return x; }
        """,
    )


def generic_cases():
    yield from deferred_arguments()
    yield from invocation_constraints()
    yield from nested_inference()
    yield from invocation_targets()
    yield from nested_diamonds()
    yield program(
        "infer-collection-constructor",
        """
        var words = new java.util.ArrayList<>(java.util.List.of("first", "second"));
        String first = words.get(0);
        var lengths = new java.util.HashMap<>(java.util.Map.of(first, first.length()));
        int size = lengths.get("first");
        System.out.println(first + size);
        """,
    )
    yield invalid(
        "infer-collection-constructor-write",
        "cant.apply.symbols",
        """void run() {
            var words = new java.util.ArrayList<>(java.util.List.of("first"));
            words.add(42);
        }""",
    )
    yield program(
        "infer-inner-constructor-context",
        """
        var owner = new Container<String>("ok");
        owner.new Handler().send();
        """,
        """
        static class Container<T> {
            final T value;
            Container(T value) { this.value = value; }
            void print(T v) { System.out.println(v); }
            class Handler {
                java.util.function.Consumer<T> sink;
                Handler() { this(Container.this::print); }
                Handler(java.util.function.Consumer<T> sink) { this.sink = sink; }
                void send() { sink.accept(value); }
            }
        }
        """,
    )
    yield from dependency_cases()
    yield from common_bounds()
    yield from projected_bounds()
    yield from supplier_exception_cases()
    yield from functional_result_cases()
    yield from dependent_lambda_cases()
    yield from lexical_cases()
    yield from poly_invocations()
    yield from capture_cases()
    yield from inheritance_cases()
    yield from argument_conversions()
    yield Case(
        "infer-inner-owner",
        {
            "lib/Index.java": """
                package lib;
                public class Index<K> {
                    public class Entry<V> {
                        public K key;
                        public V value;
                        public Entry(K k, V v) { key = k; value = v; }
                        public K key() { return key; }
                        public V value() { return value; }
                    }
                    public class Marker {}
                    public static class Nested<V> {}
                }
            """,
            "lib/Names.java": """
                package lib;
                public class Names extends Index<String> {
                    public Entry<Integer> entry = new Entry<>("first", 42);
                    public Marker marker;
                    public Nested<String> nested;
                    public Entry<Integer>[] first(java.util.List<Entry<Integer>[]> lists) {
                        return lists.get(0);
                    }
                }
            """,
        },
        "Client",
        client="""
            import lib.Index;
            import lib.Names;
            public class Client {
                public static void main(String[] args) {
                    Names names = new Names();
                    Index<String>.Entry<Integer> entry = names.entry;
                    System.out.println(entry.key().length() + entry.value());
                    entry = names.new Entry<>("next", 7);
                    System.out.println(entry.key.length() + entry.value);
                }
            }
        """,
    )
    yield Case(
        "infer-inner-owner-mismatch",
        {
            "Bad.java": """
                class Index<K> { class Entry<V> {} }
                class Bad {
                    Index<Integer> owner = new Index<>();
                    Index<String>.Entry<String> entry = owner.new Entry<String>();
                }
            """
        },
        None,
        "prob.found.req",
    )
    yield Case(
        "infer-inner-static-owner",
        {"Bad.java": "class Bad<K> { static class Entry<V> { K key; } }"},
        None,
        "non-static.cant.be.ref",
    )
    yield Case(
        "infer-inner-static-use",
        {
            "Bad.java": """
                class Bad<K> {
                    class Entry<V> { K key; }
                    static class Other { Entry<Integer> entry; }
                }
            """
        },
        None,
        "non-static.cant.be.ref",
    )
    yield program(
        "infer-capture-lower-bound",
        """
        java.util.List<? extends Number> values = java.util.List.of(12);
        java.util.List<Number> result = copy(values);
        System.out.println(result.get(0));
        """,
        """
        static <T> java.util.List<T> copy(java.util.List<? extends T> values) {
            return java.util.List.copyOf(values);
        }
        """,
    )
    yield program(
        "infer-comparator",
        """
        java.util.Comparator<String> comparator = order();
        System.out.println(comparator.compare("car", "card"));
        """,
        """
        static <T> java.util.Comparator<T> order(java.util.Comparator<? super T> cmp) {
            return java.util.Comparator.nullsFirst(cmp);
        }
        static java.util.Comparator<String> order() {
            return order(String::compareTo);
        }
        """,
    )
    yield program(
        "infer-nested",
        """
        java.util.List<String> names = names();
        System.out.println(names.isEmpty());
        """,
        """
        static <T> java.util.List<T> snapshot(java.util.List<? extends T> values) {
            return java.util.List.copyOf(values);
        }
        static java.util.List<String> names() {
            return snapshot(java.util.Collections.emptyList());
        }
        """,
    )
    yield program(
        "infer-receiver",
        """
        Throwable fail = new Exception();
        java.util.List<Throwable> errors = new java.util.ArrayList<>();
        errors.add(new Exception("first"));
        errors.forEach(fail::addSuppressed);
        System.out.println(fail.getSuppressed()[0].getMessage());
        """,
    )
    yield Case(
        "infer-inheritance",
        {
            "Main.java": """
                class Ref<T> extends java.lang.ref.WeakReference<T> {
                    Ref(T value) { super(value); }
                    T value() { return get(); }
                }
                public class Main {
                    public static void main(String[] args) {
                        Ref<String> ref = new Ref<String>("permanent");
                        System.out.println(ref.value().length());
                    }
                }
            """,
        },
    )
    yield program(
        "infer-read-extends",
        """
        java.util.List<? extends CharSequence> words = java.util.List.of("abcd");
        System.out.println(words.get(0).length());
        """,
    )
    yield program(
        "infer-bounded",
        """
        System.out.println(length("abcdef"));
        System.out.println(Main.<String>identity("abc").length());
        """,
        """
        static <T extends CharSequence & java.io.Serializable> int length(T v) {
            return v.length();
        }
        static <T> T identity(T v) { return v; }
        """,
    )
    yield Case(
        "infer-bridge",
        {
            "Main.java": """
                class Order<T extends Comparable<T>> implements java.util.Comparator<T> {
                    public int compare(T a, T b) { return a.compareTo(b); }
                }
                public class Main {
                    public static void main(String[] args) {
                        java.util.Comparator<String> order = new Order<String>();
                        System.out.println(order.compare("a", "b"));
                    }
                }
            """,
        },
    )
    yield program(
        "infer-throws",
        """
        try {
            Main.<RuntimeException>raise(new Exception("explicit"));
        } catch (Exception e) {
            System.out.println(e.getMessage());
        }
        try {
            raise(new Exception("inferred"));
        } catch (RuntimeException e) {
            System.out.println("runtime");
        } catch (Exception e) {
            System.out.println(e.getMessage());
        }
        """,
        """
        @SuppressWarnings("unchecked")
        static <E extends Throwable> void raise(Throwable e) throws E {
            throw (E)e;
        }
        """,
    )
    yield invalid(
        "infer-bad-target",
        "prob.found.req",
        'static <T> T id(T v) { return v; } Integer n = id("x");',
    )
    yield invalid(
        "infer-bad-explicit",
        "cant.apply.symbol",
        'static <T> T id(T v) { return v; } Object n = Bad.<Integer>id("x");',
    )
    yield invalid(
        "infer-bad-bound",
        "cant.apply.symbol.noargs",
        "static <T extends Number> void call() {} void f() { Bad.<String>call(); }",
    )
    yield invalid(
        "infer-checked-exception",
        "unreported.exception.need.to.catch.or.throw",
        "static <E extends Exception> void call() throws E {} void f() { Bad.<Exception>call(); }",
    )
    yield invalid(
        "infer-cyclic-bound",
        "cyclic.inheritance",
        "static <T extends T> void call() {}",
    )
    yield Case(
        "infer-forward-bound",
        {
            "Use.java": "public class Use { Box<Value> box; }",
            "Box.java": "public class Box<T extends Comparable<T>> { T value; }",
            "Value.java": """
                public class Value implements Comparable<Value> {
                    public int compareTo(Value other) { return 0; }
                }
            """,
        },
        None,
    )
    yield invalid(
        "infer-bad-class-bound",
        "not.within.bounds",
        "Box<String> box; static class Box<T extends Number> {}",
    )
    yield invalid(
        "infer-bad-f-bound",
        "not.within.bounds",
        """
        Box<BadOrder> box;
        static class Box<T extends Comparable<T>> {}
        static class BadOrder implements Comparable<String> {
            public int compareTo(String other) { return 0; }
        }
        """,
    )
    yield invalid(
        "infer-bad-dependent-bound",
        "not.within.bounds",
        "Pair<Number,String> value; static class Pair<A, B extends A> {}",
    )
    yield invalid(
        "infer-method-f-bound",
        "cant.apply.symbol.noargs",
        """
        static <T extends Comparable<T>> void ordered() {}
        void f() { Bad.<BadOrder>ordered(); }
        static class BadOrder implements Comparable<String> {
            public int compareTo(String s) { return 0; }
        }
        """,
    )
    yield invalid(
        "infer-bad-receiver",
        "cant.apply.symbol",
        'static <T extends Comparable<T>> int f(T value) { return value.compareTo("x"); }',
    )
    yield invalid(
        "infer-static-variable",
        "non-static.cant.be.ref",
        "static class Box<T> { static T value; }",
    )
    yield invalid(
        "infer-new-variable",
        "type.found.req",
        "static <T> T create() { return new T(); }",
    )
    yield program(
        "infer-diamond",
        """
        Box<String> typed = new Box<>("abc");
        System.out.println(typed.get().length());
        System.out.println(new Box<>("infer").get().length());
        Box<Integer> number = new Box<>(42);
        System.out.println(number.get().intValue());
        """,
        """
        static class Box<T> {
            T value;
            Box(T value) { this.value = value; }
            T get() { return value; }
        }
        """,
    )
    yield program(
        "infer-projected-diamond",
        """
        Pair<String, Integer> pair = new Flipped<>(42, "a");
        System.out.println(pair.first().length());
        """,
        """
        interface Pair<K, V> { K first(); }
        static class Flipped<A, B> implements Pair<B, A> {
            B value;
            Flipped(A a, B b) { value = b; }
            public B first() { return value; }
        }
        """,
    )
    yield program(
        "infer-nested-constructor",
        """
        java.util.List<String> words = new java.util.ArrayList<>(java.util.List.of("abc"));
        System.out.println(words.get(0).length());
        System.out.println(length(new java.util.ArrayList<>(java.util.Collections.emptyList())));
        """,
        "static int length(java.util.List<String> names) { return names.size(); }",
    )
    yield invalid(
        "infer-bad-constructor",
        "cant.apply.symbol",
        "Box<String> b = new Box<String>(42); static class Box<T> { Box(T v) {} }",
    )
    yield invalid(
        "infer-bad-diamond",
        "prob.found.req",
        "Box<String> b = new Box<>(42); static class Box<T> { Box(T v) {} }",
    )
    yield invalid(
        "infer-bad-super",
        "cant.apply.symbol",
        """
        static class Base<T> { Base(T t) {} }
        static class Sub extends Base<String> { Sub() { super(4); } }
        """,
    )
    yield program(
        "infer-fields",
        """
        Box<String> box = new Box<>();
        box.value = "abc";
        box.array = new String[] { "abcd" };
        System.out.println(box.value.length());
        System.out.println(box.array[0].length());
        Box<? extends CharSequence> input = box;
        System.out.println(input.value.length());
        Box<? super String> output = box;
        output.value = "abcde";
        System.out.println(box.value.length());
        """,
        "static class Box<T> { T value; T[] array; }",
    )
    yield program(
        "infer-capture-collect",
        """
        java.util.List<String> names = java.util.List.of("ab", "c", "ab");
        java.util.Set<String> unique = names.stream().collect(java.util.stream.Collectors.toSet());
        String joined = names.stream().collect(java.util.stream.Collectors.joining(","));
        System.out.println(unique.size());
        System.out.println(joined);
        """,
    )
    yield program(
        "infer-capture-method",
        """
        Class<?> c = String.class;
        Object value = convert(c, "sample");
        System.out.println(value);
        java.util.List<? extends Number> nums = java.util.List.of(1, 2);
        Number num = first(nums);
        System.out.println(num);
        """,
        """
        static <T> T convert(Class<T> c, Object arg) { return c.cast(arg); }
        static <T> T first(java.util.List<T> items) { return items.get(0); }
        """,
    )
    yield invalid(
        "infer-capture-distinct",
        "cant.apply.symbol",
        "static <T> void same(Class<T> a, Class<T> b) {} void f(Class<?> a, Class<?> b) { same(a, b); }",
    )
    yield invalid(
        "infer-capture-unsafe",
        "prob.found.req",
        "static <T> T value(Class<T> c) { return null; } void f(Class<?> a) { String name = value(a); }",
    )
    yield program(
        "infer-varargs-component",
        """
        System.out.println(argsOf("a", "b").getClass().getName());
        System.out.println(argsOf(1, 2).getClass().getName());
        String[] empty = argsOf();
        System.out.println(empty.getClass().getName());
        """,
        "static <T> T[] argsOf(T... a) { return a; }",
    )
    yield invalid(
        "infer-varargs-explicit",
        "cant.apply.symbol",
        'static <T> void take(T... a) {} void f() { Bad.<Integer>take(1, "x"); }',
    )
    yield program(
        "infer-capture-array",
        """
        Class<? extends Enum<?>> header = Column.class;
        Enum<?>[] columns = header.getEnumConstants();
        for (int i = 0; i < columns.length; i++) {
            System.out.println(columns[i].name());
        }
        for (Enum<?> column : header.getEnumConstants()) {
            System.out.println(column.ordinal());
        }
        """,
        "enum Column { NAME, COUNT }",
    )
    yield program(
        "infer-capture-iterable",
        """
        Iterable<?> any = java.util.List.of("sample");
        for (Object item : any) System.out.println(item);
        Iterable<? extends CharSequence> words = java.util.List.of("capture");
        for (CharSequence item : words) System.out.println(item.length());
        Iterable<? super String> lower = java.util.List.of("lower");
        for (Object item : lower) System.out.println(item);
        Source<String> source = new Source<>();
        source.items = java.util.List.of("abc");
        Source<? extends CharSequence> view = source;
        for (CharSequence item : view.items) System.out.println(item.length());
        """,
        "static class Source<T> { Iterable<? extends T> items; }",
    )
    yield program(
        "infer-capture-throws",
        """
        Task<java.io.IOException> task = () -> { throw new java.io.IOException("checked"); };
        run(task);
        narrow(task);
        wide(task);
        """,
        """
        interface Task<E extends Throwable> { void perform() throws E; }
        static void run(Task<?> task) {
            try { task.perform(); } catch (Throwable e) { System.out.println(e.getMessage()); }
        }
        static void narrow(Task<? extends java.io.IOException> task) {
            try { task.perform(); } catch (java.io.IOException e) { System.out.println("narrow"); }
        }
        static void wide(Task<? super java.io.IOException> task) {
            try { task.perform(); } catch (Throwable e) { System.out.println("wide"); }
        }
        """,
    )
    yield program(
        "infer-capture-result",
        """
        Box<Integer> box = new Box<>();
        System.out.println(read(box));
        System.out.println(readSuper(box));
        """,
        """
        static class Box<T extends Number> { T value() { return null; } }
        static Number read(Box<?> box) { return box.value(); }
        static Number readSuper(Box<? super Integer> box) { return box.value(); }
        """,
    )
    yield invalid(
        "infer-capture-unhandled",
        "unreported.exception.need.to.catch.or.throw",
        "interface Task<E extends Throwable> { void run() throws E; } void f(Task<?> task) throws Exception { task.run(); }",
    )
    yield invalid(
        "infer-capture-array-write",
        "prob.found.req",
        "static class Box<T> { T[] values; } void f(Box<? extends Number> b) { b.values[0] = 42; }",
    )
    yield program(
        "infer-raw-binary",
        """
        java.util.Hashtable attributes = new java.util.Hashtable();
        attributes.put("name", 42);
        java.util.Enumeration<String> keys = attributes.keys();
        System.out.println(keys.nextElement().toUpperCase());
        """,
    )
    yield program(
        "infer-raw-member",
        """
        Child raw = new Child();
        raw.values = java.util.List.of("name");
        java.util.List<String> a = raw.values;
        java.util.List<String> b = raw.get();
        System.out.println(a.get(0).length() + b.get(0).length());
        System.out.println(Parent.identity("static").length());
        System.out.println(new Typed().length());
        """,
        """
        static class Parent<T> {
            java.util.List<T> values;
            java.util.List<T> get() { return values; }
            static <U> U identity(U value) { return value; }
        }
        static class Child<T> extends Parent<T> {}
        static class Typed extends Parent<String> {
            int length() {
                values = java.util.List.of("abc");
                return super.get().get(0).length();
            }
        }
        """,
    )
    yield invalid(
        "infer-raw-method-erased",
        "prob.found.req",
        'static class Box<T> { <U> U id(U value) { return value; } } String s = new Box().id("abc");',
    )
    yield invalid(
        "infer-raw-static-typed",
        "prob.found.req",
        "static class Box<T> { static java.util.List<String> names; } java.util.List<Integer> bad = Box.names;",
    )
    yield invalid(
        "infer-raw-supertype-typed",
        "prob.found.req",
        "static class Child extends java.util.ArrayList<String> {} java.util.Iterator<Integer> bad = new Child().iterator();",
    )
    yield program(
        "infer-inherited-fields",
        """
        Child child = new Child();
        child.value = "xyz";
        System.out.println(child.value.length());
        System.out.println(child.length());
        System.out.println(child.get().length());
        """,
        """
        static class Parent<T> { T value; T get() { return this.value; } }
        static class Child extends Parent<String> {
            int length() { return value.length() + super.value.length(); }
        }
        """,
    )
    yield invalid(
        "infer-bad-field",
        "prob.found.req",
        "static class Box<T> { T value; } void set(Box<String> b) { b.value = 42; }",
    )
    yield invalid(
        "infer-bad-inherited-field",
        "prob.found.req",
        """
        static class Box<T> { T value; }
        static class Child extends Box<String> { void set() { value = 42; } }
        """,
    )
    yield invalid(
        "infer-bad-capture-field",
        "prob.found.req",
        'static class Box<T> { T value; } void set(Box<? extends CharSequence> b) { b.value = "abc"; }',
    )
    yield Case(
        "infer-anonymous-default",
        {
            "Main.java": """
                interface Source<T> {
                    T raw();
                    default T get(int i) { return raw(); }
                    default T get() { return get(0); }
                    default Source<T> wrap(int marker) {
                        return new Source<>() {
                            public T raw() { return Source.this.raw(); }
                            public T get() { return get(marker); }
                        };
                    }
                }
                public class Main {
                    public static void main(String[] args) {
                        Source<String> source = () -> "wrapped";
                        System.out.println(source.wrap(1).get().length());
                    }
                }
            """,
        },
    )
    yield Case(
        "infer-anonymous-method",
        {
            "Main.java": """
                interface Select<X, Y> {
                    default Y choose(X x, Y y, java.util.function.UnaryOperator<Y> fn) {
                        return fn.apply(y);
                    }
                    Y choose(Y y);
                }
                public class Main {
                    static <R extends CharSequence> Select<String, R> select() {
                        return new Select<>() {
                            public R choose(R value) { return choose("key", value, v -> v); }
                        };
                    }
                    public static void main(String[] args) {
                        Select<String, String> s = select();
                        System.out.println(s.choose("method").length());
                    }
                }
            """,
        },
    )
    yield Case(
        "infer-anonymous-wrong-return",
        {
            "Bad.java": """
                interface Pair<A, B> {
                    A first();
                    default B second() { return null; }
                    default Pair<A, B> copy() {
                        return new Pair<>() {
                            public A first() { return second(); }
                        };
                    }
                }
            """,
        },
        None,
        "prob.found.req",
    )


def argument_conversions():
    yield Case(
        "infer-overload-parameterized",
        {
            "lib/Choice.java": """
                package lib;
                import java.util.Collection;
                import java.util.List;
                public class Choice {
                    public interface Spec<T> {}
                    public final String selected;
                    public Choice(List<String> ids) { selected = "ids"; }
                    public Choice(Collection<? extends Spec<?>> specs) { selected = "specs"; }
                }
            """,
            "lib/Selection.java": """
                package lib;
                public class Selection extends Choice {
                    public Selection(java.util.List<? extends Spec<?>> specs) { super(specs); }
                    public Selection(Spec<?> spec) { super(java.util.Arrays.asList(spec)); }
                }
            """,
        },
        "Client",
        client="""
            import lib.Choice;
            import lib.Selection;
            import java.util.List;
            public class Client {
                public static void main(String[] args) {
                    List<String> ids = List.of("first");
                    List<Choice.Spec<?>> specs = List.of();
                    System.out.println(new Choice(ids).selected);
                    System.out.println(new Choice(specs).selected);
                    System.out.println(new Selection(specs).selected);
                    System.out.println(new Selection((Choice.Spec<?>)null).selected);
                }
            }
        """,
    )
    yield invalid(
        "infer-overload-generic-null",
        "ref.ambiguous",
        """
        Bad(java.util.List<String> s) {}
        Bad(java.util.Collection<Integer> i) {}
        Bad bad = new Bad(null);
        """,
    )
    yield Case(
        "infer-inner-supertype",
        {
            "lib/Sequence.java": """
                package lib;
                public class Sequence<T> {
                    public class Cursor implements java.util.Iterator<T> {
                        private final T value;
                        public Cursor(T value) { this.value = value; }
                        public boolean hasNext() { return true; }
                        public T next() { return value; }
                    }
                    public java.util.Iterator<T> start(T value) { return new Cursor(value); }
                }
            """
        },
        "Client",
        client="""
            import lib.Sequence;
            public class Client {
                public static void main(String[] args) {
                    Sequence<String> sequence = new Sequence<>();
                    java.util.Iterator<String> it = sequence.new Cursor("test");
                    System.out.println(it.next().length());
                    System.out.println(sequence.start("again").next().length());
                }
            }
        """,
    )
    yield invalid(
        "infer-inner-supertype-mismatch",
        "prob.found.req",
        """
        static class Outer<T> {
            class Cursor implements java.util.function.Supplier<T> {
                public T get() { return null; }
            }
            java.util.function.Supplier<Integer> wrong() { return new Cursor(); }
        }
        """,
    )
    yield program(
        "infer-wildcard-upper",
        """
        Source<Integer> source = () -> 42;
        System.out.println(read(source).get().intValue());
        System.out.println(lower(source).get().intValue());
        """,
        """
        interface Source<T extends Number> { T get(); }
        interface Pair<A, B> {}
        interface Child<A extends Number, B> extends Pair<B, A> {}
        interface Dependent<A, B extends A> {}
        interface Multi<T extends Number & Runnable> {}
        interface Ordered<T extends Comparable<T>> {}
        static Source<? extends Number> read(Source<?> source) { return source; }
        static Source<? extends Number> lower(Source<? super Integer> source) { return source; }
        static Pair<?, ? extends Number> project(Child<?, ?> source) { return source; }
        static Dependent<Number, ? extends Number> dependency(Dependent<Number, ?> d) { return d; }
        static Multi<? extends Runnable> intersection(Multi<?> source) { return source; }
        static Ordered<? extends Comparable<?>> recursive(Ordered<?> source) { return source; }
        """,
    )
    yield invalid(
        "infer-wildcard-not-narrow",
        "prob.found.req",
        "interface Source<T extends Number> {} Source<? extends Integer> f(Source<?> s) { return s; }",
    )
    yield invalid(
        "infer-wildcard-reordered",
        "prob.found.req",
        """
        interface Pair<A, B> {}
        interface Child<A extends Number, B> extends Pair<B, A> {}
        Pair<? extends Number, ?> f(Child<?, ?> source) { return source; }
        """,
    )
    yield invalid(
        "infer-wildcard-write",
        "cant.apply.symbol",
        "interface Cell<T extends Number> { void set(T v); } void f(Cell<?> c) { c.set(1); }",
    )
    yield program(
        "infer-unbox-formal",
        """
        Pair<Integer> index = new Pair<>(1);
        java.util.List<String> values = java.util.List.of("a", "b");
        System.out.println(values.get(index.key));
        System.out.println(grow(index.key, "one"));
        System.out.println(total("two", index.key, (short) 2));
        Integer missing = null;
        try { values.get(missing); } catch (NullPointerException e) { System.out.println("null"); }
        """,
        """
        static class Pair<T> { T key; Pair(T key) { this.key = key; } }
        static <T> long grow(long index, T payload) { return index + 1; }
        static <T> long total(T header, long... values) { return values[0] + values[1]; }
        """,
    )
    yield invalid(
        "infer-unbox-no-narrowing",
        "cant.apply.symbol",
        "void f(java.util.List<String> values, Long offset) { values.get(offset); }",
    )
    yield program(
        "infer-getclass",
        """
        Number n = 23;
        java.util.Map<Class<? extends Number>, Integer> map = new java.util.HashMap<>();
        map.put(Integer.class, 1);
        System.out.println(map.get(n.getClass()));
        Class<? extends Number> actual = typeOf(n);
        System.out.println(actual.cast(n).intValue());
        String text = "sample";
        System.out.println(echo(text.getClass(), text).length());
        java.util.List<String> list = java.util.List.of(text);
        Class<? extends java.util.List> type = list.getClass();
        System.out.println(type.cast(list).size());
        """,
        """
        static <N extends Number> Class<? extends Number> typeOf(N n) { return n.getClass(); }
        static <T> T echo(Class<? extends T> type, T value) { return type.cast(value); }
        """,
    )
    yield invalid(
        "infer-getclass-erasure",
        "prob.found.req",
        "Class<? extends java.util.List<String>> f(java.util.List<String> x) { return x.getClass(); }",
    )
    yield invalid(
        "infer-getclass-invariant",
        "prob.found.req",
        "Class<Number> f(Number value) { return value.getClass(); }",
    )


def dependency_cases():
    # The same constraint graph in every declaration order. Projecting C
    # onto List<D> must propagate String through D and B all the way to A.
    bounds = ("A", "B extends A", "C extends java.util.List<D>", "D extends B")
    methods, calls = [], []
    for index, order in enumerate(permutations(bounds)):
        methods.append(
            f"static <{', '.join(order)}> A head{index}(C xs) {{ return xs.get(0); }}"
        )
        calls.append(f"System.out.println(head{index}(xs).length());")
    yield program(
        "infer-incorporation-order",
        "\n".join(['var xs = java.util.List.of("value");', *calls]),
        "\n".join(methods),
    )
    # The array allocated for a spread invocation makes the solution
    # observable even when the assignment target is wider than the result.
    yield program(
        "infer-incorporation-array",
        """
        Integer[] ints = {1};
        Number[] narrow = first(ints);
        Number[] mixed = first(ints, new Number[]{2});
        Number[] empty = first();
        System.out.println(narrow[0] + " " + mixed[0] + " " + empty);
        """,
        """
        @SafeVarargs
        static <E extends Number> E[] first(E[]... rows) {
            System.out.println(rows.getClass().getName());
            return rows.length == 0 ? null : rows[0];
        }
        """,
    )
    yield program(
        "infer-dependent-projected",
        """
        java.util.ArrayList<String> names = empty();
        System.out.println(names == null);
        names = new java.util.ArrayList<>();
        names.add("hello");
        System.out.println(first(names).length());
        System.out.println(first(values()).length());
        """,
        """
        static <T, E extends java.util.List<T>> E empty() { return null; }
        static <T, E extends Iterable<T>> T first(E values) { return values.iterator().next(); }
        static class Words extends java.util.ArrayList<String> {}
        static Words values() {
            Words words = new Words();
            words.add("xy");
            return words;
        }
        """,
    )
    yield program(
        "infer-dependent-recursive",
        """
        System.out.println(wrap(new Derived()).value().id());
        System.out.println(both(new Item()).id());
        """,
        """
        interface Key<T extends Key<T>> { int id(); }
        static class Base implements Key<Base> { public int id() { return 7; } }
        static class Derived extends Base {}
        record Box<T>(T value) {}
        static <T extends Key<T>, S extends T> Box<T> wrap(S key) { return new Box<T>(key); }
        interface L { int id(); }
        interface R {}
        static class Item implements L, R { public int id() { return 11; } }
        static <W extends L & R, S extends W> W both(S item) { return item; }
        """,
    )
    yield invalid(
        "infer-dependent-wildcard",
        "cant.apply.symbol",
        """
        static <Z, U extends java.util.List<Z>> void take(java.util.List<U> values) {}
        void test(java.util.List<java.util.List<?>> values) { take(values); }
        """,
    )
    yield invalid(
        "infer-dependent-conflict",
        "cant.apply.symbol",
        """
        static <T, U extends Iterable<T>> void pair(Class<T> key, U values) {}
        void test(java.util.List<Integer> values) { pair(String.class, values); }
        """,
    )
    yield program(
        "infer-dependent-boxed",
        """
        boolean b = pass(true, x -> System.out.println(!x));
        System.out.println(b);
        long wide = identity(42);
        System.out.println(wide);
        try {
            byte value = empty();
            System.out.println(value);
        } catch (NullPointerException expected) {
            System.out.println("unboxed null");
        }
        """,
        """
        static <T> T pass(T value, java.util.function.Consumer<T> action) {
            action.accept(value);
            return value;
        }
        static <T> T identity(T value) { return value; }
        static <T> T empty() { return null; }
        """,
    )
    yield invalid(
        "infer-dependent-primitive-bound",
        "prob.found.req",
        """
        static <T extends String> T empty() { return null; }
        int result = empty();
        """,
    )
    yield program(
        "infer-dependent-diamond",
        """
        Holder<? extends Object> holder = new Holder<>(new Key());
        System.out.println(holder != null);
        """,
        """
        interface Ordered<T> {}
        static class Key implements Ordered<Key> {}
        static class Holder<T extends Ordered<T>> {
            Holder(T value) {}
        }
        """,
    )
    yield program(
        "infer-dependent-lexical",
        """
        System.out.println(new Values<Integer>().wrap("text").get());
        """,
        """
        static class Checked<T extends Comparable<T>> {
            final T value;
            Checked(T value) { this.value = value; }
            T get() { return value; }
        }
        static class Values<T> {
            <T extends Object & Comparable<T>> Checked<T> wrap(T value) {
                Checked<T> box = new Checked<T>(value);
                return box;
            }
        }
        """,
    )
    yield invalid(
        "infer-dependent-lexical-error",
        "not.within.bounds",
        """
        static class Checked<T extends Comparable<T>> {}
        <T extends Comparable<String>> Checked<T> invalid() { return null; }
        """,
    )
    yield invalid(
        "infer-dependent-secondary-error",
        "not.within.bounds",
        """
        static class Checked<T extends Comparable<Integer>> {}
        static class Other<T extends Number & Comparable<String>> {
            Checked<T> invalid;
        }
        """,
    )
    yield program(
        "infer-dependent-spread",
        """
        java.util.List<Step<String>> steps = java.util.Arrays.asList(
            step(s -> s.trim()), step(s -> s.toUpperCase()));
        String value = "   word ";
        for (Step<String> next : steps) value = next.run(value);
        System.out.println(value);
        """,
        """
        interface Step<T> { T run(T value); }
        static <T> Step<T> step(Step<T> step) { return step; }
        """,
    )


def lexical_cases():
    # A constructor's own parameter can shadow the class parameter (JLS
    # §§6.4.1, 15.9.3). Renaming that binder must preserve overload selection.
    yield program(
        "infer-identity-diamond",
        """
        var shadow = new Shadow<>("text");
        var distinct = new Distinct<>("text");
        var linked = new Linked<>("text");
        Shadow<Number> targeted = new Shadow<>("text");
        print(shadow.read());
        print(distinct.read());
        print(linked.read());
        print(targeted.read());
        """,
        """
        static class Shadow<T> {
            <T> Shadow(T x) {}
            T read() { return null; }
        }
        static class Distinct<T> {
            <U> Distinct(U x) {}
            T read() { return null; }
        }
        static class Linked<T> {
            Linked(T x) {}
            T read() { return null; }
        }
        static void print(Object value) { System.out.println("object"); }
        static void print(String value) { System.out.println("string"); }
        """,
    )
    for binder in ("T", "U"):
        yield invalid(
            f"infer-identity-field-{binder.lower()}",
            "prob.found.req",
            f"""
            static class Entry<T extends Number> {{
                T field;
                static <T> T id(T x) {{ return x; }}
                <{binder} extends Number> {binder} test({binder} arg) {{ return id(field); }}
            }}
            """,
        )
    yield Case(
        "infer-forward-member",
        {
            "Main.java": """
                public class Main extends Middle {
                    class Entry extends Middle.Entry {
                        @Override int value() { return super.value() + 1; }
                    }
                    public static void main(String[] args) {
                        System.out.println(new Main().new Entry().value());
                    }
                }
                class Middle extends Later.Node {}
                class Later extends Base {}
                class Base {
                    static class Node {
                        protected class Entry { int value() { return 41; } }
                    }
                }
            """
        },
    )
    yield Case(
        "infer-forward-member-ambiguous",
        {
            "Bad.java": """
                class Bad extends Middle.Entry {}
                class Middle extends Base implements More {}
                class Base { static class Entry {} }
                interface More { class Entry {} }
            """
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "infer-forward-member-cycle",
        {
            "Bad.java": """
                class Root { interface Tag {} }
                class Bad extends Root implements Second.Tag {}
                class Second extends Root implements Bad.Tag {}
            """
        },
        None,
        "cyclic.inheritance",
    )
    base = """
        package api;
        public class Base<T> {
            protected T echo(T value, long tag) { return value; }
            protected static long scale(long x, double factor) { return (long)(x * factor); }
            protected int apply(java.util.function.IntSupplier f) { return f.getAsInt(); }
        }
    """
    yield Case(
        "infer-protected-outer",
        {
            "api/Base.java": base,
            "Main.java": """
                public class Main extends api.Base<String> {
                    private static void access$0() {}
                    class Inner {
                        String text() {
                            return echo("ok", 9L).toUpperCase() + echo("!", 7L)
                                + scale(21L, 2.0) + apply(() -> 5);
                        }
                    }
                    public static void main(String[] args) {
                        Main instance = new Derived();
                        System.out.println(instance.new Inner().text());
                    }
                }
                class Derived extends Main {
                    @Override protected String echo(String value, long tag) {
                        return value + tag;
                    }
                }
            """,
        },
    )
    yield Case(
        "infer-protected-outer-receiver",
        {
            "api/Base.java": base,
            "Bad.java": """
                class Bad extends api.Base<String> {
                    class Inner {
                        String text(api.Base<String> other) {
                            return other.echo("no", 9L);
                        }
                    }
                }
            """,
        },
        None,
        "report.access",
    )
    yield program(
        "infer-anonymous-lexical",
        """
        System.out.println(wrap(text()).value().length());
        System.out.println(extract("ok").toUpperCase());
        """,
        """
        interface Source<T> { T value(); }
        static Source<String> text() { return () -> "abc"; }
        static <T extends CharSequence> Source<T> wrap(Source<T> source) {
            return new Source<T>() {
                Source<T> delegate = source;
                private Source<T> delegate() { return delegate; }
                public T value() {
                    T value = source.value();
                    return value == null ? delegate().value() : value;
                }
            };
        }
        static <T> T extract(T value) {
            return new Object() {
                T get() { return value; }
            }.get();
        }
        """,
    )
    yield invalid(
        "infer-anonymous-lexical-error",
        "prob.found.req",
        """
        interface Source<T> { T value(); }
        static <T> Object wrap(Source<T> source) {
            return new Object() {
                String value() { return source.value(); }
            };
        }
        """,
    )
    yield program(
        "infer-diamond-captured-token",
        """
        System.out.println(token(Number.class).type.getName());
        """,
        """
        static class Token<T> {
            final Class<T> type;
            Token(Class<T> type) { this.type = type; }
        }
        static <T> Token<?> token(Class<? super T> type) {
            return new Token<>(type);
        }
        """,
    )
    yield Case(
        "infer-secondary-receiver",
        {
            "Main.java": """
                import java.lang.reflect.AccessibleObject;
                import java.lang.reflect.Member;
                import java.lang.reflect.Modifier;

                public class Main {
                    static <M extends AccessibleObject & Member> boolean visible(M method) {
                        return Modifier.isPublic(method.getModifiers());
                    }
                    static <N extends Number & Comparable<N>> int order(N a, N b) {
                        return a.compareTo(b);
                    }
                    public static void main(String[] args) throws Exception {
                        System.out.println(visible(String.class.getMethod("trim")));
                        System.out.println(order(7, 8));
                    }
                }
            """
        },
    )


def poly_invocations():
    yield program(
        "infer-overloaded-nested-factory",
        """
        System.out.println(read(factory()));
        System.out.println(selected);
        """,
        """
        static int selected;
        static <T> java.util.function.Supplier<T> factory() {
            selected++;
            return () -> null;
        }
        static String read(String value) { return value; }
        static String read(java.util.function.Supplier<String> value) {
            return value.get() == null ? "empty" : value.get();
        }
        """,
    )
    yield program(
        "infer-trailing-class-literal",
        """
        System.out.println(make(() -> 42, int.class));
        System.out.println(make(() -> new String[]{"array"}, String[].class)[0]);
        """,
        """
        static <T> T make(java.util.function.Supplier<T> create, Class<T> type) {
            return create.get();
        }
        """,
    )
    yield invalid(
        "infer-trailing-class-mismatch",
        "cant.apply.symbol",
        """
        static <T> void accept(java.util.function.Supplier<T> create, Class<T> type) {}
        void run() { accept(() -> "bad", Integer.class); }
        """,
    )
    yield program(
        "infer-capture-consumer",
        """
        Iterable<?> values = java.util.List.of("one", "two");
        StringBuilder text = new StringBuilder();
        values.forEach(text::append);
        System.out.println(text);
        """,
    )
    yield program(
        "infer-prior-extends-diamond",
        """
        java.util.List<java.util.List<String>> data = java.util.List.of(java.util.List.of("ok"));
        show(data, new Child<>() {});
        """,
        """
        static class Parent<T> {}
        static class Child<T extends java.util.List<?>> extends Parent<T> {}
        static <T extends java.util.List<?>> void show(
                java.util.List<? extends T> data, Parent<T> target) {
            System.out.println(target.getClass().getGenericSuperclass().getTypeName());
        }
        """,
    )
    yield program(
        "infer-comparator-result",
        """
        System.out.println(ORDER.compare(2, 10) > 0);
        System.out.println(ORDER.compare(null, "null"));
        """,
        """
        static final java.util.Comparator<Object> ORDER =
            java.util.Comparator.comparing(String::valueOf);
        """,
    )
    yield Case(
        "infer-comparator-array",
        {
            "Main.java": """
                import java.lang.reflect.Method;
                import java.util.Arrays;
                import java.util.Comparator;

                public class Main {
                    public static void main(String[] args) throws Exception {
                        Method[] methods = {
                            String.class.getMethod("trim"),
                            String.class.getMethod("length")
                        };
                        Arrays.sort(methods, Comparator.comparing(Method::getName));
                        System.out.println(methods[0].getName());
                        Arrays.sort(methods, (a, b) -> b.getName().compareTo(a.getName()));
                        System.out.println(methods[0].getName());
                    }
                }
            """
        },
    )
    yield Case(
        "infer-collector-inputs",
        {
            "Main.java": """
                import java.util.stream.Collector;
                import java.util.stream.Stream;

                public class Main {
                    static class Buffer {
                        String value = "";
                        void append(String part) { value += part; }
                        Buffer merge(Buffer other) { append(other.value); return this; }
                        String finish() { return value; }
                    }
                    static Collector<String, ?, String> concatenate() {
                        return Collector.of(() -> new Buffer(), Buffer::append,
                            Buffer::merge, buffer -> { return buffer.finish(); });
                    }
                    public static void main(String[] args) {
                        String result = Stream.of("a", "b", "c").collect(concatenate());
                        System.out.println(result);
                    }
                }
            """
        },
    )
    yield invalid(
        "infer-collector-bad-supplier",
        "cant.apply.symbols",
        """
        static class Buffer {
            void add(String value) {}
            Buffer merge(Buffer other) { return this; }
            String finish() { return ""; }
        }
        java.util.stream.Collector<String, ?, String> concat() {
            return java.util.stream.Collector.of(() -> new Object(), Buffer::add, Buffer::merge, Buffer::finish);
        }
        """,
    )


def capture_cases():
    yield program(
        "infer-capture-compare",
        """
        View<?> view = new View<String>();
        Item<Item<String>> other = null;
        System.out.println(view.get() == other);
        """,
        """
        static class Item<T> {}
        static class View<X> {
            Item<? extends Item<X>> get() { return null; }
        }
        """,
    )
    yield invalid(
        "infer-capture-incomparable",
        "incomparable.types",
        """
        static class Item<T> {}
        static class View<X> {
            Item<? extends Item<X>> get() { return null; }
        }
        boolean compare(View<?> view, Item<Object> other) {
            return view.get() == other;
        }
        """,
    )
    yield invalid(
        "infer-capture-array-call",
        "prob.found.req",
        """
        interface Box<T> { T[] array(); }
        <T> T[] identity(T[] values) { return values; }
        void f(Box<? extends Exception> b) {
            identity(b.array())[0] = new Exception();
        }
        """,
    )
    yield invalid(
        "infer-capture-read-lower",
        "cant.resolve.location.args",
        """
        interface Cell<T> { java.util.List<T> list(); }
        <T> T read(java.util.List<? super T> list) { return null; }
        void f(Cell<? super String> value) {
            read(value.list()).trim();
        }
        """,
    )
    for bound in ["extends", "super"]:
        yield invalid(
            "infer-capture-receiver-" + bound,
            "cant.apply.symbol",
            f"""
            interface Cell<T> {{
                Cell<T> copy();
                void replace(Cell<T> other);
            }}
            void f(Cell<? {bound} String> value) {{
                value.replace(value.copy());
            }}
            """,
        )
    for suffix, params, args in [
        ("array", "T[] values, Comparator<? super T> cmp", "values, cmp"),
        ("reverse", "Comparator<? super T> cmp, T[] values", "cmp, values"),
        ("single", "T value, Comparator<? super T> cmp", "values[0], cmp"),
    ]:
        yield Case(
            "infer-capture-raw-" + suffix,
            {
                "Bad.java": f"""
                    import java.util.Comparator;
                    class Bad {{
                        <T> void order({params}) {{}}
                        void f(Enum[] values, Comparator<Enum<?>> cmp) {{
                            order({args});
                        }}
                    }}
                """
            },
            None,
            "cant.apply.symbol",
        )
    yield program(
        "infer-capture-write-lower",
        """
        java.util.List<Object> list = new java.util.ArrayList<>();
        java.util.List<? super String> text = list;
        java.util.List<? super CharSequence> words = list;
        text.add("line");
        text.subList(0, 1).set(0, "updated");
        String first = read(text);
        System.out.println(first);
        System.out.println(both(text, words).trim());
        """,
        """
        static <T> T read(java.util.List<? super T> list) {
            return (T) list.get(0);
        }
        static <T> T both(java.util.List<? super T> a, java.util.List<? super T> b) {
            return (T) a.get(0);
        }
        """,
    )
    yield program(
        "infer-capture-raw-equality",
        """
        Enum[] values = {Color.RED};
        java.util.Comparator<Enum<?>> cmp = (a, b) -> a.name().compareTo(b.name());
        System.out.println(first(values, cmp));
        System.out.println(Main.<Enum<?>>ordered(values, cmp));
        """,
        """
        enum Color { RED }
        static <T> T first(T[] values, java.util.Comparator<T> cmp) {
            return values[0];
        }
        static <T> T ordered(T[] values, java.util.Comparator<? super T> cmp) {
            return values[0];
        }
        """,
    )


def inheritance_cases():
    yield invalid(
        "inherited-abstract-class-clash",
        "name.clash.same.erasure.no.override",
        """
        interface Writer<T> { void write(java.util.List<T> data); }
        abstract class Base { public abstract void write(java.util.List<String> data); }
        abstract class Child extends Base implements Writer<Integer> {}
        """,
    )
    yield program(
        "lambda-erased-generic-descriptor",
        """
        Action raw = x -> x;
        System.out.println(raw.apply("erased"));
        """,
        "interface Action<T> { <U> U apply(U x); }",
    )
    yield invalid(
        "lambda-inherited-generic-descriptor",
        "prob.found.req",
        """
        interface Action { <U> U apply(U x); }
        interface Child<T> extends Action {}
        Child raw = x -> x;
        """,
    )
    yield program(
        "inherited-default-super-call",
        """
        var value = new Child();
        System.out.println(value.read());
        System.out.println(value.reference().get());
        """,
        """
        interface Read<T> { default String read() { return "interface"; } }
        static class Base implements Read<String> {}
        static class Child extends Base {
            public String read() { return "child:" + super.read(); }
            java.util.function.Supplier<String> reference() { return super::read; }
        }
        """,
    )
    yield Case(
        "infer-inheritance-invocation",
        {
            "Main.java": """
                interface Source<T, E extends Exception> { T read() throws E; }
                class Fixed implements Source<String, Exception> {
                    public String read() { return "fixed"; }
                }
                class Reversed<E extends Exception, T> implements Source<T, E> {
                    T value;
                    Reversed(T value) { this.value = value; }
                    public T read() { return value; }
                }
                public class Main {
                    static <T, E extends Exception> T get(Source<T, E> s) throws E {
                        return s.read();
                    }
                    public static void main(String[] args) throws Exception {
                        System.out.println(get(new Fixed()).length());
                        System.out.println(get(new Reversed<Exception, String>("abc")).length());
                        System.out.println(get(new Source<String, java.io.IOException>() {
                            public String read() { return "anonymous"; }
                        }).length());
                    }
                }
            """
        },
    )
    for suffix, code, declarations in [
        (
            "diamond",
            "cant.inherit.diff.arg",
            """
            interface Base<T> {}
            interface Left<X> extends Base<java.util.List<X>> {}
            interface Right extends Base<java.util.List<Integer>> {}
            interface Both extends Left<String>, Right {}
            """,
        ),
        (
            "diamond-raw",
            "cant.inherit.diff.arg",
            """
            interface Base<T> {}
            interface Left extends Base {}
            interface Right extends Base<String> {}
            abstract class Both implements Left, Right {}
            """,
        ),
        (
            "intersection-class",
            "cant.inherit.diff.arg",
            "class Bad<T extends String & Comparable<Bad>> {}",
        ),
        (
            "intersection-results",
            "types.incompatible",
            """
            interface A { Number read(); }
            interface B { String read(); }
            class Bad<T extends A & B> {}
            """,
        ),
        (
            "intersection-method",
            "types.incompatible",
            """
            interface A { long read(); }
            interface B { int read(); }
            class Bad { <T extends A & B> void consume(T reader) {} }
            """,
        ),
        (
            "intersection-capture",
            "types.incompatible",
            """
            interface A<T> { T read(); }
            interface B<T> { T read(); }
            class Bad<V extends A<?> & B<?>> {}
            """,
        ),
        (
            "intersection-method-bounds",
            "name.clash.same.erasure.no.override",
            """
            interface A { <T extends Number> T get(); }
            interface B { <U> U get(); }
            class Bad<V extends A & B> {}
            """,
        ),
        (
            "inherited-method-bounds",
            "name.clash.same.erasure.no.override",
            """
            interface A { <T extends Number> T get(); }
            interface B { <U> U get(); }
            abstract class Bad implements A, B {}
            """,
        ),
        (
            "override-method-bounds",
            "name.clash.same.erasure.no.override",
            """
            interface Base { <T> T get(); }
            abstract class Bad implements Base { public abstract <N extends Number> N get(); }
            """,
        ),
        (
            "override-capture",
            "override.incompatible.ret",
            """
            class Box<S> {}
            class Lists<T> extends Box<java.util.List<T>> {}
            class Parent { Box<java.util.List<?>> get() { return null; } }
            class Bad extends Parent { Lists<?> get() { return null; } }
            """,
        ),
        (
            "overload-collapse",
            "concrete.inheritance.conflict",
            """
            class Base<T> { void set(String value) {} }
            class Parent<T> extends Base<T> { void set(T value) {} }
            class Bad extends Parent<String> {}
            """,
        ),
        (
            "unordered-bounds",
            "already.defined",
            """
            interface Left {}
            interface Right {}
            class Bad {
                <T extends Left & Right> void set(T value) {}
                <U extends Right & Left> void set(U value) {}
            }
            """,
        ),
        (
            "inner-throwable",
            "generic.throwable",
            "class Outer<T> { class Failure extends Exception {} }",
        ),
    ]:
        yield Case(
            "infer-inheritance-" + suffix,
            {"Bad.java": declarations},
            None,
            code,
        )
    yield Case(
        "infer-inheritance-resolution",
        {
            "Main.java": """
                interface Base<T> { T get(); }
                interface Left<T> extends Base<T> {}
                interface Right<T> extends Base<T> {}
                interface Both extends Left<String>, Right<String> {}
                interface Wide { Number get(); }
                interface Narrow { Integer get(); }
                interface First { <X extends Comparable<X>> X pick(X x); }
                interface Second { <Y extends Comparable<Y>> Y pick(Y y); }
                interface Alias extends First, Second {}
                abstract class Renamed implements Alias {
                    public abstract <U extends Comparable<U>> U pick(U u);
                }
                class Box<S> {}
                class Lists<T> extends Box<java.util.List<T>> {}
                class ParentBox { Box<? extends java.util.List<?>> get() { return null; } }
                class ChildBox extends ParentBox { Lists<?> get() { return null; } }
                class Range<T extends Wide & Narrow> {}
                class Outer<T> { static class Failure extends Exception {} }
                class Settings extends java.util.Properties {}
                class Parent<T> { void set(String s) {} }
                class Child<T> extends Parent<T> { void set(T t) {} }
                class Resolves extends Child<String> {
                    void set(String s) { System.out.println(s); }
                }
                public class Main {
                    public static void main(String[] args) {
                        Resolves result = new Resolves();
                        result.set("ok");
                    }
                }
            """
        },
    )


def common_bounds():
    family = """
        interface Tagged { default int tag() { return 7; } }
        interface Named<T> { T name(); }
        static class Base { int size() { return 3; } }
        static class First extends Base implements Tagged, Named<String> {
            public String name() { return "Alice"; }
        }
        static class Second extends Base implements Named<String>, Tagged {
            public String name() { return "Bob"; }
        }
        static <T> T choose(T left, T right) { return right; }
    """
    yield program(
        "infer-common-intersection",
        """
        var value = choose(new First(), new Second());
        System.out.println(value.size() + value.tag() + value.name().length());
        var other = args.length == 0 ? new First() : new Second();
        System.out.println(other.size() + other.tag() + other.name().length());
        Named<String> named = other;
        System.out.println(named.name());
        """,
        family,
    )
    yield program(
        "infer-common-interfaces",
        """
        var both = select(new A(), new B(), new A());
        System.out.println(both.run() + both.test());
        """,
        """
        interface Run { default int run() { return 17; } }
        interface Test { default int test() { return 26; } }
        static class A implements Run, Test {}
        static class B implements Test, Run {}
        static <T extends Run & Test> T select(T first, T second, T third) {
            return second;
        }
        """,
    )
    yield program(
        "infer-common-wildcard",
        """
        var a = new java.util.ArrayList<String>();
        var b = new java.util.LinkedList<String>();
        a.add("three");
        b.add("seven");
        System.out.println(first(a, b).get(0).length());
        """,
        """
        static <T extends java.util.List<String>> T first(T a, T b) { return a; }
        """,
    )
    yield program(
        "infer-common-covariant",
        """
        var a = new Box<First>(new First());
        var b = new Box<Second>(new Second());
        var selected = unbox(a, b);
        System.out.println(selected.tag() + selected.size());
        """,
        family
        + """
        static class Box<T> { T value; Box(T value) { this.value = value; } }
        static <T> T unbox(Box<? extends T> a, Box<? extends T> b) { return b.value; }
        """,
    )
    yield program(
        "infer-common-array",
        """
        int[][] numbers = {{1, 2}};
        System.out.println(find(numbers, 3));
        System.out.println(find(new String[][] {{"a"}}, new Integer[] {8}));
        """,
        """
        static <T> int find(T[] values, T key) {
            return values[0] == key ? 1 : 0;
        }
        """,
    )
    yield invalid(
        "infer-common-missing-member",
        "cant.resolve.location.args",
        family
        + """
        void test() { choose(new First(), new Base()).tag(); }
        """,
    )
    yield invalid(
        "infer-common-required-bound",
        "cant.apply.symbol",
        family
        + """
        static <T extends Tagged> T select(T a, T b) { return a; }
        void test() { select(new First(), new Base()); }
        """,
    )
    yield invalid(
        "infer-common-invariant",
        "cant.apply.symbol",
        family
        + """
        static <T> T checked(Class<T> type, T a, T b) { return a; }
        void test() { checked(First.class, new First(), new Second()); }
        """,
    )
    yield invalid(
        "infer-common-incompatible-argument",
        "prob.found.req",
        family
        + """
        void test() {
            var selected = choose(new First(), new Second());
            Named<Integer> named = selected;
        }
        """,
    )
    yield invalid(
        "infer-common-wildcard-write",
        "cant.apply.symbols",
        family
        + """
        void test(java.util.List<String> a, java.util.List<Integer> b) {
            choose(a, b).add("element");
        }
        """,
    )
    capture = """
        interface Entry { int size(); }
        interface Label { String text(); }
        static class Item implements Label, Entry {
            public String text() { return "tag"; }
            public int size() { return 41; }
        }
        static class Store<T extends Entry> {
            T item;
            T get() { return item; }
            void set(T value) { item = value; }
        }
    """
    yield program(
        "infer-common-captured-upper",
        """
        Store<Item> store = new Store<>();
        store.set(new Item());
        Store<? extends Label> labels = store;
        System.out.println(labels.get().text().length() + labels.get().size());
        """,
        capture,
    )
    yield invalid(
        "infer-common-captured-write",
        "cant.apply.symbol",
        capture
        + """
        void test(Store<? extends Label> labels) { labels.set(new Item()); }
        """,
    )
    yield program(
        "infer-common-nested-captured-upper",
        """
        Store<Item> store = new Store<>();
        store.set(new Item());
        Source<Item> source = new Source<>(store);
        Factory<?> factory = new Factory<>(source);
        System.out.println(factory.make().fetch().get().size());
        """,
        capture
        + """
        static class Factory<T> {
            Source<T> source;
            Factory(Source<T> source) { this.source = source; }
            Source<? extends T> make() { return source; }
        }
        static class Source<T> {
            Store<? extends T> store;
            Source(Store<? extends T> store) { this.store = store; }
            Store<? extends T> fetch() { return store; }
        }
        """,
    )
    yield program(
        "infer-common-diamond",
        """
        Counter<?> counter = new Counter<>();
        System.out.println(counter.isEmpty());
        """,
        """
        static class Counter<T extends Number & Comparable<Number>> {
            T current;
            boolean isEmpty() { return current == null; }
        }
        """,
    )
    yield program(
        "infer-common-unconstrained",
        """
        System.out.println(absent() == null);
        """,
        """
        static <T extends Number & Comparable<Number>> T absent() { return null; }
        """,
    )

    yield invalid(
        "infer-common-anonymous-enclosing",
        "enclosing.class.type.non.denotable",
        """
        interface Read {}
        interface Write {}
        static class Outer<T> { class View {} }
        static <T extends Read & Write> Outer<T> make() { return null; }
        void test() { make().new View() {}; }
        """,
    )


def projected_bounds():
    yield program(
        "infer-project-token",
        """
        System.out.println(name(String.class));
        """,
        """
        static <T> Class<? extends T> narrow(Class<T> type) { return type; }
        static <U> String name(Class<? extends U> type) {
            Class<? extends U> result = narrow(type);
            return result.getName();
        }
        """,
    )
    yield invalid(
        "infer-project-token-write",
        "cant.apply.symbols",
        """
        static <U> void put(java.util.List<? extends U> values, U value) {
            values.add(value);
        }
        """,
    )
    yield program(
        "infer-project-super-overload",
        """
        System.out.println(run(new Owner<String>(), new Derived<Object>()));
        """,
        """
        static class Base<T> {}
        static class Derived<T> extends Base<T> {}
        static class Owner<T> {
            int size(Base<? super T> values) { return 1; }
            int size(Derived<? super T> values) { return 2; }
        }
        static <X> int run(Owner<? extends X> owner, Derived<X> values) {
            return owner.size(values);
        }
        """,
    )
    yield program(
        "infer-project-intersection",
        """
        show(new Box<String>(), new Box<AutoCloseable>());
        """,
        """
        static class Box<T> {
            T item;
            T get() { return item; }
        }
        static <X> Box<X> meet(Box<? super X> a, Box<? super X> b) {
            return new Box<>();
        }
        static <C extends AutoCloseable> void register(Box<? super C> output) {}
        static <T> void show(Box<T> first, Box<AutoCloseable> second) {
            T value = meet(first, second).get();
            register(first);
            System.out.println(value == null);
        }
        """,
    )
    yield invalid(
        "infer-project-incompatible",
        "cant.apply.symbol",
        """
        static <T> void pair(java.util.List<? super T> a, java.util.List<? super T> b) {}
        static void test(java.util.List<String> a, java.util.List<Integer> b) {
            pair(a, b);
        }
        """,
    )
    yield program(
        "infer-project-recursive",
        """
        Node<?> head = root();
        Node<?> next = chain();
        System.out.println(head == next);
        System.out.println(new Queue<>().empty());
        """,
        """
        static class Node<T> { T item; }
        static <T extends Node<T>> T root() { return null; }
        static <A extends Node<B>, B extends Node<C>, C extends Node<A>> A chain() {
            return null;
        }
        static class Queue<E extends Node<? extends Queue<E>>> {
            E current;
            boolean empty() { return current == null; }
        }
        """,
    )
    yield invalid(
        "infer-project-recursive-write",
        "cant.apply.symbol",
        """
        static class Node<T> { void put(T value) {} }
        static <T extends Node<T>> T root() { return null; }
        void test() { root().put("unrelated"); }
        """,
    )
    yield invalid(
        "infer-project-recursive-invariant",
        "prob.found.req",
        """
        static class Node<T> {}
        static <T extends Node<T>> T root() { return null; }
        Node<String> value = root();
        """,
    )
    yield program(
        "infer-project-raw-return",
        """
        Class raw = String.class;
        java.util.List<String> values = values(raw);
        System.out.println(values.size());
        print(other(raw));
        String key = lookup(raw, "abc");
        System.out.println(key.length());
        """,
        """
        static java.util.List<Integer> values(Class<String> token) {
            return java.util.List.of(1);
        }
        static <T> java.util.List<Integer> other(Class<T> token) {
            return java.util.List.of(2, 3);
        }
        static <T> T lookup(Class<T> token, T key) { return key; }
        static void print(java.util.List<String> values) {
            System.out.println(values.size());
        }
        """,
    )
    yield invalid(
        "infer-project-raw-target",
        "prob.found.req",
        """
        static <T> T get(Class<T> token) { return null; }
        String getString(Class raw) { return get(raw); }
        """,
    )
    yield invalid(
        "infer-project-raw-wildcard",
        "prob.found.req",
        """
        static java.util.List<Integer> values(Class<?> token) { return null; }
        java.util.List<String> test(Class raw) { return values(raw); }
        """,
    )
    inherited = """
        interface Typed<T> { java.util.List<T> entries(); }
        interface Raw { java.util.List entries(); }
        interface Left<T> extends Raw, Typed<T> {}
        interface Right<T> extends Typed<T>, Raw {}
        static class Names implements Left<String>, Right<String> {
            public java.util.List<String> entries() { return java.util.List.of("spring"); }
        }
    """
    yield program(
        "infer-project-inherited",
        """
        Names names = new Names();
        Left<String> a = names;
        Right<String> b = names;
        System.out.println(a.entries().get(0).length() + b.entries().get(0).length());
        """,
        inherited,
    )
    yield invalid(
        "infer-project-inherited-invariant",
        "prob.found.req",
        inherited
        + """
        java.util.List<Integer> test(Left<String> names) { return names.entries(); }
        """,
    )
    yield program(
        "infer-project-covariant",
        """
        Cell<Integer> count = new Cell<>(5);
        Cell<Long> timestamp = new Cell<>(10L);
        var value = choose(count, timestamp);
        System.out.println(value.get().longValue());
        System.out.println(read(choose(count, timestamp)));
        """,
        """
        static class Cell<T> {
            T value;
            Cell(T value) { this.value = value; }
            T get() { return value; }
        }
        static <T> T choose(T first, T second) { return second; }
        static <N extends Number & Comparable<? extends Number>> int read(Cell<N> cell) {
            return cell.get().intValue();
        }
        """,
    )
    yield invalid(
        "infer-project-covariant-invariant",
        "prob.found.req",
        """
        static <T> T choose(T first, T second) { return second; }
        java.util.List<Number> test(java.util.List<Long> a, java.util.List<Integer> b) {
            return choose(a, b);
        }
        """,
    )
    yield invalid(
        "infer-project-receiver-fixed",
        "cant.apply.symbol",
        """
        static class Box<T> {}
        static class Sink<T> { <U> void push(T value, U key) {} }
        <V> void test(Sink<Box<V>> sink) { sink.push(new Box<Long>(), 1); }
        """,
    )
    yield program(
        "infer-project-iterator-overload",
        """
        Item a = new Item();
        System.out.println(total(java.util.List.of(a, a)));
        System.out.println(total(new Batch()));
        """,
        """
        interface First { int count(); }
        interface Second { int value(); }
        static class Item implements First, Second {
            public int count() { return 5; }
            public int value() { return 11; }
        }
        static class Batch extends java.util.ArrayList<String> implements First {
            public int count() { return 37; }
        }
        static <T extends First & Second> int total(Iterable<T> values) {
            int n = 0;
            for (Second item : values) n += item.value();
            return n;
        }
        static <T extends First & Iterable<String>> int total(T batch) {
            return batch.count();
        }
        """,
    )
    yield program(
        "infer-project-overload-fallback",
        """
        java.util.List<String> a = java.util.List.of("text");
        java.util.List<Long> b = java.util.List.of(3L);
        System.out.println(compatible(a, b));
        System.out.println(compatible(a, a));
        """,
        """
        static <T, C extends java.util.List<T>> boolean compatible(
            java.util.List<? super T> values, C other) { return true; }
        static boolean compatible(Object a, Object b) { return false; }
        """,
    )
    fields = """
        static class Parent { int value = 4; }
        static class Base extends Parent { int more = 3; }
        interface Info { int index(); }
        interface Tag { int tag(); }
        static class Item extends Base implements Info, Tag {
            public int index() { return 6; }
            public int tag() { return 11; }
        }
        static class Pair<A extends Base & Info, B extends A> {
            A first;
            B second;
        }
    """
    yield program(
        "infer-project-dependent-field",
        """
        Pair<Item, Item> p = new Pair<>();
        p.first = new Item();
        p.second = new Item();
        Pair<?, ?> pair = p;
        Pair<? extends Parent, ? extends Tag> typed = p;
        System.out.println(pair.second.more + pair.second.index());
        System.out.println(typed.second.more + typed.second.index() + typed.second.tag());
        """,
        fields,
    )
    yield invalid(
        "infer-project-field-invalid-bound",
        "not.within.bounds",
        fields
        + """
        Pair<? extends Parent, ? extends Item> invalid;
        """,
    )
    yield invalid(
        "infer-project-field-unsafe-write",
        "prob.found.req",
        """
        static class Node<T extends Node<?, ?>, U extends T> {
            U value;
            Node<T, U> next;
        }
        static class Leaf extends Node<Leaf, Leaf> {}
        void test(Node<?, ?> node) { node.value.next = new Node<Leaf, Leaf>(); }
        """,
    )
    yield program(
        "infer-project-overloaded-diamond",
        """
        Box<?> box = new Box<>(42, "tag");
        System.out.println(box.value);
        """,
        """
        static class Box<T> {
            T value;
            Box(T value) { this.value = value; }
            <U> Box(T value, U ignored) { this.value = value; }
        }
        """,
    )


def dependent_lambda_cases():
    chain = """
        interface Stream<E, S extends Stream<E, S>> {}
        static class Chars implements Stream<String, Chars> {
            Counts lengths() { return new Counts(); }
        }
        static class Counts implements Stream<Integer, Counts> {
            int[] finish() { return new int[] { 42 }; }
        }
        static <A, B, S extends Stream<A, S>, T extends Stream<B, T>, R>
        R chain(S input, java.util.function.Function<S, T> map, java.util.function.Function<T, R> end) {
            return end.apply(map.apply(input));
        }
        """
    yield program(
        "infer-lambda-chain-stream",
        """
        var lengths = chain(new Chars(), s -> s.lengths(), s -> s.finish());
        System.out.println(lengths[0]);
        """,
        chain,
    )
    yield invalid(
        "infer-lambda-chain-stream-input",
        "cant.resolve.location.args",
        chain
        + "Object result = chain(new Chars(), s -> s.lengths(), s -> s.lengths());",
    )
    supplier = """
        static <T> T run(java.util.function.Function<String, java.util.function.Supplier<T>> f) {
            return f.apply("now").get();
        }
        static <T> java.util.function.Supplier<T> inner(
                java.util.function.Function<T, java.util.function.Supplier<T>> f) {
            return f.apply(null);
        }
        """
    yield program(
        "infer-lambda-chain-supplier",
        """
        java.util.function.Supplier<String> source = () -> "ok";
        var word = run((String name) -> {
            if (name.isEmpty()) return source;
            return inner(value -> { return source; });
        });
        System.out.println(word.length());
        """,
        supplier,
    )
    yield invalid(
        "infer-lambda-chain-supplier-explicit",
        "cant.apply.symbol",
        supplier
        + """
        java.util.function.Supplier<String> source = () -> "ok";
        Object wrong = inner((Object value) -> source);
        """,
    )
    yield invalid(
        "infer-lambda-chain-supplier-mismatch",
        "prob.found.req",
        supplier
        + """
        java.util.function.Supplier<String> source = () -> "ok";
        Integer wrong = run(name -> source);
        """,
    )
    yield program(
        "infer-lambda-chain-diamond",
        """
        java.util.Map<String, java.util.List<String>> index = new java.util.HashMap<>();
        index.computeIfAbsent("key", key -> new java.util.ArrayList<>()).add("ok");
        System.out.println(index.get("key").get(0).length());
        """,
    )
    yield invalid(
        "infer-lambda-chain-diamond-mismatch",
        "cant.apply.symbol",
        """
        void store(java.util.Map<String, java.util.List<String>> index) {
            index.computeIfAbsent("key", key -> new java.util.ArrayList<Integer>());
        }
        """,
    )


def functional_result_cases():
    run = """
        interface Step<R, A> { R run(A input); }
        static <R, A> R run(Step<R, A> step, A input) { return step.run(input); }
        """
    yield program(
        "infer-result-primitive",
        """
        int offset = args.length + 1;
        int answer = run((Integer n) -> n + offset, 41);
        long wide = run((Integer n) -> { return n; }, answer);
        double fraction = run((Integer n) -> { return n / 2.0; }, 5);
        boolean positive = run((Integer n) -> n > 0, answer);
        System.out.println(wide + fraction);
        System.out.println(positive);
        """,
        run,
    )
    yield program(
        "infer-result-block",
        """
        var text = run((Integer n) -> {
            if (n < 0) return null;
            if (n == 0) return "zero";
            return "positive";
        }, args.length);
        System.out.println(text.length());
        System.out.println(run(String::length, "abc").intValue());
        """,
        run,
    )
    box = """
        interface Transform<A, R> { R apply(A value); }
        static class Box<T> {
            final T value;
            Box(T value) { this.value = value; }
            T get() { return value; }
            <R> Box<R> map(Transform<T, R> f) { return new Box<>(f.apply(value)); }
        }
        """
    yield program(
        "infer-result-projected-reference",
        """
        Box<? extends Box<? extends Number>> b = new Box<>(new Box<>(42));
        Number fromRef = b.map(Box::get).get();
        Number fromLambda = b.map(item -> item.get()).get();
        System.out.println(fromRef.intValue() + fromLambda.intValue());
        """,
        box,
    )
    yield invalid(
        "infer-result-projected-narrow",
        "prob.found.req",
        box
        + """
        Integer wrong(Box<? extends Box<? extends Number>> b) {
            return b.map(Box::get).get();
        }
        """,
    )
    yield invalid(
        "infer-result-explicit-object",
        "prob.found.req",
        run + "int x = Bad.<Object, Integer>run((Integer n) -> n, 4);",
    )
    yield invalid(
        "infer-result-primitive-narrow",
        "prob.found.req",
        run + "int x = run((Integer n) -> { return n.longValue(); }, 4);",
    )
    yield program(
        "infer-result-concrete-object",
        """
        java.util.List<Object> values = list(() -> "ok");
        System.out.println(values.get(0));
        System.out.println(get(() -> 42));
        """,
        """
        static <T> java.util.List<T> list(java.util.function.Supplier<T> f) {
            return java.util.List.of(f.get());
        }
        static Object get(java.util.function.Supplier<Object> f) { return f.get(); }
        """,
    )
    inherited = """
        interface Typed { Iterable apply(java.util.List<String> list); }
        interface Raw { Iterable<String> apply(java.util.List list); }
        interface First extends Typed, Raw {}
        interface Second extends Raw, Typed {}
        """
    yield program(
        "infer-result-raw-subsignature",
        """
        First first = (java.util.List items) -> java.util.List.of("first");
        Second second = (java.util.List items) -> java.util.List.of("second");
        System.out.println(((Raw) first).apply(null).iterator().next().length());
        System.out.println(((Raw) second).apply(null).iterator().next().length());
        """,
        inherited,
    )
    yield invalid(
        "infer-result-raw-subsignature-input",
        "prob.found.req",
        inherited + "First wrong = (java.util.List<String> xs) -> xs;",
    )
    yield invalid(
        "infer-result-raw-subsignature-output",
        "prob.found.req",
        inherited
        + "First wrong = (java.util.List xs) -> new java.util.ArrayList<Integer>();",
    )


def supplier_exception_cases():
    yield program(
        "infer-supplier-concrete",
        """
        java.util.function.Supplier<Exception> direct = () -> missing();
        java.util.function.Supplier<? extends Exception> wildcard = () -> (missing());
        System.out.println(direct.get() == wildcard.get());
        """,
        "static <T extends Throwable> T missing() { return null; }",
    )
    yield program(
        "infer-supplier-unchecked",
        """
        System.out.println(java.util.Optional.of("ok").orElseThrow(() -> null));
        System.out.println(java.util.OptionalInt.of(9).orElseThrow(() -> { throw new Error(); }));
        try {
            java.util.Optional.empty().orElseThrow(() -> new IllegalStateException("absent"));
        } catch (IllegalStateException ex) {
            System.out.println(ex.getMessage());
        }
        try {
            java.util.OptionalDouble.empty().orElseThrow(AssertionError::new);
        } catch (AssertionError ex) {
            System.out.println("caught");
        }
        """,
    )
    yield program(
        "infer-supplier-checked",
        """
        try {
            read(java.util.Optional.empty());
        } catch (java.io.FileNotFoundException ex) {
            System.out.println(ex.getMessage());
        }
        try {
            java.util.OptionalLong.empty().orElseThrow(java.io.IOException::new);
        } catch (java.io.IOException ex) {
            System.out.println("missing");
        }
        """,
        """
        static String read(java.util.Optional<String> value) throws java.io.FileNotFoundException {
            return value.orElseThrow(() -> new java.io.FileNotFoundException("file"));
        }
        """,
    )
    yield program(
        "infer-supplier-checked-join",
        """
        try {
            java.util.Optional.empty().orElseThrow(() -> {
                if (args.length == 0) return new java.io.EOFException("eof");
                return new java.io.FileNotFoundException("file");
            });
        } catch (java.io.IOException ex) {
            System.out.println(ex.getMessage());
        }
        """,
    )
    yield program(
        "infer-supplier-user-method",
        """
        try {
            fail(() -> new java.io.IOException("failure"));
        } catch (java.io.IOException ex) {
            System.out.println(ex.getMessage());
        }
        if (args.length > 0) fail(() -> null);
        """,
        """
        static <E extends Exception> void fail(java.util.function.Supplier<E> supplier) throws E {
            throw supplier.get();
        }
        """,
    )
    for name, invocation in [
        ("lambda", "orElseThrow(() -> new java.io.IOException())"),
        ("reference", "orElseThrow(java.io.IOException::new)"),
        ("explicit", "<Exception>orElseThrow(RuntimeException::new)"),
        (
            "checked-body",
            "orElseThrow(() -> { throw new java.io.IOException(); })",
        ),
        (
            "mixed",
            "orElseThrow(() -> flag ? new Error() : new IllegalStateException())",
        ),
    ]:
        yield invalid(
            "infer-supplier-unhandled-" + name,
            "unreported.exception.need.to.catch.or.throw",
            f"void test(boolean flag) {{ java.util.Optional.empty().{invocation}; }}",
        )
    yield invalid(
        "infer-supplier-nonthrowing-default",
        "prob.found.req",
        """
        static <E extends Throwable> E make(java.util.function.Supplier<? extends E> factory) {
            return factory.get();
        }
        void test() {
            var failure = make(() -> null);
            RuntimeException narrowed = failure;
        }
        """,
    )
