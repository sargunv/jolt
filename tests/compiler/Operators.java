class Operators {
  static final long WRAP = 2147483647 + 1;
  static final int SHIFT = -1 >>> 31;

  static int arithmetic(int a, int b) {
    return ((a * 7 + b) ^ (a >> b)) / 3;
  }

  static double floating(float a, long b) {
    return a + b * 3.25;
  }

  static boolean compare(int a, int b) {
    return a < b || b != 0 && a / b > 1;
  }

  static void print(int x) {
    System.out.println(x == 0 || 1 / x > 0);
  }
}
