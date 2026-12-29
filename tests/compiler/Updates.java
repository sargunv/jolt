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
        int sum = (a[1] += 2);
        return old + next + (int)(before + after + pre + post) + small + sum + u.text.length() + calls;
    }
}
