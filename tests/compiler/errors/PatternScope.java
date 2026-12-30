class PatternScope {
  record Box(Object value) {}

  void branches(Object a, Object b, boolean flag) {
    if (a instanceof String s && b instanceof Integer s) s.intValue();
    if (a instanceof String s || b instanceof Integer s) s.intValue();
    if (flag ? a instanceof String s : b instanceof Integer s) s.intValue();
    if (a instanceof String s && b instanceof Box(String s)) {}
    if (a instanceof String s) {
      if (b instanceof String s) {}
    }
    if (!(a instanceof String s)) return;
    if (b instanceof String s) {}
  }

  void labels(Object a, Object b) {
    switch (a) {
      case String s, Integer s -> s.intValue();
      case Box(String s) when b instanceof String s -> {}
      default -> {}
    }
  }
}
