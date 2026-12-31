import java.io.IOException;
import java.io.StringReader;

class ProtectedScopes {
  void lock(int n) {
    synchronized (n) { missing(); }
    synchronized (null) {}
    synchronized (System.gc()) {}
  }

  void open() {
    try (var reader = new StringReader("")) {
      reader = null;
      Runnable reset = () -> reader = null;
    } finally {
      reader.close();
    }
  }

  void read(int count) {
    try {
      throw new IOException();
    } catch (IOException count) {
      missing();
    }
    try {
      throw new IOException();
    } catch (String | IOException failure) {
      failure.getMessage();
    }
  }
}
