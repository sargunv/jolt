"""Target-typed method and constructor references (JLS §15.13)."""

from cases import Case, invalid, program


def method_reference_cases():
    yield program(
        "reference-collector",
        """
        Accumulator<Object, ?, String> plain = new Accumulator<>(
            StringBuilder::new, StringBuilder::append, StringBuilder::append, StringBuilder::toString);
        Accumulator<String, ?, String> csv = new Accumulator<>(
            () -> new java.util.StringJoiner(","), (a, t) -> a.add(t),
            java.util.StringJoiner::merge, java.util.StringJoiner::toString);
        System.out.println(plain.reduce(1, true));
        System.out.println(csv.reduce("a", "b"));
        """,
        """
        static class Accumulator<T, A, R> {
            java.util.function.Supplier<A> supplier;
            java.util.function.BiConsumer<A,T> append;
            java.util.function.BinaryOperator<A> merge;
            java.util.function.Function<A,R> finish;
            Accumulator(java.util.function.Supplier<A> supplier, java.util.function.BiConsumer<A,T> append,
                        java.util.function.BinaryOperator<A> merge, java.util.function.Function<A,R> finish) {
                this.supplier = supplier;
                this.append = append;
                this.merge = merge;
                this.finish = finish;
            }
            R reduce(T first, T second) {
                A left = supplier.get();
                A right = supplier.get();
                append.accept(left, first);
                append.accept(right, second);
                return finish.apply(merge.apply(left, right));
            }
        }
        """,
    )
    yield program(
        "reference-flat-map",
        """
        java.util.List<String[]> words = java.util.List.of(new String[]{"one"}, new String[]{"two"});
        words.stream().flatMap(java.util.stream.Stream::of)
            .filter(word -> word.startsWith("o")).forEach(System.out::println);
        words.stream().flatMap(row -> java.util.Arrays.stream(row))
            .filter(word -> word.startsWith("t")).forEach(System.out::println);
        """,
    )
    yield program(
        "reference-common-bound",
        """
        Object array = copy(new Object[0], n -> java.lang.reflect.Array.newInstance(int.class, n));
        System.out.println(array.getClass().getComponentType());
        """,
        """
        static <T> T copy(T src, java.util.function.Function<Integer,T> allocator) {
            return allocator.apply(2);
        }
        """,
    )
    yield program(
        "reference-arrays",
        """
        java.util.function.IntFunction<int[]> numbers = int[]::new;
        java.util.function.Function<Short,String[][]> rows = String[][]::new;
        java.util.function.IntConsumer ignored = byte[]::new;
        java.util.function.IntFunction<java.util.List<?>[]> lists = java.util.List<?>[]::new;
        System.out.println(numbers.apply(3).length);
        System.out.println(rows.apply((short) 2)[0] == null);
        System.out.println(lists.apply(3).length);
        try { ignored.accept(-1); }
        catch (NegativeArraySizeException e) { System.out.println("negative"); }
        String[] names = java.util.List.of("zero", "one").toArray(String[]::new);
        System.out.println(names[1]);
        """,
    )
    yield program(
        "reference-clone",
        """
        String[] data = {"ok"};
        java.util.function.Supplier<String[]> bound = data::clone;
        java.util.function.Function<String[], String[]> unbound = String[]::clone;
        System.out.println(bound.get() != data);
        System.out.println(unbound.apply(data)[0]);
        data = null;
        try { java.util.function.Supplier<String[]> bad = data::clone; }
        catch (NullPointerException expected) { System.out.println(bound.get()[0]); }
        """,
    )
    yield program(
        "reference-explicit",
        """
        java.util.function.Function<String, String> identity = Main::<String>id;
        java.util.function.Function<String, Box<String>> box = Box<String>::<String>new;
        java.util.function.Function<Box<String>, String> read = Box<String>::get;
        java.util.function.Function<Box<String>, String> inferred = Box::get;
        java.util.function.Function<String, String> bind = box.apply("bound")::<String>use;
        java.util.function.Supplier<java.util.List<String>> empty = java.util.Collections::<String>emptyList;
        java.util.function.Supplier<java.util.List<String>> make = java.util.ArrayList<String>::new;
        System.out.println(empty.get().size() + make.get().size());
        System.out.println(read.apply(box.apply(identity.apply("ok"))));
        System.out.println(inferred.apply(box.apply("inferred")));
        System.out.println(bind.apply("value"));
        """,
        """
        static <T> T id(T t) { return t; }
        static class Box<T> {
            final T value;
            <U extends T> Box(U value) { this.value = value; }
            T get() { return value; }
            <U> U use(U other) { System.out.println(value); return other; }
        }
        """,
    )
    yield program(
        "reference-varargs",
        """
        Main owner = new Main();
        java.util.function.BiFunction<String,String,String> first = owner::<String>first;
        System.out.println(first.apply("one", "two"));
        java.util.function.Function<String,String> read = new Box<String>("value")::read;
        System.out.println(read.apply("ignored"));
        """,
        """
        <T> T first(T... values) {
            System.out.println(values.getClass().getComponentType().getName());
            return values[0];
        }
        static class Box<T> {
            T value;
            Box(T t) { value = t; }
            T read(Object... args) { return value; }
        }
        """,
    )
    yield Case(
        "reference-super",
        {
            "Main.java": """
                import java.util.function.*;
                interface Greeting { default String greet() { return "hi"; } }
                class Parent<T> {
                    T value;
                    T get() { return value; }
                }
                public class Main extends Parent<String> implements Greeting {
                    public String greet() { return "overridden"; }
                    String get() { return "overridden"; }
                    void run() {
                        Supplier<String> greeting = Greeting.super::greet;
                        Supplier<String> parent = super::get;
                        value = "base";
                        System.out.println(greeting.get());
                        System.out.println(parent.get());
                    }
                    public static void main(String[] args) { new Main().run(); }
                }
            """,
        },
    )
    yield program(
        "reference-enclosing",
        """
        Main m = new Main();
        System.out.println(m.outer().get().get().get());
        """,
        """
        private int value = 42;
        class Inner { int get() { return value; } }
        java.util.function.Supplier<java.util.function.Supplier<Inner>> outer() {
            return () -> Inner::new;
        }
        """,
    )
    for name, reason, source in [
        (
            "array-arity",
            "prob.found.req",
            "java.util.function.Supplier<int[]> a = int[]::new;",
        ),
        (
            "array-size",
            "prob.found.req",
            "java.util.function.LongFunction<int[]> a = int[]::new;",
        ),
        (
            "array-result",
            "prob.found.req",
            "java.util.function.IntFunction<String[]> a = int[]::new;",
        ),
        (
            "generic-array",
            "generic.array.creation",
            "java.util.function.IntFunction<java.util.List<String>[]> a = java.util.List<String>[]::new;",
        ),
        (
            "clone-result",
            "prob.found.req",
            "java.util.function.Function<int[],long[]> a = int[]::clone;",
        ),
        (
            "static",
            "invalid.mref",
            "static class Box<T> { static void run() {} } Runnable a = Box<String>::run;",
        ),
        (
            "explicit-arity",
            "prob.found.req",
            "static <T> T id(T t) { return t; } java.util.function.Function<String,String> f = Bad::<String,Integer>id;",
        ),
        (
            "explicit-argument",
            "prob.found.req",
            "static <T> T id(T t) { return t; } java.util.function.Function<String,Object> f = Bad::<Integer>id;",
        ),
        (
            "explicit-bound",
            "prob.found.req",
            "static <T extends Number> T f() { return null; } java.util.function.Supplier<String> s = Bad::<String>f;",
        ),
        (
            "raw-constructor",
            "invalid.mref",
            "static class Box<T> {} java.util.function.Supplier<Box<String>> s = Box::<String>new;",
        ),
        (
            "wildcard-constructor",
            "type.found.req",
            "static class Box<T> {} java.util.function.Supplier<Box<?>> s = Box<?>::new;",
        ),
        (
            "constructor-type",
            "prob.found.req",
            "static class Box<T> { Box(T t) {} } java.util.function.Function<Integer,Box<Integer>> f = Box<String>::new;",
        ),
        (
            "abstract-super",
            "abstract.cant.be.accessed.directly",
            "abstract class A { abstract void run(); } abstract class B extends A { Runnable r = super::run; }",
        ),
    ]:
        yield invalid("reference-bad-" + name, reason, source)
    yield program(
        "reference-array-object",
        """
        java.util.function.Function<int[], Class<? extends int[]>> type = int[]::getClass;
        int[] data = {1};
        java.util.function.BiPredicate<int[],Object> equal = int[]::equals;
        java.util.function.Supplier<Class<? extends int[]>> bound = data::getClass;
        System.out.println(type.apply(data).getName());
        System.out.println(bound.get() == int[].class);
        System.out.println(equal.test(data, data));
        """,
    )
    yield program(
        "reference-result-inference",
        """
        java.util.List<String> words = java.util.List.of("ok");
        System.out.println(first(words::stream));
        var number = read(Main::numbers);
        System.out.println(number.intValue());
        choose(words.stream().toArray(String[]::new));
        """,
        """
        static <T> T first(java.util.function.Supplier<java.util.stream.Stream<T>> stream) {
            return stream.get().findFirst().get();
        }
        interface Source<T> { java.util.Map<?,T> read(); }
        static <T> T read(Source<T> source) { return source.read().get("x"); }
        static <T> java.util.Map<?, Integer> numbers() {
            return java.util.Map.of("x",42);
        }
        static void choose(String[] values) { System.out.println(values[0]); }
        static void choose(Integer[] values) { System.out.println("wrong"); }
        """,
    )
    yield program(
        "reference-type-variable",
        """
        System.out.println(compare(3, 5));
        System.out.println(compare("c", "b"));
        """,
        """
        static <T extends Comparable<? super T>> int compare(T a, T b) {
            java.util.Comparator<T> c = T::compareTo;
            return c.compare(a, b);
        }
        """,
    )
    yield program(
        "reference-generic-sam",
        """
        Identity id = Main::id;
        Sink sink = Main::print;
        sink.accept(id.apply(42));
        System.out.println(id.apply("ok"));
        """,
        """
        interface Identity { <X> X apply(X x); }
        interface Sink { <T extends Number> void accept(T t); }
        static <T> T id(T value) { return value; }
        static void print(Number value) { System.out.println(value); }
        """,
    )
    yield invalid(
        "reference-bad-generic-sam",
        "prob.found.req",
        """
        interface Sink { <X> void accept(X x); }
        static <T extends Number> void print(T value) {}
        Sink sink = Bad::print;
        """,
    )
    yield invalid(
        "reference-bad-private-bound",
        "report.access",
        """
        private String value() { return "bad"; }
        static <T extends Bad> java.util.function.Function<T,String> f() {
            return T::value;
        }
        """,
    )
