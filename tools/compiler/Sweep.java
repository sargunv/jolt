import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import java.util.Locale;
import javax.tools.Diagnostic;
import javax.tools.DiagnosticCollector;
import javax.tools.JavaFileObject;
import javax.tools.ToolProvider;

// Use one compiler task per input. Neither previously compiled classes nor
// adjacent source files may supply symbols for another compilation.
public class Sweep {
    public static void main(String[] args) throws Exception {
        Path work = Path.of(args[0]);
        Path empty = work.resolve("empty");
        var compiler = ToolProvider.getSystemJavaCompiler();
        int n = 0, compiled = 0;
        try (var fm = compiler.getStandardFileManager(null, Locale.ROOT, StandardCharsets.UTF_8);
                var log = Files.newBufferedWriter(work.resolve("reference.tsv"))) {
            for (String source : Files.readAllLines(work.resolve("sources.txt"))) {
                Path output = work.resolve(Integer.toString(n)).resolve("javac");
                var diagnostics = new DiagnosticCollector<JavaFileObject>();
                var options = List.of("-proc:none", "-implicit:none", "-Xmaxerrs", "1",
                        "--class-path", empty.toString(), "--source-path", empty.toString(),
                        "-d", output.toString());
                var units = fm.getJavaFileObjects(Path.of(args[1]).resolve(source));
                if (compiler.getTask(null, fm, diagnostics, options, null, units).call()) {
                    ++compiled;
                    log.write(source + "\taccepted\t\n");
                } else {
                    var error = diagnostics.getDiagnostics().stream()
                            .filter(d -> d.getKind() == Diagnostic.Kind.ERROR).findFirst()
                            .orElseThrow(() -> new IllegalStateException("javac failed on " + source));
                    String detail = error.getMessage(Locale.ROOT).replaceAll("\\s+", " ");
                    log.write(source + "\texcluded\t" + error.getLineNumber() + ":"
                            + error.getColumnNumber() + ": " + error.getCode() + ": "
                            + detail.substring(0, Math.min(500, detail.length())) + "\n");
                }
                if (++n % 500 == 0) {
                    log.flush();
                    System.out.printf("javac checked %d, accepted %d%n", n, compiled);
                }
            }
        }
    }
}
