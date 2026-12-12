import java.io.StringWriter;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.Locale;
import javax.tools.ToolProvider;

// One fresh compilation per source. Use javac's diagnostic writer because
// -XDrawDiagnostics exposes the keys and positions used by the jtreg .out files.
public class Langtools {
    public static void main(String[] args) throws Exception {
        Path work = Path.of(args[0]);
        String empty = work.resolve("empty").toString();
        var compiler = ToolProvider.getSystemJavaCompiler();
        int n = 0;
        try (var fm = compiler.getStandardFileManager(null, Locale.ROOT, StandardCharsets.UTF_8);
                var log = Files.newBufferedWriter(work.resolve("javac.tsv"))) {
            for (String source : Files.readAllLines(work.resolve("sources.txt"))) {
                Path dir = Files.createDirectory(work.resolve(Integer.toString(n)));
                var options = List.of("-proc:none", "-implicit:none", "-XDrawDiagnostics",
                        "-Xmaxerrs", "1", "--class-path", empty, "--source-path", empty,
                        "-d", dir.resolve("javac").toString());
                var units = fm.getJavaFileObjects(work.resolve("src").resolve(source));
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
