import org.yaml.snakeyaml.Yaml;
import org.yaml.snakeyaml.error.YAMLException;
import java.util.Map;
import java.util.List;

class YamlClient {
    public static void main(String[] args) {
        Yaml yaml = new Yaml();
        String source = """
                defaults: &base
                  region: 東京
                  active: true
                servers:
                  - *base
                  - <<: *base
                    active: false
                    ports: [80, 443]
                """;
        Map<String, Object> root = yaml.load(source);
        List<?> servers = (List<?>) root.get("servers");
        if (servers.get(0) != root.get("defaults")) throw new AssertionError("alias identity");
        String output = yaml.dump(root);
        System.out.print(output);
        if (!root.equals(yaml.load(output))) throw new AssertionError("round trip");
        for (Object doc : yaml.loadAll("one\n---\n[2, 3]\n")) System.out.println(doc);
        try {
            yaml.load("truncated: [1, 2");
            throw new AssertionError("expected a parse error");
        } catch (YAMLException expected) {
            System.out.println(expected.getClass().getName());
        }
    }
}
