import java.io.IOException;

class PreciseRethrow {
  void narrow() throws java.io.EOFException {}
  void broad() throws IOException {}
  void other() throws InterruptedException {}

  void subsumed() {
    try {
      narrow();
      broad();
    } catch (Exception failure) {
      throw failure;
    }
  }

  void alternatives() {
    try {
      narrow();
      other();
    } catch (IOException | InterruptedException failure) {
      throw failure;
    }
  }

  void duplicate() {
    try {
      broad();
      other();
    } catch (IOException first) {
    } catch (java.io.EOFException | InterruptedException second) {}
  }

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
