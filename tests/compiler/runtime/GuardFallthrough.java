class GuardFallthrough {
  record Box(Object item) {}

  static int checks;

  static boolean test() {
    checks++;
    return false;
  }

  static int count(Object input) {
    int n = 0;
    switch (input) {
      case String _:
        n++;
      case Box(String _) when test():
        n++;
      case Box(Integer _):
        n++;
      default:
        n++;
    }
    return n;
  }

  public static void main(String[] args) {
    assert count("text") == 4;
    assert checks == 0;
    assert count(new Box("text")) == 1;
    assert checks == 1;
    assert count(new Box(42)) == 2;
    assert checks == 1;
  }
}
