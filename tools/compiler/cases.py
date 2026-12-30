"""Java compiler probes. Only hand-written and generated programs run main."""

import random
from dataclasses import dataclass
from fnmatch import fnmatchcase
from itertools import product
from pathlib import Path
from textwrap import dedent, indent

from libraries import LIBRARIES, pinned

ROOT = Path(__file__).resolve().parents[2]


@dataclass(frozen=True)
class Case:
    name: str
    sources: dict[str, str]
    main: str | None = "Main"
    error: str | None = None  # javac -XDrawDiagnostics code
    dependency: str | None = None  # directory or jar
    client: str | None = None  # separately compiled Client.java
    classpath: tuple[Path, ...] = ()  # pinned binary dependencies, in order
    module_path: tuple[Path, ...] = ()  # named dependencies for compilation
    assertions: bool = False  # run this program again with -ea
    inspect_options: tuple[str, ...] = ()


def program(name, body, members="", *, dependency=None, assertions=False):
    return Case(
        name,
        {
            "Main.java": f"""public class Main {{
{indent(dedent(members).strip(), "    ")}
    public static void main(String[] args) {{
{indent(dedent(body).strip(), "        ")}
    }}
}}
"""
        },
        dependency=dependency,
        assertions=assertions,
    )


def invalid(name, code, members):
    return Case(
        name,
        {"Bad.java": f"public class Bad {{\n    {members}\n}}\n"},
        None,
        code,
    )


def generated(seed, count):
    # Use arguments, not just constants, so javac cannot fold away the tree.
    # Bitwise OR keeps divisors nonzero, even in overflowing subexpressions.
    rng = random.Random(seed)

    def expr(depth):
        if depth == 0:
            return rng.choice(["x", "y", "x", "y", str(rng.randrange(1 << 31))])
        left = expr(depth - 1)
        op = rng.choice("~ - + - * / % << >> >>> & ^ |".split())
        if op == "~":
            return f"(~{left})"
        right = expr(depth - 1)
        if op in ("/", "%"):
            right = f"({right} | 1)"
        return f"({left} {op} {right})"

    members, calls = [], []
    for i in range(count):
        expression = expr(rng.randint(1, 5))
        members.append(
            f"static int f{i}(int x, int y) {{ return {expression}; }}"
        )
        for x, y in [(-2147483648, -1), (2147483647, 32), (17, -73), (0, 0)]:
            calls.append(f"System.out.println(f{i}({x}, {y}));")
    return program("generated", "\n".join(calls), "\n".join(members))


def generated_numeric(seed, count):
    # Branches stress stack-map joins. Conversions exercise mixed-width
    # operations, including Java's saturating float-to-integer conversions.
    rng = random.Random(seed)
    casts = ["byte", "char", "short", "int", "long", "float", "double"]

    def expr(depth):
        if depth == 0:
            return rng.choice(
                ["x", "y", "(float) x", "(long) y", "0.0", "-0.0"]
            )
        left = expr(depth - 1)
        op = rng.choice(["+", "-", "*", "/", "%", "cast", "if", "shift"])
        if op == "cast":
            return f"(({rng.choice(casts)}) {left})"
        right = expr(depth - 1)
        if op == "if":
            compare = rng.choice(["<", ">", "<=", ">=", "==", "!="])
            return f"(x {compare} y ? {left} : {right})"
        if op == "shift":
            return f"((long) {left} >>> (long) {right})"
        if op in ("/", "%"):
            right = f"((double) {right})"
        return f"({left} {op} {right})"

    methods, calls = [], []
    for i in range(count):
        tree = expr(rng.randint(1, 4))
        methods.append(f"""
            static long f{i}(long x, double y) {{
                return Double.doubleToLongBits({tree});
            }}""")
        for args in [
            "Long.MIN_VALUE, -0.0",
            "Long.MAX_VALUE, Double.NaN",
            "-997L, 0.125",
            "17L, Double.POSITIVE_INFINITY",
        ]:
            calls.append(f"System.out.println(f{i}({args}));")
    return program("generated-numeric", "\n".join(calls), "\n".join(methods))


def generated_bindings(seed, count):
    """Cross lexical scopes with constant expressions and runtime controls."""
    rng = random.Random(seed)
    methods, calls = [], []
    for i in range(count):
        n, step = rng.randrange(50), rng.randrange(1, 50)
        total = n + step
        word = rng.choice(["a", "java", "x", "z"])
        text = rng.choice([f'"{word}"', f'new String("{word}")'])
        decl = rng.choice(["final String", "final var", "String", "var"])
        number = rng.choice(["final int", "final var"])
        body = f"""
            byte b = start + {step};
            boolean same = prefix + bSuffix == "{word}{total}";
            return switch (value) {{
                case start + {step} -> same ? b : -b;
                default -> same ? 1 : 0;
            }};"""
        for j in range(rng.randrange(4)):
            name = f"Local{i}_{j}"
            if rng.choice([True, False]):
                body = f"""
                    class {name} {{ int read() {{ {body} }} }}
                    return new {name}().read();"""
            else:
                body = f"""
                    java.util.function.IntSupplier s{j} = () -> {{ {body} }};
                    return s{j}.getAsInt();"""
        methods.append(f"""
            static int f{i}(int value) {{
                {decl} prefix = {text};
                {number} start = {n};
                final var bSuffix = start + {step};
                {body}
            }}""")
        calls.append(f"System.out.println(f{i}({total}) + f{i}(0));")
    return program("generated-bindings", "\n".join(calls), "\n".join(methods))


LIBRARY = {
    "library/Gate.java": """
        package library;
        public sealed interface Gate permits Allowed {
            sealed interface Key permits Token {}
        }
        final class Allowed implements Gate {}
        final class Token implements Gate.Key {}
    """,
    "library/Label.java": """
        package library;
        import java.lang.annotation.*;
        @Retention(RetentionPolicy.RUNTIME)
        @Repeatable(Label.Container.class)
        @Target(ElementType.TYPE)
        public @interface Label {
            String value() default "binary";
            @Retention(RetentionPolicy.RUNTIME)
            @Target(ElementType.TYPE)
            @interface Container { Label[] value(); }
        }
    """,
    "library/Offset.java": """
        package library;
        public class Offset {
            public static int add(int x) { return x + 41; }
        }
    """,
}


def basics():
    yield program("hello", 'System.out.println("Hello, Java!");')
    yield program("unicode", r'System.out.println("漢字\0🚀\t\n");')
    yield program(
        "recursion",
        "System.out.println(fib(12));",
        """
        static int fib(int n) {
            if (n < 2) return n;
            return fib(n - 2) + fib(n - 1);
        }""",
    )
    yield program(
        "loops",
        """
        int acc = 0;
        for (int i = 0; i < 9; i++) {
            if (i % 2 == 0) acc += i;
            else acc -= i;
        }
        System.out.println(acc);
        while (acc > 1) acc--;
        System.out.println(acc);
        """,
    )
    yield program(
        "short-circuit",
        """
        int x = 0;
        System.out.println(x == 0 || 1 / x > 0);
        System.out.println(x != 0 && 1 / x < 0);
        """,
    )
    yield program(
        "overload",
        """
        System.out.println(f(7));
        System.out.println(f("seven"));
        """,
        """
        static int f(String s) { return s.length(); }
        static int f(int i) { return i * 2; }
        """,
    )
    yield program(
        "objects",
        """
        Main first = new Main(40);
        Main second = new Main(20);
        first.add(2);
        System.out.println(first.value);
        System.out.println(second.value);
        """,
        """
        private int value;
        Main(int value) { this.value = value; }
        void add(int n) { value = value + n; }
        """,
    )
    yield program(
        "arrays",
        """
        int[] a = new int[10];
        for (int i = 1; i < a.length; i++) a[i] = a[i-1] + i;
        System.out.println(a[a.length - 1]);
        """,
    )
    yield program(
        "concat",
        """
        int x = 3;
        System.out.println(x + x + " or " + x + x);
        """,
    )
    yield Case(
        "packages",
        {
            "app/Entry.java": """
            package app;
            import math.Scale;
            public class Entry {
                public static void main(String[] args) {
                    System.out.println(Scale.twice(21));
                }
            }
            """,
            "math/Scale.java": """
            package math;
            public class Scale {
                public static int twice(int n) { return n * 2; }
            }
            """,
        },
        "app.Entry",
    )
    for kind in ("directory", "jar"):
        yield program(
            "classpath-" + kind,
            "System.out.println(library.Offset.add(1));",
            dependency=kind,
        )
    yield invalid(
        "unresolved", "cant.resolve.location", "int f() { return x; }"
    )
    yield invalid("wrong-type", "prob.found.req", "int f() { return false; }")
    yield invalid(
        "duplicate", "already.defined", "void f(int x) { int x = 1; }"
    )
    yield invalid("missing-return", "missing.ret.stmt", "int f() {}")
    yield invalid("syntax", "illegal.start.of.expr", "int f() { return 1 + ; }")


def core(seed, count):
    yield from basics()
    yield generated(seed, count)
    yield generated_numeric(seed, count)
    yield generated_bindings(seed, count)


def frontier():
    demo = ROOT / "tools/compiler/demo"
    yield Case(
        "calculator",
        {
            "calculator/Expr.java": (demo / "Expr.java").read_text(
                encoding="utf-8"
            )
        },
        main="Client",
        client=(demo / "Client.java").read_text(encoding="utf-8"),
    )
    yield program(
        "long",
        """
        long x = 0xffff_ffff_ffff_ffffL;
        System.out.println((x >>> 27) * 91);
        """,
    )
    yield program(
        "double",
        """
        double d = -0.0;
        System.out.println(1 / d);
        System.out.println(d / d != d / d);
        """,
    )
    yield program(
        "inheritance",
        """
        Base a = new Sub();
        System.out.println(a.value());
        """,
        """
        static class Base { int value() { return 3; } }
        static class Sub extends Base { int value() { return super.value() + 2; } }
        """,
    )
    yield program(
        "generics",
        """
        java.util.List<String> xs = java.util.List.of("one", "two");
        for (String x : xs) System.out.println(x.toUpperCase());
        """,
    )
    yield program(
        "lambda",
        """
        int x = 2;
        java.util.function.IntUnaryOperator fn = n -> n + x;
        System.out.println(fn.applyAsInt(40));
        """,
    )
    yield program(
        "record",
        """
        Point p = new Point(5, 8);
        System.out.println(p);
        System.out.println(p.equals(new Point(5, 8)));
        """,
        "record Point(int x, int y) {}",
    )
    yield program(
        "switch",
        """
        System.out.println(s(2));
        System.out.println(s(10));
        """,
        """
        static int s(int n) {
            return switch (n) { case 1, 2 -> 5; default -> -1; };
        }
        """,
    )
    yield program(
        "exceptions",
        """
        try { System.out.println(Integer.parseInt("bad")); }
        catch (NumberFormatException e) { System.out.println("caught"); }
        finally { System.out.println("done"); }
        """,
    )
    yield Case(
        "compact", {"Main.java": 'void main() { IO.println("Java 25"); }'}
    )
    yield invalid(
        "unassigned",
        "var.might.not.have.been.initialized",
        "int f() { int x; return x; }",
    )
    yield invalid(
        "static",
        "non-static.cant.be.ref",
        "int x; static int f() { return x; }",
    )
    yield invalid(
        "unreachable", "unreachable.stmt", "void f() { return; int x = 1; }"
    )
    yield invalid(
        "final",
        "cant.assign.val.to.var",
        "void f() { final int x = 1; x = 2; }",
    )
    yield invalid(
        "ambiguous",
        "ref.ambiguous",
        "void g(String x) {} void g(Integer x) {} void f() { g(null); }",
    )


def spring():
    # Each group builds with the JDK alone. Never execute downloaded programs.
    root = ROOT / "tools/import/.imports/spring-framework"
    for module, group in [
        ("jdbc", ["jdbc/core/metadata/TableParameterMetaData"]),
        ("tx", ["transaction/config/TransactionManagementConfigUtils"]),
        ("web", ["web/util/JavaScriptUtils"]),
        ("core", ["core/Ordered"]),
        (
            "core",
            [
                "util/IdGenerator",
                "util/JdkIdGenerator",
                "util/SimpleIdGenerator",
            ],
        ),
        ("core", ["cglib/core/TinyBitSet"]),
        ("core", ["cglib/util/SorterTemplate"]),
        ("r2dbc", ["r2dbc/core/ParsedSql"]),
    ]:
        source = root / f"spring-{module}/src/main/java/org/springframework"
        files = [source / (name + ".java") for name in group]
        yield Case(
            files[0].stem,
            {p.name: p.read_text(encoding="utf-8") for p in files},
            None,
        )


def switch_matrix():
    # Exercise fallthrough, empty case entries, jumps to the next instruction
    # and jumps that must cross cleanup code. Keep each body in a separate
    # method so the classfile diff points to the failing combination.
    first = (
        "",
        "x++;",
        "x++; break;",
        "int t = n; x += t; break;",
        "if (n > 0) break; x--; break;",
        "return x;",
        "if (n < 0) continue; break;",
    )
    second = (
        "",
        "x += 2;",
        "break;",
        "if (n == 0) break; x += 3; break;",
        "int y = x; x += y; break;",
        "return x + 4;",
    )
    default = (
        "",
        "default:",
        "default: break;",
        "default: x += 8;",
        "default: return -1;",
    )
    contexts = (
        "{}",
        "try {{ {} }} finally {{ x++; }}",
        "if (n != 2) {{ {} }} else {{ x += 4; }}",
    )
    methods = []
    calls = []
    for a, b, c, context in product(first, second, default, contexts):
        name = f"dispatch{len(methods)}"
        switch = f"switch (n + j) {{ case 0: {a} case 1: {b} {c} }}"
        methods.append(f"""static int {name}(int n) {{
    int x = 0;
    for (int j = 0; j < 3; ++j) {{
        {context.format(switch)}
    }}
    return x;
}}""")
        calls.append(f"System.out.println({name}(n));")
    body = (
        "for (int n = -3; n < 5; n++) {\n"
        + indent("\n".join(calls), "    ")
        + "\n}"
    )
    return program("switch-jump-matrix", body, "\n".join(methods))


def jumps():
    yield switch_matrix()
    yield Case(
        "switch-empty-targets",
        {
            "Scan.java": """class Scan {
    static int count(int[] data) {
        int result = 0;
        for (int i = 0; i < data.length; i++) {
            switch (data[i]) {
                case 1: result++; break;
                case 2: result += 4; break;
                default:
            }
        }
        return result;
    }

    static int scan(int[] data) {
        int sum = 0;
        for (int i = 0; i < data.length; i++) {
            switch (data[i]) {
                case 1:
                    int step = i + 2;
                    sum += step;
                    break;
                case 2:
                    if (i != 0) sum++;
                    break;
                case 3:
                case 4:
                    break;
            }
        }
        return sum;
    }

    public static void main(String[] args) {
        int[] values = {1, 2, 3, 4, 5};
        System.out.println(count(values) + scan(values));
    }
}
"""
        },
        "Scan",
    )
    yield Case(
        "switch-break-chain",
        {
            "Chain.java": """class Chain {
    static int read(int x, boolean active) {
        int result = -1;
        switch (x) {
            case 1:
                result = 10;
                break;
            case 2:
                if (active) {
                    if (x > 0) {
                        result = 20;
                        break;
                    }
                }
                break;
        }
        return result;
    }

    public static void main(String[] args) {
        System.out.println(read(0, false) + read(1, false) + read(2, true) + read(2, false));
    }
}
"""
        },
        "Chain",
    )
    yield Case(
        "switch-inactive-locals",
        {
            "Dispatch.java": """class Dispatch {
    static int decode(int n) {
        int sum = 0;
        while (n > 0) {
            switch (n--) {
                case 3:
                    int extra = 40;
                    sum += extra;
                    break;
                case 2:
                    sum += 2;
                    break;
                default:
                    if (n < 0) throw new IllegalStateException();
                    sum++;
            }
        }
        return sum;
    }

    public static void main(String[] args) {
        System.out.println(decode(6));
    }
}
"""
        },
        "Dispatch",
    )
    yield Case(
        "pattern-break-chain",
        {
            "Nested.java": """class Nested {
    static int measure(Object value, boolean enabled) {
        int length;
        if (enabled) {
            if (value instanceof String text) {
                length = text.length();
            } else {
                length = 1;
            }
        } else {
            length = 0;
        }
        return length;
    }
    public static void main(String[] args) {
        System.out.println(measure("abc", true) + measure(3, true) + measure(null, false));
    }
}
"""
        },
        "Nested",
    )


def nested_finalizers():
    yield Case(
        "finally-nested-reg-segments",
        {
            "Cleanups.java": """class Cleanups {
    static int count;

    static int run(boolean early) {
        try {
            if (early) return 1;
            return 2;
        } finally {
            try {
                count++;
            } finally {
                count += 10;
            }
        }
    }

    public static void main(String[] args) {
        System.out.println(run(true) + run(false) + count);
    }
}
"""
        },
        "Cleanups",
    )
    yield Case(
        "finally-nested-monitor-and-wide",
        {
            "Release.java": """class Release {
    static long count;

    static long run(String lock, int n) {
        try {
            if (n < 0) throw new IllegalArgumentException();
            long value = n + 1L;
            return value;
        } finally {
            String copy = lock;
            long unused;
            synchronized (copy) {
                count += copy.length();
            }
            count += copy.length();
        }
    }

    public static void main(String[] args) {
        try {
            run("a", -1);
        } catch (IllegalArgumentException expected) {
            System.out.println(run("abc", 5) + count);
        }
    }
}
"""
        },
        "Release",
    )
    yield Case(
        "finally-nested-throw",
        {
            "Replace.java": """class Replace {
    static int count;

    static int run(int n) {
        try {
            if (n < 0) throw new IllegalArgumentException();
            return n;
        } finally {
            int copy = n;
            try {
                if (n == 0) throw new ArithmeticException();
                copy++;
            } finally {
                count += copy;
            }
        }
    }

    public static void main(String[] args) {
        try {
            run(-1);
        } catch (IllegalArgumentException expected) {
            System.out.println(count);
        }
        try {
            run(0);
        } catch (ArithmeticException expected) {
            System.out.println(run(7) + count);
        }
    }
}
"""
        },
        "Replace",
    )
    yield Case(
        "finally-nested-segments-sequence",
        {
            "Sequence.java": """class Sequence {
    static int count;

    static void run(boolean early) {
        try {
            if (early) return;
            count++;
        } finally {
            try {
                count += 3;
            } finally {
                count += 4;
            }
        }
        try {
            count += 5;
        } finally {
            int update = 6;
            count += update;
        }
    }

    public static void main(String[] args) {
        run(true);
        run(false);
        System.out.println(count);
    }
}
"""
        },
        "Sequence",
    )
    yield Case(
        "finally-nested-segments-deep",
        {
            "Deep.java": """class Deep {
    static int count;

    static int run(boolean early) {
        try {
            if (early) return 1;
            return 2;
        } finally {
            int one = 1;
            try {
                count++;
            } finally {
                int two = 2;
                try {
                    count += one + two;
                } finally {
                    count += one + two;
                }
                count += one + two;
            }
            count += one;
        }
    }

    public static void main(String[] args) {
        System.out.println(run(true) + run(false) + count);
    }
}
"""
        },
        "Deep",
    )
    yield Case(
        "finally-nested-unreachable",
        {
            "Dead.java": """class Dead {
    static int count;

    static int run(boolean early) {
        try {
            if (true) return 1;
            return 2;
        } finally {
            try {
                count++;
            } finally {
                count += 10;
            }
        }
    }

    public static void main(String[] args) {
        System.out.println(run(true) + run(false) + count);
    }
}
"""
        },
        "Dead",
    )
    yield Case(
        "finally-nested-uninitialized",
        {
            "Unused.java": """class Unused {
    static int count;

    static int run(boolean early) {
        {
            long a;
            double b;
            long c;
        }
        try {
            if (early) return 1;
            return 2;
        } finally {
            synchronized (Unused.class) {
                count++;
            }
        }
    }

    public static void main(String[] args) {
        System.out.println(run(true) + run(false) + count);
    }
}
"""
        },
        "Unused",
    )


def empty_finalizers():
    yield Case(
        "empty-finally-return-throw",
        {
            "Empty.java": """class Empty {
    static long run(boolean fail) {
        try {
            if (fail) throw new IllegalStateException();
            return 42L;
        } finally {
            // This block has no statements.
        }
    }

    public static void main(String[] args) {
        try {
            run(true);
        } catch (IllegalStateException expected) {
            System.out.println(run(false));
        }
    }
}
"""
        },
        "Empty",
    )
    yield Case(
        "empty-finally-switch-and-catches",
        {
            "Dispatch.java": """class Dispatch {
    static int run(int x) {
        return 7 + switch (x) {
            default -> {
                try { yield x; } finally {}
            }
        };
    }

    static int emptyBody(int x) {
        var value = switch (x) {
            default -> {
                try {} catch (RuntimeException ex) { yield 2; }
                yield 1;
            }
        };
        return value;
    }

    static int caught(int x) {
        try {
            return 12 / x;
        } catch (ArithmeticException e) {
            return -1;
        } finally {}
    }

    static int notEmpty(int x) {
        try { return x; }
        finally { ; }
    }

    public static void main(String[] args) {
        System.out.println(run(5) + emptyBody(5) + caught(0) + notEmpty(10));
    }
}
"""
        },
        "Dispatch",
    )
    yield Case(
        "empty-finally-resource",
        {
            "Close.java": """class Close implements AutoCloseable {
    public void close() {
        System.out.println("closed");
    }

    static int run() {
        try (Close c = new Close()) {
            return 11;
        } finally {}
    }

    public static void main(String[] args) {
        System.out.println(run());
    }
}
"""
        },
        "Close",
    )
    yield Case(
        "empty-finally-yield-lines",
        {
            "Yield.java": """class Yield {
    static int run(int x) {
        return switch (x) {
            default -> {
                try {
                    yield x + 1;
                } finally {
                    System.out.println("cleanup");
                }
            }
        };
    }

    public static void main(String[] args) {
        System.out.println(run(3));
    }
}
"""
        },
        "Yield",
    )


def pattern_bindings():
    yield Case(
        "pattern-preserved-ladder",
        {
            "Lengths.java": """class Lengths {
    static int measure(Object value) {
        int result;
        if (value instanceof Integer number) {
            return number;
        } else if (value instanceof String text) {
            result = text.length();
        } else {
            throw new IllegalArgumentException();
        }
        return result;
    }

    public static void main(String[] args) {
        System.out.println(measure(7) + measure("abc"));
    }
}
"""
        },
        "Lengths",
    )
    yield Case(
        "pattern-ladder-scope",
        {
            "Lifetime.java": """class Lifetime {
    static int measure(Object value) {
        int result;
        if (value instanceof Integer n) {
            result = n;
        } else if (value instanceof String s) {
            result = s.length();
        } else {
            return -1;
        }
        long s = result * 2L;
        return (int) s;
    }

    static int both(Object value) {
        int result;
        if (value instanceof Integer n) {
            result = n;
        } else if (value instanceof String s) {
            result = s.length();
        } else {
            result = 1;
        }
        long s = result * 3L;
        return (int) s;
    }

    public static void main(String[] args) {
        System.out.println(measure(4) + measure("abc") + measure(null));
        System.out.println(both(4) + both("abc") + both(null));
    }
}
"""
        },
        "Lifetime",
    )
    yield Case(
        "pattern-ladder-abrupt",
        {
            "Abrupt.java": """class Abrupt {
    static int run(Object a, Object b, Object c, Object d) {
        int result;
        if (!(a instanceof String name)) {
            return -1;
        } else if (b instanceof Integer code) {
            return code;
        } else if (!(c instanceof String text)) {
            return -2;
        } else if (d instanceof Long number) {
            result = text.length() + number.intValue();
        } else {
            throw new AssertionError();
        }
        int text = result + name.length();
        return text;
    }

    public static void main(String[] args) {
        System.out.println(run("a", 7, null, null));
        System.out.println(run("ab", null, "text", 5L));
        System.out.println(run("ab", null, null, null));
    }
}
"""
        },
        "Abrupt",
    )
    yield Case(
        "pattern-ladder-negative",
        {
            "Negative.java": """class Negative {
    static int run(Object a, Object b) {
        int value = -1;
        if (a instanceof String name) {
            value = name.length();
        } else if (!(b instanceof Integer n)) {
            return -2;
        }
        int n = 10;
        return value + n;
    }

    public static void main(String[] args) {
        System.out.println(run("abc", 4) + run(42, 11) + run(null, null));
    }
}
"""
        },
        "Negative",
    )
    yield Case(
        "pattern-labeled-break",
        {
            "Labeled.java": """class Labeled {
    static int run(Object o) {
        int result = 0;
        first: second: if (!(o instanceof String s)) {
            break first;
        } else {
            result = s.length();
        }
        long s = result + 1L;
        return (int) s;
    }

    static int nested(Object a, Object b) {
        int result = -1;
        stop: if (!(a instanceof String name)) {
            break stop;
        } else if (b instanceof Integer number) {
            result = name.length() + number;
        } else {
            return 0;
        }
        long name = result + 2L;
        return (int) name;
    }

    static int unchanged(Object o) {
        outer: if (!(o instanceof String s)) {
            return 0;
        }
        return s.length();
    }

    public static void main(String[] args) {
        System.out.println(run(5) + run("abc"));
        System.out.println(unchanged(5) + unchanged("abc"));
        System.out.println(nested("a", 4) + nested(5, 2));
    }
}
"""
        },
        "Labeled",
    )
    yield Case(
        "pattern-compound-condition",
        {
            "Compound.java": """class Compound {
    static int run(Object a, Object b) {
        if ((a instanceof Integer n || a == null) && b instanceof String text) {
            System.out.println(text.length());
        } else {
            return 0;
        }
        long n = text.length();
        return (int) n;
    }

    public static void main(String[] args) {
        System.out.println(run(2, "abc") + run(null, "xy") + run("", 2));
    }
}
"""
        },
        "Compound",
    )


def frames():
    yield Case(
        "conditional-operand-frames",
        {
            "OperandFrames.java": """import java.util.*;

class OperandFrames {
    static List<String> choose(boolean first) {
        return first ? new ArrayList<String>() : new LinkedList<String>();
    }

    static Object values(boolean first) {
        return first ? new Integer[2] : new Float[3];
    }

    static Object erased(boolean first, List<String> values) {
        return first ? values.get(0) : new StringBuilder();
    }

    public static void main(String[] args) {
        System.out.println(choose(true).size() + choose(false).size());
        System.out.println(((Object[]) values(true)).length);
        System.out.println(((Object[]) values(false)).length);
        System.out.println(erased(true, List.of("ok")));
    }
}
"""
        },
        "OperandFrames",
    )
    yield Case(
        "conditional-interface-rank",
        {
            "InterfaceFrames.java": """class InterfaceFrames {
    interface Account {}
    interface Entry {}
    interface Transaction extends Entry {}
    static class Credit implements Account, Transaction {}
    static class Debit implements Account, Transaction {}

    static Object choose(boolean first) {
        return first ? new Credit() : new Debit();
    }

    public static void main(String[] args) {
        System.out.println(choose(true) instanceof Credit);
        System.out.println(choose(false) instanceof Debit);
    }
}
"""
        },
        "InterfaceFrames",
    )
    yield Case(
        "resource-return-frames",
        {
            "ResourceReturn.java": """class ResourceReturn implements AutoCloseable {
    public void close() {
        System.out.println("close");
    }

    static CharSequence read(ResourceReturn value) {
        try (ResourceReturn resource = value) {
            return "done";
        }
    }

    public static void main(String[] args) {
        System.out.println(read(new ResourceReturn()));
        System.out.println(read(null));
    }
}
"""
        },
        "ResourceReturn",
    )
    yield Case(
        "aload-reassigned-parameter",
        {
            "Receiver.java": """class Receiver {
    static char letter(CharSequence text, boolean last) {
        text = "ab";
        return text.charAt(last ? 1 : 0);
    }

    public static void main(String[] args) {
        System.out.println(letter(null, true));
    }
}
"""
        },
        "Receiver",
    )
    yield Case(
        "aload-local-argument",
        {
            "Arguments.java": """import java.util.ArrayList;
import java.util.List;

class Arguments {
    static int read(List<Integer> numbers, int index) {
        return numbers.get(index);
    }

    static int run(int a, int b, int c, boolean last) {
        List<Integer> numbers = new ArrayList<>();
        numbers.add(a);
        numbers.add(b);
        numbers.add(c);
        return read(numbers, last ? 2 : 1);
    }

    public static void main(String[] args) {
        System.out.println(run(1, 2, 3, true));
    }
}
"""
        },
        "Arguments",
    )
    yield Case(
        "aload-reused-null-and-array",
        {
            "Reused.java": """class Reused {
    static int read(Object object, int n) {
        return object == null ? n : -n;
    }

    static int run(boolean last) {
        int total;
        {
            String text = null;
            total = read(text, last ? 1 : 2);
        }
        {
            Object[] array = new String[2];
            total += read(array, last ? 3 : 4);
        }
        return total;
    }

    public static void main(String[] args) {
        System.out.println(run(true));
    }
}
"""
        },
        "Reused",
    )


def bounded_functional_results():
    for name, members in {
        "upper": """
    static <T> T value(Supplier<T> supplier) { return supplier.get(); }
    static <T> T projected(Supplier<? extends T> supplier) { return supplier.get(); }
    static CharSequence lambda() { return value(() -> "value"); }
    static CharSequence wildcard() { return projected(() -> "projected"); }
    static CharSequence reference() { return value(StringBuilder::new); }
    static CharSequence fixed() { return Main.<CharSequence>value(() -> "fixed"); }
    public static void main(String[] args) {
        System.out.println(lambda());
        System.out.println(wildcard());
        System.out.println(reference().getClass());
        System.out.println(fixed());
    }
""",
        "comparator": """
    public static void main(String[] args) {
        Comparator<Object> c = Comparator.comparing(String::valueOf);
        Comparator<String> d = Comparator.comparing(String::trim);
        System.out.println(c.compare(1, 2));
        System.out.println(d.compare(" b", "b"));
    }
""",
        "bounded": """
    static <E, K extends Comparable<K>> K find(List<E> values, Function<? super E, K> key, K other) {
        K first = key.apply(values.get(0));
        return first.compareTo(other) < 0 ? first : other;
    }
    public static void main(String[] args) {
        System.out.println(find(List.of("b"), String::trim, "a"));
    }
""",
        "temporal": """
    static TemporalAccessor parse(String text) {
        return DateTimeFormatter.ISO_INSTANT.parse(text, Instant::from);
    }
    public static void main(String[] args) {
        System.out.println(parse("2026-03-24T02:04:06Z"));
    }
""",
        "collection": """
    public static void main(String[] args) {
        Set<String> s = Stream.of("a", "b").collect(Collectors.toCollection(LinkedHashSet::new));
        System.out.println(s);
    }
""",
        "diamond": """
    static class Convert<T, U> implements Comparator<T> {
        private final Function<T, U> converter;
        Convert(Function<T, U> converter) { this.converter = converter; }
        public int compare(T a, T b) { return converter.apply(a).equals(converter.apply(b)) ? 0 : 1; }
    }
    public static void main(String[] args) {
        Comparator<String> c = new Convert<>(String::trim);
        System.out.println(c.compare(" a", "a"));
    }
""",
        "dependent": """
    static <T,K,V> Collector<T,?,Map<K,V>> collect(
            Function<? super T, ? extends K> key, Function<? super T, ? extends V> value,
            BinaryOperator<V> merge) {
        return Collectors.collectingAndThen(
            Collectors.toMap(key, value, merge, LinkedHashMap::new), Collections::unmodifiableMap);
    }
    public static void main(String[] args) {
        Map<String,Integer> map = Stream.of("x").collect(collect(String::trim, String::length, Integer::sum));
        System.out.println(map);
    }
""",
        "multimap": """
    static <K, M extends Collection<K>> Supplier<M> make(Supplier<K> key, Supplier<M> supplier) {
        return supplier;
    }
    static <T> int apply(Supplier<T> supplier, Function<T, Integer> fn) {
        return fn.apply(supplier.get());
    }
    static <K> List<K> data() { return new ArrayList<>(); }
    public static void main(String[] args) {
        int s = apply(make(() -> "a", Main::<String>data), Collection::size);
        System.out.println(s);
    }
""",
    }.items():
        yield Case(
            "sam-result-" + name,
            {
                "Main.java": """import java.util.*;
import java.util.function.*;
import java.util.stream.*;
import java.time.*;
import java.time.format.*;
import java.time.temporal.*;

public class Main {
"""
                + members
                + "}\n"
            },
        )


def lower_bound_case(name, body, error=None):
    source = f"""import java.util.*;
import java.util.function.*;

class Main {{
    static <T> T choose(Supplier<T> src, T other) {{ return src.get(); }}
    static <T> T more(T other, Supplier<T> src) {{ return src.get(); }}
    static <T> T both(Supplier<T> left, Supplier<T> right) {{ return right.get(); }}
    static <T> T locked(List<T> list, Supplier<T> src, T item) {{ return src.get(); }}
    public static void main(String[] args) {{
{indent(dedent(body).strip(), "        ")}
    }}
}}
"""
    return Case(
        "lower-" + name,
        {"Main.java": source},
        main=None if error else "Main",
        error=error,
    )


def shared_lower_bounds():
    yield lower_bound_case(
        "reference",
        """
        Object item = choose(String::new, 2);
        System.out.println(item.getClass());
        """,
    )
    yield lower_bound_case(
        "lambda",
        """
        Object a = choose(() -> "x", 2);
        Object b = more(2, () -> "y");
        System.out.println(a);
        System.out.println(b);
        """,
    )
    yield lower_bound_case(
        "producers",
        """
        Object item = both(() -> "text", () -> 2);
        System.out.println(item);
        """,
    )
    yield lower_bound_case(
        "boxed",
        """
        Number item = choose(() -> 12L, 4);
        Number next = more(4, () -> 12L);
        System.out.println(item);
        System.out.println(next);
        """,
    )
    yield lower_bound_case(
        "fixed",
        """
        List<Object> all = new ArrayList<>();
        Object item = locked(all, String::new, 2);
        System.out.println(item.getClass());
        """,
    )
    yield lower_bound_case(
        "null",
        """
        String item = choose(() -> null, "text");
        System.out.println(item);
        """,
    )


def linkage_cases():
    yield Case(
        "record-bridge-order",
        {
            "Main.java": """import java.util.function.Supplier;

record Entry(int x) implements Comparable<Entry>, Supplier<String> {
    public int compareTo(Entry e) { return x - e.x; }
    public String get() { return "entry"; }
}

class Main {
    public static void main(String[] args) {
        Entry entry = new Entry(7);
        Comparable<Entry> order = entry;
        Supplier<String> name = entry;
        System.out.println(name.get() + order.compareTo(new Entry(2)) + entry);
    }
}
"""
        },
    )
    yield Case(
        "enclosing-inherited-constant",
        {
            "Main.java": """interface Parent { String TAG = "hello"; }

class Main implements Parent {
    static final int N = 11;
    static class Nested {
        static String hello() { return TAG + N; }
        static int length() { return TAG.length(); }
    }
    public static void main(String[] args) {
        System.out.println(Nested.hello());
        System.out.println(Nested.length());
    }
}
"""
        },
    )
    yield Case(
        "interface-object-handles",
        {
            "Main.java": """import java.util.function.*;

interface Marker {}
interface Named extends Marker { String toString(); }
interface Derived extends Named {}

class Main implements Derived {
    public String toString() { return "marker"; }
    public int hashCode() { return 42; }
    static Supplier<String> bound(Marker x) { return x::toString; }
    static Function<Marker, String> direct() { return Marker::toString; }
    static Function<Derived, String> declared() { return Derived::toString; }
    static ToIntFunction<Marker> hash() { return Marker::hashCode; }
    static Function<Marker, Class<?>> type() { return Marker::getClass; }
    static Supplier<Class<?>> type(Marker x) { return x::getClass; }
    public static void main(String[] args) {
        Main value = new Main();
        System.out.println(bound(value).get());
        System.out.println(direct().apply(value));
        System.out.println(declared().apply(value));
        System.out.println(hash().applyAsInt(value));
        System.out.println(type().apply(value) == type(value).get());
    }
}
"""
        },
    )


def expression_lowering():
    yield Case(
        "nest-constructor-positions",
        {
            "InitBound.java": """import java.util.function.*;
class InitBound {
    static Object x = new Object() {
        { System.out.println(2); }
        Supplier<String> r(Object value) {
            return value::toString;
        }
    };
    static Object y = new Object() {
        { System.out.println(3); }
        Predicate<Class<?>> s() {
            return String.class::isAssignableFrom;
        }
    };
    static Object z = new Object() {
        { System.out.println(4); }
    };
    public static void main(String[] args) {}
}
"""
        },
        "InitBound",
    )
    yield Case(
        "switch-string-try-result",
        {
            "Choice.java": """class Choice {
    static Object read(String name) {
        return switch (name) {
            case "first" -> 12;
            case "second" -> true;
            default -> {
                try {
                    yield Integer.valueOf(name);
                } catch (NumberFormatException ex) {
                    throw new IllegalArgumentException(name);
                }
            }
        };
    }

    public static void main(String[] args) {
        System.out.println(read("first"));
        System.out.println(read("second"));
        System.out.println(read("123"));
    }
}
"""
        },
        "Choice",
    )
    yield Case(
        "boxed-update-addresses",
        {
            "Main.java": """class Main {
    Integer field = 1200;
    static Integer global = 0;
    static int calls;
    static Main owner(Main x) { calls = calls * 10 + 1; return x; }
    static Integer[] data(Integer[] a) { calls = calls * 10 + 2; return a; }
    static int index() { calls = calls * 10 + 3; return 0; }
    static int rhs() { calls = calls * 10 + 4; return 5; }
    class Inner { int add() { return field += 2; } }
    static class Box<T> { T value; }
    public static void main(String[] args) {
        final Main x = new Main();
        Integer original = x.field;
        Integer previous = owner(x).field++;
        System.out.println(previous == original);
        System.out.println(x.new Inner().add());
        Integer[] a = {3, 40};
        int i = 0;
        System.out.println(data(a)[index()] += rhs());
        System.out.println(a[i++]++);
        System.out.println(++a[i]);
        System.out.println(a[0] + a[1]);
        owner(null).global--;
        System.out.println(global);
        System.out.println(calls);
        Byte b = 127;
        System.out.println(b++);
        System.out.println(b);
        Long l = 4L;
        System.out.println(--l);
        Boolean flag = true;
        System.out.println(flag &= false);
        Box<Integer> box = new Box<>();
        box.value = 8;
        System.out.println(box.value++);
        System.out.println(box.value);
        try {
            owner(null).field += rhs();
        } catch (NullPointerException expected) {
            System.out.println(calls);
        }
    }
}
"""
        },
        "Main",
    )
    yield Case(
        "captured-and-hoisted-bindings",
        {
            "Binding.java": """import java.util.function.IntSupplier;

class Binding {
    static IntSupplier reader(Object value) {
        return new IntSupplier() {
            public int getAsInt() {
                return value instanceof String text ? text.length() : 0;
            }
        };
    }
    static boolean test(Object value) {
        return value != null && ((value instanceof String s && s.isEmpty()) ||
                (value instanceof Integer n && n > 0));
    }
    static void dead(Integer n) {
        do { return; } while (n++ > 0);
    }
    public static void main(String[] args) {
        dead(null);
        System.out.println(reader("abc").getAsInt());
        System.out.println(test(2));
        System.out.println(test(""));
    }
}
"""
        },
        "Binding",
    )
    yield Case(
        "conditional-branch-joins",
        {
            "Guard.java": """class Guard {
    static boolean test(String x, String y, boolean flag) {
        if (flag || (x == null ? y != null : !x.equals(y)) || y == null) {
            return false;
        }
        return true;
    }
    static int work(Object x, boolean b) {
        int value = 3;
        if (b) {
            if (!(x instanceof String s && s.isEmpty())) {
                try {
                    value = Integer.parseInt(x.toString());
                } catch (NumberFormatException e) {}
            }
        } else {
            value = 42;
        }
        return value;
    }
    public static void main(String[] args) {
        System.out.println(test("x", "x", false));
        System.out.println(test(null, "x", false));
        System.out.println(work("", true));
        System.out.println(work(2, true));
        System.out.println(work("a", true));
        System.out.println(work(2, false));
    }
}
"""
        },
        "Guard",
    )


def lowering():
    yield from expression_lowering()
    yield from jumps()
    yield from nested_finalizers()
    yield from empty_finalizers()
    yield from pattern_bindings()
    yield from frames()
    yield from bounded_functional_results()
    yield from shared_lower_bounds()
    yield from linkage_cases()
    yield Case(
        "constant-selector-chain",
        {
            "Constant.java": """class Holder {
    static final String TAG = "tag";
    final String instance = "tag";
}
class Derived extends Holder {}
class Constant {
    static String declared() { return Holder.TAG.trim(); }
    static int inherited() { return Derived.TAG.length(); }
    static String selected(Derived x) { return x.TAG.trim(); }
    static String nonStatic(Derived x) { return x.instance.trim(); }
    static String folded() { return (Derived.TAG + Holder.TAG).trim(); }
    static String call() { return make().TAG.trim(); }
    static Derived make() { System.out.println("make"); return null; }
    public static void main(String[] args) {
        System.out.println(declared());
        System.out.println(inherited());
        System.out.println(selected(null));
        System.out.println(call());
        try { nonStatic(null); } catch (NullPointerException e) { System.out.println("null"); }
    }
}
"""
        },
        "Constant",
    )
    yield Case(
        "interface-object-lookup",
        {
            "Calls.java": """interface Base {}
interface Declared extends Base { boolean equals(Object o); }
interface Child extends Declared {}
interface Other {}
interface Overload { boolean equals(String s); }

class Calls implements Child, Other, Overload {
    public boolean equals(String s) { return false; }
    public int hashCode() { return 42; }

    static boolean fallback(Base i) { return i.equals(i) && i.equals(i); }
    static boolean declared(Declared i) { return i.equals(i) && i.equals(i); }
    static boolean inherited(Child i) { return i.equals(i) && i.equals(i); }
    static boolean overload(Overload i) { return i.equals(i) && !i.equals("x"); }
    static <T extends Base> boolean single(T i) { return i.equals(i) && i.equals(i); }
    static <T extends Base & Other> boolean compound(T i) { return i.equals(i) && i.equals(i); }
    static <T extends Declared & Other> boolean override(T i) { return i.equals(i); }
    static <T extends Child & Other> Class<?> type(T i) { return i.getClass(); }
    static int id(Base i) {
        try { return i.hashCode(); }
        finally { i.hashCode(); }
    }

    public static void main(String[] args) {
        Calls c = new Calls();
        System.out.println(fallback(c) && declared(c) && inherited(c) && overload(c));
        System.out.println(single(c) && compound(c) && override(c));
        System.out.println(type(c));
        System.out.println(id(c));
    }
}
"""
        },
        "Calls",
    )
    yield Case(
        "pattern-local-lifetimes",
        {
            "PatternSlots.java": """class PatternSlots {
    static int width(Object value) {
        int size = value instanceof String text ? text.length() : 0;
        boolean empty = value instanceof String text && text.isEmpty();
        int adjusted = size + 1;
        return empty ? 0 : adjusted;
    }

    static long unpack(Object value) {
        if (value instanceof String x) {
            long parsed = x.length();
            return parsed;
        } else if (value instanceof Integer x) {
            int scalar = x;
            return scalar;
        } else if (value instanceof Long x) {
            return x;
        }
        return -1L;
    }

    public static void main(String[] args) {
        System.out.println(width("ab") + width("") + width(null));
        System.out.println(unpack("abc") + unpack(5) + unpack(7L) + unpack(null));
    }
}
"""
        },
        "PatternSlots",
    )
    yield Case(
        "pattern-local-guards",
        {
            "Guards.java": """class Guards {
    Object value;

    int run(boolean useFirst) {
        if (useFirst) {
            int fixed = 1;
            return fixed;
        } else if (value instanceof String x && !x.isEmpty()) {
            int width = x.length();
            return width;
        } else if (value instanceof Integer x) {
            return x;
        }
        if (!(value instanceof String empty)) {
            return -1;
        }
        int length = empty.length();
        return length;
    }

    public static void main(String[] args) {
        Guards test = new Guards();
        System.out.println(test.run(true));
        System.out.println(test.run(false));
        test.value = "";
        System.out.println(test.run(false));
        test.value = "abc";
        System.out.println(test.run(false));
        test.value = 8;
        System.out.println(test.run(false));
    }
}
"""
        },
        "Guards",
    )
    yield Case(
        "pattern-local-inferred",
        {
            "Inferred.java": """class Inferred {
    static long count(Object value) {
        var size = value instanceof String text ? (long) text.length() : -1L;
        var missing = !(value instanceof String text) || text.isEmpty();
        int length = missing ? 1 : 2;
        return size + length;
    }

    public static void main(String[] args) {
        System.out.println(count("abc") + count("") + count(null));
    }
}
"""
        },
        "Inferred",
    )
    yield Case(
        "dependent-sam-results",
        {
            "Factory.java": """import java.util.function.*;

class Factory {
    interface Sink<T> extends Consumer<T> {}
    static <T> void use(Supplier<T> create, Sink<T> consume) {
        consume.accept(create.get());
    }
    static String text() { return "formatted"; }
}
""",
            "Main.java": """import java.util.*;
import java.util.stream.*;

public class Main {
    public static void main(String[] args) {
        Factory.use(() -> Factory.text(), s -> System.out.println(s.length()));
        Factory.use(() -> new StringBuilder("abc"), s -> System.out.println(s.reverse()));
        Map<String, String> inferred = Stream.of("x").collect(
            LinkedHashMap::new, (m, s) -> m.put(s, s), Map::putAll);
        Map<String, String> explicit = Stream.of("y").<Map<String, String>>collect(
            LinkedHashMap::new, (m, s) -> m.put(s, s), Map::putAll);
        System.out.println(inferred);
        System.out.println(explicit);
        Map<String, List<String>> lists = new HashMap<>();
        lists.computeIfAbsent("k", k -> new ArrayList<>()).add("value");
        System.out.println(lists);
    }
}
""",
        },
    )
    yield Case(
        "constructor-reference-receivers",
        {
            "Factory.java": """import java.util.function.*;

class Factory {
    final int offset;
    Factory(int offset) { this.offset = offset; }
    class Product {
        int value;
        Product(int n) { value = offset + n; }
    }
    class Builder {
        final IntFunction<Product> first;
        Builder() { first = Product::new; }
        IntFunction<Product> next() { return Product::new; }
    }
}
""",
            "Main.java": """import java.util.*;

public class Main {
    public static void main(String[] args) {
        Factory.Builder b = new Factory(40).new Builder();
        System.out.println(b.first.apply(1).value);
        System.out.println(b.next().apply(2).value);
        List<String> words = List.of("a", "b");
        System.out.println(words.toArray(String[]::new).getClass());
        System.out.println(words.toArray(String[]::new).getClass());
    }
}
""",
        },
    )


def semantics():
    yield from lowering()
    yield program(
        "boxed-casts",
        """
        Integer i = (Integer) 42;
        System.out.println((long) i);
        Object x = (Number) 23;
        System.out.println((int) x);
        Object flag = (Object) true;
        System.out.println((boolean) flag);
        Number n = 100L;
        try { System.out.println((int) n); }
        catch (ClassCastException e) { System.out.println("wrong wrapper"); }
        Object absent = null;
        try { System.out.println((double) absent); }
        catch (NullPointerException e) { System.out.println("null"); }
        """,
    )
    yield program(
        "boxed-increment",
        """
        Byte b = (byte) 127;
        System.out.println(b++);
        System.out.println(b);
        Long[] words = {4L};
        int index = 0;
        System.out.println(--words[index++]);
        System.out.println(index);
        Main m = new Main();
        System.out.println(m.field++);
        System.out.println(m.field += 2);
        Character c = (char) 65535;
        System.out.println((int) ++c);
        """,
        "Integer field = 41;",
    )
    yield program(
        "boxed-constants",
        """
        final int n = 120;
        Byte b = n + 7;
        Short s = (byte) 42;
        Character[] text = {65, 66, 67};
        System.out.println(b + s + suffix());
        for (Character c : text) System.out.print(c);
        """,
        "static Short suffix() { return -32768; }",
    )
    for name, declaration in [
        ("widen", "Long x = 1;"),
        ("unrepresentable", "Byte x = 128;"),
        ("nonconstant", "Byte f(int n) { return n; }"),
        ("null", "int x = (int) null;"),
        ("narrow", "byte x = (byte) Integer.valueOf(1);"),
        ("narrow-box", "Byte x = (Byte) 1;"),
        ("unrelated", 'int x = (int) (CharSequence) "abc";'),
        ("compound", "void f(Byte b) { b += 1; }"),
    ]:
        yield invalid(f"boxed-bad-{name}", "prob.found.req", declaration)
    # Distinct side effects expose evaluation order, duplicated operands and
    # false short-circuiting even when the expression's final value agrees.
    yield program(
        "order",
        """
        int x = 2;
        System.out.println(x++ + ++x * x--);
        System.out.println(x);
        int[] a = new int[3];
        int i = 0;
        a[i++] += i;
        System.out.println(a[0]);
        System.out.println(i);
        """,
    )
    yield program(
        "joins",
        """
        System.out.println(test(1, -1));
        System.out.println(test(-2, 3));
        System.out.println(test(0, 0));
        """,
        """
        static int test(int x, int y) {
            int result;
            if (x > 0 && y != 0) result = x / y;
            else if (x == 0) result = 8;
            else result = y;
            return result;
        }
        """,
    )
    yield program(
        "initializers",
        """
        Main a = new Main();
        Main b = new Main();
        System.out.println(a.value);
        System.out.println(b.value);
        """,
        """
        static int count = 4;
        static { count *= 2; }
        int value = count;
        { count++; }
        Main() { value += count; }
        """,
    )
    yield program(
        "constants",
        """
        System.out.println(LIMIT);
        System.out.println(TAG);
        """,
        """
        public static final int LIMIT = 3 * (1 << 7);
        public static final String TAG = "limit=" + LIMIT;
        """,
    )
    yield program(
        "constant-numeric",
        """
        final int n = LIMIT + 3;
        byte b = n - LIMIT;
        System.out.println(b);
        System.out.println((PREFIX + n) == "Atrue-2147483645");
        """,
        """
        static final int LIMIT = Integer.MAX_VALUE + 1;
        static final long HIGH = -1L >>> -1;
        static final int QUOTIENT = -2147483648 / -1;
        static final int REMAINDER = -2147483648 % -1;
        static final double WIDE = (1.5F * 3) - 1.25D;
        static final String DECIMAL = "" + WIDE + 1e-4 + 1e6 + 1e7 + -0.0F;
        static final String TINY = "" + Double.MIN_VALUE + Float.MIN_VALUE;
        static final char LETTER = true ? 65 : 'B';
        static final long PROMOTED = false ? 3L : 42;
        final int first = 7;
        final int second = first * 2;
        static final boolean OK = LIMIT < 0 && (0.0 / 0.0 != 0.0 / 0.0);
        static final String PREFIX = "" + (char)65 + OK;
        """,
    )
    yield Case(
        "constant-dependency",
        {
            "Main.java": """
            public class Main {
                public static final int ANSWER = Other.VALUE + 1;
                public static void main(String[] args) {
                    System.out.println(ANSWER);
                }
            }
            """,
            "Other.java": """
            class Other {
                static { System.out.println("initialized"); }
                static final int VALUE = Other.BASE + 1;
                static final int BASE = 40;
            }
            """,
        },
    )
    yield invalid(
        "constant-forward",
        "illegal.forward.ref",
        "static final int A = B; static final int B = 42;",
    )
    yield program(
        "intern",
        """
        String a = "Hello";
        String b = "Hel" + "lo";
        String c = "Hel";
        System.out.println(a == b);
        System.out.println(a == c + "lo");
        """,
    )
    yield program(
        "narrow",
        """
        byte b = 127;
        b++;
        char c = 65535;
        c++;
        System.out.println(b);
        System.out.println(c + 0);
        """,
    )
    yield program(
        "specific",
        "System.out.println(choose(null));",
        """
        static int choose(Object o) { return 1; }
        static int choose(String s) { return 2; }
        """,
    )
    yield Case(
        "dispatch",
        {
            "Main.java": """
            interface I { int value(); }
            class Parent { public int value() { return 4; } }
            public class Main extends Parent implements I {
                public int value() { return super.value() + 3; }
                public static void main(String[] args) {
                    I i = new Main();
                    Parent p = new Main();
                    System.out.println(i.value());
                    System.out.println(p.value());
                }
            }
            """
        },
    )
    yield invalid(
        "overflow", "int.number.too.large", "int f() { return 2147483648; }"
    )
    yield invalid(
        "underflow", "fp.number.too.small", "double f() { return 1.0e-999; }"
    )
    yield invalid(
        "bad-binary",
        "operator.cant.be.applied.1",
        "int f() { return 1 + true; }",
    )
    yield invalid("lossy", "prob.found.req", "byte f() { return 128; }")
    yield invalid(
        "branch-type", "prob.found.req", "void f() { if (1) return; }"
    )
    yield invalid(
        "indexed", "prob.found.req", "int f(int[] a) { return a[false]; }"
    )
    yield invalid(
        "outside-loop", "break.outside.switch.loop", "void f() { break; }"
    )
    yield invalid(
        "return-only", "already.defined", "int f() { return 1; } void f() {}"
    )
    yield invalid("wrong-arity", "cant.apply.symbol", "void f() { f(1); }")
    yield invalid(
        "bad-override",
        "method.does.not.override.superclass",
        "@Override void f() {}",
    )
    yield invalid(
        "missing-final",
        "var.might.not.have.been.initialized",
        "final int n; Bad() {}",
    )
    yield invalid(
        "conditional",
        "var.might.not.have.been.initialized",
        "int f(boolean b) { int n; if (b) n = 1; return n; }",
    )
    yield invalid(
        "final-param",
        "final.parameter.may.not.be.assigned",
        "void f(final int x) { x++; }",
    )
    yield invalid(
        "recursive-ctor", "recursive.ctor.invocation", "Bad() { this(); }"
    )
    yield Case(
        "private",
        {
            "Bad.java": "class A { private int n; }\nclass Bad { int f(A a) { return a.n; } }"
        },
        None,
        "report.access",
    )
    yield Case(
        "cyclic",
        {"Bad.java": "class Bad extends Other {}\nclass Other extends Bad {}"},
        None,
        "cyclic.inheritance",
    )
    yield Case(
        "missing-abstract",
        {"Bad.java": "interface I { int f(); }\nclass Bad implements I {}"},
        None,
        "does.not.override.abstract",
    )


def library(pattern):
    # Entire production source sets. Verify and compare their APIs without
    # initializing any library classes or running upstream tests or builds.
    if fnmatchcase("fnv", pattern):
        source = pinned(
            "https://raw.githubusercontent.com/jakedouglas/fnv-java/"
            "0b2cb5506d94e6dc3a7dc6ca311785dd3bc78143/src/main/java/com/bitlove/FNV.java",
            "4b0c411b1873abf7975ae4299704fb674da71141b00218fa99c53a30ece59bcc",
        )
        yield Case(
            "fnv", {"FNV.java": source.read_text(encoding="utf-8")}, None
        )
    for name, spec in LIBRARIES.items():
        if fnmatchcase(name, pattern):
            sources = spec.sources()
            dependencies = tuple(jar.fetch() for jar in spec.dependencies)
            modular = any(
                Path(file).name == "module-info.java" for file in sources
            )
            # Keep the installed jdk.compiler out of Inspect's parent loader.
            # Its replacement needs the same dependencies and access to the
            # base class of AnnotationProxyMaker's exception proxies.
            inspect_options = ()
            if name == "jdk-compiler":
                inspect_options = (
                    "--limit-modules",
                    "java.compiler,jdk.internal.opt,jdk.zipfs",
                    "--add-modules",
                    "jdk.internal.opt,jdk.zipfs",
                    "--add-exports",
                    "java.base/sun.reflect.annotation=ALL-UNNAMED",
                )
            yield Case(
                name,
                sources,
                None,
                classpath=() if modular else dependencies,
                module_path=dependencies if modular else (),
                inspect_options=inspect_options,
            )
