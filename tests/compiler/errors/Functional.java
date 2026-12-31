@FunctionalInterface
interface NoAction {
  private void helper() {}
  boolean equals(Object other);
}

@FunctionalInterface
interface TwoActions {
  void read();
  void write();
}

interface Action {
  default Object clone() { return null; }
  void run();
}

class Functional {
  Action action = () -> {};
}

class GroundTargets {
  interface Pair<T> { void accept(T x, T y); }
  interface Mapper<T> { void map(java.util.List<T> values); }
  interface Bound<T extends Number> { void call(T value); }

  Pair<?> pair = (String x, Integer y) -> {};
  Mapper<?> mapper = (java.util.Collection<String> x) -> {};
  Bound<?> bound = (Object x) -> {};
  java.util.function.Consumer<? extends CharSequence> text = (Number n) -> {};
  java.util.function.Consumer<?> primitive = (int i) -> {};

  static void put(java.util.function.Consumer<? super Integer> f) {}
  void test() {
    put((String s) -> {});
  }
}
