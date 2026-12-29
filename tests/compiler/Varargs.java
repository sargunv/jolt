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
