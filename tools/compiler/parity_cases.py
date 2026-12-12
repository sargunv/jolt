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
