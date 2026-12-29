class Switches {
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
        yield 2 * n;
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
}
