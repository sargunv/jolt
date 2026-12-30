import java.lang.annotation.ElementType;
import java.lang.annotation.Target;

@Target(ElementType.RECORD_COMPONENT)
@interface Column {}

record Row<T>(@Column T key, long count) {
  Row(T key) {
    this(key, 1);
  }
}

record Range(int low, int high) {
  Range {
    high = Math.max(low, high);
  }

  java.util.function.IntPredicate contains() {
    return value -> value >= low && value <= high;
  }
}

record Checked(String name) {
  Checked(final String name) {
    this.name = name.trim();
  }

  @Override public String name() {
    return name.toUpperCase();
  }
}

record Ticket(int value) {
  Ticket(int value) {
    try {
      return;
    } finally {
      if (value < 0) throw new IllegalArgumentException();
      this.value = value;
    }
  }
}

record Weighted<T>(T key, int count) {
  <U extends T, V extends U> Weighted(V key, long count) {
    this(key, (int) count);
  }
}
