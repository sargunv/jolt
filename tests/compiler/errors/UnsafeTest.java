import java.util.List;

class UnsafeTest {
  boolean test(Object value) {
    return value instanceof List<String>;
  }
}
