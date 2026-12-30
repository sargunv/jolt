import java.util.function.*;
class Refs {
    static class Entry {}
    static Supplier<Entry> Entry = Entry::new;
    @java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE)
    @interface Mark {}
    Supplier<java.util.ArrayList<String>> list = java.util.ArrayList<@Mark String>::new;
    static class Text extends java.util.ArrayList<String> {}
    interface ArrayMaker { Object make(int count); }
    interface Strings { String[] make(int count); }
    static int create(ArrayMaker maker) { return -1; }
    static int create(Strings maker) { return maker.make(5).length; }
    static int create(Supplier<String[]> maker) { return maker.get().length; }
    interface Len { int length(String s); }
    interface Build { Refs make(); }
    static int twice(int value) { return value * 2; }
    static <T> T sample(Class<T> type) { return type.cast("sample"); }
    static <T> T identity(T value) { return value; }
    static <T> java.util.List<java.util.List<? super T>> collect(
            java.util.stream.Stream<? extends java.util.List<? super T>> values) {
        return values.map(Refs::identity).collect(java.util.stream.Collectors.toList());
    }
    static int apply(IntUnaryOperator op, int arg) { return op.applyAsInt(arg); }
    int read() { return 7; }
    IntSupplier supply() { return this::read; }
    static int compute(String value) {
        java.util.Map<Class<? extends CharSequence>, java.util.List<CharSequence>> groups =
            java.util.stream.Stream.<CharSequence>of(value)
                .collect(java.util.stream.Collectors.groupingBy(CharSequence::getClass));
        assert groups.get(String.class).getFirst() == value;
        java.util.Map<Class<? extends CharSequence>, CharSequence> samples = new java.util.HashMap<>();
        assert samples.computeIfAbsent(String.class, Refs::sample).equals("sample");
        assert Refs.<String>collect(java.util.stream.Stream.of(java.util.List.of(value))).getFirst().getFirst().equals(value);
        assert java.util.stream.Stream.of((Object) value).map(String.class::cast)
            .mapToInt(String::length).sum() == value.length();
        Supplier<Entry> supplier = Refs.Entry;
        assert supplier.get().getClass() == Refs.Entry.get().getClass();
        Supplier<Entry> bound = Refs.Entry::get;
        assert bound.get().getClass() == Refs.Entry.class;
        {
            int Refs = 1;
            Supplier<Refs.Entry> entry = Refs.Entry::new;
            assert entry.get().getClass() == Entry.get().getClass();
        }
        BiFunction<Text, Integer, String> get = java.util.List::get;
        Text text = new Text();
        text.add(value);
        assert get.apply(text, 0) == value;
        String[] values = {value};
        assert create(String[]::new) == 5;
        assert create(values::clone) == 1;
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
        Result(Integer n) { value = offset + n; }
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

class Compound {
    interface Label { String text(); }
    interface Marker {}
    static class First extends RuntimeException implements Marker, Label {
        public String text() { return "first"; }
    }
    static class Second extends RuntimeException implements Marker, Label {
        public String text() { return "second"; }
    }
    static <T> String show(Function<T, String> label, T item) {
        return label.apply(item);
    }
    static String read(boolean first) {
        try {
            if (first) throw new First();
            throw new Second();
        } catch (First | Second e) {
            Supplier<String> bound = ((Marker & Label) e)::text;
            return show(Label::text, e) + e.text() + bound.get();
        }
    }
}

interface DefaultText {
    default String text() { return "default"; }
}
class Provided<T> {
    T value;
    T get() { return value; }
}
class Inherited<T> extends Provided<T> {}
class Overridden extends Inherited<String> implements DefaultText {
    Overridden() { value = "parent"; }
    @Override String get() {
        assert super.get().equals("parent");
        return "override";
    }
    @Override public String text() { return "override"; }
    Supplier<String> original() { return DefaultText.super::text; }
    class Calls {
        final Supplier<String> inherited;
        Calls() {
            Supplier<String> first = Overridden.super::get;
            super();
            inherited = first;
        }
        String read() { return inherited.get() + Overridden.super.get() + get(); }
    }
}

class Counters {
    int n = 3;
    long wide = 5;
    static int shared = 7;
}
class InheritedCounters extends Counters {}
class CounterOwner extends InheritedCounters {
    int n = -1;
    IntSupplier sum = () -> super.n + super.shared;
    class Worker {
        long update() {
            assert sum.getAsInt() == 10;
            CounterOwner.super.wide <<= 2L;
            CounterOwner.super.n += CounterOwner.super.shared++;
            return CounterOwner.super.wide + CounterOwner.super.n + n;
        }
    }
}
