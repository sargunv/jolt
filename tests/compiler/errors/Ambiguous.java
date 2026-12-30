class Ambiguous {
  interface Parse {
    int parse(String text);
  }

  interface Measure {
    int length(String text);
  }

  void accept(Parse parse) {}

  void accept(Measure measure) {}

  int read(String value) {
    return 1;
  }

  int read(Integer value) {
    return 2;
  }

  void choose(String value) {}
  void choose(CharSequence value) {}
  void choose(Integer value) {}

  void test() {
    choose(null);
    accept(String::length);
    String text = read(null);
  }
}
