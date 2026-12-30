package a.b;

public class Example {}

interface I {}

abstract class Ab\u0063 {}

class PackageTypes {
  static class Parent<T> {}

  interface Bound {}
}

class SamePackage<T extends PackageTypes.Bound> extends PackageTypes.Parent<T> {}
