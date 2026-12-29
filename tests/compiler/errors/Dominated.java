class Dominated {
  int length(Object value) {
    return switch (value) {
      case CharSequence s -> s.length();
      case String s when s.isEmpty() -> -1;
      default -> 0;
    };
  }
}
