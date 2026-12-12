"""Member classes and their enclosing instances (JLS §§8.1.3, 15.9.2)."""

from cases import Case, invalid, program


def inner_cases():
    yield program(
        "inner-private",
        """
        Main a = new Main();
        Main b = new Main();
        a.value = 9;
        Inner x = a.make(21);
        Inner y = b.new Inner(42);
        System.out.println(x.next() + y.next());
        System.out.println(x.value + a.value + b.value);
        System.out.println(x.owner() == a);
        """,
        """
        private int value = 3;
        private int plus(int n) { return value + n; }
        private final class Inner {
            private final int value;
            private Inner(int n) { value = n; }
            int next() { Main.this.value++; return plus(value); }
            Main owner() { return Main.this; }
        }
        Inner make(int value) { return new Inner(value); }
        """,
    )
    yield program(
        "inner-init-and-delegate",
        """
        Main m = new Main();
        System.out.println(m.new Read().result);
        System.out.println(m.new Read(11L, 0.5).result);
        """,
        """
        private int n = 8;
        class Read {
            long result = n++;
            { result += n; }
            Read() { this(n + 10, 0.75); }
            Read(long x, double d) { result += x + (long) (d * 4); }
        }
        """,
    )
    yield program(
        "inner-qualifier-order",
        """
        System.out.println(get(false).new Add(arg()).value);
        try {
            get(true).new Add(arg());
        } catch (NullPointerException e) {
            System.out.println("null");
        }
        """,
        """
        static Main get(boolean missing) {
            System.out.print("get ");
            return missing ? null : new Main();
        }
        static int arg() { System.out.print("arg "); return 42; }
        class Add {
            int value;
            Add(int n) { value = n; }
        }
        """,
    )
    yield program(
        "inner-super",
        """
        Main m = new Main();
        Derived child = m.new Derived();
        System.out.println(child.result);
        System.out.println(child.read());
        """,
        """
        private int x = 5;
        class Base {
            int result;
            Base(int start) { result = read() + start; }
            int read() { return -1; }
        }
        class Derived extends Base {
            Derived() { super(x); }
            int read() { return ++x; }
        }
        """,
    )
    yield program(
        "inner-static-scope",
        """
        System.out.println(Static.get());
        System.out.println(Inner.get());
        System.out.println(new Main().new Inner().shadow());
        """,
        """
        private static int n = 40;
        private static int next() { return ++n; }
        static class Static { static int get() { return n + next(); } }
        class Inner {
            static int get() { return next() + n; }
            int shadow() { int n = 10; return n + Main.n; }
        }
        """,
    )
    yield program(
        "inner-constructor-only",
        """
        Main m = new Main();
        m.new Item();
        m.new Item(2);
        System.out.println(m.value);
        """,
        """
        int value = 5;
        class Item {
            Item() { this(value); }
            Item(int n) { value += n; }
        }
        """,
    )
    yield program(
        "inner-siblings",
        """
        System.out.println(new Main().new A().make().get());
        """,
        """
        int x = 21;
        class A { B make() { return new B(x); } }
        class B {
            private int y;
            private B(int n) { y = n; }
            int get() { return x + y; }
        }
        """,
    )
    yield program(
        "inner-lambda",
        """
        Main obj = new Main();
        System.out.println(obj.maker().apply(4).read().getAsInt());
        System.out.println(obj.lambda().get().read().getAsInt());
        """,
        """
        private int base = 38;
        class Inner {
            int n;
            Inner(int n) { this.n = n; }
            java.util.function.IntSupplier read() { return () -> n + base; }
        }
        java.util.function.IntFunction<Inner> maker() { return Inner::new; }
        java.util.function.Supplier<Inner> lambda() { return () -> new Inner(5); }
        """,
    )
    yield program(
        "inner-outer-inherited",
        """
        Child c = new Child();
        System.out.println(c.new Inner().result());
        """,
        """
        static class Child extends Main {}
        private int number = 40;
        class Inner { int result() { return number + 2; } }
        """,
    )
    yield Case(
        "inner-binary",
        {
            "lib/Counter.java": """
                package lib;
                public class Counter {
                    private long n;
                    public Counter(long start) { n = start; }
                    public class Step {
                        private final long step;
                        public Step() { this(1); }
                        public Step(long amount) { step = amount; }
                        public long advance() { return n += step; }
                    }
                }
            """
        },
        "Client",
        client="""
        import lib.Counter;
        import lib.Counter.Step;
        public class Client {
            public static void main(String[] args) {
                Counter c = new Counter(32);
                Step a = c.new Step();
                Counter.Step b = c.new Step(9L);
                System.out.println(a.advance());
                System.out.println(b.advance());
                System.out.println(a.getClass().getDeclaringClass().getName());
            }
        }
        """,
    )
    yield Case(
        "inner-binary-generic",
        {
            "lib/Bag.java": """
                package lib;
                public class Bag {
                    private String name = "bag";
                    public class Slot<T> {
                        private final T value;
                        public Slot(T t) { value = t; }
                        public T get() { return value; }
                        public String label() { return name; }
                    }
                }
            """
        },
        "Client",
        client="""
        import lib.Bag;
        public class Client {
            public static void main(String[] args) {
                Bag bag = new Bag();
                Bag.Slot<String> slot = bag.new Slot<>("text");
                System.out.println(slot.label() + slot.get().length());
            }
        }
        """,
    )
    for name, reason, source in [
        (
            "static-new",
            "non-static.cant.be.ref",
            "class I {} static I f(){ return new I(); }",
        ),
        (
            "static-this",
            "non-static.cant.be.ref",
            "class I { static Bad f(){return Bad.this;} }",
        ),
        (
            "static-nested",
            "non-static.cant.be.ref",
            "static class I { Bad f(){return Bad.this;} }",
        ),
        (
            "static-read",
            "non-static.cant.be.ref",
            "int n; class I { static int f(){return n;} }",
        ),
        (
            "static-call",
            "non-static.cant.be.ref",
            "void f(){} static class I { void g(){f();} }",
        ),
        (
            "static-qualified",
            "qualified.new.of.static.class",
            "static class I {} I f(){return this.new I();}",
        ),
        (
            "bad-qualifier",
            "cant.resolve.location",
            "class I {} I f(String s){return s.new I();}",
        ),
        (
            "outer-final",
            "cant.assign.val.to.var",
            "final int x=1; class I {void f(){x++;}}",
        ),
        (
            "hidden-method",
            "cant.apply.symbol",
            "void f(int x){} class I {void f(){f(1);}}",
        ),
        (
            "hidden-ctor",
            "cant.apply.symbol",
            "class I {} I f(){ return new I(this); }",
        ),
        ("recursive", "recursive.ctor.invocation", "class I { I(){this();} }"),
    ]:
        yield invalid(f"inner-bad-{name}", reason, source)
    yield program(
        "inner-qualified-super",
        """
        Main m = new Main();
        System.out.println(new Child(m).get());
        try { new Child(null); }
        catch (NullPointerException e) { System.out.println("null"); }
        """,
        """
        int n = 40;
        class Base {
            int delta;
            Base(int delta) { this.delta = delta; }
            int get() { return n + delta; }
        }
        static class Child extends Base {
            Child(Main enclosing) { enclosing.super(2); }
        }
        """,
    )
    yield program(
        "inner-anonymous-constructor",
        """
        System.out.println(new Main().make("answer", 2).describe());
        """,
        """
        private int offset = 5;
        static class Value {
            long base;
            Value(long n) { base = n; }
            String describe() { return "?"; }
        }
        Value make(String key, int delta) {
            return new Value(35L) {
                int n = delta;
                private String label = key;
                { n += offset; }
                String describe() { return label + (base + n); }
            };
        }
        """,
    )
    yield program(
        "inner-nested-iterator",
        """
        long sum = 0;
        for (long i : values("ABC")) sum += i;
        System.out.println(sum);
        """,
        """
        static Iterable<Integer> values(String s) {
            return new Iterable<Integer>() {
                public java.util.Iterator<Integer> iterator() {
                    return new java.util.Iterator<Integer>() {
                        private int index;
                        private final int end = s.length();
                        public boolean hasNext() { return index < end; }
                        public Integer next() { return (int) s.charAt(index++); }
                    };
                }
            };
        }
        """,
    )
    yield program(
        "inner-anonymous-implicit",
        """
        Main m = new Main();
        Runnable task = m.task();
        m.n = 41;
        task.run();
        """,
        """
        private int n;
        private void show(int v) { System.out.println(v); }
        Runnable task() {
            return new Runnable() { public void run() { show(++n); } };
        }
        """,
    )
    yield program(
        "inner-unbox-and-widen",
        """
        for (Number n : new int[]{5, 9}) System.out.println(n.longValue());
        for (double d : java.util.List.of(6, 3)) System.out.println(d);
        """,
    )
    yield program(
        "inner-serializable",
        """
        System.out.println(new Main().new Node().getClass().isMemberClass());
        """,
        """
        class Node implements java.io.Serializable {}
        """,
    )
    yield invalid(
        "inner-bad-qualified-super",
        "illegal.qual.not.icls",
        "static class X {} static class Y extends X { Y(Bad b){ b.super(); } }",
    )
    yield invalid(
        "inner-bad-unbox",
        "prob.found.req",
        "void f(Iterable<Long> values) { for (int n : values) {} }",
    )
    yield Case(
        "inner-bad-private",
        {
            "Bad.java": "class Owner { private class Hidden { public Hidden(){} } }\n"
            "class Bad { Object f(Owner o) { return o.new Hidden(); } }"
        },
        None,
        "report.access",
    )
    yield program(
        "inner-deep-chain",
        """
        Main m = new Main();
        Middle mid = m.new Middle();
        Middle.Leaf leaf = mid.new Leaf();
        System.out.println(leaf.next());
        System.out.println(leaf.task(5).getAsInt());
        System.out.println(leaf.owner() == m);
        System.out.println(leaf.middle() == mid);
        """,
        """
        private int n = 20;
        private int step() { return ++n; }
        class Middle {
            private int n = 8;
            class Leaf {
                Leaf(Main.Middle Middle.this) {}
                int next() { return step() + n++ + Main.this.n; }
                Main owner() { return Main.this; }
                Middle middle() { return Main.Middle.this; }
                java.util.function.IntSupplier task(int d) {
                    return () -> d + n + Main.this.n;
                }
            }
        }
        """,
    )
    yield program(
        "inner-deep-initialization",
        """
        Main m = new Main();
        M.N.P p = m.new M().new N().new P();
        System.out.println(p.answer);
        System.out.println(p.copy().answer);
        """,
        """
        private int value = 20;
        class Base {
            int answer;
            Base(int v) { answer = read() + v; }
            int read() { return 0; }
        }
        class M {
            class N {
                class P extends Base {
                    P() { this(value); }
                    P(int v) { super(v + 1); }
                    int read() { return ++value; }
                    P copy() { return new P(); }
                }
            }
        }
        """,
    )
    yield program(
        "inner-deep-static",
        """
        System.out.println(new Scope().new Member().get());
        System.out.println(new Other().new Member().get());
        System.out.println(Other.Member.class.getDeclaringClass().getName());
        System.out.println(Scope.Member.class.getNestHost().getName());
        """,
        """
        private static int n = 20;
        private static int f() { return ++n; }
        private static class Scope {
            private int value = 21;
            class Member {
                int get() { return f() + value + new Other().new Member().get(); }
            }
        }
        static class Other {
            private static int n = 7;
            private class Member { private int get() { return n; } }
        }
        """,
    )
    yield program(
        "inner-deep-anonymous",
        """
        new Main().new Outer().new Inner().make(2).run();
        """,
        """
        private int n = 40;
        class Outer {
            class Inner {
                Runnable make(int delta) {
                    return new Runnable() {
                        public void run() { System.out.println(n + delta); }
                    };
                }
            }
        }
        """,
    )
    yield program(
        "inner-deep-private-inheritance",
        """
        Main m = new Main();
        m.n = 21;
        System.out.println(m.new Child().read());
        """,
        """
        private int n;
        private int get() { return n; }
        class Child extends Main { int read() { return n + get(); } }
        """,
    )
    yield Case(
        "inner-deep-binary",
        {
            "lib/Library.java": """
                package lib;
                public class Library {
                    public interface API {
                        class Outer {
                            private int n = 34;
                            public class Middle {
                                public class Leaf {
                                    public int plus(int k) { return n + k; }
                                }
                            }
                        }
                    }
                }
            """
        },
        "Client",
        client="""
        import lib.Library.API.Outer;
        import lib.Library.API.Outer.Middle.Leaf;
        public class Client {
            public static void main(String[] args) {
                Outer.Middle middle = new Outer().new Middle();
                Leaf leaf = middle.new Leaf();
                System.out.println(leaf.plus(8));
                System.out.println(Leaf.class.getCanonicalName());
                System.out.println(Leaf.class.getNestHost().getName());
            }
        }
        """,
    )
    for name, reason, source in [
        (
            "static-field",
            "non-static.cant.be.ref",
            "int n; static class M { class I { int f() { return n; } } }",
        ),
        (
            "static-this",
            "non-static.cant.be.ref",
            "class M { static class I { Bad f() { return Bad.this; } } }",
        ),
        (
            "static-new",
            "non-static.cant.be.ref",
            "class S {} static class M { class I { S f(){return new S();} } }",
        ),
        (
            "name",
            "already.defined",
            "class M { class Bad {} }",
        ),
        (
            "before-super",
            "cant.ref.before.ctor.called",
            "Bad(Object o) {} class M extends Bad { M(){ super(new M()); } }",
        ),
    ]:
        yield invalid(f"inner-deep-bad-{name}", reason, source)
    yield Case(
        "inner-deep-generic",
        {
            "lib/Box.java": """
                package lib;
                public class Box<T> {
                    private final T t;
                    public Box(T t) { this.t = t; }
                    public class Slot<U> {
                        private final U u;
                        public Slot(U u) { this.u = u; }
                        public class Entry {
                            public T key() { return t; }
                            public U value() { return u; }
                        }
                        public Entry entry() { return new Entry(); }
                    }
                }
            """
        },
        "Client",
        client="""
        import lib.Box;
        public class Client {
            public static void main(String[] args) {
                Box<String> b = new Box<>("key");
                Box<String>.Slot<Integer> s = b.new Slot<>(42);
                Box<String>.Slot<Integer>.Entry e = s.new Entry();
                System.out.println(e.key().length() + e.value().intValue());
                System.out.println(s.entry().value().longValue());
            }
        }
        """,
    )
    yield program(
        "inner-deep-reifiable",
        """
        Box<?>.Middle.Leaf<?>[] items = new Box<?>.Middle.Leaf<?>[2];
        System.out.println(items.length);
        """,
        """
        static class Box<T> { class Middle { class Leaf<U> {} } }
        """,
    )
    yield invalid(
        "inner-deep-bad-array",
        "generic.array.creation",
        """
        static class Box<T> { class Middle { class Leaf<U> {} } }
        Object f() { return new Box<String>.Middle.Leaf<?>[1]; }
        """,
    )
    yield Case(
        "inner-deep-annotations",
        {
            "Top.java": """
                import java.lang.annotation.*;
                @Target(ElementType.TYPE_USE) @interface Mark {}
                class Top<T> {
                    class Middle {
                        class Leaf<U> {
                            @Mark Leaf() {}
                        }
                    }
                    Top<String>.@Mark Middle.@Mark Leaf<@Mark Integer> item;
                }
            """
        },
        None,
    )
