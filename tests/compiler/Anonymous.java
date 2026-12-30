class Anonymous {
  interface Source<T> {
    T read();
  }

  Source<String> message(String prefix) {
    return new Source<>() {
      public String read() {
        return prefix + "!";
      }
    };
  }

  static int nested(int n) {
    return new Object() {
      class Handler {
        int read() {
          return n;
        }
      }

      Handler handler = new Handler();
    }.handler.read();
  }

  static int run(int n) {
    class Pair<T> {
      final T first;

      Pair(T first) {
        this.first = first;
      }
    }
    Pair<? super Integer> value = new Pair<>(n) {};
    return nested((int) value.first);
  }
}
