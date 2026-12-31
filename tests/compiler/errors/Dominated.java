class Dominated {
  int length(Object value) {
    return switch (value) {
      case CharSequence s -> s.length();
      case String s when s.isEmpty() -> -1;
      default -> 0;
    };
  }
}

class NestedDominance {
  record Cell(Object item) {}
  record Packet(Cell cell) {}

  int read(Packet packet) {
    return switch (packet) {
      case Packet(Cell(CharSequence value)) -> 1;
      case Packet(Cell(String value)) -> 2;
      default -> 3;
    };
  }
}
