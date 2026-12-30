interface Label {
  CharSequence label(long id);
}

class Hidden {
  @Deprecated(since = "2")
  public @At(32) String label(@At(33) final long id) {
    return "key";
  }

  public void reset() {}
}

public class Exposure extends Hidden implements Label {
  public int select(int n) {
    return n > 4
        ? n + 1
        : n - 2;
  }
}

class Specialized implements Label {
  public String label(long id) {
    return "key";
  }
}

class NestedChoice {
  static class Numbers extends LastNumber {}
}

class BoxedValue<T> {
  public final T get() {
    return null;
  }
}

interface Words {
  String[] get();
}

class WordList extends BoxedValue<String[]> implements Words {}

class Dispatch {
  static class Raw extends Generic {}

  static class Generic<E extends Generic<E>> implements Action<E> {
    public void run(E value) {}
  }

  interface Action<T> {
    void run(T value);
  }

  static class Base {
    <T extends Appendable & java.io.Serializable> void append(T item) {}
  }

  static class Derived extends Base {
    @Override
    <T extends java.io.Serializable & Appendable> void append(T item) {}
  }
}

interface Named {
  default String name() { return ""; }
}

abstract class NameSource {
  public abstract Object name();
}

abstract class NamedSource extends NameSource implements Named {
  int length() {
    return name().length();
  }
}

abstract class Pair<T> {
  abstract String join(T arg);

  String join(String arg) {
    return arg;
  }

  static String run(Pair<String> pair) {
    return pair.join("first");
  }
}
