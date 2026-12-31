interface Tag<T> {}

class Outer<T> {
    static class Nested<V> {}
    class Item<V> implements Tag<T> {}
}

class InvalidMembers {
    Outer<String>.Nested<Integer> badStatic;
    Outer<String>.Item badMember;
    Outer.Item<Integer> badOwner;

    Object cast(Outer<Integer>.Item<String>[] values) {
        return (Outer<? super Number>.Item<String>[]) values;
    }
}

class Mixed<T> extends Outer<T> {
    class Conflict extends Item<Integer> implements Tag<String> {}
}

class BoundAccess<E extends BoundAccess<E>> {
    private int x;
    private int get() { return x; }
    int read(E e) { return e.x + e.get(); }
}
