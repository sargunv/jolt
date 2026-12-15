"""Java 25 enum labels and poly switch results (JLS §§14.11 and 15.28)."""

from cases import Case, invalid, program


def switch_cases():
    # A dead arm still needs attribution, but Lower must not generate a
    # mapping whose static initializer would touch the discarded enum.
    yield Case(
        "switch-enum-initialization-order",
        {
            "Main.java": """enum Unused {
    A;
    static { System.out.println("unexpected"); }
}
enum First {
    A;
    static { System.out.println("first"); }
}
enum Second {
    B;
    static { System.out.println("second"); }
}
public class Main {
    static class Nested {
        static int f(First e) {
            return switch (e) { case A -> 1; };
        }
    }
    static int g(Second e) {
        if (false) return switch (Unused.A) { case A -> 2; };
        if (false && switch (Unused.A) { case A -> true; }) return 3;
        assert true : switch (Unused.A) { case A -> 4; };
        return true ? switch (e) { case B -> 5; } : switch (Unused.A) { case A -> 6; };
    }
    public static void main(String[] args) {
        try { g(null); } catch (NullPointerException expected) { }
        System.out.println(g(Second.B) + Nested.f(First.A));
    }
}
"""
        },
        "Main",
    )
    yield program(
        "switch-enum-sealed",
        """
        Item[] items = {Left.A, Left.B, Right.A, Right.B, null};
        for (Item i : items) System.out.println(label(i));
        """,
        """
        sealed interface Item permits Left, Right {}
        enum Left implements Item { A { public String toString() { return "B"; } }, B }
        enum Right implements Item { A, B }
        static int label(Item item) {
            return switch (item) {
                case null -> 0;
                case Left.A -> 1;
                case Left.B, Main.Right.A -> 2;
                case Right.B -> 3;
            };
        }
        """,
    )
    yield program(
        "switch-enum-patterns",
        """
        Object[] values = { E.A, E.B, E.C, "abc", 2, null };
        for (Object value : values) System.out.println(label(value, false));
        System.out.println(label(E.A, true));
        System.out.println(guards);
        System.out.println(selects);
        """,
        """
        enum E { A {}, B {}, C {} }
        static int guards, selects;
        static Object once(Object o) { selects++; return o; }
        static boolean guard(boolean b) { guards++; return b; }
        static String label(Object o, boolean yes) {
            return switch (once(o)) {
                case null -> "null";
                case E e when guard(yes) -> "guard";
                case E.A -> "first";
                case E.B, E.C -> "rest";
                case String s -> s;
                default -> "other";
            };
        }
        """,
    )
    yield program(
        "switch-enum-mixed",
        """
        for (E e : E.values()) System.out.println(choose(e, false));
        System.out.println(choose(E.C, true));
        """,
        """
        enum E { A, B, C }
        static int choose(E e, boolean flag) {
            return switch (e) {
                case A -> 1;
                case E x when flag -> 2;
                case E.B, C -> 3;
            };
        }
        """,
    )
    yield Case(
        "switch-enum-binary",
        {
            "Main.java": """
            import static java.time.DayOfWeek.MONDAY;
            import java.time.DayOfWeek;
            public class Main {
                public static void main(String[] args) {
                    DayOfWeek unused = null;
                    for (DayOfWeek day : DayOfWeek.values()) {
                        Object value = day;
                        switch (value) {
                            case MONDAY: System.out.print("M"); break;
                            case (DayOfWeek.TUESDAY): System.out.print("T"); break;
                            case unused.WEDNESDAY: System.out.print("W"); break;
                            case java.time.DayOfWeek.THURSDAY: System.out.print("t"); break;
                            default: System.out.print(".");
                        }
                    }
                }
            }
            """
        },
    )
    for name, selector, labels, code in [
        (
            "constant-pattern",
            "Object",
            "case E.A, Integer _ -> 1; default -> 0;",
            "invalid.case.label.combination",
        ),
        (
            "pattern-constant",
            "Object",
            "case Integer _, E.A -> 1; default -> 0;",
            "invalid.case.label.combination",
        ),
        (
            "duplicate",
            "Object",
            "case E.A -> 1; case Bad.E.A -> 2; default -> 0;",
            "duplicate.case.label",
        ),
        (
            "alias",
            "Object",
            "case E.ALIAS -> 1; default -> 0;",
            "pattern.or.enum.req",
        ),
        (
            "dominated",
            "Object",
            "case E e -> 1; case E.A -> 2; default -> 0;",
            "pattern.dominated",
        ),
        (
            "incompatible",
            "Item",
            "case Other.A -> 1; default -> 0;",
            "prob.found.req",
        ),
        ("missing", "Item", "case E.A, F.A -> 1;", "not.exhaustive"),
    ]:
        yield invalid(
            "switch-enum-bad-" + name,
            code,
            f"""
            sealed interface Item permits E, F {{}}
            enum E implements Item {{ A, B; static final E ALIAS = A; }}
            enum F implements Item {{ A }}
            enum Other {{ A }}
            int pick({selector} v) {{ return switch(v) {{ {labels} }}; }}
            """,
        )
    yield program(
        "switch-yield-unary",
        """
        System.out.println(pick(0));
        System.out.println(pick(1));
        """,
        """
        static int pick(int n) {
            int yield = 0;
            int value = switch (n) {
                case 0 -> { yield++; yield ++n; }
                default -> { yield --; yield switch (yield) { default -> { yield --n; } }; }
            };
            return 10 * value + yield;
        }
        """,
    )
    yield program(
        "switch-result-inference",
        """
        run(0);
        run(1);
        """,
        """
        static <T> void take(java.util.function.ToIntFunction<T> f, Class<T> c, T value) {
            System.out.println(f.applyAsInt(value));
        }
        static void run(int n) {
            take(switch (n) {
                case 0 -> { yield s -> s.length(); }
                default -> String::length;
            }, String.class, "abc");
        }
        """,
    )
    yield program(
        "switch-guarded-constants",
        """
        for (boolean allow : new boolean[]{false, true}) {
            for (Integer n : new Integer[]{0, 1, 2, 3, null}) System.out.println(number(n, allow));
            for (String s : new String[]{"Aa", "BB", "C"}) System.out.println(text(s, allow));
        }
        """,
        """
        static int number(Integer n, boolean allow) {
            return switch (n) {
                case null -> -1;
                case 0 -> 0;
                case Integer i when allow -> 10 + i;
                case 1, 2 -> 1;
                case Integer i -> 2;
            };
        }
        static String text(String s, boolean allow) {
            return switch (s) {
                case "Aa" -> "first";
                case String t when allow -> "guard";
                case "BB" -> "later";
                default -> "miss";
            };
        }
        """,
    )
    yield program(
        "switch-null-selector",
        """
        System.out.println(switch (null) { case null -> 1; case String s -> 2; });
        try { System.out.println(switch (null) { default -> 3; }); }
        catch (NullPointerException expected) { System.out.println("null"); }
        Object x = "text";
        switch (x) { case Integer i: case String s: case Object o: }
        """,
    )
    for name, code, body in [
        ("dominance", "pattern.dominated", "case Integer n -> 1; case 1 -> 2;"),
        (
            "duplicate",
            "duplicate.case.label",
            "case 1 -> 1; case Integer n when b -> 2; case 1 -> 3; default -> 4;",
        ),
    ]:
        yield invalid(
            "switch-guarded-bad-" + name,
            code,
            f"int f(Integer i, boolean b) {{ return switch (i) {{ {body} }}; }}",
        )
