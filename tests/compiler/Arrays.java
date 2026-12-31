class Arrays {
  interface Task<X extends Throwable> {
    void run() throws X;
  }

  static Task<? extends Throwable>[] tasks(Task<?>[] values) {
    return values;
  }

  static Task<? extends Throwable>[][] nestedTasks(Task<? super Exception>[][] values) {
    return values;
  }

  static int total(int n) {
    int[] a = new int[n];
    for (int i = 1; i < a.length; i++) a[i] = a[i - 1] + i;
    return a[n - 1];
  }

  static long nested() {
    long[][] a = {{1, 2}, {3, 4}};
    long[][] b = new long[2][3];
    return b[1][2] = a[0][1];
  }

  static String[] strings() {
    return new String[] {"left", "right"};
  }
}
