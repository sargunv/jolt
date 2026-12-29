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
