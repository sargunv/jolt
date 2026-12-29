class Initializers {
  static int first = Initializers.second;
  static int second = 42;
  int before = this.after;
  int after = second;
}

class WithParameters {
  int value;

  {
    int start = 10;
    value = start;
  }

  WithParameters(long n, int inc) {
    value = value + inc;
  }
}
