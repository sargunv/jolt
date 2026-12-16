import com.fasterxml.jackson.core.JsonFactory;
import com.fasterxml.jackson.core.JsonGenerator;
import com.fasterxml.jackson.core.JsonParseException;
import com.fasterxml.jackson.core.JsonParser;
import com.fasterxml.jackson.core.JsonToken;
import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;

class JacksonCore {
    public static void main(String[] args) throws Exception {
        JsonFactory factory = new JsonFactory();
        factory.enable(JsonParser.Feature.USE_FAST_DOUBLE_PARSER);
        ByteArrayOutputStream output = new ByteArrayOutputStream();
        try (JsonGenerator writer = factory.createGenerator(output)) {
            writer.writeStartObject();
            writer.writeStringField("title", "雪 \"line\"\n");
            writer.writeArrayFieldStart("prices");
            writer.writeNumber(9007199254740993L);
            writer.writeNumber(3.141592653589793);
            writer.writeNull();
            writer.writeEndArray();
            writer.writeEndObject();
        }
        System.out.println(output.toString(StandardCharsets.UTF_8));
        try (JsonParser parser = factory.createParser(output.toByteArray())) {
            JsonToken token;
            while ((token = parser.nextToken()) != null) {
                if (token.isNumeric()) {
                    System.out.println(parser.getNumberValue());
                } else {
                    System.out.println(token + " " + parser.getText());
                }
            }
        }
        try (JsonParser parser = factory.createParser("[1,]")) {
            parser.nextToken();
            parser.skipChildren();
            throw new AssertionError("accepted trailing comma");
        } catch (JsonParseException expected) {
            System.out.println(expected.getLocation().getColumnNr());
        }
    }
}
