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
}
