record WrongName(int x) {
  WrongName(int y) {
    this.x = y;
  }
}

record WrongType<T>(T value) {
  WrongType(Object value) {
    this.value = null;
  }
}

record MissingDelegation(int x) {
  MissingDelegation() {
    this.x = 0;
  }
}

record HiddenAccessor(int x) {
  int x() {
    return x;
  }
}

record OutOfOrder(int number, String text) {
  @Override public static String text() { return null; }

  OutOfOrder(int wrong, String text) {
    this.number = wrong;
    this.text = text;
  }

  @Override public <T> T number() { return null; }
}
