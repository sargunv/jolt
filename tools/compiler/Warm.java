import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import javax.tools.ToolProvider;

// Time a complete compilation inside a long-lived JVM. Reuse only the file
// manager, and write every iteration into a fresh, empty output directory.
public class Warm {
    public static void main(String[] args) throws Exception {
        var compiler = ToolProvider.getSystemJavaCompiler();
        int rounds = Integer.parseInt(args[0]);
        var outputs = Path.of(args[1]);
        var names = args.length == 6 && args[4].equals("--source-list")
                ? Files.readAllLines(Path.of(args[5])).toArray(String[]::new)
                : Arrays.copyOfRange(args, 4, args.length);
        try (var files = compiler.getStandardFileManager(null, null, null)) {
            for (int i = 0; i < rounds; i++) {
                var output = Files.createDirectory(outputs.resolve(Integer.toString(i)));
                var options = new ArrayList<>(List.of("-proc:none", "-encoding", "UTF-8",
                        "--class-path", args[2], "-d", output.toString()));
                if (!args[3].isEmpty()) options.addAll(List.of("--module-path", args[3]));
                long start = System.nanoTime();
                var units = files.getJavaFileObjects(names);
                var task = compiler.getTask(null, files, null, options, null, units);
                if (!task.call()) throw new IllegalStateException("javac failed");
                System.out.println(System.nanoTime() - start);
            }
        }
    }
}
