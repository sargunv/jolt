class EmptyScope {
  static class java {}
  java.lang.String text;
}

class Param<java> {
  java.util.List list;
}

class Baseline {
  private static class Hidden {}
  class Child extends Baseline {
    Hidden enclosing;
    Child.Hidden inherited;
  }
}

class Read extends Baseline {
  Hidden simple;
  Read.Hidden inherited;
  Baseline.Hidden direct;
}

class Holder<T extends Holder<T>> {
  private class Hidden {}
  T.Hidden fromBound;
  Holder.Hidden visible;
  Holder<String>.Missing missing;
}
