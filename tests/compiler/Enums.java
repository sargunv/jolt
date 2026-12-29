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
  static int run() {
    Color[] colors = Color.values();
    colors[0] = Color.BLUE;
    return Color.values()[0].code + Color.valueOf("BLUE").ordinal();
  }
}

enum Nothing {}
