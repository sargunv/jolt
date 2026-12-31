class Boxing {
    static long select(long v) { return v; }
    static long select(Integer v) { return -1; }
    static int choose(Object v) { return 1; }
    static int choose(int v) { return 2; }
    static int inc(Integer v) { return v + 1; }
    static long sum(Integer a, int b, Boolean enabled) {
        if (!enabled) return 0;
        Byte small = 100;
        Long wide = select(b);
        Integer c = b;
        int d = c;
        return inc(1) + choose(a) + (a == b ? wide : d) + small;
    }
    static Object box(int value) { return value; }
    static <T, U extends T> int unbox(U value) { return (int) value; }
    static int compute() {
        Integer i = 2;
        Object o = box(i);
        assert unbox(o) == i;
        assert (String) (Object) null == null;
        Number n = 42;
        return (int) o + n.intValue() + (int) sum(i, 2, true);
    }

    static int recover(int n) {
        var value = switch (n) {
            case 0 -> 0;
            default -> {
                try { yield (Integer) null; }
                catch (NullPointerException ignored) { yield 1; }
            }
        };
        return value;
    }
}
