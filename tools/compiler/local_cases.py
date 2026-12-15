"""Local types, captured variables and enclosing instances (JLS §14.3)."""

from cases import Case, invalid, program


def local_cases():
    yield from anonymous_members()
    # A source type can occupy a generated binary name. The anonymous
    # class, enum switch map and each local simple name share the enclosing
    # binary prefix, but only the map continues the anonymous sequence.
    yield Case(
        "local-binary-name-collisions",
        {
            "Names.java": """import java.time.DayOfWeek;
public class Names {
    static Object value = new Object() {};

    static int day(DayOfWeek d) {
        switch (d) {
            case FRIDAY: return 5;
            default: return 0;
        }
    }

    public static void main(String[] args) throws Exception {
        System.out.println(value.getClass().getName());
        { class Cell {} System.out.println(Cell.class.getName()); }
        { class Cell {} System.out.println(Cell.class.getName()); }
        { class Item {} System.out.println(Item.class.getName()); }
        System.out.println(Shade.DARK.getClass().getName());
        System.out.println(day(DayOfWeek.FRIDAY));
        System.out.println(Class.forName("Names$3").isSynthetic());
    }
}
enum Shade { DARK {}, LIGHT }
""",
            "Occupied.java": """class Names$1 {}
class Names$1Cell {}
class Names$3Cell {}
class Shade$1 {}
""",
        },
        "Names",
    )
    yield program(
        "local-constructor-reference",
        """
        System.out.println(label("item", 30L).apply(12));
        System.out.println(new Main().factory(1.5, "value").make(4, 5));
        """,
        """
        static java.util.function.IntFunction<?> label(String tag, long offset) {
            class Label {
                final int n;
                Label(int n) { this.n = n; }
                public String toString() { return tag + (n + offset); }
            }
            return Label::new;
        }
        int base = 11;
        interface Factory { Object make(long first, long second); }
        Factory factory(double scale, String name) {
            class Entry {
                final long sum;
                Entry(long... nums) { sum = base + nums[0] + nums[1]; }
                public String toString() { return name + (scale * sum); }
            }
            return Entry::new;
        }
        """,
    )
    yield program(
        "local-constructor-reference-forwarding",
        """
        System.out.println(factories(42L).get().get());
        """,
        """
        static java.util.function.Supplier<java.util.function.Supplier<?>> factories(long n) {
            class Value {
                public String toString() { return Long.toString(n); }
            }
            class Box {
                java.util.function.Supplier<Value> create() { return Value::new; }
            }
            java.util.function.Supplier<java.util.function.Supplier<?>> nested =
                () -> Value::new;
            System.out.println(new Box().create().get());
            return nested;
        }
        """,
    )
    yield program(
        "local-anonymous-lambda-capture",
        """
        make("through").run();
        """,
        """
        interface Task<E extends Exception> { void run() throws E; }
        static <E extends Exception> void invoke(Task<E> task) throws E { task.run(); }
        static Runnable make(String message) {
            return new Runnable() {
                public void run() {
                    invoke(() -> System.out.println(message));
                }
            };
        }
        """,
    )
    yield program(
        "local-interface-generic",
        """
        System.out.println(new Main().new Source().identity("inside").length());
        """,
        """
        interface Identity<T> {
            default T identity(T value) {
                class Cell { T read() { return value; } }
                return new Cell().read();
            }
        }
        class Source implements Identity<String> {}
        """,
    )
    yield program(
        "local-member-capture",
        """
        System.out.println(make(42));
        """,
        """
        static int make(int n) {
            class Outer {
                class Inner { int read() { return n; } }
                int get() { return new Inner().read(); }
            }
            return new Outer().get();
        }
        """,
    )
    yield program(
        "local-metadata",
        """
        class Cell {
            class Item { int read() { return 42; } }
            Item item() { return new Item(); }
        }
        System.out.println(Cell.class.getName());
        System.out.println(Cell.class.getSimpleName());
        System.out.println(Cell.class.isLocalClass());
        System.out.println(Cell.class.getDeclaringClass() == null);
        System.out.println(Cell.class.getEnclosingClass().getName());
        System.out.println(Cell.class.getEnclosingMethod().getName());
        System.out.println(Cell.Item.class.getDeclaringClass().getName());
        System.out.println(Cell.Item.class.getNestHost().getName());
        System.out.println(new Cell().item().read());
        """,
    )
    yield program(
        "local-shadow",
        """
        System.out.println(new Node().getClass().getName());
        {
            class Node { int n = 1; }
            class Child extends Node { int get() { return n; } }
            System.out.println(new Child().get());
            System.out.println(Node.class.getName());
        }
        {
            class Node { int n = 2; }
            System.out.println(new Node().n);
            System.out.println(Node.class.getName());
        }
        System.out.println(new Node().getClass().getName());
        """,
        "static class Node {}",
    )
    yield program(
        "local-static-kinds",
        """
        interface Shape { int perimeter(); }
        record Square(int edge) implements Shape {
            public int perimeter() { return edge * 4; }
        }
        enum Unit { CM, IN }
        Shape shape = new Square(5);
        System.out.println(shape.perimeter());
        System.out.println(new Square(5));
        System.out.println(Unit.CM);
        System.out.println(Square.class.isRecord());
        System.out.println(Shape.class.isLocalClass());
        System.out.println(Unit.class.getEnclosingMethod().getName());
        """,
    )
    yield program(
        "local-capture-wide",
        """
        Main main = new Main();
        System.out.println(main.make(7L, 4, "value").get());
        """,
        """
        private int stride = 3;
        java.util.function.Supplier<String> make(long x, int y, String label) {
            class Result implements java.util.function.Supplier<String> {
                final long n;
                Result() { this(y); }
                Result(double delta) { n = x * stride + (int) delta; }
                public String get() { return label + n; }
            }
            return new Result();
        }
        """,
    )
    yield program(
        "local-generic",
        """
        System.out.println(identity("abc").length());
        """,
        """
        static <T> T identity(T value) {
            class Pair<U> {
                final U other;
                Pair(U other) { this.other = other; }
                T first() { return value; }
                U second() { return other; }
            }
            Pair<Integer> p = new Pair<>(42);
            System.out.println(p.second().intValue());
            return p.first();
        }
        """,
    )
    yield program(
        "local-capture-super",
        """
        int x = args.length + 42;
        class A {
            A() { print(); }
            void print() { System.out.println(x); }
        }
        class B extends A {
            void print() { System.out.println(x + 1); super.print(); }
        }
        new B();
        """,
    )
    yield program(
        "local-constant",
        """
        final int n = 42;
        class Answer {
            int read() { return n; }
        }
        System.out.println(new Answer().read());
        """,
    )
    yield program(
        "local-initializer",
        """
        System.out.println(new Main(1).kind.getName());
        System.out.println(new Main().kind.getEnclosingMethod() == null);
        """,
        """
        Class<?> kind;
        { class Token {} kind = Token.class; }
        Main() {}
        Main(int n) {}
        """,
    )
    yield program(
        "local-lambda",
        """
        new Main().make(42).run();
        """,
        """
        Runnable make(int n) {
            return () -> {
                class Task { int read() { return n; } }
                System.out.println(new Task().read());
                System.out.println(Task.class.getEnclosingMethod().getName());
            };
        }
        """,
    )
    yield program(
        "local-constructor",
        """
        Main m = new Main(42);
        System.out.println(m.number.intValue());
        System.out.println(m.number.getClass().getEnclosingConstructor().getParameterCount());
        """,
        """
        Number number;
        Main(int n) {
            class N extends Number {
                public int intValue() { return n; }
                public long longValue() { return n; }
                public double doubleValue() { return n; }
                public float floatValue() { return n; }
            }
            number = new N();
        }
        """,
    )
    yield program(
        "local-transitive",
        """
        new Main().run(41);
        """,
        """
        void run(int n) {
            class First { int read() { return n; } }
            class Second {
                void call(int n) {
                    class Sum extends First {
                        int read() { return super.read() + n; }
                    }
                    System.out.println(new Sum().read());
                }
            }
            new Second().call(1);
        }
        """,
    )
    yield program(
        "local-numbering",
        """
        System.out.println(earlier.getName());
        class Id {}
        System.out.println(Id.class.getName());
        """,
        """
        static Class<?> earlier;
        static { class Id {} earlier = Id.class; }
        """,
    )
    yield program(
        "local-early",
        """
        new Main().run();
        """,
        """
        void run() {
            class One {
                One(Object value) { System.out.println(value == null); }
                One() { this(new Object() { { new One(null); } }); }
            }
            new One();
        }
        """,
    )
    yield program(
        "local-constructor-prologue",
        """
        new Main().new Derived(40);
        """,
        """
        int extra = 2;
        static class Base { Base(Runnable task) { task.run(); } }
        class Derived extends Base {
            Derived(int n) {
                class Task implements Runnable {
                    public void run() { System.out.println(n + extra); }
                }
                super(new Task());
            }
        }
        """,
    )
    yield invalid(
        "local-early-indirect",
        "cant.ref.before.ctor.called",
        """
        Bad() {}
        Bad(Object value) {}
        class Inner {}
        static class Enclosing extends Bad {
            class Derived extends Bad {
                Derived() { super(new Inner() {}); }
            }
        }
        """,
    )
    yield program(
        "local-early-assignments",
        """
        Child c = new Child(4, 9L);
        System.out.println(c.read());
        System.out.println(c.after);
        """,
        """
        static abstract class Base {
            Base(long n) { System.out.println(n); System.out.println(read()); }
            abstract long read();
        }
        static class Child extends Base {
            final long value;
            int scale;
            int extra;
            long after = value + 1;
            Child(int scale, long v) {
                this.scale = scale;
                Child.this.extra = 2;
                super(value = v);
            }
            long read() { return value * scale + extra; }
        }
        """,
    )
    yield program(
        "local-early-delegation",
        """
        System.out.println(new Main().x);
        """,
        """
        int x;
        Main() { this((this.x = 21) * 2); }
        Main(int n) { System.out.println(x); x = n; }
        """,
    )
    yield program(
        "local-early-branch",
        """
        System.out.println(new Main(2).x);
        System.out.println(new Main(-3).x);
        """,
        """
        final int x;
        Main(int n) {
            int y = n * 2;
            if (y < 0) x = -y;
            else this.x = y;
            super();
            System.out.println(y);
        }
        """,
    )
    yield program(
        "local-early-enclosing",
        """
        Main main = new Main();
        System.out.println(main.new A(3).v);
        System.out.println(main.x);
        """,
        """
        int x;
        class A {
            int v;
            A(int x) {
                Main.this.x = x;
                this.v = Main.this.x * 2;
                super();
            }
        }
        """,
    )
    for name, code, members in [
        (
            "early-read",
            "cant.ref.before.ctor.called",
            "int x; Bad() { this.x = 1; int y = x; super(); }",
        ),
        (
            "early-constant-read",
            "cant.ref.before.ctor.called",
            "final int x = 1; Bad() { int y = x; super(); }",
        ),
        (
            "early-initialized",
            "cant.assign.initialized.before.ctor.called",
            "int x = 2; Bad() { this.x = 1; super(); }",
        ),
        (
            "early-inherited",
            "cant.ref.before.ctor.called",
            "static class Base { int x; } static class Child extends Base { Child() { x=3; super(); } }",
        ),
        (
            "early-increment",
            "cant.ref.before.ctor.called",
            "int x; Bad() { x++; super(); }",
        ),
        (
            "early-compound",
            "cant.ref.before.ctor.called",
            "int x; Bad() { this.x+=3; super(); }",
        ),
        (
            "early-final-delegate",
            "var.might.already.be.assigned",
            "final int x; Bad() { this(x=3); } Bad(int n) { x=n; }",
        ),
        (
            "early-final-double",
            "var.might.already.be.assigned",
            "final int x; Bad() { x=3; super(); x=4; }",
        ),
        (
            "early-final-qualified",
            "cant.assign.val.to.var",
            "final int x; Bad() { Bad.this.x=3; super(); }",
        ),
        (
            "early-final-missing",
            "var.might.not.have.been.initialized",
            "final int x; Bad(boolean b) { if (b) this.x=3; super(); }",
        ),
        (
            "early-this",
            "cant.ref.before.ctor.called",
            "Bad() { Object other = this; super(); }",
        ),
        (
            "early-return",
            "return.before.superclass.initialized",
            "Bad(boolean b) { if (b) return; super(); }",
        ),
    ]:
        yield invalid(f"local-{name}", code, members)
    for name, code, members in [
        (
            "duplicate",
            "already.defined",
            "void f() { class A {} { class A {} } }",
        ),
        ("before", "cant.resolve.location", "void f() { new A(); class A {} }"),
        (
            "after",
            "cant.resolve.location",
            "void f() { { class A {} } new A(); }",
        ),
        (
            "binary-name",
            "cant.resolve.location",
            "static void f() { class A {} new Bad$1A(); }",
        ),
        (
            "source-member",
            "cant.resolve.location",
            "void f() { class A {} Bad.A a; }",
        ),
        (
            "annotation",
            "annotation.decl.not.allowed.here",
            "void f() { @interface A {} }",
        ),
        ("access", "illegal.start.of.expr", "void f() { public class A {} }"),
        (
            "static-field",
            "non-static.cant.be.ref",
            "void f(int x) { class A { static int n = x; } }",
        ),
        (
            "static-record",
            "non-static.cant.be.ref",
            "void f(int x) { record A() { int n() { return x; } } }",
        ),
        (
            "captured-write",
            "cant.ref.non.effectively.final.var",
            "void f(int x) { x++; class A { int v = x; } }",
        ),
        (
            "capture-mutate",
            "cant.ref.non.effectively.final.var",
            "void f(int x) { class A { int v = x; } x++; }",
        ),
        (
            "static-instantiation",
            "local.cant.be.inst.static",
            "static void f(int x) { class A { int n = x; static A a = new A(); } }",
        ),
        (
            "capture-field",
            "cannot.generate.class",
            "void f(int x) { class A { int val$x = x; } }",
        ),
        (
            "class-break",
            "break.outside.switch.loop",
            "void f() { while (true) { class A { void g() { break; } } } }",
        ),
    ]:
        yield invalid(f"local-{name}", code, members)


def anonymous_members():
    yield program(
        "local-anonymous-member-annotation",
        """
        new Runnable() {
            @Mark(Nested.ID) class Nested { static final String ID = "member"; }
            public void run() {
                System.out.println(Nested.class.getAnnotation(Mark.class).value());
                System.out.println(Nested.class.getDeclaringClass().getName());
                System.out.println(getClass().getDeclaredClasses().length);
                System.out.println(Nested.class.getNestHost().getName());
            }
        }.run();
        """,
        """
        @java.lang.annotation.Retention(java.lang.annotation.RetentionPolicy.RUNTIME)
        @interface Mark { String value(); }
        """,
    )
    yield program(
        "local-anonymous-member-generic",
        "new Host<Integer>().make().run();",
        """
        @java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE)
        @interface Mark {}
        static class Host<T> {
            Runnable make() {
                return new Runnable() {
                    class Inner<U> {
                        @Mark String @Mark [] labels = {"inner"};
                        U id(U value) { return value; }
                    }
                    Inner<String> field = new Inner<String>();
                    public void run() { System.out.println(field.id(field.labels[0])); }
                };
            }
        }
        """,
    )
    yield program(
        "local-anonymous-member-capture",
        "make(42).run();",
        """
        static Runnable make(int n) {
            return new Runnable() {
                class Handler { int read() { return n; } }
                Handler h = new Handler();
                public void run() { System.out.println(h.read()); }
            };
        }
        """,
    )
    yield program(
        "local-anonymous-inherited-outer",
        """
        Host<String> host = new Host<String>();
        host.value = "inherited";
        System.out.println(host.new Factory().make().read().length());
        """,
        """
        static class Host<T> {
            T value;
            abstract class Base<U> {
                T inherited() { return value; }
                abstract U read();
            }
            class Factory {
                Base<T> make() {
                    return new Base<T>() { T read() { return inherited(); } };
                }
            }
        }
        """,
    )
    yield program(
        "local-anonymous-repeated-initializer",
        """
        Main a = new Main();
        Main b = new Main(1L, 2.0);
        Main c = new Main(0);
        System.out.println(a.value.read() + ":" + b.value.read() + ":" + c.value.read());
        System.out.println(a.value.getClass() == b.value.getClass());
        System.out.println(a.value.getClass().getEnclosingMethod() == null);
        System.out.println(a.value.getClass().getEnclosingConstructor() == null);
        a.task.run();
        b.task.run();
        c.task.run();
        """,
        """
        static int count;
        abstract static class Base {
            final int n;
            Base(int n) { this.n = n; }
            abstract int read();
        }
        Base value = new Base(++count) {
            class Nested { int get() { return n; } }
            int read() { return new Nested().get(); }
        };
        Runnable task;
        {
            long x = ++count;
            task = new Runnable() { public void run() { System.out.println(x); } };
        }
        Main() {}
        Main(long ignored, double wider) {}
        Main(int delegating) { this(); }
        """,
    )
    yield program(
        "local-anonymous-prologue",
        """
        System.out.println(new Main().o);
        System.out.println(new Main(7).o);
        """,
        """
        final int n;
        Object o = new Object() {
            int field = n;
            public String toString() { return "" + field; }
        };
        Main() { n = 1; super(); }
        Main(int arg) { n = arg; super(); }
        """,
    )
    yield invalid(
        "local-anonymous-prologue-read",
        "var.might.not.have.been.initialized",
        """final int n;
    Object o = new Object() { int field = n; };
    Bad() { n = 1; super(); }
    Bad(int arg) { n = arg; }""",
    )
    yield invalid(
        "local-anonymous-member-scope",
        "cant.resolve.location",
        """Object o = new Object() { class Nested {} };
    Nested leaked;""",
    )
    yield invalid(
        "local-anonymous-annotation-cycle",
        "cyclic.annotation.element",
        """@interface A {
        B b();
    }
    @interface B { C[] c(); }
    @interface C { B b(); }""",
    )
    yield program(
        "local-anonymous-enum-member",
        """
        System.out.println(Kind.A.read());
        System.out.println(Kind.A.getClass().getDeclaredClasses().length);
        """,
        """
        enum Kind {
            A {
                class Label { String label() { return name(); } }
                String read() { return new Label().label(); }
            };
            abstract String read();
        }
        """,
    )
    yield program(
        "local-anonymous-repeated-qualifier",
        """
        Main a = new Main();
        Main b = new Main(1L);
        System.out.println(a.value.read());
        System.out.println(b.value.read());
        """,
        """
        static int count;
        static class Owner {
            int n = ++count;
            class Value {
                int x;
                Value(int k) { x = k; }
                int read() { return n * 10 + x; }
            }
        }
        Owner.Value value = new Owner().new Value(++count) {};
        Main() {}
        Main(long ignored) {}
        """,
    )
    yield invalid(
        "local-anonymous-enclosing-name",
        "already.defined",
        """Object o = new Object() {
        class Bad {}
    };""",
    )
