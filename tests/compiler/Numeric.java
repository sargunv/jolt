class Numeric {
  static double narrow(boolean flag, long x) {
    return (flag ? (short) 0 : (byte) x);
  }

  static long bits(boolean a, boolean b, long n) {
    return Double.doubleToLongBits(a ? (b ? -0.0 : 0.0) : (float) n);
  }

  static long limits() {
    return Long.MIN_VALUE >>> 1L;
  }

  static int truncate() {
    return (int) (0.0 / 0.0);
  }
}
