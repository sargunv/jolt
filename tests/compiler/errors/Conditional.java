record Conditional(int value) {
  Conditional(int value) {
    try {
      return;
    } finally {
      if (value >= 0) this.value = value;
    }
  }
}
