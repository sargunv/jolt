"""Generic signatures, type argument inference and JVM erasure."""

from cases import Case, invalid, program


def generic_cases():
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
