import java.util.List;
import joptsimple.OptionException;
import joptsimple.OptionParser;
import joptsimple.OptionSet;
import joptsimple.OptionSpec;

class JoptSimple {
    public static void main(String[] args) {
        OptionParser parser = new OptionParser();
        parser.acceptsAll(List.of("v", "verbose"));
        OptionSpec<Integer> ports = parser.accepts("ports").withRequiredArg()
                .ofType(Integer.class).withValuesSeparatedBy(',').defaultsTo(8080);
        OptionSet result = parser.parse("-v", "--ports=80,443", "--", "--literal");
        System.out.println(result.has("verbose"));
        System.out.println(result.valuesOf(ports));
        System.out.println(result.nonOptionArguments());
        System.out.println(parser.parse().valueOf(ports));
        try {
            parser.parse("--ports", "oops").valuesOf(ports);
            throw new AssertionError("accepted invalid integer");
        } catch (OptionException expected) {
            System.out.println(expected.options());
        }
    }
}
