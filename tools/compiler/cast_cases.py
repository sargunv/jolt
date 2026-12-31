"""Reference casts, reifiability and argument overlap (JLS §§4.5, 5.1.6, 15.20.2)."""

from cases import Case, invalid, program


def cast_cases():
    yield program(
        "cast-polluted-inferred-bound",
        """
        Box<A> box = new Box<>();
        box.value = new A();
        System.out.println(result(box) instanceof B);
        Box raw = box;
        raw.value = new C();
        try { result(box); }
        catch (ClassCastException expected) { System.out.println("base"); }
        System.out.println(explicit(box) instanceof B);
        """,
        """
        interface Item {}
        static class Base {}
        static class A extends Base implements Item {}
        static class B extends Base implements Item {}
        static class C implements Item {}
        static class Box<T> { T value; }
        static <T> T choose(T a, T b) { return b; }
        static Item result(Box<A> a) { return choose(a.value, new B()); }
        static Item explicit(Box<A> a) { return Main.<Item>choose(a.value, new B()); }
        """,
    )
    yield program(
        "cast-polluted-secondary-bound",
        """
        Box raw = new Box();
        raw.pass((Runnable) () -> {});
        try { raw.pass("polluted"); }
        catch (ClassCastException expected) { System.out.println("argument"); }
        try { raw.choose(true, "polluted"); }
        catch (ClassCastException expected) { System.out.println("conditional"); }
        System.out.println(raw.choose(false, "polluted"));
        """,
        """
        static class Box<T extends Object & Runnable> {
            void consume(Runnable r) { System.out.println("called"); }
            void pass(T value) { consume(value); }
            Runnable choose(boolean b, T value) { return b ? value : null; }
        }
        """,
    )
    yield program(
        "cast-polluted-results",
        """
        java.util.List<String> xs = (java.util.List) java.util.List.of(1);
        Box<String> box = (Box) new Box<Integer>(2);
        xs.get(0);
        Object value = xs.get(0);
        System.out.println(value);
        System.out.println((Object) box.value);
        System.out.println(plain(xs.get(0)));
        System.out.println(plain(box.value));
        System.out.println(xs.get(0) instanceof String);
        System.out.println(xs.get(0) == box.value);
        System.out.println(null == xs.get(0));
        System.out.println(choose(true, xs, box));
        for (Object x : xs) System.out.println(x);
        try { String s = box.value = xs.get(0); System.out.println(s); }
        catch (ClassCastException expected) { System.out.println((Object) box.value); }
        try {
            Object s = switch (args.length) { case 0 -> xs.get(0); default -> "x"; };
            System.out.println(s);
        } catch (ClassCastException expected) { System.out.println("yield"); }
        try { String s = xs.get(0); System.out.println(s); }
        catch (ClassCastException expected) { System.out.println("narrow"); }
        try { System.out.println(pass(xs.get(0))); }
        catch (ClassCastException expected) { System.out.println("inferred"); }
        try { System.out.println(box.value.length()); }
        catch (ClassCastException expected) { System.out.println("receiver"); }
        """,
        """
        static class Box<T> {
            T value;
            Box(T value) { this.value = value; }
        }
        static Object plain(Object x) { return x; }
        static <T> Object pass(T x) { return x; }
        static Object choose(boolean b, java.util.List<String> xs, Box<String> box) {
            return b ? xs.get(0) : box.value;
        }
        """,
    )
    yield program(
        "cast-polluted-widening",
        """
        java.util.List<String> xs = (java.util.List) java.util.List.of(new StringBuilder("ok"));
        CharSequence s = xs.get(0);
        System.out.println(s);
        System.out.println((CharSequence) xs.get(0));
        java.util.List<Integer> numbers = (java.util.List) java.util.List.of("text");
        System.out.println("value=" + numbers.get(0));
        try { long n = numbers.get(0); System.out.println(n); }
        catch (ClassCastException expected) { System.out.println("unbox"); }
        try { System.out.println("value=" + xs.get(0)); }
        catch (ClassCastException expected) { System.out.println("string"); }
        """,
    )
    yield program(
        "cast-lexical-shadow",
        """
        X<Integer> x = new X<>();
        X<Integer>.S<Byte> s = x.new S<>();
        X<Integer>.S<Byte>.XX<Long> xx = s.new XX<>();
        System.out.println(test(xx.new SS<Short>()));
        System.out.println(test(s.new Pair<Long, Short>()));
        """,
        """
        static class X<T> {
            class S<U> {
                class Pair<A, B> {}
                class XX<T> {
                    class SS<U> extends Pair<T, U> {}
                }
            }
        }
        static boolean test(X<Integer>.S<Byte>.Pair<Long, Short> p) {
            return p instanceof X<Integer>.S<Byte>.XX<Long>.SS<Short>;
        }
        """,
    )
    yield invalid(
        "cast-explicit-owner-unconstrained",
        "instanceof.reifiable.not.safe",
        """class Outer<T> {
            class Inner {}
            class Other extends Outer<String>.Inner {
                Other(Outer<String> owner) { owner.super(); }
            }
        }
        boolean test(Outer<String>.Inner i) { return i instanceof Outer<String>.Other; }""",
    )
    yield invalid(
        "cast-raw-inner-test",
        "instanceof.reifiable.not.safe",
        """class Outer<T> { class Inner {} }
        boolean test(Outer.Inner i) { return i instanceof Outer<String>.Inner; }""",
    )
    yield program(
        "cast-checked-type-test",
        """
        java.util.List<String> names = new java.util.ArrayList<String>();
        names.add("one");
        if (names instanceof java.util.ArrayList<String> list) {
            System.out.println(list.get(0));
        }
        System.out.println(names instanceof java.util.ArrayList<? extends CharSequence>);
        Object value = names;
        System.out.println(value instanceof java.util.List<?>);
        System.out.println(value instanceof java.util.List<? extends Object>);
        System.out.println(value instanceof java.util.List<?>[]);
        Object array = new java.util.List<? extends Object>[4];
        System.out.println(array instanceof java.util.List<?>[]);
        """,
    )
    yield program(
        "cast-box-then-unbox",
        """
        Number n = Integer.valueOf(42);
        System.out.println((int) n);
        try {
            System.out.println((long) n);
        } catch (ClassCastException wrongWrapper) {
            System.out.println("wrong wrapper");
        }
        System.out.println(test(Double.valueOf(3.5)));
        """,
        "static <T> double test(T n) { return (double) n; }",
    )
    yield Case(
        "cast-compatible-bounds",
        {
            "Examples.java": """
                import java.util.List;
                interface Tag<T> {}
                final class Text implements Tag<String> {}
                class Parent<T> {}
                class Child extends Parent<String> {}
                class Examples<T> extends Parent<T> {
                    <S extends CharSequence> Object cast(Text x) { return (Tag<S>) x; }
                    <U extends Comparable<? extends U>> Object up(U x) { return (Integer) x; }
                    <U extends Comparable<? super U>> Object down(U x) { return (Integer) x; }
                    <A extends Runnable, B extends Exception>
                    Object open(Tag<A> x) { return (Tag<B>) x; }
                    Object nested(List<List<?>> x) { return (List<List<? extends Object>>) x; }
                    boolean test(Parent<T> p) { return p instanceof Child; }
                    boolean compare(Class<?> x, Class<? extends Number> y) { return x == y; }
                }
            """
        },
        None,
    )
    yield Case(
        "cast-raw-through-nongeneric",
        {
            "Example.java": """
                interface Common<T> {}
                interface Left extends Common<String> {}
                interface Right extends Common<Integer> {}
                interface Raw<X> extends Left {}
                class Example {
                    Right cast(Raw value) { return (Right) value; }
                }
            """
        },
        None,
    )
    yield Case(
        "cast-enclosing-array",
        {
            "Bad.java": """
                class Outer<T> { class Member<U> {} }
                class Bad {
                    Object f(Outer<Integer>.Member<String>[] x) {
                        return (Outer<? super Number>.Member<String>[]) x;
                    }
                }
            """
        },
        None,
        "prob.found.req",
    )
    yield invalid(
        "cast-incomparable",
        "incomparable.types",
        "boolean bad(Class<? extends Number> n, Class<String> s) { return n == s; }",
    )
    for name, members in [
        (
            "variable-bounds",
            "class Box<X> {} <T extends Number,U extends String> Object f(Box<T> a) { return (Box<U>) a; }",
        ),
        (
            "super-vs-variable",
            "class Box<X> {} <T extends Integer> Object f(Box<? super Number> a) { return (Box<T>) a; }",
        ),
        (
            "upper-vs-exact",
            "class Box<X> {} Object f(Box<? extends String> a) { return (Box<Integer>) a; }",
        ),
        (
            "shared-interface",
            "interface A extends java.util.List<Integer> {} interface B extends java.util.Set<Number> {} B f(A a) { return (B) a; }",
        ),
        (
            "jdk-projection",
            "Object f() { return (java.util.Map<String, String>) System.getProperties(); }",
        ),
        (
            "recursive-bound",
            "interface Tag<T> {} static final class Text implements Tag<String> {} <T extends Tag<T>> T f(Text t) { return (T)t; }",
        ),
        (
            "multi-catch",
            """
            interface I<T> {}
            static class A extends Exception implements I<A> {}
            static class B extends Exception implements I<B> {}
            Object f(boolean b) {
                try { if (b) throw new A(); throw new B(); }
                catch(A | B e) { return (I<Integer>) e; }
            }
            """,
        ),
        (
            "unbox-capture",
            "int f(Comparable<?> v) { return (int) v; }",
        ),
    ]:
        yield invalid("cast-" + name, "prob.found.req", members)
    for name, members in [
        (
            "raw-test",
            "boolean f(java.util.List l) { return l instanceof java.util.List<String>; }",
        ),
        (
            "lost-argument-test",
            "class Base<T> {} class Sub<T,U> extends Base<T> {} boolean f(Base<Long> b) { return b instanceof Sub<Long,String>; }",
        ),
        (
            "pattern-capture",
            "boolean f(java.util.List<?> l) { return l instanceof java.util.ArrayList<String> a; }",
        ),
    ]:
        yield invalid("cast-" + name, "instanceof.reifiable.not.safe", members)
