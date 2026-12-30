class Anonymous {
  interface Source<T> {
    T read();
  }

  interface Label<T> extends Source<T> {}

  static Source<? extends CharSequence> label() {
    return new Label<>() {
      public CharSequence read() { return "label"; }
    };
  }

  static <T> T read(Source<T> source) {
    return source.read();
  }

  static String inferred(String value) {
    return read(new Source<>() {
      public String read() {
        return value;
      }
    });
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
    assert label().read().length() == 5;
    assert inferred("ok").equals("ok");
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
