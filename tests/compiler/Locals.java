class Locals {
    static int f(int value) {
        var prefix = new String("x");
        final var n = 5;
        class Middle {
            int read() {
                class Inner {
                    int read() { return prefix.length() + value + n; }
                }
                return new Inner().read();
            }
        }
        return new Middle().read();
    }
    static long g(long a) {
        class Point {
            final long x;
            Point(long x) { this.x = x; }
            long sum() { return a + x; }
        }
        return new Point(2L).sum();
    }
}
