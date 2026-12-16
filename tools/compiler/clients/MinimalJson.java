import com.eclipsesource.json.Json;
import com.eclipsesource.json.JsonArray;
import com.eclipsesource.json.JsonObject;
import com.eclipsesource.json.ParseException;

class MinimalJson {
    public static void main(String[] args) {
        JsonObject root = Json.parse(
                "{\"label\":\"café\",\"values\":[true,null,-6.25e2]}").asObject();
        JsonArray values = root.get("values").asArray();
        System.out.println(values.get(2).asDouble());
        values.remove(1).add("line\nbreak");
        root.set("label", "αβ").add("count", values.size());
        System.out.println(root);
        System.out.println(Json.parse(root.toString()).equals(root));
        try {
            Json.parse("{\n\"bad\":]");
            throw new AssertionError("accepted mismatched delimiter");
        } catch (ParseException expected) {
            System.out.println(expected.getMessage());
        }
    }
}
