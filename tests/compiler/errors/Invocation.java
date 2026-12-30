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
