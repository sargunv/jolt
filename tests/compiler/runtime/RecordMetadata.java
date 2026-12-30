import java.lang.annotation.ElementType;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.annotation.Target;
import java.lang.reflect.AnnotatedParameterizedType;
import java.util.List;

@Target(ElementType.TYPE_USE)
@Retention(RetentionPolicy.RUNTIME)
@interface Label {
  int value();
}

record Entry(List<@Label(1) String> keys, int @Label(2) [] counts) {
  Entry {}
}

class RecordMetadata {
  public static void main(String[] args) throws Exception {
    var ctor = Entry.class.getDeclaredConstructor(List.class, int[].class);
    var params = ctor.getAnnotatedParameterTypes();
    var keys = (AnnotatedParameterizedType) params[0];
    var key = keys.getAnnotatedActualTypeArguments()[0];
    assert key.getAnnotation(Label.class).value() == 1;
    assert params[1].getAnnotation(Label.class).value() == 2;
  }
}
