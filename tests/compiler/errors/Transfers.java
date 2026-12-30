class Transfers {
  int blockedBreak(Object input) {
    outer: if (!(input instanceof String s)) {
      try {
        break outer;
      } finally {
        return 0;
      }
    }
    return s.length();
  }

  void jumps(int i) {
    outer: while (i > 0) {
      int j = switch (i) {
        case 1 -> { break; }
        case 2 -> { continue outer; }
        case 3 -> { Runnable r = () -> { yield (i); }; yield 3; }
        default -> i;
      };
    }
  }

  int afterReturn() {
    return 1;
    missing();
    return;
  }

  void unexpected() {
    return System.gc();
  }

  java.util.function.Supplier<String> incomplete = () -> {
    if (true) return;
  };

  void detail(Object o) {
    assert !(o instanceof String s) : s;
    throw o;
  }
}
