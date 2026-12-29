class Counter {
  private int value;

  Counter() {
    this(1);
  }

  Counter(int value) {
    this.value = value;
  }

  int add(int n) {
    return value = value + n;
  }
}
