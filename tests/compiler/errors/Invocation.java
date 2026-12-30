package sample;

class Outer<T> {
  class Sink<U> {
    <X extends Number> void put(T key, U value, X number) {}
  }

  private static class Hidden {}

  Hidden get() {
    return null;
  }

  <V> void send(Hidden... items) {}

  <V> void send(Object... items) {}
}

class Invocation {
  void check(Outer<String> owner, Outer<String>.Sink<Integer> sink) {
    sink.put(1, null, 2);
    sink.<String>put("key", 1, "bad");
    sink.<Long, Integer>put("key", 1, 2L);
    owner.send(owner.get());
    owner.<String>send(owner.get());
  }
}

class InferredBounds {
  static class Base<T> {}

  static class Box<T extends Number> extends Base<T> {}

  interface Factory {
    Base<String> make();
  }

  void make(Factory f) {}

  static void print(long number) {}

  <T> void send(java.util.function.Consumer<T> f, T t) {}

  void test() {
    send(InferredBounds::print, 1);
    make(Box::new);
  }
}

class Diamond<T> {
  <U> Diamond(U value) {}

  void invalid() {
    var plain = new Object<>();
    var both = new <String> Diamond<>("value");
  }
}

class DiamondTargets {
  interface Value<T> {}
  interface Numeric<T extends Number> extends Value<T> {}
  interface Many<T> extends Value<java.util.List<T>> {}

  static class Pair<T> {
    Pair(T left, T right) {}
    Pair(int size) {}
  }

  void read(Value<String> value) {}

  void invalid() {
    Value<String> single = new Many<>() {};
    Value<String> text = new Numeric<>() {};
    read(new Numeric<>() {});
    read(new Many<>() {});
    new Pair<>();
    new Runnable<>() { public void run() {} };
  }
}

class Creation<T extends Creation<T>> {
  static class Box<V> {}
  abstract static class Base {}
  enum Choice { ONE }

  Object typeVariable = new T();
  Object wildcard = new Box<? extends Number>();
  Object nested = new Box<java.util.List<?>>();
  java.util.function.Supplier<T> variable = T::new;
  java.util.function.Supplier<Object> qualified = java.util.ArrayList<?>::new;
  java.util.function.Supplier<Object> abstractClass = Base::new;
  java.util.function.Supplier<Object> enumClass = Choice::new;
  java.util.function.Supplier<Object> contract = Runnable::new;
  Object arguments = new Runnable(1) { public void run() {} };
  Object witnesses = new <String> Runnable() { public void run() {} };
}
