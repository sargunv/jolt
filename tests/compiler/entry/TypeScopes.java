class TypeScopes {
  static class java {
    static class util {
      static class List {}
    }
  }

  java.util.List item;
  java.util.List create() { return new java.util.List(); }
}

class Lexical<X> {
  class X {}
  X value;
  <X> X identity(X x) { return x; }
  class Nested<T> {
    class T {}
    X outer;
    T inner;
  }
}

class ParentNames {
  protected static class X {}
}

class ChildNames<X> extends ParentNames {
  X variable;
  class Inner extends ParentNames {
    X inherited;
  }
}

interface Visible { class Hidden {} }
class Secret { private static class Hidden {} }
class Both extends Secret implements Visible {
  Hidden simple;
  Both.Hidden qualified;
}
