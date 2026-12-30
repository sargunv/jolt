import java.lang.annotation.*;

@Target(ElementType.PARAMETER)
@interface Argument {}

class Receivers<T> {
  void read(@Argument Receivers<T> this) {}
  <T> void shadow(Receivers<T> this) {}

  class Nested {
    Nested(Receivers<T> this) {}
    void check(Nested Receivers.this) {}
  }
}

@Target(ElementType.TYPE_USE)
@interface Dimension {}

class Duplicates {
  int @Dimension @Dimension [] values;
}
