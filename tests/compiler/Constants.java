import static java.util.Spliterator.ORDERED;

class Constants {
  static final int LIMIT = Values.MIN + Integer.MAX_VALUE;
  static final String NAME = Values.PREFIX + "x";
  static final int SIZE = new Object() {
    int length() { return NAME.length(); }
  }.length();

  static boolean ordered(java.util.Spliterator<?> values) {
    return values.hasCharacteristics(ORDERED);
  }

  static int captured(int input) {
    class Local {
      final int value = new Object() {
        int read() { return input; }
      }.read();
    }
    return new Local().value;
  }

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
