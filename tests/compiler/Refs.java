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
