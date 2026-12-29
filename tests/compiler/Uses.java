import java.util.List;
import java.util.function.Function;
import java.util.function.Supplier;

class Uses {
  static <T> T apply(Function<String, T> function, String s) {
    return function.apply(s);
  }

  static String read(List<String> strings) {
    Supplier<String> first = () -> strings.get(0);
    return Uses.<String>apply(s -> s.trim(), first.get());
  }

  static int run() {
    Generics<Integer> value = new Generics<>(42);
    return read(List.of(" example ")).length() + value.get();
  }
}
