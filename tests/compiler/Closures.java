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
