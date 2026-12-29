import com.fasterxml.jackson.annotation.JsonInclude;
import com.fasterxml.jackson.annotation.JsonProperty;
import java.lang.reflect.Field;

class JacksonAnnotations {
    @JsonInclude(JsonInclude.Include.NON_NULL)
    static class Document {
        @JsonProperty(value = "display_name", index = 3)
        @JsonInclude(JsonInclude.Include.NON_EMPTY)
        public String name;
    }

    public static void main(String[] args) throws Exception {
        Field field = Document.class.getField("name");
        JsonProperty property = field.getAnnotation(JsonProperty.class);
        System.out.println(property.value() + " " + property.index());
        JsonInclude.Value defaults = JsonInclude.Value.from(Document.class.getAnnotation(JsonInclude.class));
        JsonInclude.Value override = JsonInclude.Value.from(field.getAnnotation(JsonInclude.class));
        System.out.println(defaults.getValueInclusion());
        System.out.println(JsonInclude.Value.merge(defaults, override).getValueInclusion());
    }
}
