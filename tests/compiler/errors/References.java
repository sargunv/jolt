import java.util.List;
import java.util.function.*;

class References {
    Supplier<int[]> missing = int[]::new;
    LongFunction<int[]> size = int[]::new;
    IntFunction<String[]> wrong = int[]::new;
    IntFunction<List<String>[]> generic = List<String>[]::new;
    Function<int[], long[]> clone = int[]::clone;

    static class Box<T> { static void run() {} }
    Runnable bad = Box<String>::run;
    Supplier<Box<?>> wildcard = Box<?>::new;
    Supplier<Box<String>> raw = Box::<String>new;

    static int read(References r, Integer i) { return 1; }
    int read(int i) { return 2; }
    static int write(References r, int i) { return 3; }
    int write(Integer i) { return 4; }
    BiFunction<References, Integer, Integer> first = References::read;
    BiFunction<References, Integer, Integer> second = References::write;
    Runnable bound = this::run;
    Runnable unbound = References::start;
    static void run() {}
    void start() {}

    static void store(String text) {}
    static void store(Integer number) {}
    static <T> T identity(T value) { return value; }
    static <T> void route(Consumer<T> sink, Function<Integer, T> make) {}
    void reject() {
        route(identity(References::store), n -> 1.5);
        Consumer<Double> wrong = References::store;
        Consumer<Double> absent = References::missingMethod;
    }
}
