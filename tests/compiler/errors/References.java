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
}
