import java.lang.annotation.ElementType;
import java.lang.annotation.Target;

@Target(ElementType.TYPE_USE)
@interface Mark {}

class TypeQualifiers {
  @Mark java.lang.String field;
  java.util.List<@Mark java.lang.String> values;
  java.@Mark lang.String text;
}
