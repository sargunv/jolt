import java.lang.module.ModuleFinder;
import java.util.TreeSet;

// Generate probes from the actual platform, independently of Jolt's
// interpretation of the JDK image and its default module graph.
public class PlatformScope {
    public static void main(String[] args) {
        var modules = new TreeSet<String>();
        var packages = new TreeSet<String>();
        for (var module : ModuleFinder.ofSystem().findAll()) {
            modules.add(module.descriptor().name());
            packages.addAll(module.descriptor().packages());
        }
        for (String name : modules) {
            System.out.println("import module " + name + ";");
        }
        for (String name : packages) {
            System.out.println("import " + name + ".*;");
            System.out.println("package " + name + ";");
        }
    }
}
