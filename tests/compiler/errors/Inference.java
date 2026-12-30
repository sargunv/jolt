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

class InconsistentArguments {
  record Box<A>(A item) {}

  static <T> T identity(T value) { return value; }
  static <T> Box<T> wrap(T value) { return new Box<>(value); }
  static <T> void join(Box<T> left, Box<T> right) {}

  void test(Box<Integer> numbers, Box<String> words) {
    Box<String> a = new Box<>(1);
    Box<String> b = wrap(1);
    String c = identity(1);
    Box<String> d = identity(numbers);
    join(words, numbers);
  }
}
