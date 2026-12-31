package api;

import java.util.List;

public class Container<T> {
  protected static class Reader {
    public int count;
    public int read() { return count; }
  }

  public Reader reader() { return new Reader(); }

  public static class Base<E> {
    public E inherited;
  }

  public static class Pair<A extends CharSequence, B extends A> {
    public B second;
  }

  public static class Forward<A extends B, B extends Number> {
    public A first;
  }

  public static <A extends B, B extends Number> A bounded(A value) { return value; }

  public static Pair<String, ?> pair() { return null; }

  public class Item extends Base<String> {
    public class View {
      public T key;
    }

    public T value;
    public List<String> strings;

    public <U> U echo(U value) { return value; }
  }

  public static <U> U identity(U value) { return value; }
}
