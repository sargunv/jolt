import java.io.IOException;
import java.io.StringReader;

class Resources implements AutoCloseable {
  public void close() throws IOException {
    throw new IOException("close");
  }

  static int transfer(boolean skip) throws IOException {
    final int value;
    try (var input = new StringReader("x")) {
      if (skip) {
        value = input.read();
        return value;
      }
    }
    value = 0;
    return value;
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

class InitializerThrows {
  static class Parent {
    <X extends Exception> Parent(X failure) throws X {}
  }

  static int read() throws IOException {
    return 1;
  }

  static int waitForValue() throws InterruptedException {
    return 2;
  }

  Object value = new Object() {
    int first = read();
    int second = waitForValue();
  };

  InitializerThrows() throws IOException, InterruptedException {
    this(0);
  }

  InitializerThrows(int i) throws IOException, InterruptedException {}

  InitializerThrows(long i) throws Exception {}

  Object create() throws IOException {
    return new Parent(new IOException()) {};
  }

  Object capture() throws IOException {
    try {
      read();
      return null;
    } catch (Exception failure) {
      return new Object() {
        {
          if (read() == 0) throw failure;
        }
      };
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

abstract class CombinedThrows implements CombinedRead, CombinedWrite {
  void call() {
    try {
      run();
    } catch (IOException e) {
      System.out.println(e);
    }
  }

  CombinedTask task() {
    return this::run;
  }

  void reassigned(boolean again) throws Exception {
    try {
      throw new IOException();
    } catch (Exception failure) {
      try {
        if (again) throw failure;
      } catch (InterruptedException other) {
        return;
      }
      failure = new InterruptedException();
    }
  }
}

interface CombinedRead { void run() throws IOException, InterruptedException; }
interface CombinedWrite { void run() throws IOException, ReflectiveOperationException; }
interface CombinedTask { void run() throws IOException; }

class InheritedCalls {
  interface Read {
    CharSequence value() throws IOException;
    <T> Number count(T value) throws IOException;
    <E extends Exception> void fail(E e) throws E, ReflectiveOperationException;
  }

  interface Write {
    String value() throws InterruptedException;
    <U> Integer count(U value) throws InterruptedException;
    <F extends Exception> void fail(F e) throws F, InterruptedException;
  }

  interface Both extends Read, Write {}

  static java.util.function.Function<String, Integer> counter(Both both) {
    return both::count;
  }

  static void fail(Both both) throws IOException {
    both.fail(new IOException());
  }

  static <T extends Read & Write> String text(T source) {
    java.util.function.Supplier<String> get = source::value;
    return source.value() + get.get();
  }

  static <T extends Write & Read> String reverse(T source) {
    java.util.function.Supplier<String> get = source::value;
    return source.value() + get.get();
  }
}
