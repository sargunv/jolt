import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.datatype.jdk8.Jdk8Module;
import java.util.Optional;
import java.util.OptionalInt;
import java.util.stream.IntStream;

class JacksonJdk8 {
    public static class Reading {
        public Optional<String> label;
        public OptionalInt value;
    }

    public static void main(String[] args) throws Exception {
        ObjectMapper mapper = new ObjectMapper().registerModule(new Jdk8Module());
        Reading data = mapper.readValue("{\"label\":null,\"value\":42}", Reading.class);
        System.out.println(data.label.orElse("missing"));
        System.out.println(data.value.getAsInt());
        data.label = Optional.of("answer");
        System.out.println(mapper.writeValueAsString(data));
        System.out.println(mapper.writeValueAsString(IntStream.range(2, 5)));
    }
}
