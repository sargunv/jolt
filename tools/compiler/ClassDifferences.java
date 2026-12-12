import java.io.IOException;
import java.lang.classfile.Attributes;
import java.lang.classfile.ClassFile;
import java.lang.classfile.Instruction;
import java.lang.classfile.MethodModel;
import java.lang.classfile.attribute.CodeAttribute;
import java.lang.classfile.instruction.FieldInstruction;
import java.lang.classfile.instruction.InvokeInstruction;
import java.nio.file.Files;
import java.nio.file.Path;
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
                    case FieldInstruction i ->
                        i.opcode() + " " + i.owner().asInternalName() + "." + i.name() + " " + i.type();
                    default -> ((Instruction) e).opcode().name();
                }
            )
            .toList();
    }

    static List<String> lines(CodeAttribute code) {
        return code.findAttribute(Attributes.lineNumberTable())
            .map(table -> table.lineNumbers().stream().map(e -> e.startPc() + ":" + e.lineNumber()).toList())
            .orElse(List.of());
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

    static String hint(Path expected, Path actual) throws IOException {
        var reader = ClassFile.of();
        var left = reader.parse(expected).methods();
        var right = reader.parse(actual).methods();
        var signatures = left.stream().map(ClassDifferences::signature).toList();
        var delta =
            difference("method", signatures, right.stream().map(ClassDifferences::signature).toList());
        if (delta != null) {
            return delta;
        }
        String fallback = null;
        for (int i = 0; i < left.size(); i++) {
            var a = left.get(i).findAttribute(Attributes.code());
            var b = right.get(i).findAttribute(Attributes.code());
            String method = signatures.get(i) + " ";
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
            // A pool index can change when a later method introduces a
            // different constant. Prefer a decoded hint when available.
            int pc = Arrays.mismatch(a.get().codeArray(), b.get().codeArray());
            if (pc >= 0 && fallback == null) {
                fallback = method + "code byte " + pc;
            }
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
