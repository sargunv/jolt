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
