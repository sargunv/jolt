import java.io.IOException;

class PreciseRethrow {
  void narrow() throws java.io.EOFException {}
  void broad() throws IOException {}
  void other() throws InterruptedException {}

  Object anonymous() {
    broad();
    return new Object() {
      int value = readValue();
    };
  }

  static int readValue() throws InterruptedException {
    return 0;
  }

  static class Construction {
    int value = readValue();

    Construction() {
      this(0);
    }

    Construction(int i) throws IOException {
      readValue();
      super();
    }
  }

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
