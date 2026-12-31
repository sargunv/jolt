interface Bound<T> {}
interface Left { default int value() { return 1; } }
interface Right { default int value() { return 2; } }
interface Getter<T> { T get(); }
class Parent { public int get() { return 1; } }

class Circular<X extends Y, Y extends Z, Z extends Y> {}
class TailCycle<X extends Bound<X> & Y, Y extends X> {}
class Repeated<T extends Bound<T> & Bound<T>> {}
class Conflicting<T extends Bound<String> & Bound<Integer>> {}
class Incompatible<T extends Parent & Getter<String>> {}
class Ambiguous<T extends Left & Right> {}

class IntersectionBounds<T> {
  <U extends T & Bound<U>> void first() {}
  <U extends Left & T> void last() {}
  <U extends Number & String> void nonInterface() {}

  void casts(Object obj) {
    var a = (Left & Right) obj;
    Object b = (T & Bound<String>) obj;
    Object c = (Bound<String> & Bound<Integer>) obj;
    Object d = (Runnable & Number[]) obj;
  }
}
