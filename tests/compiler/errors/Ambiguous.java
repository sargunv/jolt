class Ambiguous {
  interface Parse {
    int parse(String text);
  }

  interface Measure {
    int length(String text);
  }

  void accept(Parse parse) {}

  void accept(Measure measure) {}

  int read(String value) {
    return 1;
  }

  int read(Integer value) {
    return 2;
  }

  void choose(String value) {}
  void choose(CharSequence value) {}
  void choose(Integer value) {}

  void test() {
    choose(null);
    accept(String::length);
    String text = read(null);
  }
}

class Parent<T> {
  void save(T value) {}
}

class Child<U> extends Parent<U> {
  void save(String value) {}

  static void test(Child<String> child) {
    child.save("text");
  }
}

class FunctionalTies {
  interface Read { String read(String x); }
  interface Mapper<T> { T read(T x); }
  static int pick(Read r, Object input) { return 1; }
  static <T> int pick(Mapper<T> r, T input) { return 2; }

  interface Value<T> { T get(); }
  static int select(Value<? super Integer> f) { return 1; }
  static int select(java.util.function.Supplier<Number> f) { return 2; }

  static void test() {
    pick((String s) -> s, "sample");
    select(() -> 1);
  }
}
