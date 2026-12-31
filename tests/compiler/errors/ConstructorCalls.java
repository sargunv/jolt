class ConstructorCalls {
  { this(1); }
  void outside() { super(); }
  Runnable action = () -> this(1);

  ConstructorCalls(int n) {
    hashCode();
    if (n == 0) return;
    super();
  }

  ConstructorCalls() {
    { super(); }
    this(0);
    super();
  }
}
