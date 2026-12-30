public class Main {
  static final long L = 0xffffffff;
  static final byte B = 127;
  static final char C = 65535;
  static final double D = 42L;

  static long widen(int n) {
    return n;
  }

  public static void main(String[] args) {
    System.out.println(widen(42));
    Assertions.run();
    System.out.println(new Anonymous().message("hello").read());
    System.out.println(Anonymous.run(7));
    System.out.println(Operation.PLUS.apply(Operation.TIMES.apply(20)));
    Operators.print(0);
    System.out.println(Resources.count());
    System.out.println(Next.read());
    System.out.println(Index.run());
    System.out.println(Locals.f(36) + Locals.g(1L));
    System.out.println(Closures.f(3) + Closures.test(4).getAsInt());
    new Closures().read().run();
    new Early().new Inner(7L);
    System.out.println(new Early.Child(new Early()).get());
    System.out.println(Updates.compute());
    System.out.println(Refs.compute("method"));
    System.out.println(new Adapter().test());
    System.out.println(Compound.read(true) + Compound.read(false));
    Overridden override = new Overridden();
    System.out.println(override.original().get() + override.new Calls().read());
    System.out.println(new CounterOwner().new Worker().update());
    System.out.println(Boxing.compute() + Boxing.recover(2));
    System.out.println(Varargs.run());
    System.out.println(Uses.run());
    System.out.println(Inferred.run());
    System.out.println(Producers.run());
    System.out.println(Mapping.run(4));
    System.out.println(Diamonds.run());
    System.out.println(Failures.run());
    System.out.println(Failures.missing());
    Row<String> row = new Row<>("id");
    System.out.println(row.key() + row.count());
    System.out.println(new Range(4, 2).equals(new Range(4, 4)));
    System.out.println(new Checked(" sample ").name());
    System.out.println(new Ticket(5).value());
    System.out.println(Paint.run());
    System.out.println(Operands.run(false));
    System.out.println(Iteration.sum(new int[] {5, -2, 7}, java.util.List.of(3, 4)));
    System.out.println(new Weighted<Number>(Integer.valueOf(3), 4L).count());
    Echo<String> words = new Echoing();
    System.out.println(words.echo("bridge"));
    System.out.println(Cleanup.nested("lock", 1) + Cleanup.calls);
    System.out.println(Constants.read(new Values()) + Constants.select(null) + Constants.call());
    System.out.println(ProtectedYield.choose(2));
    System.out.println(Cleanup.divide(args, 0) + Cleanup.divide(args, 7) + Cleanup.count(8L));
    System.out.println(Switches.choose(32) + Switches.dense(2) + Switches.scan(7));
    System.out.println(Numeric.bits(true, false, Long.MAX_VALUE));
    System.out.println(new Child().value());
    System.out.println(Strings.show("ok", 4));
    System.out.println(Strings.escaped(7).length());
    System.out.println(Arrays.total(10));
    System.out.println(Arrays.nested());
    System.out.println(Overloads.sum(Overloads.select("hello"), 2));
    System.out.println(Patterns.matches(java.util.List.of("ok"), new int[0]));
    System.out.println(Patterns.measure("a", new Object[] {"bc"}));
    System.out.println(Patterns.measure("a", new Object[] {5}));
    System.out.println(Patterns.any(java.util.List.of("ok")));
    System.out.println(Patterns.read(null));
    System.out.println(Patterns.same(new Patterns.First()));
    System.out.println(Blank.test(true));
    Counter counter = new Counter();
    System.out.println(counter.add(2));
    System.out.println(Control.edges("start", new int[] {1, 2, -1}));
    System.out.println(Control.edges(null, new int[0]));
    System.out.println(Control.labeled("ab"));
    System.out.println(Control.labeled(null));
    System.out.println(Control.once(3));
    System.out.println(Switches.hash("Ea") + Switches.hash("FB") + Switches.hash("🚀"));
    System.out.println(Switches.nullable("yes") + Switches.nullable(null));
    System.out.println(Switches.guarded("abc", "ab") + Switches.guarded("abc", null));
    System.out.println(Switches.guarded(7, "x") + Switches.guarded(null, null));
    System.out.println(Switches.nested(1) + Switches.nested(2));
    System.out.println(Shapes.run());
    System.out.println(Switches.guardedYield(1) + Switches.guardedYield(0));
    System.out.println(Control.fib(Control.sum(9)));
    System.out.println("漢字\0🚀");
  }
}
