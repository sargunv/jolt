"""Java 25 sealed classes and interfaces, including binary inheritance."""

from cases import Case


def sealed_cases():
    yield Case(
        "sealed-explicit",
        {
            "Main.java": """
                sealed interface Root permits Stem, Leaf {}
                final class Leaf implements Root {}
                sealed abstract class Stem implements Root permits Branch, Flower {}
                non-sealed class Branch extends Stem {}
                class Twig extends Branch {}
                final class Flower extends Stem {}
                public class Main {
                    public static void main(String[] args) {
                        System.out.println(Root.class.isSealed());
                        System.out.println(Branch.class.isSealed());
                        System.out.println(Root.class.getPermittedSubclasses()[0].getName());
                        System.out.println(Stem.class.getPermittedSubclasses()[1].getName());
                        System.out.println(new Twig() instanceof Root);
                    }
                }
            """
        },
    )
    yield Case(
        "sealed-inferred",
        {
            "Shape.java": """
                record Square(int width) implements Shape {}
                sealed interface Shape {
                    record Circle(int radius) implements Shape {}
                }
                enum Empty implements Shape { INSTANCE }
                non-sealed interface Polygon extends Shape {}
                interface Triangle extends Polygon {}
            """
        },
        None,
    )
    yield Case(
        "sealed-multiple",
        {
            "p/Joint.java": "package p; public final class Joint extends Base implements Marker {}",
            "p/Base.java": "package p; public sealed class Base permits Joint {}",
            "p/Marker.java": "package p; public sealed interface Marker permits p.Joint {}",
        },
        None,
    )
    yield Case(
        "sealed-nested",
        {
            "p/Tree.java": """
                package p;
                public sealed interface Tree<T> permits Tree.Leaf, Tree.Else {
                    record Leaf<T>(T value) implements Tree<T> {}
                    non-sealed interface Else<T> extends Tree<T> {}
                }
            """
        },
        None,
    )
    yield Case(
        "sealed-siblings",
        {
            "Types.java": """
                class Types {
                    sealed interface Key permits Id {}
                    static final class Id implements Key {}
                }
            """
        },
        None,
    )
    yield Case(
        "sealed-binary-parent",
        {
            "library/Allowed.java": "package library; public final class Allowed implements Gate {}"
        },
        None,
        dependency="jar",
    )
    yield Case(
        "sealed-binary-member",
        {
            "library/Token.java": "package library; public final class Token implements Gate.Key {}"
        },
        None,
        dependency="jar",
    )
    yield Case(
        "sealed-binary-child",
        {
            "library/Gate.java": "package library; public sealed interface Gate permits Allowed {}"
        },
        None,
        dependency="directory",
    )
    yield Case(
        "sealed-private",
        {
            "Parent.java": "sealed class Parent permits Parent.C { private static final class C extends Parent {} }"
        },
        None,
    )
    yield Case(
        "sealed-overlap",
        {
            "Sides.java": """
                sealed interface Side permits Either, Left {}
                sealed interface Other permits Either, Right {}
                final class Either implements Side, Other {}
                final class Left implements Side {}
                final class Right implements Other {}
                sealed interface Shape permits OpenShape {}
                non-sealed class OpenShape implements Shape {}
                class Sides {
                    Other both(Side side) { return (Other) side; }
                    Runnable maybe(Shape shape) { return (Runnable) shape; }
                }
            """,
        },
        None,
    )
    for name, code, source in [
        (
            "functional",
            "bad.functional.intf.anno.1",
            "@FunctionalInterface sealed interface F {void run();} non-sealed interface G extends F {}",
        ),
        (
            "private",
            "report.access",
            "sealed class S permits C.A {} class C { private static final class A extends S {} }",
        ),
        (
            "binary-name",
            "cant.resolve",
            "sealed class S permits S$A { static final class A extends S {} }",
        ),
        ("self", "invalid.permits.clause", "sealed class S permits S {}"),
        (
            "disjoint-cast",
            "prob.found.req",
            "sealed interface S {} final class A implements S { Runnable r(S s) { return (Runnable) s; } }",
        ),
        (
            "disjoint-instanceof",
            "prob.found.req",
            "sealed interface S {} final class A implements S { boolean r(S s) { return s instanceof Runnable; } }",
        ),
        (
            "disjoint-interfaces",
            "prob.found.req",
            "sealed interface S {} sealed interface T {} final class A implements S { T f(S s) {return (T) s;} } final class B implements T {}",
        ),
        (
            "non-sealed-indirect",
            "non.sealed.with.no.sealed.supertype",
            "sealed class S {} non-sealed class A extends S {} non-sealed class B extends A {}",
        ),
        (
            "multiple-restrictions",
            "cant.inherit.from.sealed",
            "sealed interface S permits A {} sealed interface T permits B {} final class A implements S, T {} final class B implements T {}",
        ),
        ("empty", "sealed.class.must.have.subclasses", "sealed class S {}"),
        (
            "empty-interface",
            "sealed.class.must.have.subclasses",
            "sealed interface S {}",
        ),
        (
            "unsealed-permits",
            "invalid.permits.clause",
            "class A permits B {} final class B extends A {}",
        ),
        (
            "non-sealed",
            "non.sealed.with.no.sealed.supertype",
            "non-sealed class A {}",
        ),
        (
            "non-sealed-interface",
            "non.sealed.with.no.sealed.supertype",
            "non-sealed interface A {}",
        ),
        (
            "final",
            "illegal.combination.of.modifiers",
            "sealed final class A {}",
        ),
        (
            "conflict",
            "illegal.combination.of.modifiers",
            "sealed non-sealed class A {}",
        ),
        (
            "duplicate",
            "invalid.permits.clause",
            "sealed interface S permits A, A {} final class A implements S {}",
        ),
        (
            "unrelated",
            "invalid.permits.clause",
            "sealed interface S permits A {} final class A {}",
        ),
        (
            "indirect",
            "invalid.permits.clause",
            "sealed class S permits A,B {} non-sealed class A extends S {} final class B extends A {}",
        ),
        (
            "unlisted",
            "cant.inherit.from.sealed",
            "sealed class S permits A {} final class A extends S {} final class B extends S {}",
        ),
        (
            "missing-class-modifier",
            "non.sealed.sealed.or.final.expected",
            "sealed class S {} class A extends S {}",
        ),
        (
            "missing-interface-modifier",
            "non.sealed.or.sealed.expected",
            "sealed interface S {} interface A extends S {}",
        ),
        ("unknown", "cant.resolve", "sealed interface S permits Missing {}"),
        (
            "unqualified-member",
            "cant.resolve",
            "sealed interface S permits A { final class A implements S {} }",
        ),
        (
            "anonymous",
            "local.classes.cant.extend.sealed",
            "sealed class S {} final class A extends S { S value = new S() {}; }",
        ),
        (
            "lambda",
            "prob.found.req",
            "sealed interface F { void run(); } non-sealed interface G extends F {} class A { F f = () -> {}; }",
        ),
    ]:
        yield Case("sealed-bad-" + name, {"Bad.java": source}, None, code)
    yield Case(
        "sealed-bad-other-file",
        {"S.java": "sealed class S {}", "A.java": "final class A extends S {}"},
        None,
        "sealed.class.must.have.subclasses",
    )
    yield Case(
        "sealed-bad-package",
        {
            "p/S.java": "package p; public sealed class S permits q.A {}",
            "q/A.java": "package q; public final class A extends p.S {}",
        },
        None,
        "class.in.unnamed.module.cant.extend.sealed.in.diff.package",
    )
    yield Case(
        "sealed-bad-binary",
        {
            "library/Other.java": "package library; final class Other implements Gate {}"
        },
        None,
        "cant.inherit.from.sealed",
        dependency="jar",
    )
