class CaptureFlow {
  AutoCloseable handle;

  void use(AutoCloseable other) throws Exception {
    try (handle; other) {}
    other = null;
  }

  void run(final int x) {
    int value;
    Runnable a = () -> value = 1;
    Runnable b = () -> x++;
    try {} catch (final Exception e) { e = null; }
  }

  void test(Object input, int limit) {
    limit++;
    switch (input) {
      case Integer i when i > limit -> {}
      case String s when (limit = s.length()) > 0 -> {}
      default -> {}
    }
  }
}
