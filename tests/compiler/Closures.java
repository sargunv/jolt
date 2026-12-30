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
    static <T extends Object & Marker & Trim> String trim(T transform) {
        return transform.apply(" ok ");
    }
    interface Read { Object get() throws Exception; }
    interface Value { Integer get(); }
    interface Source extends Read, Value {}

    static void check() {
        Texts<?> size = values -> values.get(0).length();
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
