"""Local scope, constant variables, and lambda capture (JLS §§4.12.4, 6.3–4)."""

from cases import invalid, program


def binding_cases():
    yield program(
        "binding-constant-class",
        """
        final var n = 40;
        Runnable r = () -> {
            class Local {
                final int result = n + 2;
                byte read() { return result; }
            }
            System.out.println(new Local().read());
        };
        r.run();
        """,
    )
    yield program(
        "binding-constant-string",
        """
        final var x = "ab";
        System.out.println(x + "c" == "abc");
        final String y = "ab";
        Runnable r = () -> System.out.println(y + "c" == "abc");
        r.run();
        var nonfinal = "ab";
        final var dynamic = new String("ab");
        Runnable control = () -> {
            System.out.println(nonfinal + "c" == "abc");
            System.out.println(dynamic + "c" == "abc");
        };
        control.run();
        """,
    )
    yield program(
        "binding-constant-nested",
        """
        final var prefix = "ab";
        final var count = 20 + 22;
        int offset = args.length;
        Runnable outer = () -> {
            java.util.function.IntConsumer consume = value -> {
                byte b = count;
                class Local {
                    int read() { return switch (value) { case count -> b; default -> offset; }; }
                    String text() { return prefix + "c"; }
                }
                System.out.println(new Local().read());
                System.out.println(new Local().text() == "abc");
            };
            consume.accept(count);
        };
        outer.run();
        """,
    )
    yield program(
        "binding-constant-loop",
        """
        for (final var n = 41; ; ) {
            byte b = n + 1;
            System.out.println(switch (b) { case n + 1 -> "matched"; default -> "miss"; });
            break;
        }
        for (final var text : new String[] {"ab"}) {
            System.out.println(text + "c" == "abc");
        }
        """,
    )
    yield program(
        "binding-class-scope",
        "new Main().test(41);",
        """
        void test(int x) {
            x++;
            Runnable r = () -> {
                class Local {
                    int read() { return x; }
                    int x = 5;
                    int sum(int x) { return x + this.x; }
                }
                Local local = new Local();
                System.out.println(local.sum(local.read()));
            };
            r.run();
            System.out.println(x);
        }
        """,
    )
    yield program(
        "binding-class-capture-shadow",
        """
        int n = 42 + args.length;
        class Local {
            Runnable make() {
                return () -> {
                    { int n = 7; System.out.println(n); }
                    System.out.println(n);
                };
            }
        }
        new Local().make().run();
        """,
    )
    yield program(
        "binding-class-resource",
        """
        int r = 41;
        r++;
        Runnable task = () -> {
            class Local {
                boolean read() {
                    try (var r = new java.io.StringReader("x")) { return r != null; }
                }
            }
            System.out.println(new Local().read());
        };
        task.run();
        """,
    )
    yield program(
        "binding-qualified-shadow",
        "new Main().test();",
        """
        int x = 41;
        int[] values = {42};
        void test() {
            var x = this.x + 1;
            for (var values : values) System.out.println(x + values);
        }
        """,
    )
    for name, diagnostic, code in [
        (
            "class-static",
            "non-static.cant.be.ref",
            "void f() { final var n = 42; class L { static final int A = n; } }",
        ),
        (
            "self",
            "cant.infer.local.var.type",
            "int x; void f() { var x = x; }",
        ),
        (
            "self-for",
            "cant.infer.local.var.type",
            "int x; void f() { for (var x = x; ; ) break; }",
        ),
        (
            "self-resource",
            "cant.infer.local.var.type",
            "java.io.StringReader r; void f() { try (var r = r) {} }",
        ),
        (
            "self-lambda",
            "cant.infer.local.var.type",
            "int x; void f() { var x = (Runnable) () -> System.out.println(x); }",
        ),
        (
            "pattern",
            "already.defined",
            "void f(int x) { java.util.function.Predicate<Object> p = o -> o instanceof String x; }",
        ),
        (
            "nested",
            "already.defined",
            "void f(int x) { Runnable r = () -> { Runnable t = () -> { int x = 2; }; }; }",
        ),
        (
            "local-loop",
            "already.defined",
            "void f(int x) { Runnable r = () -> { for (var x : new int[0]) {} }; }",
        ),
        (
            "ordinary-narrow",
            "prob.found.req",
            "void f() { var x = 42; byte b = x; }",
        ),
        (
            "dynamic-narrow",
            "prob.found.req",
            'void f() { final var x = Integer.parseInt("42"); Runnable r = () -> { byte b = x; }; }',
        ),
    ]:
        yield invalid("binding-bad-" + name, diagnostic, code)
