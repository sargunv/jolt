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

  static int triangle(int n) {
    int total = 0;
    while (n-- > 0) {
      if (n > 1) {
        for (int i = 0; i < n; i++) total += i;
        continue;
      }
      total += n;
    }
    return total;
  }

  static int edges(Object input, int[] values) {
    int size;
    int total = 0;
    if (input instanceof String text ? (size = text.length()) > 0 : false) {
      total = size;
    }
    int i = 0;
    int next;
    while (i < values.length && (next = values[i++]) != 0) {
      if (next < 0) break;
      total += next;
    }
    int score;
    if (total < 0 || (score = total * 2) < 0) return 0;
    return score;
  }

  static int shortCircuit(boolean a, boolean b) {
    int count = 0;
    boolean result = a && ++count > 0 && false && ++count > 0 || false || b;
    if (b || true) count += 2;
    else throw new AssertionError();
    return result ? count : -count;
  }

  static int once(int count) {
    final int initial;
    do {
      initial = count;
    } while (false);
    final int last;
    while (true) {
      last = initial - 1;
      break;
    }
    do {
      count--;
    } while (count > 1);
    return last + count;
  }

  static int labeled(Object input) {
    int sum = 0;
    check: if (!(input instanceof String s)) {
      break check;
    } else {
      sum = s.length();
    }
    outer: for (int i = 0; i < 4; i++) {
      try {
        for (int j = 0; j < 3; j++) {
          if (i == 1) continue outer;
          if (i == 3) break outer;
          sum += j;
        }
      } finally {
        sum++;
      }
    }
    int s = sum;
    return s;
  }
}
