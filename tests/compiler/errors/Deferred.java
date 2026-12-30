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
