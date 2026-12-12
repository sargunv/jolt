class DiamondCreation<T> {
    class Cell<V> { Cell(V value) {} }

    void method() {
        Object list = new java.util.ArrayList<>();
        Cell<Integer> cell = new DiamondCreation<T>.Cell<>(1);
        Cell<String> text = new DiamondCreation<T>.Cell<String>("x") {};
    }
}
