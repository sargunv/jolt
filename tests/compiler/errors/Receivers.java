import java.lang.annotation.*;

@Target(ElementType.PARAMETER)
@interface Argument {}

class Receivers<T> {
  Object outer = T.this;
  Object parent = T.super.toString();
  Class<?> array = T[][].class;

  static class Static {
    Object invalid = Receivers.super.toString();
  }

  void read(@Argument Receivers<T> this) {}
  <T> void shadow(Receivers<T> this) {}

  class Nested {
    Nested(Receivers<T> this) {}
    void check(Nested Receivers.this) {}
  }

  static void local() {
    class Local {
      Local(Receivers Receivers.this) {}
    }
  }
}

@Target(ElementType.TYPE_USE)
@interface Dimension {}

class Duplicates {
  int @Dimension @Dimension [] values;
}

@Target({})
@interface Nowhere {}

class InvalidParameters<@Nowhere T, @Argument U> {
  <@Argument V> V echo(V value) { return value; }
}

record Generated(@SafeVarargs int... values) {}
record Explicit(@SafeVarargs int... values) {
  public int[] values() { return values; }
}
