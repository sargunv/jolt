@FunctionalInterface
interface NoAction {
  private void helper() {}
  boolean equals(Object other);
}

@FunctionalInterface
interface TwoActions {
  void read();
  void write();
}

interface Action {
  default Object clone() { return null; }
  void run();
}

class Functional {
  Action action = () -> {};
}
