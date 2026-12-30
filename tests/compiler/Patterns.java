import java.util.List;

class Patterns {
  interface Source {}
  interface Base {}
  interface Sink extends Base {}
  static class First implements Source, Sink {}
  static class Second implements Source, Sink {}

  static Object choose(boolean first) {
    return first ? new First() : new Second();
  }

  static boolean matches(List<String> items, Object input) {
    return items.get(0) instanceof String && input instanceof int[] && choose(true) instanceof Sink;
  }

  static int measure(Object first, Object[] items) {
    if (!(first instanceof String label)) return -1;
    int index = 0;
    int value;
    if (items[index++] instanceof String text && !text.isEmpty()) {
      value = text.length();
    } else if (items[0] instanceof Integer number) {
      value = number;
    } else {
      return 0;
    }
    long text = value + label.length();
    return (int) text + index;
  }

  static boolean any(List<String> values) {
    boolean empty = !(values.get(0) instanceof String text) || text.isEmpty();
    return !empty;
  }

  static int read(Object input) {
    while (!(input instanceof String label)) input = "default";
    return label.length();
  }

  static int readOrExit(Object input) {
    if (!(input instanceof String label)) {
      while (true) {
        try {
          break;
        } finally {
          return -1;
        }
      }
    }
    return label.length();
  }

  static boolean either(Object value) {
    return value instanceof String text && !text.isEmpty() || value instanceof Integer number && number > 0;
  }

  static java.util.function.IntSupplier size(Object value) {
    return new java.util.function.IntSupplier() {
      public int getAsInt() {
        return value instanceof String text ? text.length() : 0;
      }
    };
  }

  static boolean same(Source x) {
    return x.equals(x) && x.equals(x);
  }
}

class Deconstruct {
  record Pair(int x, int y) {}
  record Box<T extends CharSequence>(T value) {}

  static int sum(Object value) {
    return switch (value) {
      case Pair(int x, int y) -> x + y;
      default -> 0;
    };
  }

  static int length(Box<? extends String> box) {
    if (box instanceof Box(var text)) return text == null ? 0 : text.length();
    return -1;
  }
}

class SharedPatterns {
  static int reads;

  record Row(Object key, Object value) {
    public Object key() {
      reads++;
      return key;
    }
  }

  static int read(Object input) {
    return switch (input) {
      case Row(String key, Integer i) -> i;
      case Row(String key, Long n) -> n.intValue();
      default -> -1;
    };
  }

  static int classify(Object input) {
    switch (input) {
      case Row(String _, Integer i): return i;
      case Row(String _, Long n): return n.intValue();
      default: return -1;
    }
  }

  static int measure(Object input) {
    reads = 0;
    switch (input) {
      case Row(String key, Integer i) -> {}
      case Row(String key, Long n) -> {}
      default -> {}
    }
    return reads;
  }

  static void check() {
    var row = new Row("key", 7L);
    reads = 0;
    assert classify(row) == 7 && reads == 1;
    assert measure(row) == 2;
  }
}

class RecordCoverage {
  sealed interface Bit permits On, Off {}
  record On() implements Bit {}
  record Off() implements Bit {}
  record Pair(Bit a, Bit b) {}

  static int code(Pair input) {
    return switch (input) {
      case Pair(On a, On b) -> 3;
      case Pair(On a, Off b) -> 2;
      case Pair(Off a, On b) -> 1;
      case Pair(Off a, Off b) -> 0;
    };
  }
}
