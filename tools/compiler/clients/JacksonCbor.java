import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.node.ObjectNode;
import com.fasterxml.jackson.dataformat.cbor.databind.CBORMapper;
import java.util.Arrays;
import java.util.HexFormat;

class JacksonCbor {
    public static void main(String[] args) throws Exception {
        CBORMapper mapper = new CBORMapper();
        ObjectNode document = mapper.createObjectNode();
        document.put("bytes", new byte[] {0, 127, -1});
        document.put("count", 4294967296L);
        document.putArray("flags").add(true).addNull().add(false);
        byte[] encoded = mapper.writeValueAsBytes(document);
        System.out.println(HexFormat.of().formatHex(encoded));
        JsonNode decoded = mapper.readTree(encoded);
        System.out.println(decoded.get("count").longValue());
        System.out.println(decoded.get("flags"));
        System.out.println(Arrays.toString(decoded.get("bytes").binaryValue()));
    }
}
