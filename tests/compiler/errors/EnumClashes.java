enum EnumClashes {
  FIRST,
  SECOND;

  static int FIRST;

  static EnumClashes[] values() {
    return null;
  }

  static EnumClashes valueOf(String name) {
    return FIRST;
  }
}

enum Operation {
  MISSING,
  NEGATE {
    int apply(int x) { return -x; }
  };

  abstract int apply(int x);
}
