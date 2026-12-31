class Overlaps {
    Overlaps(int count) {
        class Item {}
        class Item {}
    }

    static {
        class Value {}
        { class Value {} }
    }

    <T> void accept(T value) {
        record Key() {}
        Runnable r = () -> { class Key {} };
        { interface Key {} }
    }

    { int n = 1; int n = 2; }

    void select(int x) {
        switch (x) {
            case 1:
                class Label {}
                break;
            default:
                Label label = null;
        }
    }
}
