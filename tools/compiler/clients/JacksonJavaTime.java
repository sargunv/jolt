import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.databind.SerializationFeature;
import com.fasterxml.jackson.datatype.jsr310.JavaTimeModule;
import java.time.Duration;
import java.time.Instant;
import java.time.LocalDate;

class JacksonJavaTime {
    public static void main(String[] args) throws Exception {
        ObjectMapper mapper = new ObjectMapper().registerModule(new JavaTimeModule());
        Instant instant = Instant.parse("2026-04-03T02:01:00.123456789Z");
        System.out.println(mapper.writeValueAsString(instant));
        mapper.disable(SerializationFeature.WRITE_DATES_AS_TIMESTAMPS);
        String encoded = mapper.writeValueAsString(instant);
        System.out.println(encoded);
        System.out.println(mapper.readValue(encoded, Instant.class).equals(instant));
        System.out.println(mapper.readValue("\"2028-02-29\"", LocalDate.class).getDayOfYear());
        System.out.println(mapper.readValue("\"PT1H30M\"", Duration.class).toMinutes());
    }
}
