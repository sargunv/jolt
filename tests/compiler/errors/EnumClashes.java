enum EnumClashes {
  FIRST,
  SECOND;

  static int FIRST;

  static EnumClashes[] values() {
    return null;
  }

  static EnumClashes valueOf(String name) {
    return FIRST;
  }
}
