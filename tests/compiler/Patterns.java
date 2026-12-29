import java.util.List;

class Patterns {
  interface Source {}
  interface Base {}
  interface Sink extends Base {}
  static class First implements Source, Sink {}
  static class Second implements Source, Sink {}

  static Object choose(boolean first) {
    return first ? new First() : new Second();
  }

  static boolean matches(List<String> items, Object input) {
    return items.get(0) instanceof String && input instanceof int[] && choose(true) instanceof Sink;
  }
}
