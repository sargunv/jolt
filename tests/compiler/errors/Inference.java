class Inference {
  void test() {
    var a = null;
    var b = b;
    var c;
    var d = test();
    var e = {1, 2};
  }
}

class ContradictoryBounds {
  interface Key<T> {}
  interface First extends Key<String> {}
  interface Second extends Key<Long> {}

  static <T extends First> T key() { return null; }
  static <T extends Number> T number() { return null; }

  Second first = key();
  String second = number();
}
