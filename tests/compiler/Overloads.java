class Overloads {
  private static int select(String s) {
    return 0;
  }

  static int select(Object o) {
    return 1;
  }

  static int select(CharSequence s) {
    return s.length();
  }

  static long sum(long a, long b) {
    return a + b;
  }
}

class Specificity {
  interface Size { int size(); }
  interface Metric { int size(); }
  interface Both extends Size, Metric {}
  interface Counter<T> { int count(T value); }
  interface StringCounter extends Counter<String> { int count(String value); }

  static int measure(Both size, StringCounter counter) {
    return pick(size::size) + length(counter::count);
  }

  interface Whole {
    int get();
  }

  interface Decimal {
    double get();
  }

  static double value(Whole f) {
    return f.get();
  }

  static double value(Decimal f) {
    return f.get();
  }

  static int length(java.util.function.ToIntFunction<String> f) {
    return f.applyAsInt("test");
  }

  static int length(java.util.function.Function<String, Integer> f) {
    return -1;
  }

  static <T, R> R cycle(java.util.function.Function<T, R> f, java.util.function.Function<R, T> g, R value) {
    return f.apply(g.apply(value));
  }

  static int pick(java.util.function.IntSupplier f) {
    return f.getAsInt();
  }

  static int pick(java.util.function.Supplier<Integer> f) {
    return -1;
  }

  static void check(boolean flag) {
    double result = value(() -> {
      if (flag) {
        int number = 3;
        return number;
      }
      double number = 1.5;
      return number;
    });
    assert result == 1.5;
    assert measure(() -> 38, String::length) == 42;
    assert value(() -> 42) == 42;
    assert length(String::length) == 4;
    assert pick(flag ? "abc"::length : () -> 7) == 7;
    assert cycle(x -> x, x -> x, "cycle").equals("cycle");
  }
}

class GenericSpecificity {
  static class Base<T> {
    int size(T value) { return 1; }
  }

  static class Overload extends Base<java.util.List<?>> {
    int size(java.util.List<String> value) { return 2; }
  }

  static class OverrideRaw extends Base<java.util.List<?>> {
    @Override int size(java.util.List value) { return 3; }
  }

  static class Bounded<T extends Number> extends Base<T> {
    @Override int size(T value) { return value.intValue(); }
  }

  @SuppressWarnings("unchecked")
  static int rawSize(Bounded raw, Object value) {
    return raw.size(value);
  }

  static <T> int read(java.util.Collection<T> c) { return 1; }
  static int read(java.util.List<String> c) { return 2; }
  static <T> int pick(Iterable<? extends T> c, T fallback) { return 3; }
  static <U extends Number> int pick(java.util.List<U> c, U fallback) { return 4; }
  static <T> int rank(T value) { return 5; }
  static int rank(CharSequence value) { return 6; }

  static int select(String value) { return 7; }
  static int select(java.io.Serializable value) { return 8; }
  static int select(CharSequence value) { return 9; }

  interface Result { Integer get(); }
  interface Length { Integer apply(String s); }
  static int value(Result f) { return f.get(); }
  static <T extends Number> int value(java.util.function.Supplier<T> f) { return -1; }
  static int apply(Length f, String s) { return f.apply(s); }
  static <T, R extends Number> int apply(java.util.function.Function<T, R> f, T s) { return -1; }

  static void check() {
    Overload child = new Overload();
    assert rawSize(new Bounded<Integer>(), 7) == 7;
    Base<java.util.List<?>> base = child;
    assert child.size(java.util.List.of("x")) == 2;
    assert base.size(java.util.List.of("x")) == 1;
    OverrideRaw raw = new OverrideRaw();
    assert raw.size(null) == 3;
    base = raw;
    assert base.size(null) == 3;
    assert value(() -> 3) == 3;
    assert apply((String s) -> s.length(), "abc") == 3;
    java.util.function.ToIntFunction<String> fn = GenericSpecificity::select;
    assert fn.applyAsInt("x") == 7;
    assert read(java.util.List.of("a")) == 2;
    assert pick(java.util.List.of(2), 1) == 4;
    assert GenericSpecificity.<String>rank("x") == 6;
  }
}
