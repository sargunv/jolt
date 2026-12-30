sealed interface Choice permits Pick {}

final class Pick implements Choice {
  Runnable cast(Choice value) {
    return (Runnable) value;
  }
}

class Operators {
    boolean same(String s, Integer n) { return s == n; }
    boolean both(Integer n) { return true && n; }
    int invert(String s) { return ~s; }
    boolean independent() { return missing || (true && 3) || other; }
}
