interface Palette {
  enum Color {
    RED(1),
    BLUE(2);

    final int code;

    Color(int code) {
      this.code = code;
    }
  }
}

record Paint(Color color) implements Palette {
  static int describe(Object value) {
    return switch (value) {
      case Color.RED, java.time.DayOfWeek.MONDAY -> 1;
      case Color.BLUE -> 2;
      default -> 3;
    };
  }

  static int code(Color color) {
    return switch (color) {
      case null -> -1;
      case BLUE -> 2;
      case Color c -> c.code;
    };
  }

  static int run() {
    Color[] colors = Color.values();
    colors[0] = Color.BLUE;
    return Color.values()[0].code + Color.valueOf("BLUE").ordinal()
        + describe(Color.BLUE) + describe(java.time.DayOfWeek.MONDAY)
        + code(Color.RED) + code(null);
  }
}

enum Nothing {}
