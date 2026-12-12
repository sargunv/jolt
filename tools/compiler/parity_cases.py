"""Small compile-only inputs for javac byte and diagnostic parity."""

from cases import Case


def parity():
    yield Case("empty", {"Empty.java": "class Empty {}\n"}, None)
    yield Case(
        "point",
        {
            "Point.java": """public final class Point {
    private final int x;
    private final int y;

    public Point(int x, int y) {
        this.x = x;
        this.y = y;
    }

    public int sum() {
        return x + y;
    }
}
"""
        },
        None,
    )
    yield Case(
        "fields",
        {
            "Fields.java": """class Fields {
    static final int LIMIT = 42;
    private long count;
    public String name;
}
"""
        },
        None,
    )
    yield Case(
        "constructors",
        {
            "Box.java": """class Box {
    int value;
    Box() { this(1); }
    Box(int value) { this.value = value; }
}
"""
        },
        None,
    )
    yield Case(
        "initializer-positions",
        {
            "Positions.java": """
class Positions {
    int n;
    {
        n = 42;
    }
    static int count;
    static {
        count = 5;
    }
    Runnable read() {
        return () -> {
            System.out.println(n);
        };
    }
}
class FieldsAndBlocks {
    int n = 1;
    {
        n++;
    }
    static int last = 3;
}
"""
        },
        None,
    )
    yield Case(
        "constant-references",
        {
            "p/Read.java": """package p;
import static p.Sub.IMPORTED;
class Read extends Sub {
    static final int FIRST = A.N + B.N;
    static final int SECOND = C.N;
    static int inherited() { return BASE; }
    static int qualified() { return Sub.BASE; }
    int direct() { return super.BASE; }
    int cast() { return ((Sub)null).BASE; }
    static int choice(int x) { return Off.NO ? A.N : x + B.N; }
    static boolean test(boolean b) { return On.YES && b; }
    static int branches() {
        assert On.YES : C.N;
        if (Off.NO) return B.N;
        if (On.YES) {
            if (Other.YES) return IMPORTED;
        }
        return A.N;
    }
}
class Base {
    static final int BASE = 97;
    static final int IMPORTED = 17;
}
class Sub extends Base {}
class A { static final int N = 1; }
class B { static final int N = 2; }
class C { static final int N = 3; }
class Off { static final boolean NO = false; }
class On { static final boolean YES = true; }
class Other { static final boolean YES = true; }
"""
        },
        None,
    )
    yield Case(
        "arithmetic",
        {
            "Arithmetic.java": """class Arithmetic {
    static int f(int x, int y) {
        return (x + 7) * y - (x >>> 2);
    }
}
"""
        },
        None,
    )
    yield Case(
        "numeric-coercions",
        {
            "Numbers.java": """class Numbers {
    static long bits() { return Double.doubleToLongBits((int) 0.0); }
    static double add(double x) { return x + (char) 0.0 + (float) -0.0; }
    static byte narrow(double x) { return (byte) (byte) x; }
    static short widen(byte x) { return x; }
    static double choice(boolean b, long x) { return b ? (short) 0 : (byte) x; }
    static double grouped(boolean b, long x) { return (b ? (short) 0 : (byte) x); }
    static long widenFirst(boolean b, long x, float f) {
        return Double.doubleToLongBits(b ? x : f);
    }
    static long roundFirst(boolean b, long x, float f) {
        return Double.doubleToLongBits((b ? x : f));
    }
    static long shift(long x) { return x >>> 1L; }
    static long scaled() { return 3L * (2L >>> 1L); }
    static final long UNSIGNED = 2L >>> 1L;
    static final long SIGNED = 2L >> 1L;
    static final long SHORT_COUNT = 2L >>> 1;
    static final int INT_BASE = 2 >>> 1L;
}
"""
        },
        None,
    )
    yield Case(
        "calls",
        {
            "p/Calls.java": """package p;
public class Calls {
    public static void main(String[] args) {
        System.out.println(Twice.of(21));
    }
}
""",
            "p/Twice.java": """package p;
class Twice {
    static int of(int x) { return x + x; }
}
""",
        },
        None,
    )
    yield Case(
        "control-flow",
        {
            "Flow.java": """class Flow {
    static int sum(int n) {
        if (n < 0) return -1;
        int result = 0;
        while (n > 0) {
            result += n;
            n--;
        }
        return result;
    }
}
"""
        },
        None,
    )
    for name, code, statements in (
        ("missing-symbol", "cant.resolve.location", "return missing;"),
        ("incompatible-types", "prob.found.req", "return true;"),
        (
            "duplicate-local",
            "already.defined",
            "int x = 1; int x = 2; return x;",
        ),
        ("missing-semicolon", "expected", "return 1"),
    ):
        yield Case(
            name,
            {"Bad.java": f"class Bad {{ int f() {{ {statements} }} }}\n"},
            None,
            code,
        )

    yield Case(
        "point-record", {"Point.java": "record Point(int x, int y) {}\n"}, None
    )
    yield Case(
        "updates",
        {
            "Updates.java": """class Updates {
  static int test(int i) {
    i++;
    --i;
    i += 127;
    i -= 128;
    i += 128;
    i += 32767;
    i -= 32768;
    i += 32768;
    i += -32769;
    i += -2147483648;
    i -= -2147483648;
    return (i += 9) + i++ + ++i + --i + i--;
  }
  public static void main(String[] args) {
    System.out.println(test(7));
  }
}
"""
        },
        None,
    )
    yield Case(
        "string-recipe",
        {
            "Recipe.java": r"""class Recipe {
    static String render(Object o, Integer n, long l, double d, String s) {
        return o + " @ " + n + (char) 65 + 42 + l + d + true + null + s;
    }
    static String escape(int i) { return "\1x" + i + "y\2" + i + "\uD800"; }
    static String append(String s) { s += " tail"; return s; }
    static String grouped(String s, int i, int j) {
        s += (i + j) + ("!" + j);
        return (s + i) + (j + s) + (i + j);
    }
}
"""
        },
        None,
    )
    # javac splits before the argument that would consume slot 200.
    yield Case(
        "string-split",
        {
            "Split.java": 'class Split { static String f(long x) { return ""'
            + " + x" * 201
            + "; } }\n"
        },
        None,
    )
    # Wide constants, modified UTF-8, repeated pool entries and shared
    # bootstrap recipes with both identical and different call site types.
    yield Case(
        "pool",
        {
            "PoolFixture.java": r"""public class PoolFixture {
    static void f() {
        System.out.println(12345678901234L);
        System.out.println(12345678901234L);
        System.out.println(12.125d);
        System.out.println(1.25f);
        System.out.println(90003);
        System.out.println("hello\0🌱");
        System.err.println("hello\0🌱");
    }
    static String concat(String s) { return "test" + s; }
    static String concatAgain(String s) { return "test" + s; }
    static String withInt(int x) { return "test" + x; }
    static String other(int x) { return "other" + x; }
    static Runnable r() { return PoolFixture::f; }
    static Runnable s() { return PoolFixture::f; }
}
"""
        },
        None,
    )
    # Generation visits a synthesized constructor first. Both synthesized
    # and compact constructors follow earlier source constructors on disk.
    yield Case(
        "record-constructor-order",
        {
            "Rows.java": """public record Rows(int x, long y) {
    int g() { return x; }
    Rows(int n) { this(n, n); }
    int h() { return x + 5; }
    public Rows
    {
        x += 5;
    }
}
""",
            "Tiles.java": """public record Tiles(int x, long y) {
    int g() { return x; }
    Tiles(int n) { this(n, n); }
}
""",
        },
        None,
    )

    # Gen checks the UTF-16 length even when neither string is loaded.
    # Each supplementary character contributes two code units.
    text = "\U0001d11e" * 32767
    yield Case(
        "local-string-limit",
        {
            "Limit.java": f"""class Limit {{
    void run() {{
        final String fits = "{text}";
        final String over = "{text}x";
    }}
}}
"""
        },
        None,
        "limit.string",
    )

    # The annotated constant consumes no slot, even when the nested
    # lambda uses it. The next local keeps its own annotation range.
    yield Case(
        "lambda-bindings",
        {
            "Bindings.java": """import java.lang.annotation.*;
import java.util.function.IntSupplier;

@Target(ElementType.TYPE_USE)
@Retention(RetentionPolicy.RUNTIME)
@interface Mark {}

class Bindings {
    static IntSupplier read(int input) {
        final @Mark int base = 40;
        final var prefix = "j";
        @Mark int offset = input + 1;
        return () -> {
            IntSupplier nested = () -> base + offset;
            return nested.getAsInt() + prefix.length();
        };
    }
    static IntSupplier read() {
        return () -> 0;
    }
    static IntSupplier other() {
        return () -> 1;
    }
}
"""
        },
        None,
    )

    # Lower uses direct ordinals for enums declared in the same top-level
    # class. Other enum types need a runtime map shared by the nest.
    yield Case(
        "enum-switch-direct",
        {
            "Direct.java": """class Direct {
    enum Size { SMALL, MEDIUM, LARGE }

    static int code(Size size) {
        switch (size) {
            case LARGE: return 3;
            case SMALL: return 1;
            default: return 2;
        }
    }
}
"""
        },
        None,
    )
    yield Case(
        "enum-declarations",
        {
            "E.java": """@Deprecated
enum E {
    FIRST(1),
    SECOND(2);
    final int value;
    static final int k = FIRST.value;
    int plus() { return value + 1; }
    E(final int x) {
        value = x;
    }
}
enum Empty {}
enum Clash { $VALUES, $VALUES$; private static void $values(int i) {} }
enum Body {
    A(1) { int get() { return 1; } }, B(2);
    Body(int... args) {}
    int get() { return 2; }
}
"""
        },
        None,
    )
    yield Case(
        "enum-switch-shared",
        {
            "app/Shared.java": """package app;
import java.lang.Thread.State;
import java.time.DayOfWeek;

public class Shared {
    static int day(DayOfWeek d) {
        switch (d) {
            case SUNDAY: return 1;
            case MONDAY: return 2;
            default: return 0;
        }
    }

    static class Member {
        static int day(DayOfWeek d) {
            switch (d) {
                case MONDAY: return 4;
                case FRIDAY: return 5;
                default: return 0;
            }
        }

        static int state(State s) {
            switch (s) {
                case BLOCKED: return 2;
                case RUNNABLE: return 1;
                default: return 0;
            }
        }
    }
}
"""
        },
        None,
    )
    for name, method in (
        ("empty", "static void run(DayOfWeek d) { switch (d) {} }"),
        (
            "default",
            "static int run(DayOfWeek d) { return switch (d) { default -> 1; }; }",
        ),
        (
            "nullable",
            """static int run(DayOfWeek d) {
        return switch (d) {
            case null -> -1;
            case THURSDAY -> 4;
            default -> 0;
        };
    }""",
        ),
        (
            "expression",
            """static int run(DayOfWeek d) {
        return switch (d) {
            case SATURDAY, SUNDAY -> 2;
            case FRIDAY -> 1;
            default -> 0;
        };
    }""",
        ),
    ):
        yield Case(
            "enum-switch-" + name,
            {
                "Schedule.java": f"""import java.time.DayOfWeek;
class Schedule {{
    {method}
}}
"""
            },
            None,
        )

    # The annotation, its enum argument and its class literal are the
    # only references to these member types in the annotated class.
    yield Case(
        "nested-annotation-descriptors",
        {
            "Tagged.java": """class Annotations {
    @interface Tag {
        Thread.State state();
        Class<?> type();
    }
}
@Annotations.Tag(state = Thread.State.NEW, type = java.util.Map.Entry.class)
class Tagged {}
"""
        },
        None,
    )

    yield Case(
        "inner-constructors",
        {
            "Outer.java": """class Outer {
    int value;
    class Member {
        String text() { return "member"; }
        Member(final int n, long l) {
            int x = n + 1;
            super();
            if (x > l) value = n;
        }
        Member() { this(1, 2); }
    }
    private class Private { int read() { return value; } }
    void run(Outer other, String s, long n) {
        other.new Member() {
            String text() { return s + n + value; }
        };
    }
}
"""
        },
        None,
    )

    yield Case(
        "local-constructors",
        {
            "Bindings.java": """class Bindings {
    static long run(String s, long n) {
        class Local {
            long f() {
                class Nested {
                    long read() { return s.length() + n; }
                }
                return new Nested().read();
            }
        }
        return new Local().f();
    }
}
"""
        },
        None,
    )


def extended():
    yield from parity()
    yield Case(
        "strictfp",
        {
            "Square.java": "class Square { strictfp double f(double x) { return x * x; } }\n"
        },
        None,
    )
    yield Case(
        "unchecked-notes",
        {
            "Raw.java": "class Raw { void f(java.util.List list) { list.add(1); } }\n"
        },
        None,
    )
    yield Case(
        "multiple-errors",
        {
            "Bad.java": """class Bad {
    int f() { return true; }
    int g() { return missing; }
}
"""
        },
        None,
        "prob.found.req",
    )
