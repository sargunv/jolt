class LocalMetadata {
  static final int value = switch (0) {
    default -> {
      class Local {
        int get() {
          var type = Local.class;
          assert type.isLocalClass();
          assert type.getEnclosingClass() == LocalMetadata.class;
          assert type.getEnclosingMethod() == null;
          assert type.getEnclosingConstructor() == null;
          return 42;
        }
      }
      yield new Local().get();
    }
  };

  public static void main(String[] args) {
    assert value == 42;
  }
}
