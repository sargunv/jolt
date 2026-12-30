class Varargs {
  int n;
  Varargs(int... values) { n = values.length; }
  static int count(int start, Object... values) { return start + values.length; }
  static int sum(long... args) {
    int total = 0;
    for (int i = 0; i < args.length; i++) total += args[i];
    return total;
  }
  static int item(String[]... rows) { return rows.length; }
  static int run() {
    var a = new Varargs();
    var b = new Varargs(1, 2);
    return count(a.n) + count(b.n, 3, "text") + sum(8, 9, 10) + sum(new long[]{12}) + item(new String[]{"x"});
  }
}

class ArrayArguments {
  @SafeVarargs
  static <T> T first(T... values) {
    return values[0];
  }

  static int run() {
    int[] ints = {7};
    Integer[] boxed = {9};
    var row = first(ints);
    var number = first(boxed);
    java.util.function.Function<int[], int[]> adapt = ArrayArguments::first;
    java.util.function.Function<Integer[], Integer> fixed = ArrayArguments::first;
    return row[0] + number + adapt.apply(ints)[0] + fixed.apply(boxed);
  }
}
