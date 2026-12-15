import java.lang.classfile.Annotation;
import java.lang.classfile.AnnotationValue;
import java.lang.classfile.AttributedElement;
import java.lang.classfile.Attributes;
import java.lang.classfile.ClassFile;
import java.lang.classfile.TypeAnnotation;
import java.lang.classfile.constantpool.ClassEntry;
import java.lang.module.ModuleDescriptor;
import java.lang.reflect.AccessFlag;
import java.net.URL;
import java.net.URLClassLoader;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;

// Run with -Xverify:all. Resolve every emitted class, including classes that main
// doesn't touch. Reading members forces verification without running <clinit>.
public class Inspect {
    public static void main(String[] args) throws Exception {
        Path root = Path.of(args[0]);
        var api = new ArrayList<String>();
        var entries = new URL[args.length];
        for (int i = 0; i < args.length; i++) entries[i] = Path.of(args[i]).toUri().toURL();
        try (var loader = new URLClassLoader(entries, ClassLoader.getPlatformClassLoader());
                var files = Files.walk(root)) {
            for (Path file : files.filter(p -> p.toString().endsWith(".class")).toList()) {
                var model = ClassFile.of().parse(file);
                String owner = model.thisClass().asInternalName();
                if (!root.resolve(owner + ".class").equals(file)) {
                    throw new IllegalArgumentException("wrong class path for " + owner + ": " + file);
                }
                // A module descriptor is not a loadable class. Validate it with
                // the module system and compare every directive, including flags,
                // target modules and provider order, independent of pool indices.
                if (owner.equals("module-info")) {
                    try (var bytes = Files.newInputStream(file)) {
                        var module = ModuleDescriptor.read(bytes);
                        api.add(owner + " " + model.majorVersion() + "." + model.minorVersion()
                                + " " + model.flags().flagsMask() + " " + module.name()
                                + " " + module.modifiers().stream().sorted().toList()
                                + " " + module.rawVersion() + " " + module.mainClass() + metadata(model));
                        for (var r : module.requires()) {
                            api.add("requires " + r.name() + " " + r.modifiers().stream().sorted().toList()
                                    + " " + r.rawCompiledVersion());
                        }
                        for (var e : module.exports()) {
                            api.add("exports " + e.source() + " " + e.modifiers().stream().sorted().toList()
                                    + " " + e.targets().stream().sorted().toList());
                        }
                        for (var o : module.opens()) {
                            api.add("opens " + o.source() + " " + o.modifiers().stream().sorted().toList()
                                    + " " + o.targets().stream().sorted().toList());
                        }
                        module.uses().forEach(service -> api.add("uses " + service));
                        module.provides().forEach(p -> api.add("provides " + p.service() + " " + p.providers()));
                    }
                    continue;
                }
                var type = Class.forName(owner.replace('/', '.'), false, loader);
                if (type.getClassLoader() != loader) {
                    throw new IllegalStateException("platform class shadows " + file);
                }
                type.getDeclaredMethods();
                type.getDeclaredConstructors();
                type.getDeclaredFields();
                // An enum switch may use a compiler-generated mapping class.
                // Verify it above. Its existence is an implementation choice.
                // A package descriptor is synthetic too, but its annotations
                // are part of the package API, including CLASS retention.
                if (model.flags().has(AccessFlag.SYNTHETIC)
                        && !owner.endsWith("/package-info")) continue;

                api.add(owner + " class " + model.majorVersion() + "." + model.minorVersion()
                        + " " + model.flags().flagsMask() + " "
                        + model.superclass().map(ClassEntry::asInternalName).orElse("-")
                        + " " + model.interfaces().stream().map(ClassEntry::asInternalName).toList()
                        + metadata(model));
                // Each member must agree with its declaring class about its
                // InnerClasses entry, including static and visibility flags.
                if (type.isMemberClass()) {
                    api.add(owner + " member " + type.getDeclaringClass().getName() + " "
                            + type.getSimpleName() + " " + type.getModifiers() + " nest "
                            + type.getNestHost().getName());
                }
                // Component order determines the canonical constructor's arguments.
                // An empty Record attribute still distinguishes a zero-component record.
                model.findAttribute(Attributes.record()).ifPresent(record ->
                        api.add(owner + " record " + record.components().stream()
                                .map(c -> c.name() + " " + c.descriptor() + metadata(c)).toList()));
                model.findAttribute(Attributes.permittedSubclasses()).ifPresent(permits ->
                        api.add(owner + " permits " + permits.permittedSubclasses().stream()
                                .map(ClassEntry::asInternalName).toList()));
                for (var field : model.fields()) {
                    if (field.flags().has(AccessFlag.PRIVATE)) continue;
                    api.add(owner + " field " + field.flags().flagsMask() + " "
                            + field.fieldName() + " " + field.fieldType() + metadata(field)
                            + field.findAttribute(Attributes.constantValue())
                                    .map(a -> " = " + literal(a.constant().constantValue()))
                                    .orElse(""));
                }
                for (var method : model.methods()) {
                    if (method.flags().has(AccessFlag.PRIVATE)
                            || method.methodName().equalsString("<clinit>")) continue;
                    // javac may lower a qualified super access to a
                    // package-private static helper. Other compilers can
                    // use the JVM field or invocation instruction directly.
                    var flags = method.flags();
                    if (flags.has(AccessFlag.SYNTHETIC) && flags.has(AccessFlag.STATIC)
                            && !flags.has(AccessFlag.PUBLIC) && !flags.has(AccessFlag.PROTECTED)
                            && !flags.has(AccessFlag.BRIDGE)
                            && method.methodName().stringValue().matches("access\\$[0-9]+")) continue;
                    api.add(owner + " method " + method.flags().flagsMask() + " "
                            + method.methodName() + " " + method.methodType() + metadata(method)
                            + method.findAttribute(Attributes.exceptions())
                                    .map(a -> " throws " + a.exceptions().stream()
                                            .map(ClassEntry::asInternalName).toList())
                                    .orElse(""));
                }
            }
        }
        if (api.isEmpty()) throw new IllegalStateException("no classes under " + root);
        api.sort(null);
        api.forEach(System.out::println);
    }

    private static String metadata(AttributedElement element) {
        return element.findAttribute(Attributes.signature())
                .map(a -> " " + a.signature().stringValue()).orElse("")
                + element.findAttribute(Attributes.deprecated()).map(a -> " deprecated").orElse("")
                + element.findAttribute(Attributes.runtimeVisibleAnnotations())
                        .map(a -> " visible " + annotations(a.annotations())).orElse("")
                + element.findAttribute(Attributes.runtimeInvisibleAnnotations())
                        .map(a -> " invisible " + annotations(a.annotations())).orElse("")
                + element.findAttribute(Attributes.runtimeVisibleTypeAnnotations())
                        .map(a -> " visibleTypes " + typeAnnotations(a.annotations())).orElse("")
                + element.findAttribute(Attributes.runtimeInvisibleTypeAnnotations())
                        .map(a -> " invisibleTypes " + typeAnnotations(a.annotations())).orElse("")
                + element.findAttribute(Attributes.runtimeVisibleParameterAnnotations())
                        .map(a -> " visibleParams " + a.parameterAnnotations().stream()
                                .map(Inspect::annotations).toList()).orElse("")
                + element.findAttribute(Attributes.runtimeInvisibleParameterAnnotations())
                        .map(a -> " invisibleParams " + a.parameterAnnotations().stream()
                                .map(Inspect::annotations).toList()).orElse("")
                + element.findAttribute(Attributes.annotationDefault())
                        .map(a -> " default " + value(a.defaultValue())).orElse("");
    }

    private static List<String> annotations(List<Annotation> list) {
        return list.stream().map(Inspect::annotation).sorted().toList();
    }

    // Attribute order may differ. The indices and path into a signature
    // distinguish identically annotated arguments, bounds and array layers.
    private static List<String> typeAnnotations(List<TypeAnnotation> list) {
        return list.stream().map(a -> {
            var target = a.targetInfo();
            String index = switch (target) {
                case TypeAnnotation.EmptyTarget t -> "";
                case TypeAnnotation.SupertypeTarget t -> "" + t.supertypeIndex();
                case TypeAnnotation.FormalParameterTarget t -> "" + t.formalParameterIndex();
                case TypeAnnotation.TypeParameterTarget t -> "" + t.typeParameterIndex();
                case TypeAnnotation.TypeParameterBoundTarget t ->
                        t.typeParameterIndex() + "/" + t.boundIndex();
                case TypeAnnotation.ThrowsTarget t -> "" + t.throwsTargetIndex();
                default -> throw new IllegalArgumentException("unexpected type target " + target);
            };
            var path = a.targetPath().stream()
                    .map(p -> p.typePathKind() + "/" + p.typeArgumentIndex()).toList();
            return target.targetType() + " " + index + path + annotation(a.annotation());
        }).sorted().toList();
    }

    private static String annotation(Annotation annotation) {
        return annotation.className().stringValue()
                + annotation.elements().stream()
                        .map(e -> e.name() + "=" + value(e.value())).sorted().toList();
    }

    // Use descriptors, tags, and code units. Class loading or toString on
    // an annotation proxy loses invisible uses and can initialize enum types.
    private static String value(AnnotationValue value) {
        return (char) value.tag() + switch (value) {
            case AnnotationValue.OfArray array ->
                    array.values().stream().map(Inspect::value).toList().toString();
            case AnnotationValue.OfAnnotation nested -> annotation(nested.annotation());
            case AnnotationValue.OfClass type -> type.className().stringValue();
            case AnnotationValue.OfEnum field ->
                    field.className().stringValue() + "." + field.constantName();
            case AnnotationValue.OfConstant constant -> literal(constant.resolvedValue());
        };
    }

    // Printing a lone surrogate directly loses it during UTF-8 encoding.
    private static String literal(Object value) {
        return value instanceof String || value instanceof Character
                ? value.toString().chars().boxed().toList().toString() : value.toString();
    }
}
