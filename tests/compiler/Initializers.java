class Initializers {
  static int first = Initializers.second;
  static int second = 42;
  int before = this.after;
  int after = second;
}
