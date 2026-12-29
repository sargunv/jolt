"""Compilation unit, package and static-import rules (JLS §§7.4–7.5)."""

from cases import Case


def import_cases():
    yield Case(
        "imports-package-field-through-foreign-parent",
        {
            "p/Base.java": "package p; public class Base { int count; }",
            "q/Mid.java": "package q; public class Mid extends p.Base {}",
            "p/Leaf.java": "package p; public class Leaf extends q.Mid {}",
            "p/Test.java": "package p; class Test { int read(Leaf l) { return l.count; } }",
        },
        None,
        "not.def.public.cant.access",
    )
    yield Case(
        "imports-protected-qualifier",
        {
            "lib/Source.java": """
                package lib;
                class Parent { protected int SIZE = 1; }
                interface Values { int SIZE = 42; }
                public class Source extends Parent implements Values {}
            """,
            "Main.java": """
                public class Main extends lib.Source {
                    static final int N = lib.Source.SIZE;
                    public static void main(String[] args) {
                        lib.Source obj = new Main();
                        System.out.println(N + obj.SIZE);
                    }
                }
            """,
        },
    )
    yield Case(
        "imports-static-before-ordinary",
        {
            "Bad.java": """import static java.util.Map.Entry;
import java.security.KeyStore.Entry;
class Bad {}""",
        },
        None,
        "already.defined.static.single.import",
    )
    yield Case(
        "imports-shared-declaration",
        {
            "Main.java": """
                import static java.util.Calendar.*;
                import static java.util.GregorianCalendar.*;
                public class Main {
                    public static void main(String[] args) {
                        System.out.println(ERA);
                        System.out.println(getInstance() != null);
                    }
                }
            """
        },
    )
    yield Case(
        "imports-overloads",
        {
            "Main.java": """
                package p;
                import static p.A.f;
                import static p.B.f;
                class A { static int f(int n) { return 1; } }
                class B {
                    static int f(long n) { return 2; }
                    static int f(String s) { return 3; }
                }
                public class Main {
                    public static void main(String[] args) {
                        System.out.println(f(0) + f(1L) + f("str"));
                    }
                }
            """
        },
        "p.Main",
    )
    yield Case(
        "imports-member-types",
        {
            "Main.java": """
                import static java.util.Map.Entry;
                import java.lang.Thread.*;
                import static lib.Types.*;
                import lib.*;
                public class Main {
                    public static void main(String[] args) {
                        Entry<String, Integer> e = java.util.Map.entry("n", 40);
                        Code c = new Code();
                        State state = State.NEW;
                        System.out.println(e.getValue() + c.extra() + state.ordinal());
                    }
                }
            """,
            "lib/Types.java": """
                package lib;
                public class Types {
                    public static class Code { public int extra() { return 2; } }
                }
            """,
        },
    )
    yield Case(
        "imports-inherited-bound",
        {
            "p/Main.java": """
                package p;
                import static p.A.Box.Inner;
                class A { static class Box<T extends Inner> extends Parent {} }
                class Parent { static class Inner {} }
                public class Main {
                    public static void main(String[] args) {
                        System.out.println(new Inner().getClass().getName());
                    }
                }
            """,
        },
        "p.Main",
    )
    yield Case(
        "imports-precedence",
        {
            "Main.java": """
                package p;
                import p.Main;
                import static p.A.*;
                import static p.B.n;
                import static p.B.get;
                class A { static int n = 3; static int get(int n) { return n; } }
                class B { static int n = 11; static int get(long n) { return 31; } }
                public class Main {
                    public static void main(String[] args) {
                        System.out.println(n + get(1));
                    }
                }
            """
        },
        "p.Main",
    )
    yield Case(
        "imports-visible-fields",
        {
            "p/Main.java": """
                package p;
                import static p.A.*;
                import static p.B.*;
                import static p.A.Item;
                import static p.B.Item;
                class A { private static int n; static class Item {} }
                class B { static int n = 42; static class Item {} }
                public class Main {
                    public static void main(String[] args) { System.out.println(n); }
                }
            """
        },
        "p.Main",
    )
    for name, code, source in [
        (
            "binary-name",
            "cant.resolve.location",
            "import java.util.Map$Entry; class Bad {}",
        ),
        (
            "ambiguous-type",
            "ref.ambiguous",
            """package p;
            import static p.A.Item;
            import static p.B.Item;
            class A {static class Item {}}
            class B {static class Item {}}
            class Bad { Item i; }""",
        ),
        ("empty", "doesnt.exist", "import nonexistent.pack.Missing;"),
        ("empty-star", "doesnt.exist", "import nonexistent.pack.*;"),
        (
            "empty-static",
            "cant.resolve.location",
            "import static java.lang.Math.MISSING;",
        ),
        (
            "fully-qualified",
            "doesnt.exist",
            "import java.util.Map;\nimport Map.Entry;\nclass Bad {}",
        ),
        (
            "star-qualified",
            "doesnt.exist",
            "import java.awt.*;\nimport JobAttributes.*;\nclass Bad {}",
        ),
        (
            "package-prefix",
            "pkg.clashes.with.class.of.same.name",
            "package java.lang.String.sub;\nclass Bad {}",
        ),
        (
            "type-shadow",
            "cant.resolve.location",
            "package java;\nimport java.util.Set;\nclass util { Set value; }",
        ),
        (
            "same-unit",
            "already.defined.this.unit",
            "package p;\nimport java.util.List;\nclass List {}",
        ),
        (
            "clash",
            "already.defined.single.import",
            "import java.util.List;\nimport java.awt.List;\nclass Bad {}",
        ),
        ("subpackages", "doesnt.exist", "import java.*;\nclass Bad {}"),
        (
            "non-static-type",
            "cant.resolve.location",
            "package p;\nimport static p.A.Inner;\nclass A { class Inner {} }",
        ),
        (
            "static-interface",
            "cant.resolve.location",
            "package p;\nimport static p.A.f;\ninterface I { static void f(){} } class A implements I {}",
        ),
        (
            "static-conflict",
            "ref.ambiguous",
            """package p;
            import static p.A.f;
            import static p.B.f;
            class A { static void f(int x){} }
            class B { static void f(int x){} }
            class Bad { void g(){ f(2); } }""",
        ),
    ]:
        yield Case(f"imports-reject-{name}", {"Bad.java": source}, None, code)
