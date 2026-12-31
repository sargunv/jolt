import java.util.ArrayList;
import java.util.LinkedList;
import java.util.List;

class Operands {
  static List<String> choose(boolean first) {
    return first ? new ArrayList<String>() : new LinkedList<String>();
  }

  static CharSequence read(List<String> names) {
    return names.get(0);
  }

  static int common(boolean first, String text, StringBuilder buffer) {
    var value = first ? text : buffer;
    return value.length();
  }

  static Comparable<?> boxed(boolean first) {
    return first ? Boolean.TRUE : Integer.valueOf(1);
  }

  static int run(boolean first) {
    assert common(first, "word", new StringBuilder("more")) == 4;
    assert boxed(first) != null;
    int n;
    int value = first ? n = 2 : (n = 3);
    int[] a = {value, n};
    System.out.println(a.clone().getClass().getName());
    System.out.println(choose(first).size() + read(List.of("name")).length());
    return (first ? new Integer[1] : new Float[2]).length + n;
  }
}
