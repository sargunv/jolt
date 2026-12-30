class PreviewPatterns {
  record Pair(int x, Object y) {}

  boolean match(Object pair) {
    return pair instanceof Pair(int x, long y);
  }

  boolean test(Object value) {
    return value instanceof int;
  }

  int classify(long value) {
    return switch (value) {
      case 0L -> 0;
      default -> 1;
    };
  }
}
