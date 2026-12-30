interface Tag<T> {}

class Outer<T> {
    static class Nested<V> {}
    class Item<V> implements Tag<T> {}
}

class InvalidMembers {
    Outer<String>.Nested<Integer> badStatic;
    Outer<String>.Item badMember;
    Outer.Item<Integer> badOwner;
}

class Mixed<T> extends Outer<T> {
    class Conflict extends Item<Integer> implements Tag<String> {}
}
