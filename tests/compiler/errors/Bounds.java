class Bounds {
  static class Box<T extends Number> { Box(T x) {} }
  static class Pair<A, B extends A> {}
  Box<String> a;
  Box<? extends String> b;
  Box<? super String> c;
  Pair<Number,String> d;
  Box<Integer,Long> f;
  String<Integer> g;
  Object h = new Box<>("hi");
  void m() { Box<String> i; }
}
