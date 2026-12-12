import org.slf4j.helpers.FormattingTuple;
import org.slf4j.helpers.MessageFormatter;

class Slf4j {
    public static void main(String[] args) {
        Object[] cycle = new Object[2];
        cycle[0] = new int[] {1, 2, 3};
        cycle[1] = cycle;
        Throwable cause = new IllegalArgumentException("invalid");
        Object[] fields = {"input", cycle, cause};
        FormattingTuple result = MessageFormatter.arrayFormat("\\{} {}: {}", fields);
        System.out.println(result.getMessage());
        System.out.println(result.getArgArray().length);
        System.out.println(result.getThrowable() == cause);
        System.out.println(MessageFormatter.format("x={} y={}", null, "ok").getMessage());
    }
}
