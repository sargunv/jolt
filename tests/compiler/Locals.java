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

class Forwarded {
  static void check(String prefix, double fraction, int count, long id) {
    class Base {
      String name() {
        return prefix + fraction + count;
      }
    }
    class Child extends Base {
      String label() {
        return name() + id;
      }
    }
    Runnable action = () -> {
      String first = new Base() {
        String label() {
          return name() + id;
        }
      }.label();
      assert first.equals(new Child().label());
      assert first.equals("v2.074");
    };
    action.run();
  }
}
