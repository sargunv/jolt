package base;

abstract class Base<T> {
  abstract void accept(T value);
}

public abstract class Parent<U> extends Base<U> {
  void accept(String value) {}
}
