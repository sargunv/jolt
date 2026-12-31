class Switches {
  static int assignedInInitializer(Integer value) {
    int result = switch (value) {
      case Integer i when i > 0:
        result = i;
        yield result;
      default:
        yield 0;
    };
    return result;
  }

  static boolean assignedOnTrue(int n, boolean ready) {
    int x;
    return switch (n) {
      case 1 -> ready ? (x = n) > 0 : false;
      case 2 -> (x = n) > 0;
      default -> false;
    } && x == n;
  }

  static long skippedDeclaration(int n) {
    switch (n) {
      case 0:
        if (true) return 0;
        long value = 1;
      default:
        value = n;
        return value;
    }
  }

  static long sharedLocal(int n) {
    switch (n) {
      case 0:
        long result = n;
        return result;
      default:
        result = 1;
        while (n > 0) result *= n--;
        return result;
    }
  }

  static int choose(int value) {
    final var base = 17;
    byte b = base + 15;
    boolean same = value != 0;
    return switch (value) {
      case base + 15 -> same ? b : -b;
      default -> same ? 1 : 0;
    };
  }

  static int dense(int value) {
    return 5 + switch (value) {
      case -1, 1 -> 4;
      case 2 -> {
        int n = choose(value);
        yield(2 * n);
      }
      case 3 -> throw new IllegalArgumentException();
      default -> 0;
    };
  }

  static int scan(int n) {
    int total = 0;
    while (n > 0) {
      switch (n--) {
        case 4:
          total += 3;
          break;
        case 2:
          continue;
        default:
          total++;
      }
    }
    return total;
  }

  static int hash(String word) {
    return switch (word) {
      case "Ea" -> 1;
      case "FB" -> 2;
      case "Aa", "🚀" -> 3;
      default -> 0;
    };
  }

  static int nullable(String word) {
    return switch (word) {
      case "yes" -> 1;
      case null, default -> 0;
    };
  }

  static int grouped(Object value) {
    switch (value) {
      case String _:
      case Integer _:
        return 1;
      case null:
      case Double _:
        return 2;
      default:
        return 3;
    }
  }

  static int guarded(Object value, Object prefix) {
    return switch (value) {
      case null -> -1;
      case String _ when (true ? false : prefix == null) -> 98;
      case String s when s.isEmpty() && false -> 99;
      case String s when prefix instanceof String p && s.startsWith(p) -> p.length();
      case String _, Integer _ when prefix == null -> 5;
      case Number n -> n.intValue();
      case Object other -> 0;
    };
  }

  static int nested(Object value) {
    switch (value) {
      case Number n when switch (n.intValue()) {
        case 1 -> true;
        default -> false;
      }: return 1;
      default: return 0;
    }
  }

  static int guardedYield(int n) {
    int result;
    if (switch (n) {
      case 1 -> {
        try {
          yield (result = n) > 0;
        } finally {
          n++;
        }
      }
      default -> false;
    }) return result;
    return n;
  }
}

class SwitchTargets {
  static <T> T empty() { return null; }
  static String choose(String s) { return "text"; }
  static String choose(Object o) { return "object"; }

  static <T> T get(java.util.function.Supplier<T> source) { return source.get(); }
  static <T> T map(java.util.function.Function<String, T> op) { return op.apply("hello"); }

  static int lengths(int n) {
    var word = get(switch (n) {
      case 0 -> {
        String text = "first";
        if (n == 0) yield () -> text;
        else throw new Error();
      }
      default -> {
        try {
          yield () -> "last";
        } finally {
          n++;
        }
      }
    });
    var length = map(n == 0 ? s -> s.length() : String::length);
    return word.length() + length.intValue();
  }

  static String run(int n) {
    return lengths(n) + choose(n == 1 ? empty() : "one") + choose(switch (n) {
      case 0 -> empty();
      case 1 -> {
        if (n > 2) yield empty();
        yield "a";
      }
      default -> switch (n - 2) {
        case 0 -> empty();
        default -> "b";
      };
    });
  }
}
