import java.util.function.Function;
import java.util.function.Supplier;

class Deferred {
  static Supplier<String> text = () -> "ok";

  static <T> Supplier<T> select(Function<T, Supplier<T>> f) {
    return null;
  }

  static void test() {
    var bad = select(x -> text);
    var block = select((var x) -> { return text; });
    select((a, b) -> text);
  }

  static <T> T identity(T value) { return value; }
  static <T> void array(T[] values) {}

  void targets() {
    String text = identity(() -> "bad");
    Runnable task = identity(x -> x);
    var missing = identity(String::length);
    array(() -> {});
  }
}

class NestedOverload {
  static <T> T map(Function<String, T> fn) { return fn.apply("x"); }
  static void pick(Object x) {}
  static void pick(String x) {}

  void test() {
    pick(map(s -> s.length()));
    pick(map((String s) -> s.length()));
    pick(map(String::length));
  }
}

class VoidBody {
  static void use(java.util.function.Consumer<String> action) {}
  static void pick(Runnable action) {}
  static void pick(java.util.function.IntSupplier value) {}

  void test(String text) {
    Runnable literal = () -> 3;
    Runnable wrapped = () -> (text.length());
    Runnable call = () -> text.length();
    use(s -> s.length() + 1);
    use(s -> { return 3; });
    pick(() -> new int[2]);
  }
}

class NestedReturn {
  static <U> U map(Function<String, java.util.List<U>> fn) { return null; }

  Supplier<Integer> bad = () -> map(value -> {
    return () -> value;
  });
}
