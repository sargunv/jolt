class Assignment {
  static final int a, b;
  final int x, y;

  int choose(boolean flag) {
    int z;
    if (flag) z = 1;
    return z;
  }

  void repeat(int n) {
    final int once;
    while (n-- > 0) once = n;
  }

  void disjoint(boolean more, boolean skip) {
    final int value;
    while (more) {
      if (skip) value = 1;
      else value = 2;
    }
  }

  void nested(boolean more, boolean next) {
    final int value;
    outer: while (more) {
      while (next) {
        value = 1;
        continue outer;
      }
    }
  }

  void firstPass(boolean more) {
    final int value;
    while (more) {
      value = 1;
      value = 2;
    }
  }

  int read(boolean flag) {
    int value;
    if (flag) System.out.println(value);
    return value;
  }
}
