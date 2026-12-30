class WriteTargets {
  static final int SIZE;
  static {
    WriteTargets.SIZE = 1;
  }

  void update(boolean test, int[] data, int n) {
    test++;
    data.length = n;
    (n + 1) = data[0];
    this = null;
  }

  int choose(boolean test, int n) {
    return test ? n = 1 : n = 2;
  }
}
