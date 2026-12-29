"""Canonical record constructors and overloads (JLS §§8.8.7, 8.10.4)."""

from cases import Case, invalid, program


def record_cases():
    yield program(
        "record-component-member-scope",
        """
        Piece piece = new Piece(Piece.Kind.TEXT, "comment");
        System.out.println(piece.kind());
        System.out.println(new Value(Value.Kind.ONE));
        record Local(Kind kind) { enum Kind { TWO } }
        System.out.println(new Local(Local.Kind.TWO));
        record Inherited(Kind kind) implements Parent {}
        System.out.println(new Inherited(Inherited.Kind.ONE));
        """,
        """
        enum Kind { OUTER }
        record Piece(@Mark Kind kind, String text) {
            @interface Mark {}
            enum Kind { TEXT }
        }
        interface Parent { enum Kind { ONE } }
        record Value(Kind kind) implements Parent {}
        """,
    )
    for site, declaration in [
        ("bound", "record R<T extends Tag>(T value) { interface Tag {} }"),
        ("implements", "record R(int n) implements Tag { interface Tag {} }"),
        ("annotation", "@Tag record R(int n) { @interface Tag {} }"),
    ]:
        yield Case(
            "record-component-outside-" + site,
            {"R.java": declaration},
            None,
            "cant.resolve",
        )
    yield program(
        "record-explicit-assignment",
        """
        System.out.println(new Pair(2, 3));
        System.out.println(new Pair(3, 2));
        System.out.println(new Pair(-5, 4));
        System.out.println(new Empty());
        """,
        """
        record Pair(int left, int right) {
            Pair(int left, int right) {
                if (left < 0) {
                    this.left = 0;
                    this.right = right;
                    return;
                }
                if (left < right) {
                    this.left = right;
                    this.right = left;
                } else {
                    this.left = left;
                    this.right = right;
                }
            }
        }
        record Empty() { Empty() { System.out.println("init"); } }
        """,
    )
    yield program(
        "record-explicit-delegation",
        """
        System.out.println(new Span());
        System.out.println(new Span(2));
        try { new Span(-2); }
        catch (IllegalArgumentException e) { System.out.println("invalid"); }
        """,
        """
        record Span(long from, long to) {
            Span() { this(1); }
            Span(int count) {
                if (count < 0) throw new IllegalArgumentException();
                long end = count * 2L;
                this(0, end);
                System.out.println(this.to + end);
            }
            Span(long from, long to) {
                this.to = to;
                this.from = from + 1;
            }
        }
        """,
    )
    yield program(
        "record-explicit-varargs-delegation",
        """
        Labels labels = new Labels("a", "b");
        System.out.println(labels.names()[0]);
        System.out.println(new Labels().names().length);
        System.out.println(new Id().value());
        System.out.println(new Code().value());
        """,
        """
        record Labels(String... names) {
            Labels(String... names) { this.names = names; }
            Labels() { this(new String[]{"default"}); }
        }
        record Id(int value) {
            Id { value = Math.abs(value); }
            Id() { this(-7); }
        }
        record Code(int value) { Code() { this(42); } }
        """,
    )
    yield program(
        "record-explicit-generic-overload",
        """
        System.out.println(new Text(new StringBuilder("word"), 2));
        """,
        """
        record Text(String value) {
            <T extends CharSequence> Text(T input, int n) {
                this(input.toString().repeat(n));
            }
        }
        """,
    )
    yield program(
        "record-explicit-dependent-overload",
        """
        Entry<Number> e = new Entry<Number>(Integer.valueOf(42), 3L);
        System.out.println(e.value().intValue() + e.count());
        """,
        """
        record Entry<T>(T value, int count) {
            <U extends T, V extends U> Entry(V v, long n) { this(v, (int)n); }
        }
        """,
    )
    yield invalid(
        "record-explicit-unrelated-overload",
        "cant.apply.symbols",
        "record R<T>(T x) { <U> R(U y, int n) { this(y); } }",
    )
    yield program(
        "record-explicit-return-finally",
        """
        System.out.println(new Token(5));
        try { new Token(-1); } catch (IllegalArgumentException e) { System.out.println("invalid"); }
        """,
        """
        record Token(int value) {
            Token(int value) {
                try { return; }
                finally {
                    if (value < 0) throw new IllegalArgumentException();
                    this.value = value;
                }
            }
        }
        """,
    )
    yield program(
        "record-explicit-wildcard",
        'System.out.println(new Items(java.util.List.of("ok")).values());',
        """
        record Items(java.util.List<?> values) {
            Items(java.util.List<? extends Object> values) { this.values = values; }
        }
        """,
    )
    yield invalid(
        "record-explicit-return-finally-unassigned",
        "var.might.not.have.been.initialized",
        "record R(int x) { R(int x) { try { return; } finally { if (x > 0) this.x = x; } } }",
    )
    yield Case(
        "record-explicit-client",
        {
            "api/Entry.java": """
            package api;
            public record Entry<T>(T value, int weight) {
                public Entry(final T value, int weight) {
                    if (weight < 0) throw new IllegalArgumentException();
                    this.value = value;
                    this.weight = weight * 2;
                }
                public Entry(T value) { this(value, 1); }
            }
            """,
        },
        "Client",
        client="""
        import api.Entry;
        public class Client {
            public static void main(String[] args) throws Exception {
                Entry<String> e = new Entry<>("first");
                System.out.println(e.value().toUpperCase());
                System.out.println(e);
                System.out.println(new Entry<>(7, 3).weight());
                for (var p : Entry.class.getConstructor(Object.class, int.class).getParameters()) {
                    System.out.println(p.getName());
                    System.out.println(p.getModifiers());
                    System.out.println(p.getParameterizedType());
                }
                System.out.println(Entry.class.getConstructor(Object.class).getParameters()[0].isNamePresent());
            }
        }
        """,
    )
    for name, record in [
        ("name", "record R(int x) { R(int y) { this.x = y; } }"),
        ("erased", "record R<T>(T x) { R(Object x) { this.x = null; } }"),
        (
            "type-args",
            "record R(java.util.List<String> x) { R(java.util.List<Integer> x) { this.x = null; } }",
        ),
        ("type-parameter", "record R(int x) { <U> R(int x) { this.x = x; } }"),
        ("visibility", "public record R(int x) { R(int x) { this.x = x; } }"),
        ("super", "record R(int x) { R(int x) { super(); this.x = x; } }"),
        ("this", "record R(int x) { R(int x) { this(); } R() { this(0); } }"),
        (
            "throws",
            "record R(int x) { R(int x) throws RuntimeException { this.x = x; } }",
        ),
        ("varargs", "record R(int... x) { R(int[] x) { this.x = x; } }"),
        ("array", "record R(int[] x) { R(int... x) { this.x = x; } }"),
    ]:
        yield invalid(
            "record-explicit-" + name,
            "invalid.canonical.constructor.in.record",
            record,
        )
    for name, code, record in [
        (
            "deprecated-tag",
            "record.cant.declare.field.modifiers",
            "record R(/** @deprecated */ @Deprecated int x) {}",
        ),
        (
            "duplicate",
            "already.defined",
            "record R(int x) { R {} R(int x) { this.x = x; } }",
        ),
        (
            "noncanonical",
            "non.canonical.constructor.invoke.another.constructor",
            "record R(String x) { R(int n) { this.x = String.valueOf(n); } }",
        ),
        (
            "noncanonical-super",
            "non.canonical.constructor.invoke.another.constructor",
            "record R(int x) { R() { super(); } }",
        ),
        (
            "recursive",
            "recursive.ctor.invocation",
            'record R(int x) { R() { this("x"); } R(String s) { this(); } }',
        ),
        (
            "read",
            "var.might.not.have.been.initialized",
            "record R(int x) { R(int x) { this.x = this.x; } }",
        ),
        (
            "unassigned",
            "var.might.not.have.been.initialized",
            "record R(int x) { R(int x) { if (x > 0) this.x = x; } }",
        ),
        (
            "double",
            "var.might.already.be.assigned",
            "record R(int x) { R(int x) { this.x = x; this.x = 2; } }",
        ),
        (
            "after-delegation",
            "var.might.already.be.assigned",
            "record R(int x) { R() { this(1); this.x = 2; } }",
        ),
        (
            "early-return",
            "return.before.superclass.initialized",
            "record R(int x) { R(boolean b) { if (b) return; this(0); } }",
        ),
    ]:
        yield invalid("record-explicit-" + name, code, record)
