class Strings {
  static final String LABEL = "value=" + 42;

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
