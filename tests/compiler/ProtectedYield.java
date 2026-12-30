class ProtectedYield {
  static int total(int a, int b, int c) {
    return a + b + c;
  }

  static int choose(int n) {
    return total(1, 2, switch (n) {
      case 0 -> 3;
      default -> {
        try {
          yield 42 / n;
        } finally {
          int saved = n;
          n += saved;
        }
      }
    });
  }
}

class MixedYield {
  static Object read(String key) {
    return switch (key) {
      case "skip" -> key;
      default -> {
        try {
          long divisor = Long.parseLong(key);
          yield 42 / divisor;
        } catch (ArithmeticException failure) {
          yield failure.getClass().getName();
        }
      }
    };
  }
}
