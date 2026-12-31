class AbruptSwitch {
  static int choose(boolean first, int key) {
    return 1 + (first ? 41 : switch (key) {
      default -> {
        try {
          yield 0;
        } finally {
          throw new IllegalStateException();
        }
      }
    });
  }

  static int nested(int key) {
    return 1 + switch (key) {
      case 0 -> switch (switch (key) {
        default -> {
          if (false) yield 2;
          throw new IllegalStateException();
        }
      }) { default -> 0; };
      default -> {
        try {
          yield 4;
        } finally {
          assert key != 0;
        }
      }
    };
  }

  static boolean guard(boolean first, int key) {
    return first && switch (key) {
      default -> {
        if (false) yield true;
        throw new IllegalStateException();
      }
    };
  }

  static int caught(int key) {
    try {
      return Math.max(1, switch (key) {
        default -> {
          if (false) yield 2;
          throw new IllegalStateException();
        }
      });
    } catch (IllegalStateException expected) {
      return 3;
    }
  }

  public static void main(String[] args) {
    assert choose(true, 0) == 42;
    assert !guard(false, 0);
    assert caught(0) == 3;
    assert nested(1) == 5;
    try {
      nested(0);
      throw new AssertionError();
    } catch (IllegalStateException expected) {}
    try {
      choose(false, 0);
      throw new AssertionError();
    } catch (IllegalStateException expected) {}
  }
}
