class Cleanup {
  static int quotient(int n, boolean divide) {
    if (divide) {
      try {
        n = 42 / n;
      } catch (ArithmeticException failure) {
        n = -1;
      }
    } else {
      n = 0;
    }
    return n;
  }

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
