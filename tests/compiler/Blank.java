class Blank {
    static int f(boolean flag, int x) {
        long v;
        int left = x;
        if (flag) {
            v = 1;
        } else {
            v = 2;
        }
        return left;
    }
    static int test(boolean b) {
        int x;
        if (b) x = 1;
        else x = 2;
        return x;
    }
}
