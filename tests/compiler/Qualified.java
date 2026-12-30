class Qualified {
    private int value = 20;
    class Inner {
        private int value;
        Inner(int v) { this.value = v; }
        int total() { return Qualified.this.value + value; }
    }
    static class Factory {
        static Qualified.Inner create(Qualified obj) {
            return obj.new Inner(22);
        }
    }
}
class Next {
    static int read() { return Qualified.Factory.create(new Qualified()).total(); }
}

interface Directory {
    java.util.List<Qualified.Inner> entries();
    interface Store {
        interface Handle {}
    }
}

class Index<K> {
    class Entry<V> {
        K key;
        V value;

        Entry(K key, V value) {
            this.key = key;
            this.value = value;
        }

        class View {
            K key() { return Entry.this.key; }
            V value() { return Entry.this.value; }
            java.util.function.Supplier<K> reader(int Entry) {
                return Entry.this::read;
            }
        }

        K read() { return key; }
        View view() { return new View(); }
    }

    Entry<Integer> make(K k) {
        return new Index<K>.Entry<>(k, 42) {};
    }

    static int run() {
        Index<String> index = new Index<>();
        Index<String>.Entry<Integer> item = index.make("text");
        Index<String>.Entry<Integer>.View view = item.new View();
        assert view.reader(0).get().equals("text");
        return view.key().length() + item.view().value();
    }
}

class EnclosingConstructor {
    class Stored implements java.io.Serializable {
        int this$0;

        Stored(int value) {
            class Local {
                int read() { return value; }
            }
            this$0 = new Local().read();
        }
    }
}
