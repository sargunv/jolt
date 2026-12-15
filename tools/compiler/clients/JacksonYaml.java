import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.dataformat.yaml.YAMLMapper;

class JacksonYaml {
    public static void main(String[] args) throws Exception {
        YAMLMapper mapper = new YAMLMapper();
        String text = "name: example\nactive: true\nports: [80, 443]\nnotes: |\n  first\n  second\n";
        JsonNode input = mapper.readTree(text);
        System.out.println(input.get("ports").get(1).intValue());
        System.out.println(input.get("active").booleanValue());
        String written = mapper.writeValueAsString(input);
        System.out.print(written);
        System.out.println(mapper.readTree(written).equals(input));
    }
}
