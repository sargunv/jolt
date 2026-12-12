"""Generic signatures, type argument inference and JVM erasure."""

from cases import Case, invalid, program


def generic_cases():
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
