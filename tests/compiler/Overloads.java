class Overloads {
  private static int select(String s) {
    return 0;
  }

  static int select(Object o) {
    return 1;
  }

  static int select(CharSequence s) {
    return s.length();
  }

  static long sum(long a, long b) {
    return a + b;
  }
}

class Specificity {
  interface Whole {
    int get();
  }

  interface Decimal {
    double get();
  }

  static double value(Whole f) {
    return f.get();
  }

  static double value(Decimal f) {
    return f.get();
  }

  static int length(java.util.function.ToIntFunction<String> f) {
    return f.applyAsInt("test");
  }

  static int length(java.util.function.Function<String, Integer> f) {
    return -1;
  }

  static void check(boolean flag) {
    double result = value(() -> {
      if (flag) {
        int number = 3;
        return number;
      }
      double number = 1.5;
      return number;
    });
    assert result == 1.5;
    assert value(() -> 42) == 42;
    assert length(String::length) == 4;
  }
}
