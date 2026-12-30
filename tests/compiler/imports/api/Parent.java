package api;
public class Parent {
    public static int count() { return 1; }
    public static int size;

    public static class Nested {
        public static class Leaf {}
        public static int count;
        public static int size() { return 2; }
    }
}
