import java.io.IOException;
import java.io.StringReader;

class Resources implements AutoCloseable {
  public void close() throws IOException {
    throw new IOException("close");
  }

  static int count() {
    Resources r = new Resources();
    try (r; var input = new StringReader("x")) {
      if (input.read() == 'x') throw new IOException("read");
      return 0;
    } catch (IOException failure) {
      return failure.getSuppressed().length;
    }
  }
}

class Bounded {
  static <T extends CharSequence & java.io.Closeable> int length(T text) throws IOException {
    try (text) {
      return text.length();
    }
  }

  static <T extends Object & AutoCloseable> AutoCloseable choose(boolean first, T a, T b) {
    return first ? a : b;
  }
}
