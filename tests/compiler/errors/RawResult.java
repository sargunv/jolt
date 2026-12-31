import java.util.List;
import java.util.function.Supplier;

class RawResult {
  static <T> T first(List<T> values) { return null; }

  String read(List raw) {
    return first(raw);
  }

  static List<String> invoke(Supplier<List<String>> f) { return f.get(); }
  static List<String> wildcard(Supplier<List<?>> f) { return null; }
  static List load() { return null; }

  @SuppressWarnings("unchecked")
  void results(List raw, List<String> typed, boolean flag, int key) {
    String expression = invoke(() -> raw).get(0);
    String block = invoke(() -> { return raw; }).get(0);
    String conditional = invoke(() -> flag ? raw : typed).get(0);
    String selection = invoke(() -> switch (key) { case 0 -> raw; default -> typed; }).get(0);
    String reference = invoke(RawResult::load).get(0);
    String silent = wildcard(() -> raw).get(0);
    String local = invoke(() -> { List<String> value = raw; return value; }).get(0);
  }
}
