import java.util.function.*;
class Refs {
    interface Len { int length(String s); }
    interface Build { Refs make(); }
    static int twice(int value) { return value * 2; }
    static int apply(IntUnaryOperator op, int arg) { return op.applyAsInt(arg); }
    int read() { return 7; }
    IntSupplier supply() { return this::read; }
    static int compute(String value) {
        Len len = String::length;
        IntSupplier size = value::length;
        Build build = Refs::new;
        return apply(Refs::twice, size.getAsInt()) + apply(x -> x + 1, len.length(value)) + build.make().supply().getAsInt();
    }
}

class Adapter extends Refs {
    int offset = 35;
    class Result {
        final int value;
        Result(int n) { value = offset + n; }
    }
    IntFunction<Result> create = Result::new;
    static long first(long... args) { return args[0]; }
    @Override int read() { return -1; }
    int test() {
        IntSupplier base = super::read;
        Function<Short, int[][]> rows = int[][]::new;
        IntFunction<Long> widen = Adapter::first;
        int[][] a = rows.apply((short) 2);
        a[0] = new int[] {base.getAsInt()};
        Supplier<int[][]> copy = a::clone;
        int[][] b = copy.get();
        assert a != b && a[0] == b[0];
        a = null;
        try {
            Supplier<int[][]> bad = a::clone;
            throw new AssertionError();
        } catch (NullPointerException expected) {
            return create.apply(widen.apply(b[0][0]).intValue()).value;
        }
    }
}
