class BridgeClash {
  interface Sink<T> {
    void put(T item);
  }

  static class Parent {
    public void put(Object item) {}
  }

  static class Child extends Parent implements Sink<String> {
    public void put(String item) {}
  }

  @Override
  void unrelated() {}
}
