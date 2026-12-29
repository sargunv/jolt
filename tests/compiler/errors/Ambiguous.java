class Ambiguous {
  interface Parse {
    int parse(String text);
  }

  interface Measure {
    int length(String text);
  }

  void accept(Parse parse) {}

  void accept(Measure measure) {}

  void test() {
    accept(String::length);
  }
}
