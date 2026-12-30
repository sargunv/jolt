class Reachability {
  void nested() {
    {
      return;
      int dead = 1;
    }
    int recovered = 2;
  }

  int exits() {
    while (false) {}
    for (; false; ) System.gc();
  }
}
