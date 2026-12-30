import java.io.IOException;

class PreciseRethrow {
  void read() throws IOException {
    try {
      throw new IOException();
    } catch (Exception failure) {
      try {
        throw failure;
      } catch (InterruptedException other) {}
    }
  }
}
