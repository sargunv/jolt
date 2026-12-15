import java.io.StringWriter;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Locale;
import javax.tools.ToolProvider;

// One fresh compilation per action. Use javac's diagnostic writer because
// -XDrawDiagnostics exposes the keys and positions used by the jtreg .out files.
public class Langtools {
    public static void main(String[] args) throws Exception {
        Path work = Path.of(args[0]);
        Path root = work.resolve("src");
        String empty = work.resolve("empty").toString();
        var compiler = ToolProvider.getSystemJavaCompiler();
        int n = 0;
        try (var fm = compiler.getStandardFileManager(null, Locale.ROOT, StandardCharsets.UTF_8);
                var log = Files.newBufferedWriter(work.resolve("javac.tsv"))) {
            for (String source : Files.readAllLines(work.resolve("sources.txt"))) {
                Path dir = Files.createDirectory(work.resolve(Integer.toString(n)));
                var paths = Arrays.stream(source.split("\t")).map(root::resolve).toList();
                var options = new ArrayList<>(List.of("-proc:none", "-implicit:none",
                        "-XDrawDiagnostics", "-Xmaxerrs", "1", "--class-path", empty,
                        "-d", dir.resolve("javac").toString()));
                // Multi-source actions can declare a module. javac requires
                // those inputs on any explicit source path, so let lookup
                // default to the empty class path for that suite.
                if (paths.size() == 1) options.addAll(List.of("--source-path", empty));
                var units = fm.getJavaFileObjectsFromPaths(paths);
                var output = new StringWriter();
                boolean ok = compiler.getTask(output, fm, null, options, null, units).call();
                if (!output.getBuffer().isEmpty()) {
                    Files.writeString(dir.resolve("javac.log"), output.toString());
                }
                log.write(source + "\t" + (ok ? "accepted" : "rejected") + "\n");
                if (++n % 500 == 0) {
                    log.flush();
                    System.out.println("javac checked " + n);
                }
            }
        }
    }
}
