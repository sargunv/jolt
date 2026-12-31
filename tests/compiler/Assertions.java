interface PositiveCheck {
  default void check(int n) {
    assert n > 0 : n;
  }
}

class Assertions implements PositiveCheck {
  static int count;
  int $assertionsDisabled;

  static void run() {
    assert ++count == 1 : count;
    assert true : switch (Thread.State.NEW) {
      default -> "unused";
    };
    if (false) {
      assert false;
    }
    try {
      new Assertions().check(-1);
    } catch (AssertionError error) {
      System.out.println(error.getMessage());
    }
    System.out.println(count);
  }
}
