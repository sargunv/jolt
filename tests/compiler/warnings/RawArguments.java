import java.util.List;
import java.util.function.Function;

class RawArguments {
  static <T> T head(List<T> list) { return null; }
  static List<String> names(List<String> list) { return list; }
  static String pick(String s) { return "string"; }
  static String pick(Object o) { return "object"; }

  static String check(List raw) {
    Function<List, Object> first = RawArguments::head;
    var values = names(raw);
    return pick(head(raw)) + pick(values.get(0)) + pick(first.apply(raw));
  }
}
