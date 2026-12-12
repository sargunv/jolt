import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.dataformat.smile.databind.SmileMapper;
import java.util.HexFormat;

class JacksonSmile {
    public static void main(String[] args) throws Exception {
        SmileMapper mapper = new SmileMapper();
        String[] names = {"Zoë", "Zoë", "東京"};
        byte[] encoded = mapper.writeValueAsBytes(names);
        System.out.println(HexFormat.of().formatHex(encoded));
        JsonNode decoded = mapper.readTree(encoded);
        System.out.println(decoded);
        String[] roundTrip = mapper.readValue(encoded, String[].class);
        System.out.println(String.join(" / ", roundTrip));
    }
}
