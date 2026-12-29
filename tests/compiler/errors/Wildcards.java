import java.util.List;

class Wildcards {
  static class Box<T extends Number> {
    List<T> values;
  }

  static void copy(Box<?> source, List<?> into) {
    var values = source.values;
    values.set(0, values.get(0));
    into.addAll(values);
  }
}
