import java.lang.classfile.Attributes;
import java.lang.classfile.ClassFile;
import java.lang.classfile.TypeAnnotation.TargetType;
import java.lang.classfile.TypeAnnotation.TypeArgumentTarget;
import java.lang.classfile.TypeAnnotation.TypePathComponent.Kind;

class ConstructorMetadata {
  class Inner<T> {}

  <T> ConstructorMetadata() {}

  static Object create() {
    return new <ConstructorMetadata.Inner<@Label(4) String>> ConstructorMetadata();
  }

  public static void main(String[] args) throws Exception {
    var bytes = ConstructorMetadata.class.getResourceAsStream("ConstructorMetadata.class");
    var model = ClassFile.of().parse(bytes.readAllBytes());
    for (var method : model.methods()) {
      if (!method.methodName().equalsString("create")) continue;
      var code = method.code().orElseThrow();
      var attribute = code.findAttribute(Attributes.runtimeVisibleTypeAnnotations()).orElseThrow();
      var annotation = attribute.annotations().getFirst();
      var target = (TypeArgumentTarget) annotation.targetInfo();
      assert target.targetType() == TargetType.CONSTRUCTOR_INVOCATION_TYPE_ARGUMENT;
      assert target.typeArgumentIndex() == 0;
      var path = annotation.targetPath();
      assert path.size() == 2;
      assert path.getFirst().typePathKind() == Kind.INNER_TYPE;
      assert path.getLast().typePathKind() == Kind.TYPE_ARGUMENT;
      assert path.getLast().typeArgumentIndex() == 0;
      return;
    }
    throw new AssertionError();
  }
}
