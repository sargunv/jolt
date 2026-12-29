import java.lang.annotation.ElementType;
import java.lang.annotation.Target;
import java.util.List;

@Target(ElementType.TYPE_USE)
@interface Element {}

class Iteration {
  static long sum(int[] array, List<Integer> values) {
    long total = 0;
    for (@Element int value :
        array) {
      if (value < 0) continue;
      total += value;
    }
    for (final long value : values) total += value;
    for (var word : List.of("abc", "xy")) total += word.length();
    return total;
  }
}
