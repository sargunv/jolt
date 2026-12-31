package a.b;

public class Example {
  public Object state(java.lang.management.ThreadInfo info) {
    return info.getThreadState();
  }
}

interface I {}

abstract class Ab\u0063 {}

class PackageTypes {
  static class Parent<T> {}

  interface Bound {}
}

class SamePackage<T extends PackageTypes.Bound> extends PackageTypes.Parent<T> {}
