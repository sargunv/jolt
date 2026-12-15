import java.io.IOException;
import java.lang.classfile.AttributedElement;
import java.lang.classfile.Attributes;
import java.lang.classfile.ClassFile;
import java.lang.classfile.Instruction;
import java.lang.classfile.MethodModel;
import java.lang.classfile.TypeAnnotation;
import java.lang.classfile.attribute.CodeAttribute;
import java.lang.classfile.attribute.RuntimeInvisibleTypeAnnotationsAttribute;
import java.lang.classfile.attribute.RuntimeVisibleTypeAnnotationsAttribute;
import java.lang.classfile.constantpool.ClassEntry;
import java.lang.classfile.constantpool.ConstantPool;
import java.lang.classfile.constantpool.DynamicConstantPoolEntry;
import java.lang.classfile.constantpool.LoadableConstantEntry;
import java.lang.classfile.constantpool.MemberRefEntry;
import java.lang.classfile.constantpool.MethodHandleEntry;
import java.lang.classfile.constantpool.MethodTypeEntry;
import java.lang.classfile.constantpool.ModuleEntry;
import java.lang.classfile.constantpool.NameAndTypeEntry;
import java.lang.classfile.constantpool.PackageEntry;
import java.lang.classfile.constantpool.PoolEntry;
import java.lang.classfile.constantpool.StringEntry;
import java.lang.classfile.constantpool.Utf8Entry;
import java.lang.classfile.instruction.BranchInstruction;
import java.lang.classfile.instruction.FieldInstruction;
import java.lang.classfile.instruction.InvokeDynamicInstruction;
import java.lang.classfile.instruction.InvokeInstruction;
import java.lang.classfile.instruction.TypeCheckInstruction;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.TreeSet;

// Triage a numbered parity case without loading or executing its classes.
// Only Files.mismatch decides byte equality. The decoded hint is deliberately
// selective and can describe just one of several independent differences.
class ClassDifferences {
    static List<String> classes(Path root) throws IOException {
        try (var files = Files.walk(root)) {
            return files.filter(p -> p.toString().endsWith(".class"))
                .map(p -> root.relativize(p).toString())
                .toList();
        }
    }

    static String signature(MethodModel m) {
        return m.methodName().stringValue() + m.methodType().stringValue();
    }

    static List<String> instructions(CodeAttribute code) {
        return code.elementStream()
            .filter(Instruction.class::isInstance)
            .map(
                e -> switch (e) {
                    case InvokeInstruction i ->
                        i.opcode()
                            + " "
                            + i.owner().asInternalName()
                            + "."
                            + i.name()
                            + i.type()
                            + (i.isInterface() ? " interface" : "");
                    case InvokeDynamicInstruction i -> i.opcode() + " " + i.name() + i.type();
                    case TypeCheckInstruction i -> i.opcode() + " " + i.type().asInternalName();
                    case FieldInstruction i ->
                        i.opcode()
                            + " "
                            + i.owner().asInternalName()
                            + "."
                            + i.name()
                            + " "
                            + i.type();
                    default -> ((Instruction) e).opcode().name();
                }
            )
            .toList();
    }

    static List<String> lines(CodeAttribute code) {
        return code.findAttribute(Attributes.lineNumberTable())
            .map(
                table -> table.lineNumbers()
                    .stream()
                    .map(e -> e.startPc() + ":" + e.lineNumber())
                    .toList()
            )
            .orElse(List.of());
    }

    // Labels are scoped to their own Code attribute. Report the actual
    // bytecode indices, including the exclusive ends of local ranges.
    static String target(AttributedElement owner, TypeAnnotation.TargetInfo info) {
        String position = switch (info) {
            case TypeAnnotation.TypeArgumentTarget t ->
                ((CodeAttribute) owner).labelToBci(t.target()) + ":" + t.typeArgumentIndex();
            case TypeAnnotation.OffsetTarget t ->
                Integer.toString(((CodeAttribute) owner).labelToBci(t.target()));
            case TypeAnnotation.LocalVarTarget t -> {
                var code = (CodeAttribute) owner;
                yield t.table()
                    .stream()
                    .map(
                        r -> r.index()
                            + "@"
                            + code.labelToBci(r.startLabel())
                            + ".."
                            + code.labelToBci(r.endLabel())
                    )
                    .toList()
                    .toString();
            }
            case TypeAnnotation.TypeParameterBoundTarget t ->
                t.typeParameterIndex() + ":" + t.boundIndex();
            case TypeAnnotation.TypeParameterTarget t -> Integer.toString(t.typeParameterIndex());
            case TypeAnnotation.SupertypeTarget t -> Integer.toString(t.supertypeIndex());
            case TypeAnnotation.FormalParameterTarget t ->
                Integer.toString(t.formalParameterIndex());
            case TypeAnnotation.ThrowsTarget t -> Integer.toString(t.throwsTargetIndex());
            case TypeAnnotation.CatchTarget t -> Integer.toString(t.exceptionTableIndex());
            case TypeAnnotation.EmptyTarget t -> "";
        };
        return info.targetType() + " " + position;
    }

    static List<String> typeAnnotations(AttributedElement owner) {
        var sites = new ArrayList<String>();
        for (var attribute : owner.attributes()) {
            List<TypeAnnotation> annotations = switch (attribute) {
                case RuntimeVisibleTypeAnnotationsAttribute a -> a.annotations();
                case RuntimeInvisibleTypeAnnotationsAttribute a -> a.annotations();
                default -> List.of();
            };
            for (var annotation : annotations) {
                var path = annotation.targetPath()
                    .stream()
                    .map(p -> p.typePathKind() + ":" + p.typeArgumentIndex())
                    .toList();
                sites.add(
                    attribute.attributeName()
                        + " "
                        + annotation.annotation().className()
                        + " "
                        + target(owner, annotation.targetInfo())
                        + " "
                        + path
                );
            }
        }
        return sites;
    }

    static List<String> branches(CodeAttribute code) {
        return code.elementStream()
            .filter(BranchInstruction.class::isInstance)
            .map(BranchInstruction.class::cast)
            .map(i -> i.opcode() + " " + code.labelToBci(i.target()))
            .toList();
    }

    static String difference(String kind, List<String> left, List<String> right) {
        int i = 0;
        while (i < left.size() && i < right.size() && left.get(i).equals(right.get(i))) {
            i++;
        }
        if (i == left.size() && i == right.size()) {
            return null;
        }
        return kind
            + "["
            + i
            + "] "
            + (i < left.size() ? left.get(i) : "<end>")
            + " -> "
            + (i < right.size() ? right.get(i) : "<end>");
    }

    // The tag distinguishes equally named method and interface references.
    // Keep each clue on one tab-delimited line even for string constants.
    static String constant(PoolEntry entry) {
        String text = switch (entry) {
            case ClassEntry c -> "class " + c.asInternalName();
            case MemberRefEntry m ->
                "member " + m.owner().asInternalName() + "." + m.name() + " " + m.type();
            case NameAndTypeEntry n -> "name/type " + n.name() + " " + n.type();
            case DynamicConstantPoolEntry d ->
                "bootstrap #" + d.bootstrapMethodIndex() + " " + constant(d.nameAndType());
            case MethodHandleEntry h -> "handle " + h.kind() + " #" + h.reference().index();
            case MethodTypeEntry t -> "method type " + t.descriptor();
            case ModuleEntry m -> "module " + m.name();
            case PackageEntry p -> "package " + p.name();
            case Utf8Entry u -> "utf8 " + u.stringValue();
            case StringEntry s -> "string " + s.stringValue();
            case LoadableConstantEntry c -> c.constantValue().toString();
        };
        return "tag "
            + entry.tag()
            + " "
            + text.replace("\\", "\\\\")
                .replace("\n", "\\n")
                .replace("\r", "\\r")
                .replace("\t", "\\t");
    }

    static String poolDifference(ConstantPool left, ConstantPool right) {
        // Long and double constants occupy two slots.
        int i = 1;
        while (i < left.size() || i < right.size()) {
            String a = i < left.size() ? constant(left.entryByIndex(i)) : "<end>";
            String b = i < right.size() ? constant(right.entryByIndex(i)) : "<end>";
            if (!a.equals(b)) {
                return "constant pool #" + i + " " + a + " -> " + b;
            }
            i += left.entryByIndex(i).width();
        }
        return null;
    }

    static String hint(Path expected, Path actual) throws IOException {
        var reader = ClassFile.of();
        var expectedClass = reader.parse(expected);
        var actualClass = reader.parse(actual);
        var left = expectedClass.methods();
        var right = actualClass.methods();
        var signatures = left.stream().map(ClassDifferences::signature).toList();
        var delta = difference(
            "method",
            signatures,
            right.stream().map(ClassDifferences::signature).toList()
        );
        if (delta != null) {
            return delta;
        }
        delta = difference(
            "type annotation",
            typeAnnotations(expectedClass),
            typeAnnotations(actualClass)
        );
        if (delta != null) {
            return "class " + delta;
        }
        var expectedFields = expectedClass.fields();
        var actualFields = actualClass.fields();
        for (int i = 0; i < Math.min(expectedFields.size(), actualFields.size()); i++) {
            var a = expectedFields.get(i);
            var b = actualFields.get(i);
            if (!a.fieldName().equals(b.fieldName()) || !a.fieldType().equals(b.fieldType())) {
                break;
            }
            delta = difference("type annotation", typeAnnotations(a), typeAnnotations(b));
            if (delta != null) {
                return "field " + a.fieldName() + " " + delta;
            }
        }
        String branch = null;
        String fallback = null;
        for (int i = 0; i < left.size(); i++) {
            var a = left.get(i).findAttribute(Attributes.code());
            var b = right.get(i).findAttribute(Attributes.code());
            String method = signatures.get(i) + " ";
            delta = difference(
                "type annotation",
                typeAnnotations(left.get(i)),
                typeAnnotations(right.get(i))
            );
            if (delta != null) {
                return method + delta;
            }
            if (a.isPresent() != b.isPresent()) {
                return method + "Code attribute presence";
            }
            if (a.isEmpty()) {
                continue;
            }
            delta = difference("instruction", instructions(a.get()), instructions(b.get()));
            if (delta != null) {
                return method + delta;
            }
            delta = difference("pc:line", lines(a.get()), lines(b.get()));
            if (delta != null) {
                return method + delta;
            }
            if (a.get().maxLocals() != b.get().maxLocals()) {
                return method + "max_locals " + a.get().maxLocals() + " -> " + b.get().maxLocals();
            }
            delta =
                difference("type annotation", typeAnnotations(a.get()), typeAnnotations(b.get()));
            if (delta != null) {
                return method + "Code " + delta;
            }
            // A pool index can change when a later method introduces a
            // different constant. Prefer a decoded hint when available.
            int pc = Arrays.mismatch(a.get().codeArray(), b.get().codeArray());
            if (pc >= 0 && branch == null) {
                delta = difference("branch", branches(a.get()), branches(b.get()));
                if (delta != null) {
                    branch = method + delta;
                } else if (fallback == null) {
                    fallback = method + "code byte " + pc;
                }
            }
        }
        if (branch != null) {
            return branch;
        }
        delta = poolDifference(expectedClass.constantPool(), actualClass.constantPool());
        if (delta != null) {
            return delta;
        }
        return fallback != null ? fallback : "other difference, inspect with javap -v -p";
    }

    public static void main(String[] args) throws IOException {
        if (args.length != 1) {
            throw new IllegalArgumentException("expected a numbered parity directory");
        }
        Path root = Path.of(args[0]);
        Path left = root.resolve("javac/out"), right = root.resolve("candidate/out");
        var paths = new TreeSet<>(classes(left));
        paths.addAll(classes(right));
        if (paths.isEmpty()) {
            throw new IllegalArgumentException("no class files");
        }
        int changed = 0;
        for (String path : paths) {
            Path a = left.resolve(path), b = right.resolve(path);
            String reason;
            if (Files.notExists(a)) {
                reason = "extra";
            } else if (Files.notExists(b)) {
                reason = "missing";
            } else {
                long offset = Files.mismatch(a, b);
                if (offset < 0) {
                    continue;
                }
                reason = "byte " + offset + "\t" + hint(a, b);
            }
            System.out.println(path + "\t" + reason);
            changed++;
        }
        System.err.println(changed + " of " + paths.size() + " class paths differ");
        if (changed != 0) {
            System.exit(1);
        }
    }
}
