class CaptureFlow {
  AutoCloseable handle;

  void declaredBeforeAssignment() {
    int value;
    class Local {
      int read() { return value + value; }
      int again() { return value; }
    }
    value = 1;
    new Local().read();
  }

  void separateBodies() {
    int value;
    Runnable first = () -> System.out.println(value);
    Object second = new Object() {
      int read() { return value; }
    };
    System.out.println(value);
  }

  void discarded() {
    if (false) {
      Runnable task = () -> {
        int value;
        Runnable nested = () -> System.out.println(value);
      };
    }
  }

  void branchReads(boolean flag) {
    int value;
    Runnable task = () -> {
      if (flag) System.out.println(value);
      System.out.println(value);
    };
    class Local {
      int read() { return flag ? value : value; }
    }
  }

  void updatesReadFirst() {
    Integer boxed;
    int number;
    Runnable first = () -> boxed++;
    class Local {
      void add() { number += 2; }
    }
  }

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

  void guardOrder(Object input, int first, int second) {
    switch (input) {
      case String s when (first = second++) > 0 -> {}
      case Integer i when (first += second) > i -> {}
      default -> {}
    }
  }

  void nestedWrites(int value) {
    Runnable task = () -> {
      if (false) value = 1;
      System.out.println(value);
    };
    Object obj = new Object() {
      int next = value = value + 1;
    };
  }
}
