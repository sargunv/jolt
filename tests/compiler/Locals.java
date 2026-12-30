class LocalOwner<T> {
    void instance() {
        class Parent {}
        class Child extends Parent {}
        Runnable action = new Runnable() {
            class Member<U> {}
            Member<T> field = new Member<>();
            public void run() { assert field != null; }
        };
        action.run();
        assert new Child() instanceof Parent;
    }

    static void nested() {
        class Local<U> {
            class Member<V> {}
            Member<U> field = new Member<>();
        }
        assert new Local<String>().field != null;
    }
}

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
  static int amount = 1;

  static int lexical(int amount) {
    java.util.function.IntSupplier read = () -> amount;
    class Local {
      int amount = 2;
      class Member {
        int read() { return amount; }
      }
    }
    return read.getAsInt() + new Local().new Member().read();
  }

  static long recursive(int value, long delta) {
    class Local {
      Local copy() {
        return new Local();
      }

      java.util.function.Supplier<Local> factory() {
        return Local::new;
      }

      Local child(int extra) {
        return new Local() {
          long sum() {
            return super.sum() + extra;
          }
        };
      }

      long sum() {
        return delta + value;
      }
    }
    return new Local().copy().factory().get().child(3).sum();
  }

  static int shadowed(int value) {
    class First {
      int read() { return value; }
    }
    class Second {
      int read(long value) {
        class Both {
          int sum() {
            return new First().read() + (int) value;
          }
        }
        java.util.function.IntSupplier sum = () -> new Both().sum();
        return sum.getAsInt();
      }
    }
    return new Second().read(1);
  }

  static void discarded(int value) {
    if (false) {
      Runnable skipped = () -> System.out.println(value);
    }
    Runnable kept = () -> {
      if (false) {
        class Nested {}
        System.out.println(value);
      }
    };
    kept.run();
  }

  static void check(String prefix, double fraction, int count, long id) {
    java.util.function.IntSupplier direct = () -> prefix.indexOf(count);
    var anonymous = new java.util.function.IntSupplier() {
      public int getAsInt() {
        return prefix.indexOf(count);
      }
    };
    assert direct.getAsInt() == anonymous.getAsInt();
    discarded(count);
    assert lexical(40) == 42;
    assert shadowed(41) == 42;
    assert recursive(4, 35L) == 42;
    int unused;
    java.util.function.IntSupplier constant = () -> false ? unused : 42;
    assert constant.getAsInt() == 42;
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
