class Unrelated {
  record Key<T>(T key) {
    <U> Key(U value, int index) {
      this(value);
    }
  }
}
