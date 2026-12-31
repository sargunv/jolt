import java.lang.annotation.ElementType;
import java.lang.annotation.Target;

enum Color { RED, BLUE }
@interface Nested { int number() default 42; }
@interface Other {}

class Constants {
    static int dynamic;
    static Color color = Color.RED;
    static final Class<String> type = String.class;
    static final String text = "abc".trim();
    static Nested nested;
}

@Target({ElementType.TYPE, ElementType.TYPE})
@interface Settings {
    int invalid() default Constants.dynamic;
    Class<?> clazz() default Constants.type;
    Color shade() default Constants.color;
    Nested annotation() default Constants.nested;
    Nested other() default @Other;
    int number() default @Nested;
    String text() default Constants.text;
    int computed() default 1 + Integer.valueOf(2);
    int[] values() default new int[]{1, 2};
    Color select() default true ? Color.RED : Color.BLUE;
    Class<?> nullType() default null;
}

@Settings(shade = (Color.BLUE), number = 1, number = 2)
class Subject {}
