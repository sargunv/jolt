import java.io.IOException;
import java.io.InputStream;

class Exceptions {
  void write(int first, int second) throws IOException, InterruptedException {}

  void copy(InputStream input) {
    write(input.read(), input.read());
    throw new IOException();
  }

  void absent(java.util.Optional<String> value) {
    value.orElseThrow(IOException::new);
    value.orElseThrow(() -> new java.io.EOFException());
    value.<Exception>orElseThrow(IllegalStateException::new);
  }

  interface Read<T, E extends Exception> { T read(String key) throws E; }
  static <T, E extends Exception> T fetch(Read<T, E> reader) throws E {
    return reader.read("key");
  }
  static <T> T identity(T value) { return value; }

  String test() {
    return identity(fetch(key -> { throw new IOException(key); }));
  }
}

class Later {
  void run() throws Exception {
    try {} catch (IOException impossible) {}
  }
}
