import java.lang.annotation.ElementType;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.annotation.Target;

@Retention(RetentionPolicy.RUNTIME)
@Target({ElementType.TYPE, ElementType.METHOD, ElementType.FIELD, ElementType.PARAMETER})
@interface ApiLabel {
  String value();
  Class<?> type() default String.class;
  int[] numbers() default {1, 2, 3};
}

@interface SourceInfo {
  ApiLabel label() default @ApiLabel("source");
}

@ApiLabel(value = "example", type = int[].class, numbers = 7)
@SourceInfo
class Labels {
  @ApiLabel("field") static final int VALUE = 1;

  @Deprecated(since = "1", forRemoval = true)
  @ApiLabel("method")
  static <T> T id(@ApiLabel("param") T value) {
    return value;
  }
}

@java.lang.annotation.Repeatable(Tags.class)
@interface Tag {
  int value();
}

@interface Tags {
  Tag[] value();
}

@Tag(2)
@Tag(4)
class Tagged {
  static Class<?> array() {
    return int[][].class;
  }
}

@Retention(RetentionPolicy.RUNTIME)
@Target({ElementType.TYPE_USE, ElementType.METHOD, ElementType.PARAMETER})
@interface Used {
  int value();
}

interface Echo<T> {
  T echo(T value);
}

class Echoing implements Echo<String> {
  @Override
  @Used(1)
  public String echo(@Used(2) final String value) {
    return value;
  }
}

@Target(ElementType.TYPE_PARAMETER)
@interface ParameterLabel {}

class Parameters<@SourceInfo @ParameterLabel T> {
  <@SourceInfo @ParameterLabel U> U echo(U value) {
    return value;
  }
}
