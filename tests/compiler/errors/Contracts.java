import java.util.List;

interface Contract<T> {
  T get();
}

class Missing implements Contract<String> {}

class Parent {
  void accept(List items) {}
}

class Contracts extends Parent {
  void accept(List<Integer> items) {}
}
