"""Small Java 25 rejection probes. Each source isolates one semantic rule."""

from cases import Case


def adversarial():
    # JVMS §4.11. A method limit belongs to the matching overload, while
    # the constant pool is shared by the entire class.
    yield Case(
        "encoding-code",
        {
            "Bad.java": "class Bad {\n"
            "    void run() {}\n"
            "    void run(int x) { int[] values = {"
            + "x," * 12000
            + "}; }\n}\n"
        },
        None,
        "limit.code",
    )
    yield Case(
        "encoding-name",
        {"Bad.java": "class Bad {\n    int " + "x" * 65536 + ";\n}\n"},
        None,
        "limit.string.overflow",
    )
    # JLS §§8.1–8.4 and 9.3–9.4. Interface members acquire implicit flags,
    # so checking the written modifiers alone misses illegal combinations.
    for name, code, source in [
        (
            "class-abstract-final",
            "illegal.combination.of.modifiers",
            "abstract final class Bad {}",
        ),
        (
            "class-public-private",
            "mod.not.allowed.here",
            "public private class Bad {}",
        ),
        ("class-duplicate", "duplicate.class", "class Bad {} class Bad {}"),
        (
            "field-duplicate",
            "already.defined",
            "class Bad { int n; double n; }",
        ),
        (
            "constructor-duplicate",
            "already.defined",
            "class Bad { Bad(int a) {} Bad(int b) {} }",
        ),
        (
            "method-duplicate",
            "array.and.varargs",
            "class Bad { void f(int[] a) {} void f(int... b) {} }",
        ),
        (
            "method-abstract-strict",
            "illegal.combination.of.modifiers",
            "abstract class Bad { abstract strictfp void f(); }",
        ),
        (
            "annotation-class-repeat",
            "duplicate.annotation.missing.container",
            "@Deprecated @Deprecated class Bad {}",
        ),
        (
            "annotation-method-repeat",
            "duplicate.annotation.missing.container",
            "class Bad { @Deprecated @Deprecated void f() {} }",
        ),
        (
            "annotation-param-repeat",
            "duplicate.annotation.missing.container",
            "class Bad { void f(@Deprecated @Deprecated int n) {} }",
        ),
        (
            "annotation-element-repeat",
            "already.defined",
            "@interface Bad { int x(); int x(); }",
        ),
        (
            "annotation-invalid-modifier",
            "mod.not.allowed.here",
            "@interface Bad { static int x(); }",
        ),
        ("class-static", "mod.not.allowed.here", "static class Bad {}"),
        (
            "field-final-volatile",
            "illegal.combination.of.modifiers",
            "class Bad { final volatile int n = 1; }",
        ),
        (
            "field-transient-repeat",
            "repeated.modifier",
            "class Bad { transient transient int n; }",
        ),
        (
            "field-strict",
            "mod.not.allowed.here",
            "class Bad { strictfp int n; }",
        ),
        (
            "method-strict-repeat",
            "repeated.modifier",
            "class Bad { strictfp strictfp void f() {} }",
        ),
        (
            "method-native-abstract",
            "illegal.combination.of.modifiers",
            "abstract class Bad { abstract native void f(); }",
        ),
        (
            "method-native-body",
            "native.meth.cant.have.body",
            "class Bad { native void f() {} }",
        ),
        (
            "method-native-strict",
            "illegal.combination.of.modifiers",
            "class Bad { native strictfp void f(); }",
        ),
        (
            "method-private-abstract",
            "illegal.combination.of.modifiers",
            "abstract class Bad { abstract private void f(); }",
        ),
        (
            "method-abstract-body",
            "abstract.meth.cant.have.body",
            "abstract class Bad { abstract void f() {} }",
        ),
        (
            "method-missing-body",
            "missing.meth.body.or.decl.abstract",
            "class Bad { void f(); }",
        ),
        (
            "method-default",
            "mod.not.allowed.here",
            "class Bad { default void f() {} }",
        ),
        (
            "constructor-static",
            "mod.not.allowed.here",
            "class Bad { static Bad() {} }",
        ),
        (
            "constructor-strict",
            "mod.not.allowed.here",
            "class Bad { strictfp Bad() {} }",
        ),
        (
            "parameter-repeat",
            "repeated.modifier",
            "class Bad { void f(final final int x) {} }",
        ),
        (
            "parameter-conflict",
            "already.defined",
            "class Bad { void f(int n, long n) {} }",
        ),
        (
            "parameter-abstract",
            "already.defined",
            "interface Bad { void f(int n, long n); }",
        ),
        (
            "parameter-native",
            "already.defined",
            "class Bad { native void f(int n, long n); }",
        ),
        (
            "local-repeat",
            "repeated.modifier",
            "class Bad { void f() { final final int n = 1; } }",
        ),
        (
            "interface-private-field",
            "mod.not.allowed.here",
            "interface Bad { private int n = 1; }",
        ),
        (
            "interface-volatile-field",
            "mod.not.allowed.here",
            "interface Bad { volatile int n = 1; }",
        ),
        ("interface-blank-field", "expected", "interface Bad { int n; }"),
        (
            "interface-private-body",
            "missing.meth.body.or.decl.abstract",
            "interface Bad { private void f(); }",
        ),
        (
            "interface-static-body",
            "missing.meth.body.or.decl.abstract",
            "interface Bad { static void f(); }",
        ),
        (
            "interface-protected",
            "mod.not.allowed.here",
            "interface Bad { protected void f(); }",
        ),
        (
            "interface-final",
            "mod.not.allowed.here",
            "interface Bad { final void f(); }",
        ),
        (
            "interface-synchronized",
            "mod.not.allowed.here",
            "interface Bad { synchronized void f(); }",
        ),
        (
            "interface-native",
            "mod.not.allowed.here",
            "interface Bad { native void f(); }",
        ),
        (
            "interface-default-repeat",
            "repeated.modifier",
            "interface Bad { default default void f() {} }",
        ),
        (
            "interface-default-static",
            "illegal.combination.of.modifiers",
            "interface Bad { default static void f() {} }",
        ),
        (
            "interface-default-object",
            "default.overrides.object.member",
            'interface Bad { default String toString() { return "i"; } }',
        ),
        (
            "interface-default-hash",
            "default.overrides.object.member",
            "interface Bad { default int hashCode() { return 1; } }",
        ),
        (
            "interface-default-final",
            "mod.not.allowed.here",
            "interface Bad { final default void f() {} }",
        ),
        (
            "interface-static-synchronized",
            "mod.not.allowed.here",
            "interface Bad { static synchronized void f() {} }",
        ),
        (
            "interface-static-abstract",
            "illegal.combination.of.modifiers",
            "interface Bad { static abstract void f(); }",
        ),
        (
            "interface-private-abstract",
            "illegal.combination.of.modifiers",
            "interface Bad { private abstract void f(); }",
        ),
        (
            "interface-default-equals",
            "default.overrides.object.member",
            "interface Bad { default boolean equals(Object o) { return false; } }",
        ),
        (
            "interface-abstract-strict",
            "mod.not.allowed.here",
            "interface Bad { abstract strictfp void f(); }",
        ),
        (
            "interface-member-private",
            "illegal.combination.of.modifiers",
            "interface Bad { private enum E { X } }",
        ),
        (
            "interface-member-protected",
            "illegal.combination.of.modifiers",
            "interface Bad { protected interface I {} }",
        ),
        (
            "interface-default-private",
            "illegal.combination.of.modifiers",
            "interface Bad { private default void f() {} }",
        ),
    ]:
        yield Case("adversarial-" + name, {"Bad.java": source}, None, code)

    # JLS §§8.4.8 and 9.4.1. Incompatible inherited methods are errors even
    # in classes with no explicitly declared methods.
    for name, code, declarations, child in [
        (
            "abstract-over-concrete",
            "does.not.override.abstract",
            "class A { public void f() {} } abstract class B extends A { public abstract void f(); }",
            "class Bad extends B {}",
        ),
        (
            "default-diamond",
            "types.incompatible",
            "interface A { default int f() { return 1; } } interface B { default int f() { return 2; } }",
            "class Bad implements A, B {}",
        ),
        (
            "default-abstract",
            "does.not.override.abstract",
            "interface A { default int f() { return 1; } } interface B { int f(); }",
            "class Bad implements A, B {}",
        ),
        (
            "default-abstract-parent",
            "does.not.override.abstract",
            "interface A { default int f() { return 1; } } abstract class B { public abstract int f(); }",
            "class Bad extends B implements A {}",
        ),
        (
            "inherited-visibility",
            "override.weaker.access",
            "class A { void f() {} } interface B { void f(); }",
            "class Bad extends A implements B {}",
        ),
        (
            "inherited-static",
            "override.static",
            "class A { public static void f() {} } interface B { void f(); }",
            "class Bad extends A implements B {}",
        ),
        (
            "inherited-return",
            "does.not.override.abstract",
            "class A { public int f() { return 1; } } interface B { long f(); }",
            "class Bad extends A implements B {}",
        ),
        (
            "interface-return",
            "types.incompatible",
            "interface A { int f(); } interface B { long f(); }",
            "interface Bad extends A, B {}",
        ),
        (
            "abstract-return",
            "types.incompatible",
            "interface A { String f(); } interface B { Integer f(); }",
            "abstract class Bad implements A, B {}",
        ),
        (
            "interface-throws",
            "override.meth.doesnt.throw",
            "interface A { void f(); }",
            "class Bad implements A { public void f() throws Exception {} }",
        ),
        (
            "override-throws",
            "override.meth.doesnt.throw",
            "class A { void f() throws java.io.IOException {} }",
            "class Bad extends A { void f() throws Exception {} }",
        ),
        (
            "override-static",
            "override.meth",
            "class A { static void f() {} }",
            "class Bad extends A { void f() {} }",
        ),
        (
            "override-primitive",
            "override.incompatible.ret",
            "class A { int f() { return 0; } }",
            "class Bad extends A { long f() { return 0; } }",
        ),
        (
            "hide-instance",
            "override.static",
            "class A { void f() {} }",
            "class Bad extends A { static void f() {} }",
        ),
        (
            "inherit-static-interface",
            "cant.resolve.location.args",
            "interface A { static int f() { return 1; } }",
            "class Bad implements A { int x = Bad.f(); }",
        ),
        (
            "invoke-static-interface",
            "illegal.static.intf.meth.call",
            "interface A { static int f() { return 1; } }",
            "class Bad { int f(A a) { return a.f(); } }",
        ),
        (
            "ambiguous-field",
            "ref.ambiguous",
            "interface A { int N = 1; } interface B { int N = 2; }",
            "class Bad implements A, B { int value = N; }",
        ),
        (
            "ambiguous-qualified-field",
            "ref.ambiguous",
            "interface A { int N = 1; } interface B { int N = 2; }",
            "class Bad implements A, B { int value = Bad.N; }",
        ),
        (
            "abstract-call",
            "abstract.cant.be.accessed.directly",
            "abstract class A { abstract int f(); }",
            "class Bad extends A { int f() { return super.f(); } }",
        ),
        (
            "abstract-instance",
            "abstract.cant.be.instantiated",
            "abstract class A {}",
            "class Bad { A x = new A(); }",
        ),
        (
            "final-parent",
            "cant.inherit.from.final",
            "final class A {}",
            "class Bad extends A {}",
        ),
        (
            "duplicate-interface",
            "repeated.interface",
            "interface A {}",
            "class Bad implements A, A {}",
        ),
        (
            "class-as-interface",
            "intf.expected.here",
            "class A {}",
            "class Bad implements A {}",
        ),
        (
            "interface-as-class",
            "no.intf.expected.here",
            "interface A {}",
            "class Bad extends A {}",
        ),
    ]:
        yield Case(
            "adversarial-" + name,
            {"Bad.java": declarations + "\n" + child},
            None,
            code,
        )

    # JLS §§4.12, 5, 10 and 15. Include cases where a JVM conversion or
    # checkcast exists, but is not a permitted Java source conversion.
    for name, code, members in [
        ("array-narrow", "prob.found.req", "byte[] a = {1, 128};"),
        ("array-boolean", "prob.found.req", "boolean[] a = {0};"),
        ("array-widen", "prob.found.req", "long[] a = new int[3];"),
        ("array-object", "prob.found.req", "Object[] a = new int[3];"),
        (
            "array-cast",
            "prob.found.req",
            "int[] f(long[] a) { return (int[]) a; }",
        ),
        (
            "array-store",
            "prob.found.req",
            "void f(String[] a, Object o) { a[0] = o; }",
        ),
        (
            "array-assign-length",
            "cant.assign.val.to.var",
            "void f(int[] a) { a.length = 0; }",
        ),
        (
            "array-long-size",
            "prob.found.req",
            "int[] f(long n) { return new int[n]; }",
        ),
        (
            "array-long-index",
            "prob.found.req",
            "int f(int[] a, long i) { return a[i]; }",
        ),
        (
            "array-reference-index",
            "prob.found.req",
            "int f(int[] a, Object i) { return a[i]; }",
        ),
        (
            "array-non-array",
            "array.req.but.found",
            "int f(int n) { return n[0]; }",
        ),
        (
            "array-enhanced-for",
            "prob.found.req",
            "void f(long[] a) { for (int n : a) {} }",
        ),
        ("primitive-null", "prob.found.req", "void f() { int n = null; }"),
        (
            "primitive-boolean",
            "prob.found.req",
            "int f(boolean b) { return (int) b; }",
        ),
        ("primitive-char", "prob.found.req", "char f() { return -1; }"),
        (
            "primitive-shift",
            "operator.cant.be.applied.1",
            "int f(int n) { return n << 2.0; }",
        ),
        (
            "primitive-logical",
            "operator.cant.be.applied",
            "boolean f(int n) { return !n; }",
        ),
        (
            "primitive-bitwise",
            "operator.cant.be.applied.1",
            "int f(int n) { return n & true; }",
        ),
        (
            "primitive-equality",
            "operator.cant.be.applied.1",
            "boolean f(int n) { return n == null; }",
        ),
        (
            "primitive-argument",
            "cant.apply.symbol",
            "void take(byte n) {} void f() { take(1); }",
        ),
        ("primitive-box", "prob.found.req", "Byte f() { return 128; }"),
        ("primitive-unbox", "prob.found.req", "int f(Long n) { return n; }"),
        (
            "primitive-step",
            "operator.cant.be.applied",
            "void f(boolean b) { b++; }",
        ),
        (
            "primitive-cast",
            "prob.found.req",
            "int f(String s) { return (int) s; }",
        ),
        (
            "cast-unrelated",
            "prob.found.req",
            "Integer f(String s) { return (Integer) s; }",
        ),
        (
            "cast-final-interface",
            "prob.found.req",
            "Runnable f(String s) { return (Runnable) s; }",
        ),
        (
            "compare-unrelated",
            "incomparable.types",
            "boolean f(String s, Integer n) { return s == n; }",
        ),
        (
            "test-unrelated",
            "prob.found.req",
            "boolean f(String s) { return s instanceof Integer; }",
        ),
        (
            "assign-final",
            "cant.assign.val.to.var",
            "final int n = 3; void f() { n = 4; }",
        ),
        (
            "assign-blank-other",
            "cant.assign.val.to.var",
            "final int n; Bad(Bad b) { b.n = 1; }",
        ),
        (
            "assign-blank-type",
            "cant.assign.val.to.var",
            "static final int n; static { Bad.n = 1; }",
        ),
        (
            "assign-blank-twice",
            "var.might.already.be.assigned",
            "final int n; Bad() { n = 1; n = 2; }",
        ),
        (
            "assign-final-branch",
            "var.might.already.be.assigned",
            "void f(boolean b) { final int n; if (b) n = 1; n = 2; }",
        ),
        (
            "assign-final-loop",
            "var.might.be.assigned.in.loop",
            "void f(boolean b) { final int n; while (b) n = 1; }",
        ),
        (
            "assign-final-compound",
            "cant.assign.val.to.var",
            "void f() { final int n = 1; n += 1; }",
        ),
        (
            "assign-missing",
            "var.might.not.have.been.initialized",
            "int f() { int n; return n; }",
        ),
        (
            "assign-self",
            "var.might.not.have.been.initialized",
            "int f() { int n = n; return n; }",
        ),
        (
            "assign-shadow",
            "already.defined",
            "void f(int n) { { int n = 1; } }",
        ),
        (
            "assign-no-value",
            "prob.found.req",
            "void g() {} Object f() { return g(); }",
        ),
        (
            "assign-not-variable",
            "unexpected.type",
            "void f() { int x = 1; (x + 1) = 2; }",
        ),
        ("assign-forward", "illegal.forward.ref", "int n = m; int m = 2;"),
        (
            "assign-forward-static",
            "illegal.forward.ref",
            "static int n = m; static int m = 2;",
        ),
        (
            "assign-forward-block",
            "illegal.forward.ref",
            "{ int x = n; } int n = 1;",
        ),
        (
            "assign-forward-static-block",
            "illegal.forward.ref",
            "static { int x = n; } static int n = 1;",
        ),
        ("assign-forward-multiple", "illegal.forward.ref", "int a = b, b = 1;"),
        (
            "assign-forward-constant",
            "illegal.forward.ref",
            "static int x = N + 2; static final int N = 3;",
        ),
        (
            "assign-forward-condition",
            "illegal.forward.ref",
            "int x = true ? 1 : n; int n = 3;",
        ),
        (
            "assign-forward-lambda",
            "illegal.forward.ref",
            "Runnable r = () -> System.out.println(x); int x = 1;",
        ),
        (
            "assign-forward-compound",
            "illegal.forward.ref",
            "int x = (n += 2); int n = 3;",
        ),
        (
            "assign-forward-increment",
            "illegal.forward.ref",
            "int x = n++; int n = 3;",
        ),
        ("assign-final-self-field", "illegal.self.ref", "final int x = x + 1;"),
        (
            "assign-final-forward-field",
            "illegal.forward.ref",
            "final int x = y; final int y = 1;",
        ),
        ("assign-self-field", "illegal.self.ref", "int n = n;"),
        (
            "static-this",
            "non-static.cant.be.ref",
            "static Bad f() { return this; }",
        ),
        (
            "static-field",
            "non-static.cant.be.ref",
            "int n; static int f() { return n; }",
        ),
        (
            "static-call",
            "non-static.cant.be.ref",
            "void g() {} static void f() { g(); }",
        ),
        (
            "static-qualified-field",
            "non-static.cant.be.ref",
            "int n; int f() { return Bad.n; }",
        ),
        (
            "static-qualified-call",
            "non-static.cant.be.ref",
            "void g() {} void f() { Bad.g(); }",
        ),
        (
            "static-initializer",
            "non-static.cant.be.ref",
            "int n; static { n = 3; }",
        ),
        (
            "static-super",
            "non-static.cant.be.ref",
            "static String f() { return super.toString(); }",
        ),
        ("static-return", "ret.outside.meth", "static { return; }"),
        ("instance-return", "ret.outside.meth", "{ return; }"),
        ("constructor-result", "prob.found.req", "Bad() { return 1; }"),
        (
            "constructor-early-field",
            "cant.ref.before.ctor.called",
            "int n; Bad() { this(n); } Bad(int n) {}",
        ),
        (
            "constructor-early-call",
            "cant.ref.before.ctor.called",
            "int n() { return 1; } Bad() { this(n()); } Bad(int n) {}",
        ),
        ("throws-type", "prob.found.req", "void f() throws String {}"),
        ("throw-type", "prob.found.req", "void f() { throw new Object(); }"),
        (
            "catch-type",
            "prob.found.req",
            "void f() { try {} catch (String x) {} }",
        ),
        (
            "catch-duplicate",
            "except.already.caught",
            "void f() { try {} catch (Exception e) {} catch (Exception e) {} }",
        ),
    ]:
        yield Case(
            "adversarial-" + name,
            {"Bad.java": "class Bad {\n    " + members + "\n}"},
            None,
            code,
        )

    # JLS §6.6.2. Protected access in a different package depends on the
    # qualifier's static type as well as the class performing the lookup.
    for name, code, base, child in [
        (
            "protected-method",
            "report.access",
            "protected int f() { return 0; }",
            "int g(p.Base b) { return b.f(); }",
        ),
        (
            "protected-constructor",
            "report.access",
            "protected Base() {}",
            "p.Base x = new p.Base();",
        ),
        (
            "protected-sibling",
            "report.access",
            "protected int n;",
            "int f(Other b) { return b.n; }",
        ),
        ("private-constructor", "report.access", "private Base() {}", ""),
        (
            "private-static",
            "report.access",
            "private static int f() { return 1; }",
            "int n = p.Base.f();",
        ),
        (
            "private-method",
            "report.access",
            "private void f() {}",
            "void g() { super.f(); }",
        ),
        (
            "package-method",
            "not.def.public.cant.access",
            "void f() {}",
            "void g() { super.f(); }",
        ),
        ("package-constructor", "not.def.public.cant.access", "Base() {}", ""),
        (
            "protected-constant",
            "report.access",
            "protected final int n = 4;",
            "int f(p.Base b) { return b.n; }",
        ),
    ]:
        extra = (
            "\nclass Other extends p.Base {}"
            if name == "protected-sibling"
            else ""
        )
        yield Case(
            "adversarial-" + name,
            {
                "p/Base.java": "package p; public class Base { " + base + " }",
                "q/Bad.java": "package q; class Bad extends p.Base { "
                + child
                + " }"
                + extra,
            },
            None,
            code,
        )

    # Positive controls for the distinctions that matter to these checks.
    yield Case(
        "adversarial-legal-initializers",
        {
            "Main.java": """
                public class Main {
                    int before = this.after;
                    int writeOnly = (after = 4);
                    int otherKind = STATIC;
                    int first = 5, second = first;
                    int after = 9;
                    static final int STATIC = 7;
                    static int early = Main.late;
                    static int late = 13;
                    public static void main(String[] args) {
                        Main m = new Main();
                        System.out.println(m.before + m.writeOnly + m.otherKind
                                + m.first + m.second + m.after + early + late);
                    }
                }
            """
        },
    )
    yield Case(
        "adversarial-legal-interface",
        {
            "Example.java": """
                public interface Example {
                    int BASE = 42;
                    class Member {}
                    interface Nested {}
                    static int get() { return BASE; }
                    private int value() { return BASE; }
                    default int f() { return value(); }
                    default boolean equals(int x) { return x == BASE; }
                    String toString();
                }
            """
        },
        main=None,
    )
    yield Case(
        "adversarial-javadoc-deprecated",
        {
            "Example.java": r"""
                /** @deprecated Use a replacement. */
                public class Example {
                    /** @deprecated */ int first, second;
                    int ordinary; /**@deprecated*/ int sameLine;
                    /** @deprecatedOnce */ int longerTag;
                    /** Mention @deprecated in prose. */ int prose;
                    /* @deprecated */ int ordinaryComment;
                    /// @deprecated ignored by javac's classfile writer
                    int markdown;
                    /** \u0040deprecated */ Example() {}
                    /**
                     * Example.
                     * @deprecated Use newMethod().
                     */
                    public void oldMethod() {}
                    /** @deprecated */ @Deprecated public void both() {}
                }
            """
        },
        main=None,
    )
