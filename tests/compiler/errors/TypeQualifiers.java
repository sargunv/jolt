import java.lang.annotation.ElementType;
import java.lang.annotation.Target;

@Target(ElementType.TYPE_USE)
@interface Mark {}

@Target(ElementType.TYPE_USE)
@interface Other {}

class TypeQualifiers {
  static class Nested<T> {}

  @Mark java.lang.String field;
  java.util.List<@Mark java.lang.String> values;
  java.@Mark lang.String text;
  java.util.List<? extends @Mark TypeQualifiers.Nested<?>[]> nested;
  @Mark @Other TypeQualifiers.Nested<String>[] array;
  java.util.@Mark Map.Entry<String, String> entry;
}
