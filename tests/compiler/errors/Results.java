interface Value<T> {
    T value();
}

class WrongResult implements Value<String> {
    public Object value() { return null; }
}

class PrimitiveResult implements Value<Boolean> {
    public boolean value() { return false; }
}

record ExplicitResult(String value) implements Value<Number> {
    public String value() { return value; }
}

record ImplicitResult(int value) implements Value<Integer> {}

class RawResultList implements Value<java.util.List<String>> {
    public java.util.List value() { return null; }
}
