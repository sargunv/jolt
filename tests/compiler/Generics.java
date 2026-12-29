import java.util.List;

class Generics<T extends Number & Comparable<T>> {
  List<? extends T[]> values;
  List<? super T> sink;
  T value;

  Generics(T value) {
    this.value = value;
  }

  T get() {
    return value;
  }

  static <U extends Comparable<U>, X extends Exception> U first(U[] items) throws X {
    return items[0];
  }
}

class Integers extends Generics<Integer> {
  Integers(Integer n) {
    super(n);
  }

  Integer get() {
    return 42;
  }
}
