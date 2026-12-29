import java.io.IOException;
import java.io.InputStream;

class Exceptions {
  void write(int first, int second) throws IOException, InterruptedException {}

  void copy(InputStream input) {
    write(input.read(), input.read());
    throw new IOException();
  }
}
