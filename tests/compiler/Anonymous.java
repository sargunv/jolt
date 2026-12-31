class Anonymous {
  class Base<T> {
    Base(long id, final T value) {}
  }

  Object forwarded(Anonymous owner) {
    return owner.new Base<String>(1L, "ok") {};
  }

  void checkOwner() {
    class Local {
      Anonymous owner() { return Anonymous.this; }
    }
    class Child extends Anonymous {
      void check() {
        java.util.function.Supplier<Local> factory = Local::new;
        assert new Local() {}.owner() == Anonymous.this;
        assert factory.get().owner() == Anonymous.this;
      }
    }
    new Child().check();
  }

  interface Source<T> {
    T read();
  }

  interface Label<T> extends Source<T> {}

  interface Factory<T> {
    record Key(int id) {}
    T get(Key key);
  }

  static Factory<Integer> factory() {
    return new Factory<>() {
      public Integer get(Key key) { return key.id(); }
    };
  }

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
    class Handler {
      int read() { return -1; }
    }
    assert new Handler().read() == -1;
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
    new Anonymous().checkOwner();
    assert factory().get(new Factory.Key(n)) == n;
    assert label().read().length() == 5;
    assert inferred("ok").equals("ok");
    class Pair<T> {
      final T first;

      Pair(T first) {
        this.first = first;
      }
    }
    Pair<Source<Integer>> pair = new Pair<>(new Source<Integer>() {
      public Integer read() { return n; }
    }) {};
    assert pair.first.read() == n;
    Pair<Source<Integer>> inferred = new Pair<>(new Source<>() {
      public Integer read() { return n; }
    }) {};
    assert inferred.first.read() == n;
    Pair<Source<Integer>> explicit = new Pair<Source<Integer>>(new Source<>() {
      public Integer read() { return n; }
    }) {};
    assert explicit.first.read() == n;
    Pair<? super Integer> value = new Pair<>(n) {};
    return nested((int) value.first);
  }
}
