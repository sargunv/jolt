import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

class JsonOrg {
    public static void main(String[] args) {
        JSONObject object = new JSONObject(
                "{\"a/b\":[\"café\",null,1.25e2],\"flags\":{\"active\":true}}");
        System.out.println(object.query("/a~1b/0"));
        System.out.println(object.query("/flags/active"));
        JSONArray items = object.getJSONArray("a/b");
        System.out.println(items.isNull(1));
        System.out.println(items.getBigDecimal(2).toPlainString());
        items.put(1, "a\nb").put(false);
        System.out.println(items);
        System.out.println(new JSONObject(object.toString()).similar(object));
        try {
            new JSONArray("[0,");
            throw new AssertionError("accepted truncated array");
        } catch (JSONException expected) {
            System.out.println(expected.getMessage());
        }
    }
}
