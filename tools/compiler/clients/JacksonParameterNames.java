import com.fasterxml.jackson.annotation.JsonCreator;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.module.paramnames.ParameterNamesModule;

class JacksonParameterNames {
    record Point(int x, int y) {}

    public static void main(String[] args) throws Exception {
        ParameterNamesModule module = new ParameterNamesModule(JsonCreator.Mode.PROPERTIES);
        ObjectMapper mapper = new ObjectMapper().registerModule(module);
        Point point = mapper.readValue("{\"y\":2,\"x\":40}", Point.class);
        System.out.println(module.version());
        System.out.println(point.x() + point.y());
        System.out.println(mapper.writeValueAsString(point));
    }
}
