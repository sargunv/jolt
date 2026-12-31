import java.lang.annotation.ElementType;
import java.lang.annotation.Target;
import java.util.List;

@Target(ElementType.TYPE_USE)
@interface Element {}

class Iteration {
  static <E> E first(Iterable<E> items) {
    for (E item : items) return item;
    return null;
  }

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

class LoopBindings {
  static String read(Object input, int n) {
    while (n > 0 && false) { if (n-- > 0) break; }
    for (int i = 0; !(input instanceof String text); i++) input = "value";
    return text;
  }
}

abstract class Covariant<T> implements Iterable<T> {
  interface Cursor<E> extends java.util.Iterator<E> {}

  public abstract Cursor<T> iterator();

  static <N extends Number & Iterable<Integer>> void read(
      N numbers, Covariant<String> words, List<? extends int[]> rows) {
    for (double n : numbers) System.out.println(n);
    for (var word : words) System.out.println(word.length());
    for (var row : rows) for (int n : row) System.out.println(n);
  }
}
