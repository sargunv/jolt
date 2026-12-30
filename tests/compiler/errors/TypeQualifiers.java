import java.lang.annotation.ElementType;
import java.lang.annotation.Target;

@Target(ElementType.TYPE_USE)
@interface Mark {}

@Target(ElementType.TYPE_USE)
@interface Other {}

@Target(ElementType.TYPE_USE)
@interface Detail {
  int value();

  String text() default "";

  Class<?> type() default int.class;

  char[] chars() default {};
}

@Target(ElementType.TYPE_USE)
@interface Group {
  byte code();

  ElementType target();

  Detail[] details();
}

class TypeQualifiers {
  static class Nested<T> {}

  @Mark java.lang.String field;
  java.util.List<@Mark java.lang.String> values;
  java.@Mark lang.String text;
  java.util.List<? extends @Mark TypeQualifiers.Nested<?>[]> nested;
  @Mark @Other TypeQualifiers.Nested<String>[] array;
  java.util.@Mark Map.Entry<String, String> entry;
  @Detail(1 + 2) java.lang.String folded;
  @Detail(value = 2, text = "a\n\"é", type = String[].class, chars = {'a', '\''})
  java.lang.String escaped;
  @Group(code = -2, target = ElementType.FIELD, details = @Detail(4)) java.lang.String grouped;
  java.util.List<@Detail(5) TypeQualifiers.Nested<String>> annotated;
}
