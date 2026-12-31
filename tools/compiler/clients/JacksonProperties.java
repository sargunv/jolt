import com.fasterxml.jackson.dataformat.javaprop.JavaPropsMapper;
import java.util.Arrays;
import java.util.Properties;
import java.util.TreeMap;

class JacksonProperties {
    public static class Settings {
        public String name;
        public int[] ports;
    }

    public static void main(String[] args) throws Exception {
        JavaPropsMapper mapper = new JavaPropsMapper();
        Settings server = new Settings();
        server.name = "proxy";
        server.ports = new int[] {80, 443};
        Properties values = mapper.writeValueAsProperties(server);
        System.out.println(new TreeMap<>(values));
        Settings parsed = mapper.readPropertiesAs(values, Settings.class);
        System.out.println(parsed.name + " " + Arrays.toString(parsed.ports));
    }
}
