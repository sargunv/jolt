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

class CapturedArray {
  interface Source<T> {
    T[] read();
  }

  static <T> T[] identity(T[] values) {
    return values;
  }

  void write(Source<? extends Number> source) {
    identity(source.read())[0] = Integer.valueOf(1);
  }
}
