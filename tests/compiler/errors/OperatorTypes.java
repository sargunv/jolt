class OperatorTypes {
  static <T> T make() { return null; }

  void update(int n, Byte b, Number x) {
    n += make();
    b += 1;
    n += "text";
    x += "other";
    make() += missing;
  }

  int badSum = System.gc() + (System.gc());
  int badUnary = -System.gc();
}
