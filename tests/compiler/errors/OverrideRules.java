class OverrideRules {
  interface Label {
    String text();
  }

  static class Parent {
    public Number count() { return 1; }
    String text() { return ""; }
    void clear() {}
    static void save() {}
  }

  static class Child extends Parent implements Label {
    public String count() { return ""; }
    static void clear() {}
    void save() {}
  }

  interface Writer {
    void write() throws java.io.IOException;
  }

  static class BadWriter implements Writer {
    public void write() throws Exception {}
  }

  interface Identity {
    default int hashCode() { return 0; }
  }

  interface Source {
    <T> T get();
  }

  abstract static class Numbers implements Source {
    public abstract <N extends Number> N get();
  }

  static class Box<T> {}
  static class Lists<T> extends Box<java.util.List<T>> {}

  interface Boxes {
    Box<java.util.List<?>> box();
  }

  abstract static class Unknown implements Boxes {
    public abstract Lists<?> box();
  }
}
