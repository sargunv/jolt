class Capture {
  interface Read {
    int get();
  }

  Read read(int value) {
    Read current = () -> value;
    value = 42;
    return current;
  }
}
