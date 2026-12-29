import java.util.stream.IntStream;
import java.util.stream.Stream;
import org.apache.commons.lang3.StringUtils;
import org.apache.commons.lang3.builder.Diff;
import org.apache.commons.lang3.builder.DiffBuilder;
import org.apache.commons.lang3.builder.DiffResult;
import org.apache.commons.lang3.reflect.MethodUtils;
import org.apache.commons.lang3.stream.LangCollectors;

class CommonsLang {
    public static void main(String[] args) throws Exception {
        String title = StringUtils.normalizeSpace("  Apache\u00a0Commons\t Lang  ");
        System.out.println(Stream.of(title, " ", "3").collect(LangCollectors.joining()));
        DiffResult<String> result = DiffBuilder.<String>builder()
                .setLeft("old").setRight("new").build()
                .append("stable", 1, 1)
                .append("available", false, true)
                .append("version", 16, 17)
                .build();
        for (Diff<?> diff : result.getDiffs()) {
            System.out.println(diff.getFieldName() + " " + diff.getLeft() + " -> " + diff.getRight());
        }
        IntStream numbers = (IntStream) MethodUtils.invokeStaticMethod(IntStream.class, "of", 4, 9, 12);
        System.out.println(numbers.sum());
    }
}
