sealed interface Choice permits Pick {}

final class Pick implements Choice {
  Runnable cast(Choice value) {
    return (Runnable) value;
  }
}

class Operators {
    boolean same(String s, Integer n) { return s == n; }
    boolean both(Integer n) { return true && n; }
    int invert(String s) { return ~s; }
    boolean independent() { return missing || (true && 3) || other; }
}

class UnrelatedCasts {
  interface Tag<T> {}
  interface Left extends Tag<String> {}
  interface Right extends Tag<Integer> {}
  static class A extends Exception implements Tag<A> {}
  static class B extends Exception implements Tag<B> {}

  Right cast(Left value) { return (Right) value; }
  int unbox(Comparable<?> value) { return (int) value; }
  boolean test(Tag<?> value) { return value instanceof Tag<String>; }

  Object failed(boolean first) {
    try {
      if (first) throw new A();
      throw new B();
    } catch (A | B problem) {
      return (Tag<Integer>) problem;
    }
  }
}
