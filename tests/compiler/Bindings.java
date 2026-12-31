class Bindings {
  static int value(String text) {
    final var start = 17;
    final int number = start + 4;
    final String prefix = "code";
    byte small = number;
    var same = prefix + number == "code21";
    var suffix = new String("21");
    return same && text != null && text == prefix + suffix ? small : -small;
  }
}
