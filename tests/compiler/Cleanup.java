class Cleanup {
  static int divide(Object lock, int n) {
    try {
      synchronized (lock) {
        return 42 / n;
      }
    } catch (ArithmeticException failure) {
      return -1;
    } finally {
      n++;
    }
  }

  static long count(long n) {
    try {
      return n + 1;
    } finally {
      n++;
    }
  }

  static long calls;

  static int nested(String lock, int n) {
    try {
      if (n < 0) throw new IllegalArgumentException();
      return n;
    } finally {
      synchronized (lock) {
        calls += lock.length();
      }
    }
  }
}
