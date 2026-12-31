class Recursive {
  interface Box<U> {}

  <T extends Box<Box<? super T>>> void convert(T value) {
    Box<? super T> box = value;
  }
}

class RecursiveSolution {
  static class Node<T> { void set(T value) {} T value; }
  static <A extends Node<B>, B extends Node<A>> A mutual() {return null;}
  static <A extends Node<A>> A self() {return null;}
  void invalid() {
    self().set("bad");
    mutual().value.set("bad");
    var local = self();
    local.set(local);
  }
}
