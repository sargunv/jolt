import com.squareup.javapoet.CodeBlock;
import com.squareup.javapoet.JavaFile;
import com.squareup.javapoet.MethodSpec;
import com.squareup.javapoet.TypeSpec;
import java.util.List;
import javax.lang.model.element.Modifier;

class Poet {
    public static void main(String[] args) throws Exception {
        CodeBlock sum = List.of(2, 10, 30).stream()
                .map(n -> CodeBlock.of("$L", n))
                .collect(CodeBlock.joining(" + "));
        MethodSpec main = MethodSpec.methodBuilder("main")
                .addModifiers(Modifier.PUBLIC, Modifier.STATIC)
                .addParameter(String[].class, "args")
                .addStatement("$T.out.println($S + ($L))", System.class, "sum = ", sum)
                .build();
        TypeSpec program = TypeSpec.classBuilder("Generated")
                .addModifiers(Modifier.PUBLIC, Modifier.FINAL)
                .addMethod(main)
                .build();
        JavaFile source = JavaFile.builder("example", program).build();
        if (!source.toJavaFileObject().getCharContent(false).toString().equals(source.toString())) {
            throw new AssertionError("inconsistent generated source");
        }
        System.out.print(source);
    }
}
