import java.lang.annotation.*;
import java.util.function.UnaryOperator;

interface Factory<T> {
  T get(String name);
}

class BridgeMetadata implements Factory<String> {
  @Retention(RetentionPolicy.RUNTIME)
  @Target(ElementType.TYPE_USE)
  @interface Label { int value(); }

  public String get(@Label(1) String name) {
    UnaryOperator<String> f = (@Label(2) String input) -> input;
    return f.apply(name);
  }

  public static void main(String[] args) {
    int methods = 0;
    for (var method : BridgeMetadata.class.getDeclaredMethods()) {
      if (method.getName().equals("main")) continue;
      var labels = method.getAnnotatedParameterTypes()[0].getAnnotationsByType(Label.class);
      assert labels.length == 1;
      if (method.isBridge()) {
        assert labels[0].value() == 1;
        methods |= 1;
      } else if (method.isSynthetic()) {
        assert labels[0].value() == 2;
        methods |= 2;
      } else {
        assert labels[0].value() == 1;
        methods |= 4;
      }
    }
    assert methods == 7;
  }
}
