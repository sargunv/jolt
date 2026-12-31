import java.util.Arrays;
import org.apache.commons.cli.CommandLine;
import org.apache.commons.cli.DefaultParser;
import org.apache.commons.cli.MissingOptionException;
import org.apache.commons.cli.Option;
import org.apache.commons.cli.Options;
import org.apache.commons.cli.ParseException;

class CommonsCli {
    public static void main(String[] args) throws ParseException {
        Options options = new Options();
        options.addOption(Option.builder("o").longOpt("out").hasArg().required().build());
        options.addOption("v", "verbose", false, "show details");
        options.addOption("I", "include", true, "search path");
        DefaultParser parser = new DefaultParser();
        String[] command = {"-v", "--out=dir", "-I", "src", "-Ilib", "--", "-raw"};
        CommandLine line = parser.parse(options, command);
        System.out.println(line.hasOption("verbose"));
        System.out.println(line.getOptionValue("o"));
        System.out.println(Arrays.toString(line.getOptionValues("include")));
        System.out.println(Arrays.toString(line.getArgs()));
        try {
            parser.parse(options, new String[] {"-v"});
            throw new AssertionError("missing required option");
        } catch (MissingOptionException expected) {
            System.out.println(expected.getMissingOptions());
        }
    }
}
