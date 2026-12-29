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
