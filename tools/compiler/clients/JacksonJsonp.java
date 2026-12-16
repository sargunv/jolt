import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.datatype.jsr353.JSR353Module;
import javax.json.Json;
import javax.json.JsonObject;

class JacksonJsonp {
    public static void main(String[] args) throws Exception {
        ObjectMapper mapper = new ObjectMapper().registerModule(new JSR353Module());
        JsonObject input = Json.createObjectBuilder()
                .add("name", "caf\u00e9")
                .add("values", Json.createArrayBuilder().add(42).add(false).addNull())
                .build();
        String encoded = mapper.writeValueAsString(input);
        System.out.println(encoded);
        JsonObject decoded = mapper.readValue(encoded, JsonObject.class);
        System.out.println(decoded.getJsonArray("values").getInt(0));
        System.out.println(decoded.equals(input));
    }
}
