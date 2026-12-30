class Updates {
    static int calls;
    long n;
    byte b;
    String text = "x";
    static Updates receiver(Updates u) { calls++; return u; }
    static int compute() {
        var u = new Updates();
        int[] a = { 2, 3 };
        long[] wide = {7};
        int i = 0;
        a[i++] *= 10;
        int old = a[--i]++;
        int next = ++a[i];
        long before = wide[i]--;
        long after = ++wide[i];
        receiver(u).n += 7;
        long post = receiver(u).n--;
        long pre = ++receiver(u).n;
        receiver(u).b *= 8;
        byte small = ++u.b;
        u.text += calls;
        Object wideText = u;
        wideText += u.text;
        assert ((String) wideText).endsWith(u.text);
        int sum = (a[1] += 2);
        return old + next + (int)(before + after + pre + post) + small + sum + u.text.length() + calls;
    }

    Integer boxed = 1200;
    static class Box<T> { T value; }

    static void boxedUpdates() {
        final Updates u = new Updates();
        Integer original = u.boxed;
        int before = calls;
        Integer previous = receiver(u).boxed++;
        assert previous == original && calls == before + 1;
        Integer[] values = {3, 7};
        int i = 0;
        int total = values[i++] += ++receiver(u).boxed;
        assert i == 1 && total == 1205 && values[0] == total;
        Box<Integer> box = new Box<>();
        box.value = 42;
        Integer old = box.value++;
        assert old == 42 && box.value == 43;
        Byte small = 127;
        Byte last = small++;
        assert last == 127 && small == -128;
        Boolean flag = true;
        flag &= false;
        assert !flag;
        try {
            receiver(null).boxed += ++i;
        } catch (NullPointerException expected) {
            assert i == 1 && calls == before + 3;
            return;
        }
        throw new AssertionError();
    }
}
