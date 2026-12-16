"""Member classes and their enclosing instances (JLS §§8.1.3, 15.9.2)."""

from cases import Case, invalid, program


def inner_cases():
    yield from member_qualifiers()
    yield from instance_constants()
    yield from inherited_contracts()
    yield Case(
        "inner-protected-type-visibility",
        {
            "base/Parent.java": """
                package base;
                public class Parent {
                    protected interface Reader { int read(); }
                    protected @interface Mark {}
                }
            """,
        },
        "Client",
        client="""
            public class Client extends base.Parent {
                @Mark static Reader reader() { return () -> 42; }
                public static void main(String[] args) {
                    System.out.println(reader().read());
                }
            }
        """,
    )
    yield Case(
        "inner-protected-type-unrelated",
        {
            "p/Base.java": "package p; public class Base { protected interface Secret {} }",
            "Other.java": "class Other { p.Base.Secret secret; }",
        },
        None,
        "report.access",
    )
    yield Case(
        "inner-protected-enclosing",
        {
            "base/Parent.java": """
                package base;
                public class Parent<T> {
                    protected T value;
                    protected static int count = 40;
                }
            """,
        },
        "Client",
        client="""
            public class Client extends base.Parent<String> {
                class Inner {
                    int read() {
                        value = value.trim();
                        return value.length() + count++;
                    }
                }
                public static void main(String[] args) {
                    Client owner = new Client();
                    owner.value = " ab ";
                    System.out.println(owner.new Inner().read());
                    System.out.println(owner.value + count);
                }
            }
        """,
    )
    yield Case(
        "inner-protected-hidden-owner",
        {
            "base/Parent.java": """
                package base;
                class Hidden {
                    protected String text = "value";
                    protected static int count = 41;
                }
                public class Parent extends Hidden {}
            """,
            "Main.java": """
                public class Main extends base.Parent {
                    class Inner {
                        String read() { return Main.this.text + ++count; }
                    }
                    public static void main(String[] args) {
                        System.out.println(new Main().new Inner().read());
                    }
                }
            """,
        },
    )
    yield Case(
        "inner-protected-foreign-receiver",
        {
            "base/Parent.java": "package base; public class Parent { protected int value; }",
            "Bad.java": """
                class Bad extends base.Parent {
                    class Inner {
                        int read(base.Parent p) { return p.value; }
                    }
                }
            """,
        },
        None,
        "report.access",
    )
    yield Case(
        "inner-bridge-binary",
        {
            "base/Base.java": """
                package base;
                public class Base<T> {
                    public T echo(T s) { return s; }
                }
            """,
            "base/Text.java": """
                package base;
                public class Text extends Base<String> {
                    @Override public String echo(String s) { return s + "!"; }
                }
            """,
        },
        "Client",
        client="""
            public class Client extends base.Text {
                @Override public String echo(String s) { return super.echo(s) + "?"; }
                public static void main(String[] args) {
                    base.Base<String> ref = new Client();
                    System.out.println(ref.echo("text"));
                    try { ((base.Base) ref).echo(42); }
                    catch (ClassCastException e) { System.out.println("checked"); }
                }
            }
        """,
    )
    yield invalid(
        "inner-bridge-erasure-clash",
        "name.clash.same.erasure.no.override.1",
        """
        interface Sink<T> { void accept(T x); }
        static class Parent { public void accept(Object x) {} }
        static class Child extends Parent implements Sink<String> {
            public void accept(String x) {}
        }
        """,
    )
    yield program(
        "inner-local-early-receiver",
        "new Main();",
        """
        Main() {
            class Local {
                Local(Main Main.this) { System.out.println("local"); }
            }
            new Local();
            super();
            new Local();
        }
        """,
    )
    yield invalid(
        "inner-no-static-local-receiver",
        "non-static.cant.be.ref",
        "static void f() { class Local { Local(Bad Bad.this) {} } }",
    )
    yield Case(
        "inner-outer-super",
        {
            "base/Parent.java": """
                package base;
                public class Parent<T> {
                    protected long count = 1L;
                    protected static int shared = 8;
                    protected T value;
                    protected T read() { return value; }
                    protected long add(long n, double d) { return count + n + (long) d; }
                    protected static int next() { return ++shared; }
                }
            """,
            "Main.java": """
                public class Main extends base.Parent<Integer> {
                    String count = "hidden";
                    Main() { value = 40; }
                    @Override protected Integer read() { return 100; }
                    @Override protected long add(long n, double d) { return -1; }
                    class Inner {
                        void check() {
                            System.out.println(Main.super.read());
                            System.out.println(Main.this.read());
                            System.out.println(Main.super.value++);
                            System.out.println(Main.super.value);
                            System.out.println(Main.super.count++);
                            System.out.println(Main.super.count += 2L);
                            System.out.println(Main.this.count);
                            System.out.println(Main.super.add(2L, 4.5));
                            System.out.println(Main.this.add(2L, 4.5));
                            System.out.println(Main.super.next());
                            Main.super.shared++;
                            System.out.println(Main.super.shared);
                        }
                    }
                    public static void main(String[] args) { new Main().new Inner().check(); }
                }
            """,
        },
    )
    yield program(
        "inner-super-and-virtual",
        """
        new Child().new Inside().both();
        """,
        """
        interface Default { default int value() { return 1; } }
        static class Base implements Default {}
        static class Child extends Base {
            public int value() { return 2; }
            class Inside {
                void both() {
                    System.out.println(Child.this.value());
                    System.out.println(Child.super.value());
                }
            }
        }
        """,
    )
    yield invalid(
        "inner-super-abstract",
        "abstract.cant.be.accessed.directly",
        """abstract class Base { abstract int x(); }
        class Impl extends Base {
            int x() { return 1; }
            class Nested { int call() { return Impl.super.x(); } }
        }""",
    )
    yield program(
        "inner-visibility-bridge",
        """
        System.out.println(new Second().read());
        System.out.println(new PublicChild().read());
        """,
        """
        static class Hidden { public int read() { return 42; } }
        public static class First extends Hidden {}
        public static class Second extends First {}
        protected static class Protected extends Hidden {}
        public static class PublicChild extends Protected {}
        """,
    )
    yield program(
        "inner-bridge-covariant",
        """
        Root r = new Cursor.Child();
        System.out.println(r.parent() == r);
        System.out.println(Cursor.Child.class.getDeclaredMethods()[0].isBridge());
        System.out.println(External.class.getDeclaredMethods().length);
        """,
        """
        public static abstract class Root { public abstract Root parent(); }
        public static abstract class Cursor extends Root {
            @Override public final Cursor parent() { return this; }
            protected static final class Child extends Cursor {}
        }
        static class External extends Cursor {}
        """,
    )
    yield program(
        "inner-bridge-erased",
        """
        Op<String> op = new Text.Scope.Child();
        System.out.println(op.echo("forwarded"));
        try {
            ((Op) op).echo(1);
        } catch (ClassCastException expected) {
            System.out.println("checked");
        }
        System.out.println(new Text.Override().echo("direct"));
        """,
        """
        interface Op<T> { T echo(T x); }
        static class Text implements Op<String> {
            public String echo(String value) { return value; }
            static class Scope { static class Child extends Text {} }
            static class Override extends Text {
                public String echo(String value) { return value.toUpperCase(); }
            }
        }
        """,
    )
    yield program(
        "inner-bridge-clone",
        """
        Copy copy = new Copy.Child();
        System.out.println(copy.clone() == copy);
        """,
        """
        static class Copy {
            public Copy clone() { return this; }
            static class Child extends Copy {}
        }
        """,
    )
    yield invalid(
        "inner-bridge-final",
        "override.meth",
        """
        static class Root { Object value() { return null; } }
        static class Cursor extends Root {
            final String value() { return "parent"; }
            static class Child extends Cursor {
                String value() { return "child"; }
            }
        }
        """,
    )
    yield program(
        "inner-anonymous-object-method",
        """
        Contract obj = new Pending() { public int get() { return 42; } };
        System.out.println(obj.equals(obj));
        System.out.println(obj.get());
        """,
        """
        interface Contract { boolean equals(Object other); int get(); }
        abstract static class Pending implements Contract {}
        """,
    )
    yield program(
        "inner-anonymous-lambda",
        """
        Main m = new Main();
        Runnable r = m.factory(40).apply(2);
        System.out.println(r.getClass().getEnclosingMethod().getName());
        r.run();
        """,
        """
        int n;
        java.util.function.IntFunction<Runnable> factory(int base) {
            return delta -> new Runnable() {
                public void run() { n = base + delta; System.out.println(n); }
            };
        }
        """,
    )
    yield program(
        "inner-anonymous-overloaded",
        """
        Main m = new Main(42);
        System.out.println(m.task.getClass().getEnclosingConstructor().getParameterCount());
        m.task.run();
        """,
        """
        final Runnable task;
        Main() { this(0); }
        Main(int n) { task = new Runnable() { public void run() { System.out.println(n); } }; }
        """,
    )
    yield program(
        "inner-anonymous-order",
        """
        System.out.println(single.getClass().getName());
        System.out.println(wrap().value.getClass().getName());
        System.out.println(new Box<>(42) {}.value.intValue());
        """,
        """
        static class Box<T> {
            final T value;
            Box(T value) { this.value = value; }
        }
        static Box<String> single = new Box<>("one") {};
        static Box<Box<Integer>> wrap() {
            return new Box<Box<Integer>>(new Box<>(42) {}) {};
        }
        """,
    )
    yield program(
        "inner-anonymous-shadow",
        """
        System.out.println(make(3, 4, 5).read());
        """,
        """
        static abstract class Base {
            int value;
            Base(int n) { value = n * 2; }
            abstract int read();
        }
        static Base make(int value, int local, int n) {
            Base b = new Base(value) {
                int echo(int n) { return n; }
                int read() {
                    int sum = 0;
                    for (int local : new int[]{1, 2}) sum += echo(local);
                    return value + sum;
                }
            };
            value++;
            local++;
            n++;
            return b;
        }
        """,
    )
    yield program(
        "inner-anonymous-static",
        """
        Runnable task = new Runnable() {
            static final String LABEL = "value";
            static final int BASE = 21;
            static int current = BASE;
            static { current *= 2; }
            public void run() { System.out.println(LABEL + current++); }
        };
        task.run();
        task.run();
        """,
    )
    yield program(
        "inner-anonymous-enclosing",
        """
        Main left = new Main();
        left.n = 20;
        Main right = new Main();
        right.n = 21;
        Scope s = left.new Scope();
        System.out.println(s.local().read());
        System.out.println(s.other(right).read());
        System.out.println(new Main() {}.new Value<Integer>(2, 1L) {}.read());
        try { s.other(null); }
        catch (NullPointerException e) { System.out.println("null"); }
        """,
        """
        int n;
        class Value<T> {
            long value;
            Value(T t, long k) { value = n + k; }
            long read() { return value; }
        }
        class Scope {
            Value<String> local() { return new Value<>("a", 1L) {}; }
            Value<String> other(Main m) { return m.new Value<>("b", 2L) {}; }
        }
        """,
    )
    yield program(
        "inner-anonymous-explicit",
        """
        System.out.println(new Derived().value);
        System.out.println(new <Integer>Base(42) {}.value);
        """,
        """
        static class Base {
            int value;
            <N extends Number> Base(N n) { value = n.intValue(); }
        }
        static class Derived extends Base {
            Derived() { <String>this("JAVA"); }
            <K extends CharSequence> Derived(K k) { <Integer>super(k.length()); }
        }
        """,
    )
    yield invalid(
        "inner-anonymous-bad-capture",
        "cant.apply.diamond.1",
        """
        static class Box<T> { Box(T x) {} }
        Object wrap(Box<? extends Integer> i) { return new Box<>(i) {}; }
        """,
    )
    yield invalid(
        "inner-anonymous-bad-enclosing",
        "enclosing.class.type.non.denotable",
        """
        static class Box<T> { class Member {} }
        Object make(Box<?> b) { return b.new Member() {}; }
        """,
    )
    for name, use in [
        ("new", 'Object f = new <Integer>Base("x") {};'),
        (
            "super",
            'static class Child extends Base { Child() { <Integer>super("x"); } }',
        ),
    ]:
        yield invalid(
            f"inner-anonymous-bad-explicit-{name}",
            "cant.apply.symbol",
            f"""
            static class Base {{ <T> Base(T x) {{}} }}
            {use}
            """,
        )
    yield Case(
        "inner-anonymous-protected",
        {
            "lib/Base.java": """
                package lib;
                public class Base {
                    protected Base(String s) { System.out.println("protected " + s); }
                    public Base(Object o) { System.out.println("public " + o); }
                }
            """,
            "Main.java": """
                import lib.Base;
                public class Main extends Base {
                    Main() { super("super"); }
                    public static void main(String[] args) {
                        new Main();
                        new Base("ordinary");
                        new Base("anonymous") {};
                        java.util.function.Function<String, Base> f = Base::new;
                        f.apply("reference");
                        new Unrelated().make();
                    }
                }
                class Unrelated {
                    Base make() { return new Base("subclass") {}; }
                }
            """,
        },
    )
    yield Case(
        "inner-anonymous-generic",
        {
            "lib/Value.java": """
                package lib;
                public abstract class Value<T> {
                    private final T value;
                    protected <U extends Number> Value(T value, U n, long count) {
                        this.value = value;
                        System.out.println(n.longValue() + count);
                    }
                    public T get() { return value; }
                    public abstract String describe();
                }
            """,
            "Main.java": """
                import lib.Value;
                public class Main {
                    Value<String> make(String prefix) {
                        return new Value<String>("java", 40, 2L) {
                            public String describe() { return prefix + get(); }
                        };
                    }
                    public static void main(String[] args) {
                        System.out.println(new Main().make("hello ").describe());
                    }
                }
            """,
        },
    )
    yield program(
        "inner-anonymous-varargs",
        """
        Item<String> xs = new Item<>(String.class, "a", "b") {};
        System.out.println(xs.values[1].length());
        """,
        """
        static class Item<T> {
            final T[] values;
            Item(Class<T> type, T... values) { this.values = values; }
        }
        """,
    )
    yield program(
        "inner-anonymous-throws",
        """
        try { fail(); }
        catch (java.io.IOException e) { System.out.println(e.getMessage()); }
        """,
        """
        static class Fails<E extends Exception> {
            Fails(E e) throws E { throw e; }
        }
        static void fail() throws java.io.IOException {
            new Fails<java.io.IOException>(new java.io.IOException("checked")) {};
        }
        """,
    )
    for name, access, parent, expr in [
        ("unrelated", "protected", "", "new Base()"),
        ("subclass", "protected", "extends Base", "new Base()"),
        ("private", "private", "", "new Base() {}"),
        ("package", "", "", "new Base() {}"),
    ]:
        yield Case(
            f"inner-anonymous-bad-{name}",
            {
                "lib/Base.java": f"package lib; public class Base {{ {access} Base() {{}} }}",
                "Bad.java": f"""
                    import lib.Base;
                    class Bad {parent} {{
                        Object make() {{ return {expr}; }}
                    }}
                """,
            },
            None,
            "not.def.public.cant.access"
            if name == "package"
            else "report.access",
        )
    yield invalid(
        "inner-anonymous-bad-type",
        "cant.apply.symbol",
        """
        static class Box<T> { Box(T x) {} }
        Object make() { return new Box<String>(42) {}; }
        """,
    )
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


def instance_constants():
    yield program(
        "inner-instance-constant-initialization",
        "new Child();",
        """
        static abstract class Parent {
            Parent() { print(); }
            abstract void print();
        }
        static class Child extends Parent {
            final long number = 42L;
            final String text = "hello";
            final int dynamic = Integer.parseInt("7");
            void print() {
                System.out.println(this.number + ":" + this.text + ":" + this.dynamic);
            }
        }
        """,
    )
    yield program(
        "inner-instance-constant-receiver",
        """
        System.out.println(receiver(true).number);
        try { System.out.println(receiver(false).text); }
        catch (NullPointerException expected) { System.out.println("null"); }
        System.out.println(receiver(false).shared);
        System.out.println(calls);
        """,
        """
        static int calls;
        static class Value {
            final double number = 2.5;
            final String text = "constant";
            static final int shared = 7;
        }
        static Value receiver(boolean valid) {
            calls++;
            return valid ? new Value() : null;
        }
        """,
    )


def inherited_contracts():
    callback = """
        interface Box<T> { T get(); }
        interface Callback<T> { void call(T value); }
        static <T> void use(Box<T> box, Callback<? super T> cb) {
            cb.call(box.get());
        }
    """
    yield program(
        "inner-contract-nested-bound",
        """
        test(new Box<AutoCloseable>() {
            public AutoCloseable get() { return null; }
        });
        """,
        callback
        + """
        static <C extends Object & AutoCloseable> void test(Box<C> box) {
            use(box, new Callback<AutoCloseable>() {
                public void call(AutoCloseable value) {
                    System.out.println(value == null);
                }
            });
        }
        """,
    )
    yield invalid(
        "inner-contract-unrelated-bound",
        "cant.apply.symbol",
        callback
        + """
        static <C extends Object & AutoCloseable> void test(Box<C> box) {
            use(box, new Callback<Runnable>() {
                public void call(Runnable value) {}
            });
        }
        """,
    )
    yield program(
        "inner-contract-member-supertype",
        """
        Outer<String> outer = new Outer<>();
        Source<String> source = outer.new Child().new Cursor();
        System.out.println(source.read("hello").length());
        System.out.println(source.getClass().getGenericSuperclass());
        """,
        """
        interface Source<T> { T read(T value); }
        static class Outer<T> {
            class Base {
                class Entry implements Source<T> {
                    public T read(T value) { return value; }
                }
            }
            class Child extends Base {
                class Cursor extends Entry implements Source<T> {
                    @Override public T read(T value) { return super.read(value); }
                }
            }
        }
        """,
    )
    yield invalid(
        "inner-contract-conflict",
        "cant.inherit.diff.arg",
        """
        interface Item<T> {}
        class Outer<T> {
            class Base { class Entry implements Item<T> {} }
            class Child extends Base {
                class Cursor extends Entry implements Item<String> {}
            }
        }
        """,
    )
    yield program(
        "inner-contract-qualified-super",
        """
        Outer<String> outer = new Outer<>();
        Outer<String>.Child child = outer.new Child();
        System.out.println(child.read("simple"));
        System.out.println(child.new Reader().read("qualified"));
        """,
        """
        static class Outer<T> {
            class Base {
                T get(T value) { return value; }
            }
            class Child extends Base {
                T read(T value) { return super.get(value); }
                class Reader {
                    T read(T value) { return Child.super.get(value); }
                }
            }
        }
        """,
    )
    yield program(
        "inner-contract-redeclared-bridge",
        """
        Extra<String> value = new Child();
        System.out.println(value.read());
        """,
        """
        interface Original<T> { Object read(); }
        interface Extra<T> extends Original<T> { Object read(); }
        public abstract static class Parent<T> implements Original<T> {
            public String read() { return "ok"; }
        }
        public static class Child extends Parent<String> implements Extra<String> {}
        """,
    )
    yield Case(
        "inner-contract-visibility-bridge",
        {
            "api/Visible.java": """
                package api;
                interface Source<T> { T get(); }
                class Hidden<T> implements Source<T> {
                    private final T value;
                    Hidden(T value) { this.value = value; }
                    public T get() { return value; }
                }
                public class Visible<T> extends Hidden<T> {
                    public Visible(T value) { super(value); }
                }
            """
        },
        "Client",
        client="""
            public class Client extends api.Visible<String> {
                Client() { super("text"); }
                public static void main(String[] args) {
                    System.out.println(new Client().get().length());
                }
            }
        """,
    )
    yield invalid(
        "inner-contract-overload-conflict",
        "concrete.inheritance.conflict",
        """
        static class Base<T> { public void f(T x) {} }
        static class Parent<U extends Number> extends Base<Integer> {
            public void f(U x) {}
        }
        static class Child extends Parent<Integer> {}
        """,
    )
    yield Case(
        "inner-contract-binary-overrides",
        {
            "Base.java": """
                public class Base<T> {
                    public String format(T x) { return "base"; }
                }
            """,
            "NumberBase.java": """
                public class NumberBase<U extends Number> extends Base<U> {
                    @Override public String format(U x) { return x.toString(); }
                }
            """,
        },
        "Client",
        client="""
            public class Client extends NumberBase<Integer> {
                public static void main(String[] args) {
                    Base<Integer> ref = new Client();
                    System.out.println(ref.format(42));
                }
            }
        """,
    )


def member_qualifiers():
    yield program(
        "inner-qualifier-inherited-diamond",
        "System.out.println(new Child().read());",
        """
        static class Container<T> {
            class Entry<U> { U value; Entry(U value) { this.value = value; } }
        }
        static class Child extends Container<Integer> {
            String read() { return new Child.Entry<>("inherited").value; }
        }
        """,
    )
    yield invalid(
        "inner-qualifier-raw-diamond",
        "improperly.formed.type.inner.raw.param",
        """
        class Container<T> {
            class Entry<U> { Entry(U u) {} }
            Object create() { return new Container.Entry<>("text"); }
        }
        """,
    )
    yield program(
        "inner-qualifier-bound-field",
        """
        System.out.println(new Scope<Both>().read(new Both()));
        System.out.println(new Scope<Both>().explicit());
        """,
        """
        static class Parent {
            static int count = 30;
            int value = 5;
            private int hidden = 3;
        }
        interface Tag { int EXTRA = 4; }
        interface Other extends Tag {}
        static class Both extends Parent implements Other {}
        static class Scope<E extends Parent & Tag & Other> {
            int read(E e) { return E.count + e.value + E.EXTRA + ((Parent) e).hidden; }
            int explicit() { Parent E = new Parent(); return E.hidden; }
        }
        """,
    )
    yield program(
        "inner-qualifier-bound-chain",
        """
        System.out.println(new Scope<Value, Value>().read(new Value()));
        """,
        """
        static class Holder<T> {
            T value;
            private int code;
            static class Kind { static final int CODE = 19; }
        }
        interface Tag { int code = 23; }
        static class Value extends Holder<String> implements Tag {}
        static class Scope<X extends Holder<String> & Tag, Y extends X> {
            int read(Y item) {
                item.value = "ok";
                String text = item.value;
                return switch (Y.Kind.CODE) {
                    case X.Kind.CODE -> text.length() + Y.code;
                    default -> -1;
                };
            }
        }
        """,
    )
    yield invalid(
        "inner-qualifier-bound-write",
        "prob.found.req",
        """
        class Holder<T> { T value; }
        class Scope<X extends Holder<String>> { void set(X x) { x.value = 1; } }
        """,
    )
    yield Case(
        "inner-qualifier-bound-shadow",
        {
            "Bad.java": """
                class E { static final int n = 3; }
                class Bad<E extends Bad<E>> {
                    private static int n = 1;
                    int read() { return E.n; }
                }
            """
        },
        main=None,
        error="report.access",
    )
    for suffix, field, target in [
        ("private", "private int n;", "e.n"),
        ("static-private", "private static int n;", "E.n"),
        ("private-call", "private int n() {return 1;}", "e.n()"),
    ]:
        yield invalid(
            "inner-qualifier-bound-" + suffix,
            "report.access",
            f"""
            class Scope<E extends Scope<E>> {{
                {field}
                int read(E e) {{ return {target}; }}
            }}
            """,
        )
    yield invalid(
        "inner-qualifier-bound-ambiguous",
        "ref.ambiguous",
        """
        interface First { int N = 1; }
        interface Second { int N = 2; }
        class Scope<E extends First & Second> { int f() { return E.N; } }
        """,
    )
    yield program(
        "inner-qualifier-diamond",
        'new Outer<String>("key").check();',
        """
        static class Outer<T> {
            T key;
            Outer(T key) { this.key = key; }
            class Entry<U> {
                U value;
                Entry(U value) { this.value = value; }
                T key() { return key; }
            }
            void check() {
                Entry<Integer> a = new Outer<T>.Entry<>(3);
                Entry<Integer> b = new Main.Outer<T>.Entry<>(7) {};
                Entry<String> c = new Outer<T>.Entry<String>("text");
                System.out.println(a.key());
                System.out.println(a.value + b.value + c.value.length());
            }
        }
        """,
    )
    yield program(
        "inner-qualifier-variable",
        """
        Parent p = new Parent();
        Scope<Parent> s = new Scope<>();
        System.out.println(s.new Child(p).read());
        """,
        """
        static class Parent {
            long n = 42;
            class Inner { long read() { return n; } }
        }
        static class Scope<X extends Parent> {
            class Child extends X.Inner {
                Child(Parent p) { p.super(); }
            }
        }
        """,
    )
    yield program(
        "inner-qualifier-owner-erasure",
        """
        System.out.println(new Scope<Parent<String>>().read(null));
        """,
        """
        static class Parent<T> {
            class Entry<U> { U value; }
        }
        static class Scope<X extends Parent<String>> {
            Integer read(X.Entry<Integer> entry) { return entry == null ? 1 : entry.value; }
        }
        """,
    )
    yield invalid(
        "inner-qualifier-owner-diamond",
        "illegal.start.of.type",
        "class Outer<T> { class Inner {} Object x = new Outer<>.Inner(); }",
    )
    yield invalid(
        "inner-qualifier-missing-member",
        "cant.resolve.location",
        "class Outer {} class Scope<X extends Outer> { X.Missing x; }",
    )
    yield invalid(
        "inner-qualifier-erased-read",
        "prob.found.req",
        """
        class Outer<T> { class Inner { T value; } }
        class Scope<X extends Outer<String>> { String read(X.Inner x) { return x.value; } }
        """,
    )
    yield invalid(
        "inner-qualifier-own-supertype",
        "type.var.cant.be.deref",
        """
        class Outer { class Inner {} }
        class Base<T> {}
        class Scope<X extends Outer> extends Base<X.Inner> {}
        """,
    )
    yield invalid(
        "inner-qualifier-intersection-ambiguous",
        "ref.ambiguous",
        """
        static class Base { static class Item {} }
        interface Other { class Item {} }
        class Scope<X extends Base & Other> { X.Item x; }
        """,
    )
    yield program(
        "inner-qualifier-intersection",
        "System.out.println(new Scope<Both>().value());",
        """
        static class Base {}
        interface Tagged { class Item { int n = 7; } }
        interface More extends Tagged {}
        static class Both extends Base implements More {}
        static class Scope<X extends Base & Tagged & More> {
            int value() { X.Item item = new Tagged.Item(); return item.n; }
        }
        """,
    )
