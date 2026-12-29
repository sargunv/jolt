class Constants {
  static final int LIMIT = Values.MIN + Integer.MAX_VALUE;
  static final String NAME = Values.PREFIX + "x";

  static String read(Values values) {
    return values.text.trim();
  }

  static String select(Values values) {
    return values.PREFIX.trim();
  }

  static String call() {
    return (Values.PREFIX + NAME).trim();
  }
}

class Values {
  static final int MIN = -2;
  static final String PREFIX = "key";
  final String text = "constant";
}
