import java.util.List;

class Unchecked {
  static void put(List xs) {
    xs.add(1);
  }

  static void log(Object... args) {}

  static void call(String[] names) {
    log(names);
  }
}
