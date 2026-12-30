abstract enum AbstractEnum { A }
final enum FinalEnum { B }
abstract record AbstractRecord(int x) {}
final interface FinalInterface {}

interface Enclosing {
    protected class Nested {}
    private record Entry(int n) {}
}

@interface Elements {
    default int first() { return 1; }
    static int second() { return 2; }
    private int third() { return 3; }
    abstract static int fourth();
}

enum Visibility {
    ONLY;
    protected Visibility() {}
}
