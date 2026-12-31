class NameLookup {
    static class Member {}
    Member[] members = {new Member()};
    static void f() {
        class Local {}
        NameLookup$1Local a = null;
        NameLookup$Member b = null;
        Local[] instances = {new Local()};
        Dollar$Sign c = null;
    }
}
class Dollar$Sign {}

interface MissingMember<T> {
    default void test(MissingMember<T> other) {
        missing();
        this.missing();
        other.<T>missing(1);
        MissingMember.missing();
    }
}
