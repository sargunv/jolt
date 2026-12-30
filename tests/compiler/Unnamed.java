class Unnamed {
  record Box(Object item) {}
  record Pair(long left, double right) {}

  record Nested(Box inner) {}

  static Object unwrap(Object input) {
    return input instanceof Nested(Box(var item)) ? item : null;
  }

  static boolean pair(Object value) {
    return value instanceof Pair(var _, double _);
  }

  static int count(Box box, Object input) {
    int n = 0;
    int _ = n++, _ = n++;
    for (var _ : new int[] {1, 2}) n++;
    java.util.function.IntBinaryOperator read = (_, _) -> 3;
    return switch (box) {
      case Box(String _), Box(Integer _) when input instanceof String s -> s.length() + n;
      case Box(_) -> read.applyAsInt(0, 1);
    };
  }
}
