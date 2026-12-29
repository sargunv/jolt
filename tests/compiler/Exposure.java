interface Label {
  CharSequence label(long id);
}

class Hidden {
  public String label(long id) {
    return "key";
  }

  public void reset() {}
}

public class Exposure extends Hidden implements Label {
  public int select(int n) {
    return n > 4
        ? n + 1
        : n - 2;
  }
}

class Specialized implements Label {
  public String label(long id) {
    return "key";
  }
}
