import java.util.function.*;
class Closures {
    int n;
    static int f(int start) {
        int value = start + 2;
        IntSupplier s = () -> {
            IntSupplier t = () -> value * 2;
            return t.getAsInt();
        };
        IntUnaryOperator u = x -> x + start;
        return u.applyAsInt(s.getAsInt());
    }
    Runnable read() {
        return () -> {
            System.out.println(n);
        };
    }
    static IntSupplier test(int x) {
        return () -> {
            class L { int read() { return x; } }
            return new L().read();
        };
    }
}

class Early {
    int base = 35;
    class Inner {
        Inner(long n) {
            this(() -> {
                Runnable nested = () -> System.out.println(n + base);
                nested.run();
            });
        }
        Inner(Runnable action) { action.run(); }
    }
    class Parent {
        int get() { return base; }
    }
    static class Child extends Parent {
        Child(Early enclosing) {
            enclosing.super();
        }
    }
}

class Functions {
    interface Transform<T> { T apply(T value); }
    interface Words extends Transform<String> {}
    interface Trim { String apply(String value); }
    interface Combined extends Words, Trim {}
    interface Marker {}
    interface ReadList<T> { int size(T list); }
    interface Texts<S extends CharSequence> extends ReadList<java.util.List<S>> {}
    interface Count<T> { int count(T value); }
    interface Get<T extends CharSequence & Comparable<T>> { T get(); }
    interface Lists<T> extends ReadList<java.util.List<T>> {}
    static <T extends Object & Marker & Trim> String trim(T transform) {
        return transform.apply(" ok ");
    }
    interface Read { Object get() throws Exception; }
    interface Value { Integer get(); }
    interface Source extends Read, Value {}

    static void check() {
        Texts<?> size = values -> values.get(0).length();
        Lists<? super String> lists = (java.util.List<CharSequence> values) -> values.getFirst().length();
        Get<? extends String> get = () -> "abc";
        assert lists.size(java.util.List.of("abc")) == get.get().length();
        Count<? super Integer> wide = (Number n) -> n.intValue();
        Object narrow = (Count<? extends Number> & Marker) (Integer n) -> n * 2;
        assert wide.count(42) == 42 && narrow instanceof Marker;
        assert trim(String::trim).equals("ok");
        Combined trim = String::trim;
        Words words = trim;
        Trim exact = trim;
        assert words.apply(" left").equals(exact.apply("left "));
        Object marked = (Marker & Words & Trim) String::trim;
        assert marked instanceof Marker;
        assert ((Words) marked).apply(" both ").equals(((Trim) marked).apply("both"));
        Source source = () -> 42;
        Value read = source;
        assert source.get().equals(read.get());
    }
}

class Persisted {
    interface Op extends java.io.Serializable, IntUnaryOperator {}
    static int twice(int n) { return n * 2; }

    static void check(int offset) {
        Op plus = n -> offset + n;
        Op times = Persisted::twice;
        try {
            var buffer = new java.io.ByteArrayOutputStream();
            try (var out = new java.io.ObjectOutputStream(buffer)) {
                out.writeObject(plus);
                out.writeObject(times);
            }
            try (var in = new java.io.ObjectInputStream(new java.io.ByteArrayInputStream(buffer.toByteArray()))) {
                Op first = (Op) in.readObject();
                Op second = (Op) in.readObject();
                assert first.applyAsInt(2) == offset + 2;
                assert second.applyAsInt(21) == 42;
            }
        } catch (java.io.IOException | ClassNotFoundException failure) {
            throw new AssertionError(failure);
        }
    }
}
