import java.io.IOException;

class InitializerFailure {
  static int read() throws IOException {
    return 0;
  }

  final int value = read();
  static int other = read();

  static class Nested {
    void run() {
      read();
    }
  }
}
