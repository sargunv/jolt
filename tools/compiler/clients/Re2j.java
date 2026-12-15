import com.google.re2j.Matcher;
import com.google.re2j.Pattern;
import com.google.re2j.PatternSyntaxException;

class Re2j {
    public static void main(String[] args) {
        Pattern pattern = Pattern.compile("(\\p{L}+)=([0-9]+)");
        String input = "size=21, élan=34, λ=55";
        Matcher match = pattern.matcher(input);
        while (match.find()) {
            System.out.println(match.start() + " " + match.group(1) + " " + match.group(2));
        }
        System.out.println(pattern.matcher(input).replaceAll("$2:$1"));
        System.out.println(Pattern.matches("(a+)+b", "a".repeat(500)));
        try {
            Pattern.compile("[a-");
            throw new AssertionError("accepted unterminated character class");
        } catch (PatternSyntaxException expected) {
            System.out.println(expected.getDescription());
        }
    }
}
