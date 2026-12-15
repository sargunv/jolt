import com.google.gson.Gson;
import com.google.gson.GsonBuilder;
import com.google.gson.JsonElement;
import com.google.gson.JsonParser;
import com.google.gson.annotations.SerializedName;
import com.google.gson.reflect.TypeToken;
import java.io.StringReader;
import java.util.List;
import java.util.Map;

class GsonClient {
    record Reading(@SerializedName("name") String device, int value) {}

    public static void main(String[] args) {
        Gson gson = new GsonBuilder().serializeNulls().create();
        List<Reading> readings = List.of(new Reading("a<b", 40), new Reading(null, 2));
        String json = gson.toJson(readings);
        System.out.println(json);
        TypeToken<List<Reading>> type = new TypeToken<List<Reading>>() {};
        List<Reading> parsed = gson.fromJson(new StringReader(json), type);
        if (!readings.equals(parsed)) throw new AssertionError("record round trip");
        System.out.println(parsed.stream().mapToInt(Reading::value).sum());
        JsonElement tree = JsonParser.parseString("{\"meta\":{\"a\":1,\"b\":false},\"items\":[null,\"雪\"]}");
        Map<?, ?> map = gson.fromJson(tree, Map.class);
        System.out.println(gson.toJson(map));
        System.out.println(tree.getAsJsonObject().getAsJsonArray("items").get(1).getAsString());
    }
}
