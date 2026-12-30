class Strings {
  static class Buffer<T> {
    T value;
  }

  static String append(Buffer<String> buffer, int n) {
    return buffer.value += " " + n;
  }

  static final String LABEL = "value=" + 42;
  static final String SCALES = "" + 1e-4 + 1e-3 + 1e6 + 1e7 + -0.0F;
  static final String TINY = "" + 0x7p-149F + 0x1p-1073 + Float.MIN_VALUE;
  static final String BLOCK =
      """
        alpha\s
          beta\
        gamma
      \t\141
      """;

  static String show(Object object, int x) {
    return object + " " + x + " -> " + (x + x);
  }

  static String escaped(int i) {
    return "\1x" + i + "y\2" + i + "\uD800";
  }

  static String append(String s, int x, int y) {
    s += (x + y) + ("!" + y);
    return (s + x) + (y + s) + (x + y);
  }
}
