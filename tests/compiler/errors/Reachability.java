class Reachability {
  int target(boolean again) {
    outer: do {
      do {
        continue outer;
      } while (again);
      return 1;
    } while (again);
    return 2;
  }

  int cleanup() {
    while (true) {
      try {
        break;
      } finally {
        return 1;
      }
    }
    return 2;
  }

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
