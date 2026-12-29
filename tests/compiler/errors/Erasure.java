class Erasure<X, Y> {
  void f(X a) {}

  void f(Y b) {}

  <T> void g(T a) {}

  <U> void g(U b) {}

  void g(Object c) {}
}
