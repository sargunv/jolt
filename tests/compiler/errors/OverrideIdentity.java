interface Reader<T> {
    T read();
}

class BrokenReader implements Reader<String> {
    @Override public Object read() { return null; }
}

class Storage<T> {
    public void write(T value) {}
    static void reset() {}
    @Deprecated public final void close() {}
}

class Store extends Storage<String> {
    @Override public void write(Object value) {}
    static <U> void reset() {}
    @Override private void close() {}
}

interface Copies {
    @Override Object clone();
    @Override default int hashCode() { return 0; }
}

enum Entry {
    ONE {
        @Override protected void finalize() {}
    };
    void finalize(int n) {}
}

enum Operation {
    READ;
    @Override public <T> void finalize() {}
}
