"""Reference joins must survive JVM verification and preserve virtual dispatch."""

from itertools import product

from cases import Case, invalid, program

SHAPES = """
    static class Base { int value() { return 0; } }
    static class Left extends Base { int value() { return 1; } }
    static class Right extends Base { int value() { return 2; } }
"""


def cleanup_matrix():
    # Every ordered triple exercises normal exit, return, continue, throw
    # and break. Compare the effects of closing a resource while another
    # exception or a return value is pending.
    wrappers = (
        'try { %s } finally { log.append("f"); }',
        'try { %s } finally { log.append("g"); if (n == 1) return 42L; }',
        "try { %s } catch (IllegalStateException e) { log.append(e.getMessage()); }",
        "synchronized (log) { %s }",
        "try (Resource r$ = new Resource(n)) { %s }",
        "try { %s } finally { try { if (n == 1) throw new IllegalArgumentException(); } "
        'catch (IllegalArgumentException e) { log.append("i"); } }',
    )
    methods = [
        """
        static StringBuilder log = new StringBuilder();
        static class Resource implements AutoCloseable {
            final int n;
            Resource(int n) { this.n = n; log.append("open"); }
            public void close() {
                log.append("close");
                if (n == 2) throw new IllegalStateException("close");
            }
        }
    """
    ]
    calls = []
    for i, layers in enumerate(product(wrappers, repeat=3)):
        body = """
            log.append(n);
            if (n == 0) return n;
            if (n == 1) continue;
            if (n == 2) throw new IllegalStateException("x");
            if (n == 3) break;
        """
        for depth, layer in enumerate(layers):
            body = layer.replace("$", str(depth)) % body
        methods.append(f"""
            static long f{i}(int initial) {{
                for (int n = initial; n < 5; n++) {{ {body} }}
                return 11L;
            }}
        """)
        calls.append(f"""
            for (int n = 0; n < 5; n++) {{
                log.setLength(0);
                try {{ System.out.println(f{i}(n)); }}
                catch (RuntimeException ex) {{
                    System.out.println(ex.getMessage() + ex.getSuppressed().length);
                }}
                System.out.println(log);
            }}
        """)
    return program("flow-cleanup-matrix", "".join(calls), "".join(methods))


def projections():
    # The capture of Box<?> is bounded by Number. A local inferred from
    # List<CAP> needs a wildcard, so each read gets a fresh capture.
    box = """
        static class Box<T extends Number> {
            T value;
            java.util.List<T> values;
            java.util.List<java.util.List<T>> rows;
            T get() { return value; }
            java.util.List<T> all() { return values; }
        }
    """
    yield program(
        "projection-var-scalar",
        """
        Box<?> box = new Box<Integer>();
        var field = box.value;
        var result = box.get();
        field = 2.5;
        result = field;
        System.out.println(result.doubleValue());
        """,
        box,
    )
    yield program(
        "projection-var-list",
        """
        Box<Integer> source = new Box<Integer>();
        source.values = new java.util.ArrayList<Integer>();
        source.values.add(7);
        source.rows = java.util.List.of(source.values);
        Box<? super Integer> box = source;
        var values = box.all();
        Number first = values.get(0);
        System.out.println(first.intValue());
        for (var row : box.rows) {
            System.out.println(row.get(0).intValue());
            row.set(0, null);
        }
        System.out.println(values.get(0));
        """,
        box,
    )
    # Both bounds of the capture are Number, so even an invariant
    # List<Number> can be assigned directly from the field and method.
    yield program(
        "projection-var-equal-bounds",
        """
        Box<? super Number> box = new Box<Number>();
        box.values = new java.util.ArrayList<Number>();
        java.util.List<Number> field = box.values;
        java.util.List<Number> result = box.all();
        field.add(5);
        result.add(0.5);
        System.out.println(box.all());
        """,
        box,
    )
    yield program(
        "projection-var-recursive",
        """
        Ordered<? super Integer> box = new Ordered<Integer>();
        var value = box.number;
        value = 3.5;
        Comparable<?> c = value;
        System.out.println(c);
        """,
        "static class Ordered<T extends Number & Comparable<T>> { T number; }",
    )
    yield program(
        "projection-var-inner",
        """
        Outer<Integer> outer = new Outer<Integer>();
        Outer<Integer>.Inner source = outer.new Inner();
        source.field = 17;
        Outer<?>.Inner inner = source;
        var n = inner.field;
        System.out.println(n.intValue());
        """,
        "static class Outer<T extends Number> { class Inner { T field; } }",
    )
    for name, bound, code, body in (
        (
            "field",
            "?",
            "cant.apply.symbol",
            "var n = b.values; n.set(0, n.get(0));",
        ),
        (
            "method",
            "? super Integer",
            "cant.apply.symbols",
            "var n = b.all(); n.add(2);",
        ),
        (
            "loop",
            "?",
            "cant.apply.symbol",
            "for (var n : b.rows) n.set(0, n.get(0));",
        ),
        (
            "loop-write",
            "? super Integer",
            "cant.apply.symbols",
            "for (var n : b.rows) n.add(2);",
        ),
        (
            "equal-bounds-narrow",
            "? super Number",
            "prob.found.req",
            "java.util.List<Integer> n = b.all();",
        ),
        (
            "distinct-bounds",
            "? super Integer",
            "prob.found.req",
            "java.util.List<Number> n = b.values;",
        ),
    ):
        yield invalid(
            f"projection-var-{name}",
            code,
            box + f"void f(Box<{bound}> b) {{ {body} }}",
        )


def flow():
    yield cleanup_matrix()
    yield from projections()
    yield from protected_switches()
    yield from unnamed_variables()
    yield from definite_assignment()
    yield from reachability()
    yield program(
        "flow-super-concrete-ancestor",
        """
        Leaf leaf = new Leaf();
        System.out.println(leaf.name());
        System.out.println(leaf.parent().get());
        """,
        """
        interface Contract { String name(); }
        static class Base { public String name() { return "base"; } }
        static class Middle extends Base {}
        static abstract class Branch extends Middle implements Contract {}
        static class Leaf extends Branch {
            public String name() { return super.name() + "-leaf"; }
            java.util.function.Supplier<String> parent() { return super::name; }
        }
        """,
    )
    yield program(
        "flow-anonymous-pattern-shadow",
        """
        Object input = "match";
        String label = args.length == 0 ? "outer" : args[0];
        Runnable task = new Runnable() {
            public void run() {
                if (args.length == 0 && input instanceof String task) {
                    System.out.println(task);
                }
                if (!(input instanceof String label) || label.isEmpty()) {
                    System.out.println(label);
                } else {
                    System.out.println(label);
                }
                System.out.println(label);
            }
        };
        task.run();
        """,
    )
    yield program(
        "flow-anonymous-pattern-guard",
        """
        Object input = "matched";
        Runnable task = new Runnable() {
            public void run() {
                if (!(input instanceof String task) || task.isEmpty()) { return; }
                System.out.println(task.length());
            }
        };
        task.run();
        """,
    )
    yield invalid(
        "flow-anonymous-pattern-unmatched",
        "var.might.not.have.been.initialized",
        """
        void test(Object input) {
            Runnable task = new Runnable() {
                public void run() {
                    if (input instanceof String task) System.out.println(task);
                    else System.out.println(task);
                }
            };
        }
        """,
    )
    yield program(
        "flow-switch-target",
        """
        for (int n = 0; n < 3; n++) {
            System.out.println(pick(n).get());
            consume(switch (n) {
                case 0 -> Main::text;
                default -> () -> "argument";
            });
            Number number = switch (n) { case 0 -> 1; default -> 2.0; };
            System.out.println(number.getClass().getName());
            byte small = switch (n) { case 0 -> 1; default -> 2; };
            System.out.println(small);
        }
        """,
        """
        interface Source { String get(); }
        static String text() { return "zero"; }
        static void consume(Source s) { System.out.println(s.get()); }
        static Source pick(int n) {
            return switch (n) {
                case 0 -> Main::text;
                case 1 -> () -> "one " + n;
                default -> {
                    int k = n * n;
                    yield () -> "square " + k;
                }
            };
        }
        """,
    )
    yield invalid(
        "flow-switch-argument-conversion",
        "cant.apply.symbol",
        "void take(Byte n) {} void f(int i) { take(switch(i) { default -> 1; }); }",
    )
    yield invalid(
        "flow-switch-incompatible",
        "prob.found.req",
        'int f(int i) { return switch(i) { case 0 -> 5; default -> "bad"; }; }',
    )
    yield invalid(
        "flow-loop-write-location",
        "var.might.be.assigned.in.loop",
        """void f(boolean b) {
            final int n;
            while (b) {
                n = 1;
                continue;
            }
        }""",
    )
    yield invalid(
        "flow-static-final-location",
        "var.might.not.have.been.initialized",
        "static final int unassigned;",
    )
    yield from exception_flow()
    yield program(
        "flow-expression-chains",
        """
        Box box = new Box();
        box.next = box;
        System.out.println(box.step(1).next.items()[0].step(2).total);
        int n = 1;
        System.out.println(n++ * 3 + n++ - n++ + n++);
        System.out.println(n++ == 5 && n++ == 6 && n++ == 7 && n++ == 8);
        System.out.println(n++ != 9 || n++ != 10 || n++ == 11 || n++ > 0);
        System.out.println(n);
        String text = "prefix";
        System.out.println("pre" + "fix" == text);
        """,
        """
        static class Box {
            int total;
            Box next;
            Box step(int n) { total = 10 * total + n; return this; }
            Box[] items() { return new Box[]{this}; }
        }
        """,
    )
    yield program(
        "flow-blank-final",
        """
        final int once, stopped, branch;
        do { once = 1; } while (false);
        while (true) { stopped = 2; break; }
        if (args.length == 0) branch = 3; else branch = 4;
        System.out.println(once + stopped + branch);
        """,
    )
    for name, body in [
        ("switch", "switch (n) { case 0: x = 1; break; } x = 2;"),
        ("short", "if (n == 0 && (x = 1) > 0) {} x = 2;"),
        ("catch", "try { x = 1; } catch (Exception e) { x = 2; }"),
        ("finally", "try { x = 1; } finally { x = 2; }"),
        ("break", "while (n > 0) { x = 1; break; } x = 2;"),
    ]:
        yield invalid(
            "flow-blank-final-" + name,
            "var.might.already.be.assigned",
            "void f(int n) { final int x; " + body + " }",
        )
    yield invalid(
        "flow-blank-field",
        "var.might.already.be.assigned",
        "final int x; Bad(boolean test) { if (test) x = 1; x = 2; }",
    )
    yield invalid(
        "flow-blank-final-continue",
        "var.might.be.assigned.in.loop",
        "void f(int n) { final int x; for (;;) { if (n-- > 0) { x = 1; continue; } break; } }",
    )
    yield program(
        "flow-if-ladder",
        """
        System.out.println(pick("apple", 1));
        System.out.println(pick("pear", 2));
        System.out.println(pick(null, 3));
        System.out.println(guard("peach"));
        System.out.println(guard(4));
        """,
        """
        static int pick(Object v, int n) {
            int count;
            if (!(v instanceof String text)) return -1;
            else if (n == 1) count = 2;
            else if (n == 2) count = 3;
            else count = text.length();
            return count + text.length();
        }
        static String guard(Object v) {
            if (v instanceof String s) System.out.println(s);
            else if (v instanceof Integer i) return i.toString();
            else return "empty";
            return s;
        }
        """,
    )
    yield invalid(
        "flow-if-ladder-unassigned",
        "var.might.not.have.been.initialized",
        """
        int f(int n) {
            int value;
            if (n == 1) value = 2;
            else if (n == 2) {}
            else value = 3;
            return value;
        }
        """,
    )
    yield invalid(
        "flow-if-ladder-scope",
        "cant.resolve.location",
        """
        int f(Object v) {
            if (v == null) return 0;
            else if (!(v instanceof String s)) return 1;
            return s.length();
        }
        """,
    )
    yield program(
        "flow-branches",
        "System.out.println(pick(true)); System.out.println(pick(false));",
        SHAPES
        + """
        static int pick(boolean flag) {
            Base b;
            if (flag) b = new Left(); else b = new Right();
            return b.value();
        }
        """,
    )
    yield program(
        "flow-loop",
        """
        Base b = new Left();
        for (int i = 0; i < 3; i++) {
            System.out.println(b.value());
            b = new Right();
        }
        System.out.println(b.value());
        """,
        SHAPES,
    )
    yield program(
        "flow-conditional",
        """
        System.out.println(pick(true).value());
        System.out.println(pick(false).value());
        System.out.println((args.length == 0 ? new Left() : new Right()).value());
        """,
        SHAPES
        + """
        static Base pick(boolean flag) { return flag ? new Left() : new Right(); }
        """,
    )
    yield program(
        "flow-switch",
        """
        var b = switch (args.length) {
            case 0 -> new Left();
            case 1 -> new Right();
            default -> null;
        };
        System.out.println(b.value());
        """,
        SHAPES,
    )
    yield program(
        "flow-try",
        "System.out.println(pick(0)); System.out.println(pick(1));",
        SHAPES
        + """
        static int pick(int n) {
            Base b = new Left();
            try {
                b = new Right();
                System.out.println(4 / n);
            } catch (ArithmeticException e) {
                System.out.println(b.value());
                b = new Left();
            } finally { System.out.println(b.value()); }
            return b.value();
        }
        """,
    )
    yield program(
        "flow-parameters",
        "System.out.println(choose(new Left(), true)); System.out.println(choose(new Left(), false));",
        SHAPES
        + """
        static int choose(Base b, boolean flag) {
            if (flag) b = new Right();
            return b.value();
        }
        """,
    )
    yield program(
        "flow-array",
        """
        Base[] a;
        if (args.length == 0) a = new Left[]{new Left()};
        else a = new Right[]{new Right()};
        System.out.println(a[0].value());
        System.out.println((args.length == 0 ? a : new Right[0]).length);
        """,
        SHAPES,
    )
    yield program(
        "flow-library",
        """
        java.io.Reader r;
        if (args.length == 0) r = new java.io.StringReader("x");
        else r = new java.io.CharArrayReader(new char[]{'z'});
        try { System.out.println(r.read()); }
        catch (java.io.IOException e) { throw new IllegalStateException(e); }
        """,
    )
    yield invalid(
        "flow-unassigned",
        "var.might.not.have.been.initialized",
        'int f(boolean c) { String s; if (c) s = "a"; return s.length(); }',
    )
    yield program(
        "flow-fragment",
        """
        System.out.println(apply(100, args.length == 0 ? new Left() : new Right()));
        System.out.println(apply(200, args.length == 0 ? new Right() : new Left()));
        """,
        SHAPES
        + """
        static int apply(int base, Base b) { return base + b.value(); }
        """,
    )
    yield program(
        "flow-finally-return",
        "System.out.println(pick(true).value()); System.out.println(pick(false).value());",
        SHAPES
        + """
        static Base pick(boolean flag) {
            try {
                if (flag) return new Left();
                return new Right();
            } finally { System.out.println("cleanup"); }
        }
        """,
    )
    yield program(
        "flow-cleanup-nested-locals",
        """
        int outer;
        try { outer = 42; }
        finally {
            int inner;
            try { inner = 13; }
            finally { synchronized (args) { System.out.println(Thread.holdsLock(args)); } }
            System.out.println(inner);
        }
        System.out.println(outer);
        System.out.println(Thread.holdsLock(args));
        """,
    )
    yield program(
        "flow-cleanup-local-identity",
        """
        for (int i = 0; i < 3; i++) {
            try {
                System.out.println(result(i));
            } catch (IllegalStateException ex) {
                System.out.println(ex.getMessage());
            }
            System.out.println(current == first);
        }
        """,
        """
        static Class<?> first, current;
        static int result(int n) {
            try {
                if (n == 0) return 17;
                if (n == 1) throw new IllegalStateException("body");
            } finally {
                class Local {}
                Runnable save = () -> current = Local.class;
                save.run();
                if (first == null) first = current;
            }
            return 42;
        }
        """,
    )
    yield program(
        "flow-cleanup-handler-priority",
        """
        for (int i = 0; i < 3; i++) {
            try {
                System.out.println(result(i));
            } catch (IllegalArgumentException outer) {
                System.out.println("outer " + outer.getMessage());
            }
        }
        """,
        """
        static long result(int n) {
            try {
                if (n == 0) return 11L;
                if (n == 1) throw new IllegalArgumentException("body");
                return 22L;
            } catch (IllegalArgumentException caught) {
                System.out.println("body " + caught.getMessage());
                return 33L;
            } finally {
                try {
                    throw new IllegalArgumentException("nested");
                } catch (IllegalArgumentException inner) {
                    System.out.println("inner " + inner.getMessage());
                }
                if (n == 2) throw new IllegalArgumentException("cleanup");
            }
        }
        """,
    )
    yield program(
        "flow-cleanup-pending-locals",
        """
        String text;
        done: {
            try { text = "saved"; break done; }
            finally { try { System.out.println("cleanup"); } finally {} }
        }
        System.out.println(text);
        long value;
        int offset = switch (args.length) {
            default -> {
                try { value = 37L; yield 2; }
                finally { if (switch (args.length) { default -> true; }) System.out.println("yield"); }
            }
        };
        System.out.println(value + offset);
        """,
    )
    yield invalid(
        "flow-cleanup-unassigned",
        "var.might.not.have.been.initialized",
        """
        int f(boolean b) {
            int value;
            try { if (b) value = 3; }
            finally { synchronized (this) {} }
            return value;
        }
        """,
    )
    yield program(
        "flow-shared-interface",
        """
        var item = args.length == 0 ? new Left() : new Right();
        System.out.println(item.value());
        """,
        """
        interface Root { int value(); }
        interface Value extends Root {}
        static class Left implements Value { public int value() { return 12; } }
        static class Right implements Value { public int value() { return 34; } }
        """,
    )
    yield program(
        "flow-generic",
        """
        var list = args.length == 0
            ? new java.util.ArrayList<String>()
            : new java.util.LinkedList<String>();
        list.add("left");
        System.out.println(list.get(0).length());
        """,
    )
    yield program(
        "flow-null",
        """
        Base b = args.length == 0 ? null : new Left();
        if (b == null) b = new Right();
        System.out.println(b.value());
        """,
        SHAPES,
    )
    yield invalid(
        "flow-not-assignable",
        "prob.found.req",
        SHAPES
        + """
        int f(boolean c) {
            Left a;
            if (c) a = new Left(); else a = new Right();
            return a.value();
        }
        """,
    )
    yield program(
        "flow-short-circuit",
        """
        int[] values = {1, 2, 3, -1};
        int i = 0;
        int data;
        while (i < values.length && (data = values[i++]) != -1) {
            System.out.println(data);
        }
        int other;
        if (i < 0 || (other = i * 10) < 0) return;
        System.out.println(other);
        """,
    )
    yield program(
        "flow-pattern",
        """
        System.out.println(size("abc"));
        System.out.println(size(null));
        System.out.println(size(42));
        System.out.println(count);
        """,
        """
        static int count;
        static Object source(Object x) { count++; return x; }
        static int size(Object x) {
            if (source(x) instanceof String s && !s.isEmpty()) return s.length();
            return -1;
        }
        """,
    )
    yield program(
        "flow-negated-pattern",
        """
        System.out.println(clean(" hello "));
        System.out.println(clean(null));
        System.out.println(clean(""));
        """,
        """
        static String clean(Object value) {
            if (!(value instanceof String text) || text.isEmpty()) return "empty";
            return text.trim();
        }
        """,
    )
    yield program(
        "flow-pattern-combinations",
        """
        System.out.println(join("abc", "def"));
        System.out.println(join("abc", null));
        """,
        """
        static String join(Object x, Object y) {
            if (!(x instanceof String first && y instanceof String second)) return "no";
            return first + second;
        }
        """,
    )
    yield program(
        "flow-expression-pattern",
        """
        System.out.println(accept("abc"));
        System.out.println(accept(""));
        System.out.println(accept(null));
        """,
        """
        static boolean accept(Object x) {
            return x instanceof String s && !s.isEmpty();
        }
        """,
    )
    yield invalid(
        "flow-skipped-assignment",
        "var.might.not.have.been.initialized",
        "int f(boolean c) { int n; if (c || (n = 3) > 0) return n; return 0; }",
    )
    yield invalid(
        "flow-pattern-scope",
        "cant.resolve.location",
        "int f(Object o) { if (o instanceof String s) return 1; return s.length(); }",
    )
    yield invalid(
        "flow-duplicate-bindings",
        "match.binding.exists",
        "void f(Object x, Object y) { if (x instanceof String s || y instanceof String s) {} }",
    )
    yield program(
        "flow-array-pattern",
        """
        Object data = new int[]{3, 7};
        if (data instanceof int[] numbers) System.out.println(numbers[1]);
        if (!(data instanceof String text)) System.out.println("array");
        else System.out.println(text);
        """,
    )
    yield program(
        "flow-pattern-loop",
        """
        Object next = "first";
        while (next instanceof String value) {
            System.out.println(value);
            next = null;
        }
        while (!(next instanceof String last)) next = "second";
        System.out.println(last);
        """,
    )
    yield program(
        "flow-monitor",
        """
        Object lock = new Object();
        System.out.println(inside(lock));
        System.out.println(Thread.holdsLock(lock));
        synchronized (once(lock)) {
            System.out.println(Thread.holdsLock(lock));
            System.out.println(inside(lock));
            System.out.println(Thread.holdsLock(lock));
        }
        System.out.println(Thread.holdsLock(lock));
        System.out.println(calls);
        """,
        """
        static int calls;
        static Object once(Object lock) { calls++; return lock; }
        static boolean inside(Object lock) {
            synchronized (once(lock)) { return Thread.holdsLock(lock); }
        }
        """,
    )
    yield program(
        "flow-monitor-exception",
        """
        Object lock = new Object();
        try {
            synchronized (lock) { throw new IllegalStateException("bad"); }
        } catch (IllegalStateException ex) {
            System.out.println(ex.getMessage());
            System.out.println(Thread.holdsLock(lock));
        }
        Object missing = null;
        try { synchronized (missing) { System.out.println("unreachable"); } }
        catch (NullPointerException expected) { System.out.println("null lock"); }
        """,
    )
    yield program(
        "flow-monitor-jumps",
        """
        Object lock = new Object();
        for (int i = 0; i < 3; ++i) {
            System.out.println(Thread.holdsLock(lock));
            synchronized (lock) {
                try { if (i == 0) continue; break; }
                finally { System.out.println(Thread.holdsLock(lock)); }
            }
        }
        System.out.println(Thread.holdsLock(lock));
        """,
    )
    yield invalid(
        "flow-monitor-type",
        "type.found.req",
        "void fail() { synchronized (1) {} }",
    )
    yield program(
        "flow-pattern-conditional",
        """
        System.out.println(clean(" hello "));
        System.out.println(clean(null));
        System.out.println(clean(1));
        """,
        """
        static String clean(Object value) {
            String first = value instanceof String s ? s.trim() : "empty";
            return !(value instanceof String s) ? first : first + s.length();
        }
        """,
    )
    yield program(
        "flow-pattern-wildcard",
        """
        Object item = java.util.List.of("abc");
        if (!(item instanceof java.util.List<?> values)) return;
        System.out.println(values.size());
        System.out.println(values.get(0));
        """,
    )
    yield program(
        "flow-switch-string",
        r"""
        String[] keys = {"FB", "Ea", new String("Bb"), "Aa", "C#", "🚀", "\ud800", "miss"};
        for (String key : keys) System.out.println(pick(key));
        try { pick(null); } catch (NullPointerException e) { System.out.println("null"); }
        System.out.println(calls);
        """,
        r"""
        static int calls;
        static String once(String key) { calls++; return key; }
        static int pick(String key) {
            return switch (once(key)) {
                case "FB" -> 1;
                case "Ea" -> 2;
                case "B" + "b", "🚀" -> 3;
                case "Aa" -> 4;
                case "\ud800" -> 5;
                default -> -1;
            };
        }
        """,
    )
    yield program(
        "flow-switch-enum",
        """
        for (Level level : Level.values()) {
            System.out.println(pick(level));
            System.out.println(count(level));
        }
        try { pick(null); } catch (NullPointerException e) { System.out.println("null"); }
        """,
        """
        enum Level {
            OFF, INFO, WARN, ERROR;
            public String toString() { return "level"; }
        }
        static int pick(Level level) {
            return switch (level) {
                case OFF -> 0;
                case Level.INFO, WARN -> 1;
                case ERROR -> 2;
            };
        }
        static int count(Level level) {
            int result = 0;
            switch (level) {
                case ERROR:
                    result++;
                case WARN:
                    result++;
                    break;
                default:
                    result = -1;
            }
            return result;
        }
        """,
    )
    yield program(
        "flow-switch-binary-enum",
        """
        for (java.time.DayOfWeek day : java.time.DayOfWeek.values()) {
            System.out.println(switch (day) {
                case SATURDAY, SUNDAY -> 0;
                default -> 1;
            });
        }
        """,
    )
    yield program(
        "flow-switch-null",
        """
        String[] keys = {"left", "right", null};
        for (String key : keys) {
            String label = switch (key) {
                case "left" -> key;
                case null, default -> "other";
            };
            System.out.println(label);
        }
        Integer[] keys2 = {1, 2, null};
        for (Integer key : keys2) {
            System.out.println(switch (key) {
                case null -> 0;
                case 1 -> 1;
                default -> 9;
            });
        }
        """,
    )
    yield invalid(
        "flow-switch-enum-duplicate",
        "duplicate.case.label",
        "enum E { A, B } int f(E e) { return switch(e) { case A, E.A -> 1; default -> 0; }; }",
    )
    yield invalid(
        "flow-switch-string-duplicate",
        "duplicate.case.label",
        'int f(String s) { return switch(s) { case "a" + "b", "ab" -> 1; default -> 0; }; }',
    )
    yield invalid(
        "flow-switch-enum-missing",
        "not.exhaustive",
        "enum E { A, B } int f(E e) { return switch(e) { case A -> 1; }; }",
    )
    yield program(
        "flow-array-matrix",
        """
        int n = 1;
        int[][] matrix = new int[n++][n++];
        matrix[0][1] = 7;
        System.out.println(n + ":" + matrix.length + ":" + matrix[0].length);
        System.out.println(matrix[0][0] + matrix[0][1]);
        long[][][] cube = new long[2][args.length == 0 ? 3 : 5][4];
        cube[1][2][3] = 12345678900L;
        System.out.println(cube[0][2][3] + cube[1][2][3]);
        String[][] words = new String[2][1];
        words[1][0] = "hello";
        System.out.println(words[0][0] == null);
        System.out.println(words[1][0].length());
        """,
    )
    yield program(
        "flow-array-partial",
        """
        int[][][] rows = new int[2][3][];
        System.out.println(rows.length + ":" + rows[0].length);
        System.out.println(rows[1][1] == null);
        rows[1][1] = new int[]{4, 5};
        System.out.println(rows[1][1][0]);
        String[][][] names = new String[1][][];
        System.out.println((new String[1][][])[0] == null);
        names[0] = new String[][]{{"A"}, {}, {"B", "C"}};
        System.out.println(names[0][1].length + names[0][2][1]);
        System.out.println(new int[][]{{6}}[0][0]);
        java.util.List<?>[][] items = new java.util.List<?>[2][1];
        System.out.println(items.length);
        """,
    )
    yield program(
        "flow-array-order",
        """
        try { int[][] a = new int[size(-1)][size(2)]; }
        catch (NegativeArraySizeException e) { System.out.println("negative"); }
        try { int[][] b = new int[size(0)][size(-1)]; }
        catch (NegativeArraySizeException e) { System.out.println("negative"); }
        try { int[][][] c = new int[size(-1)][fail()][size(5)]; }
        catch (IllegalArgumentException e) { System.out.println("failed"); }
        Integer empty = null;
        try { int[][] d = new int[empty][size(6)]; }
        catch (NullPointerException e) { System.out.println("unboxing"); }
        """,
        """
        static int size(int n) { System.out.println(n); return n; }
        static int fail() { throw new IllegalArgumentException(); }
        """,
    )
    yield program(
        "flow-array-sizes",
        """
        byte b = 2;
        char c = 3;
        short s = 1;
        Integer n = 5;
        double[][][][] values = new double[b][c][s][n];
        System.out.println(values[1][2][0].length);
        byte[][] empty = new byte[2][0];
        System.out.println(empty[1].length);
        """,
    )
    yield program(
        "flow-array-maximum-rank",
        "Object all = new int" + "[0]" * 255 + ";\n"
        "Object partial = new int[0][1]" + "[]" * 253 + ";\n"
        "System.out.println(all.getClass() == partial.getClass());",
    )
    array = "int" + "[]" * 255
    yield program(
        "flow-array-maximum-rank-call",
        "System.out.println(size(create()));",
        f"static {array} create() {{ return new int[2]{'[]' * 254}; }}\n"
        f"static int size({array} x) {{ return x.length; }}",
    )
    for name, code, expr in [
        ("long", "prob.found.req", "new int[1][2L]"),
        ("boolean", "prob.found.req", "new int[false][1]"),
        ("null", "prob.found.req", "new String[1][null]"),
        ("unsized", "expected", "new int[1][][2]"),
        ("missing", "array.dimension.missing", "new int[][]"),
        (
            "generic",
            "generic.array.creation",
            "new java.util.List<String>[1][2]",
        ),
        (
            "generic-literal",
            "generic.array.creation",
            "new java.util.List<String>[][]{}",
        ),
        ("variable", "generic.array.creation", "new T[1][2]"),
        ("rank", "limit.dimensions", "new int" + "[0]" * 256),
        ("partial-rank", "limit.dimensions", "new int[0]" + "[]" * 255),
        (
            "initializer",
            "illegal.array.creation.both.dimension.and.initialization",
            "new int[1][2]{{1, 2}}",
        ),
    ]:
        yield invalid(
            "flow-array-invalid-" + name,
            code,
            "<T> Object make() { return " + expr + "; }",
        )
    yield program(
        "flow-type-switch-guards",
        """
        Object[] values = {null, "", "text", 2, -1, new Object()};
        for (Object value : values) System.out.println(label(value));
        System.out.println(selects + ":" + guards);
        """,
        """
        static int selects, guards;
        static Object once(Object value) { selects++; return value; }
        static boolean empty(String s) { guards++; return s.isEmpty(); }
        static String label(Object value) {
            return switch (once(value)) {
                case null -> "none";
                case String s when empty(s) -> "empty";
                case String s -> "length " + s.length();
                case Integer n when n > 0 -> "positive";
                case Number n -> "number " + n.intValue();
                default -> "other";
            };
        }
        """,
    )
    yield program(
        "flow-type-switch-guard-anonymous",
        """
        System.out.println(check(2, 5));
        System.out.println(check(-3, 7));
        System.out.println(check("other", 8));
        """,
        """
        interface Test { boolean test(); }
        static int check(Object o, int n) {
            n++;
            switch (o) {
                case Integer i when new Test() {
                    int n = 1;
                    public boolean test() {
                        final int bound;
                        bound = n;
                        return i > bound;
                    }
                }.test() -> { return n; }
                default -> { return 0; }
            }
        }
        """,
    )
    yield program(
        "flow-type-switch-guard-scopes",
        """
        System.out.println(check(1, true));
        System.out.println(check(2, true));
        System.out.println(check("x", true));
        System.out.println(check(1, false));
        """,
        """
        static int check(Object o, boolean enabled) {
            int limit;
            if (enabled) {
                limit = 1;
                int[] counts = {0};
                switch (o) {
                    case Number n when n instanceof Integer i && switch (i) {
                        case 1 -> true;
                        default -> false;
                    } && (i = limit) == ++counts[0]: return i;
                    default: return counts[0];
                }
            } else {
                limit = 4;
            }
            return limit;
        }
        """,
    )
    yield invalid(
        "flow-type-switch-guard-later-write",
        "cant.ref.non.effectively.final.var",
        """void check(Object o, int limit) {
            switch (o) {
                case Integer i when i == limit -> {}
                default -> {}
            }
            limit = 0;
        }""",
    )
    yield invalid(
        "flow-type-switch-guard-loop",
        "cant.ref.non.effectively.final.var",
        """void check(Object o) {
            int n;
            while (o != null) {
                n = 1;
                switch (o) {
                    case Integer i when i == n -> {}
                    default -> {}
                }
            }
        }""",
    )
    yield invalid(
        "flow-type-switch-guard-field",
        "cannot.assign.not.declared.guard",
        """int n;
        void check(Object o, Bad other) {
            switch (o) {
                case Integer i when other.n++ > i -> {}
                default -> {}
            }
        }""",
    )
    yield program(
        "flow-type-switch-guard-binding",
        """
        System.out.println(test("a", "abc"));
        System.out.println(test("abcd", "ab"));
        System.out.println(test("x", null));
        """,
        """
        static int test(Object a, Object b) {
            return switch (a) {
                case String s when b instanceof String t && t.length() > s.length() -> t.length();
                case String s -> s.length();
                default -> 0;
            };
        }
        """,
    )
    yield program(
        "flow-type-switch-null",
        """
        System.out.println(pick(2));
        System.out.println(pick(null));
        try { other(null); } catch (NullPointerException ex) { System.out.println("null"); }
        """,
        """
        static int pick(Object value) {
            return switch (value) {
                case Object o -> o.toString().length();
                case null -> -1;
            };
        }
        static int other(Object value) {
            return switch (value) {
                case String s -> s.length();
                default -> 0;
            };
        }
        """,
    )
    yield program(
        "flow-type-switch-array",
        """
        Object[] inputs = {new int[2], new String[]{"hello"}, java.util.List.of(1, 2, 3), null, 0};
        for (Object input : inputs) {
            int result;
            switch (input) {
                case int[] a -> result = a.length;
                case Object[] a -> result = a[0].toString().length();
                case java.util.List<?> a -> result = a.size();
                case null, default -> result = -1;
            }
            System.out.println(result);
        }
        """,
    )
    yield program(
        "flow-type-switch-colon",
        """
        Object[] inputs = {"ab", 5, 2L};
        for (Object value : inputs) {
            switch (value) {
                case String s:
                    System.out.println(s.length());
                    break;
                case Integer s:
                    System.out.println(s.intValue());
                default:
                    System.out.println("tail");
            }
        }
        """,
    )
    yield program(
        "flow-type-switch-unnamed",
        """
        Object[] inputs = {"hello", 4, 5L, null};
        for (Object value : inputs) {
            System.out.println(switch (value) {
                case String _, Integer _ when args.length == 0 -> 3;
                case null -> 0;
                case Object _ -> 4;
            });
        }
        """,
    )
    yield program(
        "flow-type-switch-sealed",
        """
        Shape[] shapes = {new Circle(0), new Circle(3), new Square(4)};
        for (Shape shape : shapes) System.out.println(area(shape));
        """,
        """
        sealed interface Shape permits Circle, Square {}
        record Circle(int radius) implements Shape {}
        record Square(int side) implements Shape {}
        static int area(Shape shape) {
            return switch (shape) {
                case Circle c when c.radius() == 0 -> -1;
                case Circle c -> c.radius() * c.radius() * 3;
                case Square s -> s.side() * s.side();
            };
        }
        """,
    )
    yield program(
        "flow-type-switch-abstract",
        """
        System.out.println(which(new Point()));
        System.out.println(which(new Line()));
        System.out.println(which(new Dot()));
        """,
        """
        abstract sealed static class Shape permits Point, Edge {}
        final static class Point extends Shape {}
        abstract sealed static class Edge extends Shape permits Line, Dot {}
        final static class Line extends Edge {}
        final static class Dot extends Edge {}
        static int which(Shape value) {
            return switch (value) {
                case Point p -> 1;
                case Dot d -> 2;
                case Line l -> 3;
            };
        }
        """,
    )
    yield Case(
        "flow-type-switch-binary",
        {
            "library/Main.java": """
                package library;
                public class Main {
                    public static void main(String[] args) {
                        Gate gate = new Allowed();
                        System.out.println(switch (gate) {
                            case Allowed a -> "open";
                        });
                    }
                }
            """
        },
        "library.Main",
        dependency="jar",
    )
    yield program(
        "flow-type-switch-guard-exception",
        """
        Object input = "first";
        try {
            System.out.println(switch (input) {
                case String s when fail(s) -> "accepted";
                case String s -> "fallback";
                default -> "other";
            });
        } catch (IllegalStateException e) { System.out.println(e.getMessage()); }
        """,
        """
        static boolean fail(String value) { throw new IllegalStateException(value); }
        """,
    )
    yield program(
        "flow-type-switch-string",
        """
        String[] items = {"first", "second", "third", null};
        for (String s : items) {
            System.out.println(switch (s) {
                case "first" -> 1;
                case String value when value.startsWith("s") -> 2;
                case String value -> value.length();
                case null -> 0;
            });
        }
        """,
    )
    for name, code, labels in [
        ("missing", "not.exhaustive", "case String s -> 1;"),
        ("guarded-total", "not.exhaustive", "case Object v when enabled -> 1;"),
        (
            "dominance",
            "pattern.dominated",
            "case CharSequence a -> 1; case String b -> 2; default -> 3;",
        ),
        (
            "guard-true",
            "pattern.dominated",
            "case String a when true -> 1; case String s -> 2; default -> 0;",
        ),
        (
            "guard-false",
            "guard.has.constant.expression.false",
            "case String s when 1 == 2 -> 1; default -> 0;",
        ),
        (
            "guard-type",
            "prob.found.req",
            "case String s when 3 -> 1; default -> 0;",
        ),
        (
            "guard-write",
            "cannot.assign.not.declared.guard",
            "case String s when (enabled = true) -> 1; default -> 0;",
        ),
        (
            "guard-mutable",
            "cant.ref.non.effectively.final.var",
            'case String s when s.isEmpty() -> {s = "no"; yield 3;} default -> 0;',
        ),
        (
            "unconditional",
            "unconditional.pattern.and.default",
            "case Object v -> 1; default -> 2;",
        ),
        (
            "default-first",
            "pattern.dominated",
            "default -> 1; case Integer i -> 2;",
        ),
        (
            "shared",
            "flows.through.from.pattern",
            "case String s, Integer i -> 1; default -> 3;",
        ),
        (
            "fallthrough",
            "flows.through.to.pattern",
            "case String s: System.out.println(s); case Integer n: yield n; default: yield 0;",
        ),
        (
            "binding-scope",
            "cant.resolve.location",
            "case String s -> 1; default -> s.length();",
        ),
        (
            "array",
            "pattern.dominated",
            "case Object[] a -> 1; case String[] b -> 2; default -> 3;",
        ),
    ]:
        yield invalid(
            "flow-type-switch-error-" + name,
            code,
            "int f(Object v0, boolean enabled) { return switch(v0) {"
            + labels
            + "}; }",
        )
    yield invalid(
        "flow-type-switch-missing-subtype",
        "not.exhaustive",
        "sealed interface S permits A, B {} record A() implements S {} record B() implements S {} int f(S s) { return switch(s) { case A a -> 1; }; }",
    )


def reachability():
    yield invalid(
        "flow-alive-recovery",
        "unreachable.stmt",
        """int f() {
            return 1;
            ; ;
            final int x = 2, y = 3;
            return x + y;
            final class Local {}
        }
        Bad() { throw new Error(); super(); }
        void loop() { for (; false;) System.out.println(1); }""",
    )
    yield invalid(
        "flow-alive-joins",
        "unreachable.stmt",
        """int f(boolean b) {
            if (b) {
                do { return 1; int x = 0; } while (false);
            } else {
                try { synchronized (this) { return 2; int y = 1; } }
                finally { System.out.println(b); }
            }
        }
        int g(int n) {
            return switch (n) { default -> { yield n; int z = 2; } };
        }
        int h(int n) {
            switch (n) { default: return n; int z = 2; }
            return 3;
        }
        int i(int n) {
            switch (n) { default -> { return n; int z = 2; } }
        }""",
    )
    yield invalid(
        "flow-alive-attr-first",
        "cant.resolve.location",
        """void f() { return; unknown++; }
        void g() { while (false) missing = 1; }""",
    )
    yield invalid(
        "flow-alive-attr-limit",
        "cant.resolve.location",
        "void f() { return; " + ";" * 101 + " unknown++; }",
    )
    yield invalid(
        "flow-alive-resource-uses",
        "try.with.resources.expr.effectively.final.var",
        """AutoCloseable r, s;
        void f(AutoCloseable t) throws Exception {
            try (r; this.s; t) {}
            class Local { void run() throws Exception { try (t) {} } }
            t = null;
        }""",
    )


def exception_flow():
    yield program(
        "flow-exception-finally",
        """
        System.out.println(replace(false));
        System.out.println(replace(true));
        try { escape(); } catch (B expected) { System.out.println("B"); }
        try { propagate(); } catch (A expected) { System.out.println("A"); }
        """,
        """
        static class A extends Exception {}
        static class B extends Exception {}
        static int replace(boolean first) {
            try {
                if (first) throw new A();
                return 1;
            } catch (A e) { throw new B(); }
            finally { return 2; }
        }
        static void escape() throws B {
            try { throw new A(); }
            finally { throw new B(); }
        }
        static void propagate() throws A {
            try { throw new A(); }
            finally { System.out.println("cleanup"); }
        }
        """,
    )
    yield program(
        "flow-exception-precise",
        """
        for (int i = 0; i < 3; i++) {
            try { relay(i); }
            catch (A a) { System.out.println("A"); }
            catch (B b) { System.out.println("B"); }
        }
        try { unchecked(); }
        catch (IllegalStateException e) { System.out.println("unchecked"); }
        """,
        """
        static class A extends Exception {}
        static class B extends Exception {}
        static class C extends Exception {}
        static void relay(int n) throws A, B {
            try {
                try {
                    if (n == 0) throw new A();
                    if (n == 1) throw new B();
                    throw new C();
                } catch (C ignored) { System.out.println("C"); }
                catch (Exception e) { throw e; }
            } catch (A | B e) { throw e; }
        }
        static void unchecked() {
            try { throw new IllegalStateException(); }
            catch (Throwable t) { throw t; }
        }
        """,
    )
    yield program(
        "flow-exception-narrow",
        """
        try { narrow(); } catch (B expected) { System.out.println("B"); }
        """,
        """
        static class A extends Exception {}
        static class B extends A {}
        static void broad() throws A { throw new B(); }
        static void narrow() throws B {
            try { broad(); } catch (B b) { throw b; } catch (A a) {}
        }
        """,
    )
    for name, code, members in [
        (
            "discarded",
            "except.never.thrown.in.try",
            """
            void f() {
                try {
                    try { throw new A(); } finally { return; }
                } catch (A e) {}
            }
            """,
        ),
        (
            "discarded-catch",
            "except.never.thrown.in.try",
            """
            void f() {
                try {
                    try { throw new A(); }
                    catch (A e) { throw new B(); }
                    finally { return; }
                } catch (B e) {}
            }
            """,
        ),
        (
            "precise-sibling",
            "except.never.thrown.in.try",
            """
            void f() throws Exception {
                try { throw new A(); }
                catch (Exception e) {
                    try { throw e; } catch (B unrelated) {}
                }
            }
            """,
        ),
        (
            "reassigned",
            "unreported.exception.need.to.catch.or.throw",
            """
            void f(boolean b) throws A {
                try { throw new A(); }
                catch (Exception e) {
                    if (b) throw e;
                    e = new B();
                }
            }
            """,
        ),
        (
            "conditional-finally",
            "unreported.exception.need.to.catch.or.throw",
            """
            void f(boolean b) {
                try { throw new A(); }
                finally { if (b) return; }
            }
            """,
        ),
        (
            "inside-finally",
            "unreported.exception.need.to.catch.or.throw",
            """
            void f() {
                try { throw new A(); }
                finally { throw new B(); }
            }
            """,
        ),
        (
            "partial",
            "unreported.exception.need.to.catch.or.throw",
            """
            void broad() throws Exception {}
            void f() throws A {
                try { broad(); }
                catch (A a) {}
                catch (Exception e) { throw e; }
            }
            """,
        ),
    ]:
        yield invalid(
            "flow-exception-" + name,
            code,
            "static class A extends Exception {} static class B extends Exception {}"
            + members,
        )
    yield invalid(
        "flow-exception-finally-break",
        "unreachable.stmt",
        "void f() { done: try { break done; } finally { return; } f(); }",
    )
    yield program(
        "flow-exception-finally-jump",
        """
        final int x;
        done: try {
            try { break done; }
            finally { x = 42; }
        } finally { System.out.println("outer"); }
        System.out.println(x);
        int i = 0;
        while (true) {
            try { if (i == 2) break; continue; }
            finally { i++; }
        }
        System.out.println(i);
        """,
    )
    yield program(
        "flow-exception-inherited",
        """
        Both<A> f = new Provider();
        try { f.get(); } catch (A e) { System.out.println("A"); }
        try { close(new Resource<B>(new B())); }
        catch (B e) { System.out.println("B"); }
        """,
        """
        static class A extends Exception {}
        static class B extends Exception {}
        interface Wide { int get() throws Throwable; }
        interface Narrow<X extends Throwable> { int get() throws X; }
        interface Both<T extends Throwable> extends Wide, Narrow<T> {}
        static class Provider implements Both<A> {
            public int get() throws A { throw new A(); }
        }
        static class Resource<E extends Exception> implements AutoCloseable {
            E e;
            Resource(E e) { this.e = e; }
            public void close() throws E { throw e; }
        }
        static <E extends Exception> void close(Resource<E> r) throws E {
            try (r) { System.out.println("closing"); }
        }
        """,
    )
    yield invalid(
        "flow-exception-inherited-variable",
        "unreported.exception.need.to.catch.or.throw",
        """
        interface Wide { Integer get() throws Throwable; }
        interface Narrow<E extends Throwable> { Object get() throws E; }
        interface Both<E extends Throwable> extends Wide, Narrow<E> {}
        <E extends Throwable> void f() {
            Both<E> callback = () -> { throw new Throwable(); };
        }
        """,
    )
    yield invalid(
        "flow-exception-type-variable",
        "unreported.exception.need.to.catch.or.throw",
        "<E extends Exception> void f() throws E { throw new Exception(); }",
    )
    yield program(
        "flow-exception-infer",
        """
        run(() -> run(() -> System.out.println("nested")));
        run(Main::empty);
        try { run(Main::checked); }
        catch (A a) { System.out.println("reference"); }
        try {
            run(() -> {
                try { checked(); }
                catch (Throwable t) { throw t; }
            });
        } catch (A a) { System.out.println("precise"); }
        try { both(Main::mixed); }
        catch (A a) { System.out.println("A"); }
        catch (B b) { System.out.println("B"); }
        """,
        """
        static class A extends Exception {}
        static class B extends Exception {}
        interface Task<E extends Throwable> { void get() throws E; }
        interface Pair<E extends Exception> { void get() throws E, B; }
        static <E extends Throwable> void run(Task<E> t) throws E { t.get(); }
        static <E extends Exception> void both(Pair<E> p) throws E, B { p.get(); }
        static <E extends Throwable> void empty() throws E { System.out.println("empty"); }
        static void checked() throws A { throw new A(); }
        static void mixed() throws A, B { throw new B(); }
        """,
    )
    for name, bound, action in [
        ("bound", "java.io.IOException", "() -> {}"),
        ("caught", "Exception", "() -> { throw new java.io.IOException(); }"),
        ("ref", "Exception", "Bad::checked"),
    ]:
        yield invalid(
            "flow-exception-infer-" + name,
            "unreported.exception.need.to.catch.or.throw",
            """
            interface Task<E extends Exception> { void get() throws E; }
            static void checked() throws java.io.IOException {}
            """
            + f"static <E extends {bound}> void run(Task<E> t) throws E {{ t.get(); }}"
            + f"void f() {{ run({action}); }}",
        )
    yield program(
        "flow-exception-correlated",
        "both(() -> {}, e -> System.out.println(e.getMessage()));",
        """
        interface Task<T extends Exception> { void run() throws T; }
        interface Handler<T> { void accept(T t); }
        static <E extends Exception> void both(Task<E> task, Handler<E> handler) {
            try { task.run(); } catch (Exception e) { throw new RuntimeException(e); }
        }
        """,
    )
    yield program(
        "flow-exception-resource-bound",
        """
        try {
            use(first);
            try (first; holder().other) { System.out.println("fields"); }
        } catch (Exception e) { throw new AssertionError(e); }
        """,
        """
        interface Named { String name(); }
        static class Handle implements Named, AutoCloseable {
            String id;
            Handle(String id) { this.id = id; }
            public String name() { return id; }
            public void close() { System.out.println(id); }
        }
        static final Handle first = new Handle("first");
        final Handle other = new Handle("other");
        static Main holder() { System.out.println("evaluate"); return new Main(); }
        static <T extends Named & AutoCloseable> void use(T resource) throws Exception {
            try (resource) { System.out.println("intersection"); }
        }
        """,
    )
    yield invalid(
        "flow-exception-resource-field",
        "try.with.resources.expr.effectively.final.var",
        "AutoCloseable resource; void f() throws Exception { try (resource) {} }",
    )
    yield program(
        "flow-exception-unchecked-rethrow",
        """
        for (int i = 0; i < 3; i++) {
            try { relay(i); }
            catch (RuntimeException e) { System.out.println(e.getMessage()); }
            catch (AssertionError e) { System.out.println(e.getMessage()); }
        }
        """,
        """
        static void task(int i) throws Throwable {
            if (i == 0) throw new IllegalStateException("unchecked");
            if (i == 1) throw new AssertionError("error");
            throw new Exception("checked");
        }
        static void relay(int i) {
            try { task(i); }
            catch (RuntimeException | Error e) { throw e; }
            catch (Throwable e) { throw new RuntimeException("wrapped " + e.getMessage()); }
        }
        """,
    )
    yield program(
        "flow-exception-abstract-inherited",
        "new Concrete().call();",
        """
        static class A extends Exception {}
        static class B extends Exception {}
        static class C extends Exception {}
        abstract static class Base { public abstract void run() throws A, B; }
        interface Task { void run() throws B, C; }
        abstract static class Combined extends Base implements Task {
            void call() {
                try { run(); }
                catch (B e) { System.out.println("caught"); }
            }
        }
        static class Concrete extends Combined {
            public void run() throws B { throw new B(); }
        }
        """,
    )


def definite_assignment():
    yield invalid(
        "flow-final-parameter-dead-branch",
        "final.parameter.may.not.be.assigned",
        "void update(final int n) { if (false) n++; }",
    )
    yield invalid(
        "flow-switch-captured-constant",
        "var.might.not.have.been.initialized",
        """
        Runnable read(int n) {
            switch (n) {
                case 0: final int value = 42;
                default: return () -> System.out.println(value);
            }
        }
        """,
    )
    yield program(
        "flow-constant-edges",
        """
        final int answer;
        final boolean enabled = 2 * 3 == 6;
        if (enabled) answer = 42;
        else System.out.println(answer);
        if (!enabled) answer = -1;
        System.out.println(answer);
        final boolean test;
        for (; (test = args.length == 0) && false; ) {}
        System.out.println(test);
        final int once;
        do { once = 7; } while (1 > 2);
        System.out.println(once);
        System.out.println(loop());
        int unused;
        do { break; } while (unused > 1);
        """,
        """
        static int loop() {
            final int dead;
            int n = 3;
            while (2 + 2 == 4) {
                if (false) dead = 1;
                if (--n == 0) return n;
            }
        }
        """,
    )
    yield program(
        "flow-conditional-edges",
        """
        check("java", false);
        check(4, true);
        check(0, false);
        """,
        """
        static void check(Object v, boolean b) {
            int n;
            if (v instanceof String s ? (n = s.length()) > 0 : false)
                System.out.println(n);
            int m;
            if (!(b ? (m = 1) < 0 : (m = 2) < 0)) System.out.println(m);
            if (b ? true : Boolean.FALSE) System.out.println("boxed");
            try {
                if (b ? true : null) System.out.println("unboxed");
            } catch (NullPointerException e) {
                System.out.println("null");
            }
        }
        """,
    )
    for name, code, body in [
        (
            "dead-read",
            "var.might.not.have.been.initialized",
            "int x; if (false) x = 1; return x;",
        ),
        (
            "dead-local",
            "var.might.not.have.been.initialized",
            "if (false) { int x; return x; } return 0;",
        ),
        (
            "dead-write",
            "var.might.already.be.assigned",
            "final int x; if (false) x = 1; x = 2; return x;",
        ),
        (
            "initialized",
            "cant.assign.val.to.var",
            "final int x = 1; if (false) x = 2; return x;",
        ),
        ("return", "missing.ret.stmt", "if (true) return 1;"),
        ("loop", "unreachable.stmt", "while (1 == 2) {} return 1;"),
        (
            "conditional",
            "var.might.not.have.been.initialized",
            "int x; if (b ? (x = 0) == 0 : true) return x; return 0;",
        ),
        (
            "second-iteration",
            "var.might.be.assigned.in.loop",
            "final int x; while (true) { if (false) x = 1; else if (b) { x = 2; break; } } return 0;",
        ),
    ]:
        yield invalid(
            "flow-constant-" + name, code, "int f(boolean b) { " + body + " }"
        )


def unnamed_variables():
    yield program(
        "flow-unnamed-locals",
        r"""
        int n = 1;
        final int _ = n++, _ = n++;
        long _ = n++;
        int[] _ = {n++};
        var _ = n++;
        int \u005f = n++;
        for (int _ = n++, _ = n++, k = 0; k < 2; k++) {
            for (var _ : new String[]{"a", "b"}) { int _ = n++; }
        }
        System.out.println(n);
        """,
    )
    yield program(
        "flow-unnamed-resources",
        """
        try (Handle _ = new Handle(1); final Handle _ = new Handle(2)) {
            try (var _ = new Handle(3)) {
                throw new IllegalArgumentException();
            }
        } catch (IllegalArgumentException | Error _) {
            try { throw new IllegalStateException(); }
            catch (RuntimeException _) { System.out.println("caught"); }
        }
        """,
        """
        static class Handle implements AutoCloseable {
            int id;
            Handle(int n) { id = n; }
            public void close() { System.out.println(id); }
        }
        """,
    )
    yield program(
        "flow-unnamed-lambdas",
        """
        int value = args.length + 5;
        Combine first = (_, _, n) -> value + n;
        Combine second = (var _, var _, var n) -> n;
        Combine third = (long _, double _, int _) -> { int _ = value; return 7; };
        java.util.function.IntSupplier outer = () -> {
            java.util.function.IntUnaryOperator inner = _ -> value;
            return inner.applyAsInt(2);
        };
        System.out.println(first.apply(1L, 2.5, 3));
        System.out.println(second.apply(1L, 2.5, 3));
        System.out.println(third.apply(1L, 2.5, 3));
        System.out.println(outer.getAsInt());
        """,
        "interface Combine { int apply(long x, double y, int z); }",
    )
    yield program(
        "flow-unnamed-patterns",
        """
        System.out.println(read(new Box("x"), "guard"));
        System.out.println(read(new Box(1), 3));
        System.out.println(read(new Box(null), "guard"));
        System.out.println(test(new Pair(1,2)));
        """,
        """
        record Box(Object item) {}
        record Pair(long a, double b) {}
        static String read(Box box, Object extra) {
            return switch (box) {
                case Box(String _), Box(Integer _) when extra instanceof String s -> s;
                case Box(_) -> "fallback";
            };
        }
        static boolean test(Object value) {
            return value instanceof Pair(var _, double _);
        }
        """,
    )
    for name, reason, source in [
        ("uninitialized", "expected", "void f() { int _; }"),
        ("uninitialized-for", "expected", "void f() { for (int _; ; ) {} }"),
        (
            "read",
            "use.of.underscore.not.allowed.non.variable",
            "int f() { int _ = 1; return _; }",
        ),
        (
            "parameter",
            "use.of.underscore.not.allowed.non.variable",
            "void f(String _) {}",
        ),
        (
            "constructor",
            "use.of.underscore.not.allowed.non.variable",
            "Bad(int _) {}",
        ),
        (
            "array",
            "use.of.underscore.not.allowed.with.brackets",
            "void f() { int _[] = new int[1]; }",
        ),
        (
            "lambda-array",
            "use.of.underscore.not.allowed.with.brackets",
            "java.util.function.Consumer<int[]> c = (int _[]) -> {};",
        ),
        (
            "compound-var",
            "restricted.type.not.allowed.compound",
            "void f() { var _ = 1, _ = 2; }",
        ),
    ]:
        yield invalid("flow-unnamed-" + name, reason, source)


def protected_switches():
    yield program(
        "flow-protected-sibling-slots",
        """
        for (String key : new String[] {"skip", "0", "3"}) {
            System.out.println(read(key));
        }
        """,
        """
        static Object read(String key) {
            return switch (key) {
                case "skip" -> key;
                default -> {
                    try {
                        long divisor = Long.parseLong(key);
                        yield 42 / divisor;
                    } catch (ArithmeticException failure) {
                        yield failure.getClass().getName();
                    }
                }
            };
        }
        """,
    )
    yield program(
        "flow-protected-unbox",
        """
        var value = switch (1) {
            case 0 -> 0;
            default -> {
                try { yield (Integer) null; }
                catch (NullPointerException ex) { System.out.println("caught"); yield 1; }
                finally { System.out.println("finally"); }
            }
        };
        System.out.println(value);
        """,
    )
    yield program(
        "flow-protected-abrupt",
        """
        try { System.out.println(f()); }
        catch (IllegalArgumentException ex) { System.out.println("thrown"); }
        """,
        """
        static int f() {
            return 1 + switch (1) {
                default -> {
                    try { yield 5; }
                    finally { throw new IllegalArgumentException(); }
                }
            };
        }
        """,
    )
    yield program(
        "flow-protected-reference",
        """
        for (int i = 0; i < 4; i++) {
            CharSequence value = switch (i) {
                case 0 -> null;
                default -> {
                    try {
                        if (i == 1) yield "text";
                        yield new StringBuilder("builder");
                    } finally {
                        if (i == 2) yield new StringBuffer("buffer");
                    }
                }
            };
            if (value != null) System.out.println(value.length());
        }
        """,
    )
    yield program(
        "flow-protected-nested",
        """
        for (int i = 0; i < 5; i++) {
            try { System.out.println(choose(i)); }
            catch (IllegalArgumentException ex) { System.out.println(ex.getMessage()); }
        }
        """,
        """
        static int choose(int n) {
            return 1 + switch (n) {
                case 0 -> 100;
                default -> {
                    try {
                        try {
                            yield 2 + switch (n) {
                                default -> {
                                    try { yield 12 / (n - 1); }
                                    catch (ArithmeticException ex) { yield 20; }
                                }
                            };
                        } finally {
                            System.out.print("inner ");
                            if (n == 2) yield 40;
                            if (n == 3) throw new IllegalArgumentException("thrown");
                        }
                    } finally {
                        System.out.print("outer ");
                        if (n == 4) yield 60;
                    }
                }
            };
        }
        """,
    )
    yield program(
        "flow-protected-constructor",
        """
        for (int i = 0; i < 2; i++) {
            System.out.println(new Main(12345, 5, switch (i) {
                default -> {
                    try { yield 6.5 + 7 / i; }
                    catch (ArithmeticException ex) { yield -1.75; }
                    finally { System.out.print("evaluated "); }
                }
            }).value);
        }
        """,
        """
        double value;
        Main(int x, int y, double z) { value = x + y + z; }
        """,
    )
    yield program(
        "flow-protected-monitor",
        """
        Object lock = new Object();
        for (int i = 0; i < 2; i++) {
            try {
                String result = switch (i) {
                    default -> {
                        synchronized (lock) {
                            if (i == 1) throw new IllegalStateException();
                            yield Thread.holdsLock(lock) ? "held" : "lost";
                        }
                    }
                };
                System.out.println(result);
            } catch (IllegalStateException ex) {
                System.out.println("exception");
            }
            System.out.println(Thread.holdsLock(lock));
        }
        """,
    )
    yield program(
        "flow-protected-resource",
        """
        for (int i = 0; i < 3; i++) {
            System.out.println(10 + switch (i) {
                default -> {
                    try (Resource r = new Resource(i)) {
                        if (i == 2) throw new IllegalStateException("original");
                        yield 7;
                    } catch (IllegalStateException ex) {
                        System.out.println(ex.getMessage());
                        yield ex.getSuppressed().length;
                    }
                }
            });
        }
        """,
        """
        static class Resource implements AutoCloseable {
            int n;
            Resource(int n) { this.n = n; }
            public void close() {
                System.out.println("close");
                if (n > 0) throw new IllegalStateException("close failed");
            }
        }
        """,
    )
    yield program(
        "flow-protected-standalone",
        """
        for (int i = 0; i < 3; i++) {
            var value = switch (i) {
                case 0 -> 8;
                case 1 -> { try { yield 5.25; } finally { System.out.print("fraction "); } }
                default -> { try { yield 7L; } finally { System.out.print("long "); } }
            };
            System.out.println(value);
        }
        """,
    )
    yield program(
        "flow-protected-boolean",
        """
        for (int i = 0; i < 3; i++) {
            int v;
            if (switch(i) {
                case 0 -> { try { yield false; } finally { v = 10; yield true; } }
                case 1 -> {
                    try { yield i > 0 && (v = 20) == 20; }
                    finally { System.out.print("tested "); }
                }
                default -> false;
            } && v > 0) System.out.println(v);
        }
        """,
    )
    yield program(
        "flow-protected-return",
        """
        System.out.println(f());
        """,
        """
        static long f() {
            try {
                return switch (0) {
                    default -> { try { yield 7L; } finally { System.out.println("yield"); } }
                };
            } finally {
                System.out.println("return");
            }
        }
        """,
    )
    yield invalid(
        "flow-protected-return-outside",
        "return.outside.switch.expression",
        "int f(int n) { return switch(n) { default -> { try { yield 3; } finally { return 4; } } }; }",
    )
    yield invalid(
        "flow-protected-break-outside",
        "break.outside.switch.expression",
        "void f() { outer: while(true) { int x = switch(1) { default -> { try { yield 3; } finally { break outer; } } }; } }",
    )
    yield invalid(
        "flow-protected-unassigned",
        "var.might.not.have.been.initialized",
        "int f(int n) { int i; if (switch(n) { default -> { try { yield true; } finally { if (n > 0) i = 1; } } }) return i; return 0; }",
    )
