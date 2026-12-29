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
