import java.util.Date;

class Legacy {
  /** @deprecated Use current instead. */
  static int previous, original;

  /// @deprecated Markdown does not set the classfile attribute.
  static int current;

  @Deprecated(forRemoval = true)
  static void old(String name) {}

  void self() {
    old("local");
  }
}

class Deprecation {
  int read(Date date) {
    Legacy.old("client");
    return date.getYear() + Legacy.previous;
  }

  @SuppressWarnings("removal")
  void quiet() {
    Legacy.old("quiet");
  }

  @Override
  protected void finalize() throws Throwable {
    super.finalize();
  }
}
