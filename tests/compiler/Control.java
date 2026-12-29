class Control {
  static final long MIN = -9223372036854775808L;

  static int fib(int n) {
    if (n < 2) return n;
    return fib(n - 2) + fib(n - 1);
  }

  static int sum(int n) {
    int acc = 0;
    for (int i = 0; i < n; i++) {
      if (i % 2 == 0) acc += i;
      else acc -= i;
    }
    while (acc > 1) acc--;
    return acc;
  }
}
