enum EnumInitialization {
  FIRST {
    int value = SECOND.ordinal();
  },
  SECOND;

  static int initial = EnumInitialization.count;
  static final int copy = EnumInitialization.LIMIT;
  static int count;
  static final int LIMIT = 10;

  Runnable task = () -> System.out.println(count);

  EnumInitialization() {
    Runnable action = () -> System.out.println(count);
  }
}
