interface Palette {
  enum Tone implements java.util.function.IntSupplier {
    DARK { public int getAsInt() { return 1; } }
  }

  static int ordinal(Color color) {
    return switch (color) {
      case BLUE -> 0;
      case RED -> 1;
    };
  }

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
  static int mapped(Color color) {
    return switch (color) {
      case RED -> 10;
      case BLUE -> 20;
    };
  }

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
    enum Shade {
      LIGHT,
      DARK {
        int intensity() { return 1; }
      };

      int intensity() { return 0; }
    }
    assert Shade.LIGHT.intensity() == 0 && Shade.DARK.intensity() == 1;
    Color[] colors = Color.values();
    colors[0] = Color.BLUE;
    return Color.values()[0].code + Color.valueOf("BLUE").ordinal()
        + describe(Color.BLUE) + describe(java.time.DayOfWeek.MONDAY)
        + code(Color.RED) + code(null) + mapped(Color.RED) + Palette.ordinal(Color.BLUE);
  }
}

enum Nothing {}

enum Operation {
  PLUS(1) {
    int apply(int x) {
      return x + operand;
    }
  },
  TIMES(2) {
    int apply(int x) {
      return x * operand;
    }
  };

  final int operand;

  Operation(int operand) {
    this.operand = operand;
  }

  abstract int apply(int value);
}
