class MethodEntry {
    static MissingReturn apply(MissingReceiver this, MissingParameter p) throws Unknown {
        return null;
    }

    void read(final String this) {}
    void write(String Other.this) {}
    int count() { return "bad"; }
    native int compute() { return 0; }
    void fail() throws Missing, String {}

    class Inner {
        Object bad = String.this;
        void self(Inner MethodEntry.this) {}
    }

    static class Nested {
        Object bad = MethodEntry.this;
    }
}

class Varargs {
    int first() { return "bad"; }
    @SafeVarargs Varargs() {}
    @SafeVarargs void virtual(String... args) {}
    @SafeVarargs private <T> void safe(T... args) {}
}
