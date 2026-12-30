class ResultTypes {
  int number(boolean b) {
    return b ? "first" : "second";
  }

  String text(boolean b) {
    return b ? 1 : false;
  }

  int choose(int i) {
    return switch (i) {
      case 1 -> "one";
      default -> false;
    };
  }

  boolean duplicate(Object a, Object b, boolean test) {
    return test ? a instanceof String x : b instanceof String x;
  }

  boolean alternative(Object a, Object b) {
    return a instanceof String x ? x.isEmpty() : !(b instanceof String x);
  }
}
