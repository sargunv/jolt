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

class StaticBoundary {
  void test(int value) {
    class Local {
      static int run() {
        class Nested {
          int read() {
            return value;
          }
        }
        return new Nested().read();
      }
    }
  }
}
