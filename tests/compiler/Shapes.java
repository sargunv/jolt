class Shapes {
  sealed interface Shape permits Box, Round {}
  record Box(int edge) implements Shape {}
  abstract static sealed class Round implements Shape {}
  static final class Circle extends Round {}
  static non-sealed class Oval extends Round {}

  static int size(Shape shape) {
    return switch (shape) {
      case Box box -> box.edge();
      case Circle c -> 1;
      case Oval o -> 2;
    };
  }

  static int run() {
    return size(new Box(7)) + size(new Circle()) + size(new Oval());
  }
}
