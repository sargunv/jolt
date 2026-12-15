import com.fasterxml.jackson.annotation.JsonProperty;
import com.fasterxml.jackson.core.type.TypeReference;
import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import java.util.List;
import java.util.Map;

class JacksonDatabind {
    record Team(@JsonProperty("team_id") int id, List<String> names) {}

    public static void main(String[] args) throws Exception {
        ObjectMapper mapper = new ObjectMapper();
        String json = "{\"team_id\":7,\"names\":[\"Al\",\"Bea\"]}";
        Team team = mapper.readValue(json, Team.class);
        System.out.println(team.id() + " " + String.join(", ", team.names()));
        JsonNode tree = mapper.valueToTree(team);
        System.out.println(tree.at("/names/1").asText());
        System.out.println(mapper.writeValueAsString(tree));
        Map<String, List<Integer>> groups = mapper.readValue(
                "{\"scores\":[19,23]}", new TypeReference<Map<String, List<Integer>>>() {});
        System.out.println(groups.get("scores").get(0) + groups.get("scores").get(1));
    }
}
