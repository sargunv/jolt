class Initializers {
  static int first = Initializers.second;
  static int second = 42;
  int before = this.after;
  int after = second;

  static int beforeBlank = Initializers.blank;
  static final int blank;
  static { blank = 42; }

  int beforeFinal = this.initialized;
  final int initialized = second;
}

class WithParameters {
  int value;

  {
    int start = 10;
    value = start;
  }

  WithParameters(long n,
      int inc) {
    value = value + inc;
  }
}

class CallLines extends WithParameters {
  final int code = 7;

  CallLines(int n) {
    super(1,
        Math.abs(n));
  }

  int read(CallLines other) {
    return
        other.code;
  }

  static Object nested = new Object() {
    { System.out.println("created"); }
    java.util.function.Supplier<String> text(Object value) {
      return
          value::toString;
    }
  };
}
