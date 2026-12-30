import java.util.List;

@SuppressWarnings({"unchecked", "strictfp"})
class Quiet {
  strictfp void put(List xs) {
    xs.add(2);
  }
}

class Scoped {
  @SuppressWarnings("unchecked")
  static <T> void consume(T... items) {}
}

class ReifiableTarget {
  static void accept(List<?> items) {}

  static void check(List raw) {
    accept(raw);
  }
}
