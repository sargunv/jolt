import java.util.List;
import java.util.function.Consumer;

class Generics<T extends Number & Comparable<T>> {
  List<? extends T[]> values;
  List<? super T> sink;
  T value;

  Generics(T value) {
    this.value = value;
  }

  T get() {
    return value;
  }

  static <U extends Comparable<U>, X extends Exception> U first(U[] items) throws X {
    return items[0];
  }
}

class Integers extends Generics<Integer> {
  Integers(Integer n) {
    super(n);
  }

  Integer get() {
    return 42;
  }
}

class Inferred {
  static <V, R> R map(java.util.Collection<V> source, java.util.function.Function<? super V, R> fn) {
    return fn.apply(source.iterator().next());
  }

  static <V, R> R map(List<V> source, java.util.function.Function<? super V, R> fn) {
    return fn.apply(source.getLast());
  }

  record Rows<T>(List<List<? extends T>> values) {
    @SafeVarargs
    static <V> Rows<V> of(List<? extends V>... rows) {
      return new Rows<>(java.util.Arrays.asList(rows));
    }
  }

  static <K, V> java.util.function.Predicate<java.util.Map.Entry<V, K>> inverse(
      java.util.function.Predicate<? super java.util.Map.Entry<K, V>> test) {
    return entry -> test.test(java.util.Map.entry(entry.getValue(), entry.getKey()));
  }

  static <A, B> boolean reversed(java.util.function.Predicate<? super java.util.Map.Entry<A, B>> test, A key, B value) {
    var predicate = inverse(test);
    return predicate.test(java.util.Map.entry(value, key));
  }

  static <E, K extends E> java.util.TreeSet<K> sorted(java.util.Comparator<E> order) {
    return new java.util.TreeSet<>(order);
  }

  static <K> java.util.SortedSet<K> keys(java.util.Comparator<? super K> order) {
    return sorted(order);
  }

  static <E> E element(List<? extends E>[] items) {
    return items[0].get(0);
  }

  @SafeVarargs
  static <E> E copied(List<? extends E>... items) {
    return element(java.util.Arrays.copyOf(items, items.length));
  }

  @SafeVarargs
  static <E extends Number> E[] first(E[]... rows) {
    System.out.println(rows.getClass().getName());
    return rows[0];
  }

  static <T, E extends Iterable<T>> T head(E items) {
    return items.iterator().next();
  }

  @SuppressWarnings("unchecked")
  static <N extends Number> N number() {
    return (N) Integer.valueOf(12);
  }

  static int twice(int n) {
    return n * 2;
  }

  static int run() {
    String mapped = map(List.of("a", "b"), (CharSequence s) -> s.toString());
    assert mapped.equals("b");
    Rows<Number> rows = Rows.of(List.of(1), List.of(2.5));
    assert rows.values().get(1).get(0).doubleValue() == 2.5;
    Choice<Number> choice = new NestedChoice.Numbers();
    assert choice.pick(1, 2) == 2;
    assert reversed(entry -> entry.getValue().length() == entry.getKey(), 3, "abc");
    assert keys(String.CASE_INSENSITIVE_ORDER).add("value");
    assert copied(List.of("item")).equals("item");
    Integer[] ints = {7};
    Number[] one = first(ints);
    Number[] both = first(ints, new Number[]{2});
    return twice(number()) + one[0].intValue() + both[0].intValue() + head(List.of("yes")).length();
  }
}

class Producers {
  static <T> java.util.function.Supplier<T> factory(String key, java.util.function.Supplier<? extends T> make) {
    return make::get;
  }

  static <T> java.util.function.Supplier<T> factory(int key, java.util.function.Supplier<? extends T> make) {
    return make::get;
  }

  static <T> T choose(java.util.function.Supplier<T> source, T alternative) {
    return source.get();
  }

  static <T> T both(java.util.function.Supplier<T> a, java.util.function.Supplier<T> b) {
    return b.get();
  }

  static <T> T first(java.util.function.Function<String, Iterable<T>> source) {
    return source.apply("abc").iterator().next();
  }

  static Object run() {
    assert first(s -> {
      String word = s.repeat(2);
      return () -> List.of(word).iterator();
    }).length() == 6;
    java.util.function.Supplier<List<String>> empty = factory("empty", () -> new java.util.ArrayList<>(2));
    java.util.function.Supplier<List<Integer>> list = factory(1, () -> { return java.util.Collections.emptyList(); });
    assert empty.get().add("ok") && list.get().isEmpty();
    java.util.Comparator<String> byScore = java.util.Comparator.comparing((String s) -> {
      return Float.parseFloat(s);
    }).thenComparingInt(String::length);
    assert byScore.compare("2", "10") < 0 && byScore.compare("2.0", "2") > 0;
    java.util.function.Supplier<List<Number>> numbers = factory("numbers", () -> java.util.Arrays.asList(2));
    assert numbers.get().set(0, 3.5).intValue() == 2;
    Object text = choose(String::new, 1);
    Number wide = choose(() -> 3L, 1);
    Object result = both(() -> "a", () -> 2);
    return text.toString() + wide + result;
  }
}

class Failures {
  interface Operation<T, E extends Exception> {
    T get() throws E;
  }

  static <T, E extends Exception> T invoke(Operation<T, E> operation) throws E {
    return operation.get();
  }

  static String read(java.util.Optional<String> value) throws java.io.IOException {
    return value.orElseThrow(java.io.IOException::new);
  }

  static String absent() throws java.io.IOException {
    return read(java.util.Optional.empty());
  }

  static List<String> recovered() throws java.io.IOException {
    return invoke(() -> {
      try {
        return List.of(invoke(Failures::absent));
      } catch (java.io.IOException failure) {
        return List.of("empty");
      }
    });
  }

  static String missing() {
    try {
      assert recovered().getFirst().equals("empty");
      return invoke(() -> List.of(invoke(() -> read(java.util.Optional.empty())))).getFirst();
    } catch (java.io.IOException failure) {
      return "empty";
    }
  }

  static <E extends Exception> void raise(java.util.function.Supplier<E> error) throws E {
    throw error.get();
  }

  static String run() {
    try {
      raise(() -> new java.io.FileNotFoundException("absent"));
    } catch (java.io.FileNotFoundException failure) {
      return failure.getMessage();
    }
    return "unreachable";
  }
}

class Mapping {
  static <T> java.util.function.Supplier<T> pick(
      java.util.function.Function<T, java.util.function.Supplier<T>> fn) {
    return fn.apply(null);
  }

  static <T> T wrap(java.util.function.Function<String, java.util.function.Supplier<T>> fn) {
    return fn.apply("nested").get();
  }

  static java.util.function.Supplier<String> make(Object unused) {
    return () -> "exact";
  }

  static String run(int offset) {
    var lengths = List.of("one", "two").stream().map(String::length).map(n -> {
      int sum = n + offset;
      return sum;
    }).toList();
    java.util.function.Supplier<String> fallback = () -> "unused";
    var value = wrap((String s) -> {
      if (offset > 0) return pick(x -> () -> s);
      return fallback;
    });
    var exact = pick(Mapping::make);
    return lengths.get(0) + value + exact.get();
  }
}

class Diamonds {
  interface Box<T> {}
  record Item<T>(T value) implements Box<T> {}
  record Empty<T>() implements Box<T> {}

  static class Text<T extends CharSequence> implements Box<T> {
    <U extends T> Text(U value) {}
  }

  static <T> T identity(T value) { return value; }

  static <T> List<T> nested(T value) {
    return List.of(identity(value), identity(identity(value)));
  }

  static <T extends Box<String>> int length(T box) {
    return box instanceof Item(var value) ? value.length() : 0;
  }

  static <T> T get(Box<T> box, T fallback) {
    return fallback;
  }

  static String kind(String value) { return "text"; }
  static String kind(CharSequence value) { return "sequence"; }
  static String kind(Object value) { return "object"; }

  static String run() {
    assert length(new Item<>("abc")) == 3;
    java.util.Set<String> words = java.util.stream.Stream.of("a", "a", "b")
        .collect(java.util.stream.Collectors.toCollection(java.util.LinkedHashSet::new));
    return kind(get(new Empty<>(), null)) + kind(get(new Item<>(42), "text"))
        + kind(get(new Item<>(new StringBuilder()), "text"))
        + kind(get(new Text<>(null), null))
        + kind(get(new Text<>("text"), new StringBuilder()))
        + nested("item") + words;
  }
}

class TargetBounds {
  record Cell<T>(T value) {}
  record Pack<T extends Number>(Cell<T> cell, List<T> items) {}

  static Number first(Pack<? super Integer> input) {
    return switch (input) {
      case Pack(Cell(var value), var items) -> value == null ? items.get(0) : value;
      default -> 0;
    };
  }

  static Number make() {
    return first(new Pack<Number>(new Cell<>(2.5), List.of(3)));
  }
}

class RecursiveBound<T extends Number & Comparable<T>> {
  T number;

  static Comparable<?> read(RecursiveBound<? super Integer> input) {
    var n = input.number;
    n = 3.5;
    return n;
  }
}

class BoundSite<X extends BoundSite.Base<String> & BoundSite.Tag, Y extends X> {
  static class Base<T> {
    private int code;
    T value;
    class Entry<U> { U key; }
  }

  interface Tag { int code = 42; }
  static class Item extends Base<String> implements Tag {}

  Integer key(X.Entry<Integer> e) {
    return e.key;
  }

  int read(Y item) {
    item.value = "abc";
    return item.value.length() + Y.code;
  }
}

class CheckedCasts {
  interface View<X> {
    List<? extends List<X>> items();
  }

  boolean same(View<?> input, List<List<String>> other) {
    return input.items() == other;
  }

  <T extends Comparable<? extends T>> Integer number(T value) {
    return (Integer) value;
  }

  boolean checked(List<String> names, Object other) {
    return names instanceof java.util.ArrayList<String>
        && other instanceof List<? extends Object>[];
  }
}

class ArgumentBounds {
  static <T> List<T> combine(List<? extends T> a, List<? extends T> b) {
    List<T> result = new java.util.ArrayList<>();
    result.addAll(a);
    result.addAll(b);
    return result;
  }

  static <T> void transfer(List<? super T> out, T value) {
    out.add(value);
  }

  static <T> T transform(java.util.function.Supplier<T> f) {
    return f.get();
  }

  static <T> Class<? extends T> narrow(Class<T> type) {
    return type;
  }

  static <T> void check(List<Integer> xs, List<Double> ys, List<? super Number> sink, Class<? extends T> token) {
    List<Number> left = combine(xs, ys);
    List<Number> right = combine(ys, xs);
    transfer(sink, 42);
    long wide = transform(() -> 1);
    Class<? extends T> result = narrow(token);
  }
}

class DependentBounds {
  static <A extends List<B>, B extends Number> A left() { return null; }
  static <B extends Number, A extends List<B>> A right() { return null; }
  static <A extends List<B>, B extends List<C>, C extends Number> A chain(C value) { return null; }
  static <A extends Comparable<B>, B extends Comparable<A>> A cycle(A a, B b) { return a; }

  static void check() {
    var first = left();
    var second = right();
    var third = chain(1);
    first.add(1);
    second.add(1);
    third.add(List.of(2));
    System.out.println(cycle(3, 7));
  }
}

class RecursiveBounds {
  interface Marker {}
  static class Node<T> {}
  static class Child extends Node<Child> implements Marker {}

  static <T extends Node<T>> T make() { return null; }
  static <X extends Node<Y>, Y extends Node<X>> X mutual() { return null; }

  static void check() {
    Marker one = make();
    Marker two = mutual();
    Child concrete = make();
  }
}

class UpperBounds {
  interface Root<A> {}
  interface Child<A> extends Root<A> {}
  interface Nested<A> extends Root<List<A>> {}

  static <A, B extends Root<A>> A read(Consumer<? super B> sink) { return null; }
  static <B extends Root<List<A>>, A> A element(Consumer<? super B> sink) { return null; }

  static int lengths(Consumer<Child<String>> a, Consumer<Nested<String>> b) {
    var first = read(a);
    var second = element(b);
    return first.length() + second.length();
  }
}

class IntersectCapture {
 interface Mark { int code(); }
 static class Value<T extends Number> { T n; }
 static int read(Value<? extends Mark> v) {
  var n = v.n;
  return n.code() + n.intValue();
 }
 static class Pair<T extends Number, U extends T> { U item; }
 static Number choose(Pair<Integer, ?> input) { return input.item; }
}

class CommonTypes {
  interface Root { int n(); }
  interface Extra { int m(); }
  record Box<T>(T value) {}

  static <T> T choose(T a, T b) { return a; }

  static <T extends Root & Extra, A extends T, B extends T> T narrow(A a, B b) {
    var shared = choose(a, b);
    shared.n();
    shared.m();
    return shared;
  }

  static <A extends Root & Extra, B extends Root & Extra> int interfaces(A a, B b) {
    var shared = choose(a, b);
    return shared.n() + shared.m();
  }

  static <T extends Number & Comparable<? extends Number>> int read(Box<T> box) {
    return box.value().intValue();
  }

  static int run() {
    var array = choose(new int[]{1}, new long[]{2L});
    java.io.Serializable first = array;
    Cloneable second = array;
    var numbers = choose(new Integer[]{1}, new Double[]{2.0});
    var i = new Box<>(3);
    var d = new Box<>(4.0);
    return numbers[0].intValue() + (first == second ? read(choose(i, d)) : 0);
  }
}

class IdentityBase<V> {
  V identity(V value) { return value; }
}

abstract class Choice<T> {
  abstract <E extends T> E pick(E first, E last);
}

class LastNumber extends Choice<Number> {
  @Override
  <E extends @At(34) Number> E pick(E first, E last) { return last; }
}

class ForwardBounds<X extends Y, Y extends Comparable<X>> extends IdentityBase<X> {
  X echo(X value) { return identity(value); }
  int compare(X value) { return value.compareTo(value); }
  <A extends B, B extends Comparable<A>> int comparePair(A a, A b) { return a.compareTo(b); }
}

class DependentCapture {
  interface Left { int left(); }
  interface Right { int right(); }
  static class Base { int count = 2; }
  static class Value extends Base implements Left, Right {
    public int left() { return 3; }
    public int right() { return 5; }
  }

  static class Pair<B extends A, A extends Base & Left> { B value; }

  static int read(Pair<? extends Right, ? extends Object> pair) {
    var value = pair.value;
    return pair.value.count + value.left() + value.right();
  }

  static int run() {
    Pair<Value, Value> pair = new Pair<>();
    pair.value = new Value();
    return read(pair);
  }

  static List<Class<? extends Object>> classes(List<Class<?>> types) {
    return types;
  }

  interface Box<T> { T get(); }

  static <T> Box<T> meet(Box<? super T> x, Box<? super T> y) { return null; }

  static <T extends Left> int both(Box<T> x, Box<Right> y) {
    var value = meet(x, y).get();
    return value.left() + value.right();
  }
}

class WildcardArguments {
  <X, A extends List<? extends X>, Y, B extends List<? extends Y>> void upper(List<A> a, List<B> b) {}
  <Z, U extends List<Z>> void direct(U value) {}
  <Z> void order(Z[] values, java.util.Comparator<Z> comparator) {}

  void accept(List<List<?>> values, List[] array, java.util.Comparator<List<?>> comparator) {
    upper(values, values);
    direct(values.get(0));
    order(array, comparator);
  }
}

class FunctionalTarget {
  static <T> T identity(T value) { return value; }

  static int run() {
    java.util.function.IntSupplier supplier = identity(() -> 7);
    List<java.util.function.ToIntFunction<String>> functions = List.of(String::length, s -> s.indexOf('x'));
    return supplier.getAsInt() + functions.get(0).applyAsInt("abc") + functions.get(1).applyAsInt("ax");
  }
}

class NestedTarget {
  static int value;

  static <T, R> java.util.function.Function<? super T, ? extends R> wrap(
      java.util.function.Function<? super T, ? extends R> fn) { return fn; }

  static <T> T invoke(T input, java.util.function.Function<? super T, ? extends T> fn) {
    return fn.apply(input);
  }

  static <T> T nested(T input, java.util.function.Function<? super T, ? extends T> fn) {
    return invoke(input, wrap(fn));
  }

  static <T> T map(java.util.function.Function<String, T> f) { return f.apply("abc"); }
  static <T> T identity(T value) { return value; }
  @SuppressWarnings("unchecked")
  static <T> T[] array(T... values) { return values; }
  static <A, B> B apply(A a, java.util.function.Function<A, B> f) { return f.apply(a); }
  static <T> void route(Consumer<T> sink, java.util.function.Function<Integer, T> make) {
    sink.accept(make.apply(3));
  }
  static void choose(Consumer<String> action) { action.accept("four"); }
  static void choose(Runnable action) { action.run(); }
  static void store(String s) { value = s.length(); }
  static void store(Integer i) { value = i * 2; }

  static void run(Object input) {
    assert nested("java", String::toUpperCase).equals("JAVA");
    var text = identity(identity(map(s -> s.trim())));
    assert text.length() == 3;
    List<? extends List<? extends Number>> rows = List.of(List.of(42));
    var first = rows.stream().map(List::getFirst).findFirst().get();
    assert first.intValue() == 42;
    var words = identity(array(map(s -> s.trim()), map(s -> s.substring(1))));
    assert words.getClass() == String[].class && words[1].equals("bc");
    assert apply(map(s -> s.length()), n -> n.intValue()) == 3;
    choose(NestedTarget::store);
    assert value == 4;
    route(identity(NestedTarget::store), n -> n + 1);
    assert value == 8;
    route(identity(NestedTarget::store), n -> "word");
    assert value == 4;
    List<java.util.function.Supplier<String>> choices =
        List.of(input instanceof String s ? identity(() -> s) : () -> "");
    assert choices.get(0).get().equals(input);
  }
}
