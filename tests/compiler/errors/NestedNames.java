package nested;

class Outer {
    interface Member {
        record Member(int n) {}
    }
    class Member {}
    class Child {
        class Outer {}
    }
}
