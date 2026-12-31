import java.util.List;

class Inherited {
  interface A {
    default String label() { return "a"; }
  }

  interface B {
    default String label() { return "b"; }
  }

  interface C {
    String label();
  }

  class Diamond implements A, B {}
  class Missing implements A, C {}

  interface Left {
    List<Integer> items();
    void accept(List<String> values);
  }

  interface Numbers {
    List<Long> items();
  }

  interface Names {
    void accept(List<Integer> values);
  }

  interface Results extends Left, Numbers {}
  abstract class Inputs implements Left, Names {}

  interface Reader<T> {
    T read();
  }

  interface Provider<U> {
    U read();
  }

  class Ambiguous<V extends Reader<?> & Provider<?>> {}
  class Generic<T> {
    class Failure extends Exception {}
  }
}

class SpecializedOverloads {
  static class Base<T> {
    void put(String value) {}
  }

  static class Parent<T> extends Base<T> {
    void put(T value) {}
  }

  static class Child extends Parent<String> {}

  interface Pick<T> {
    void select(T value);
    void select(String value);
  }

  void ambiguous(Pick<String> receiver) {
    receiver.select("abc");
  }
}
