"""Single-module builds against the JDK, including JVM service discovery."""

from cases import Case


def module_cases():
    yield Case(
        "module-service",
        {
            "demo/Run.java": """package demo;
                public class Run {
                    public static void main(String[] args) {
                        for (Runnable r : java.util.ServiceLoader.load(Runnable.class)) {
                            if (r.getClass().getModule() == Run.class.getModule()) r.run();
                        }
                    }
                }
            """,
            "impl/First.java": """package impl;
                public class First implements Runnable {
                    public void run() { System.out.println("one"); }
                }
            """,
            "impl/Factory.java": """package impl;
                public class Factory {
                    private Factory() {}
                    public static Runnable provider() { return () -> System.out.println("two"); }
                }
            """,
            "module-info.java": """module example {
                uses java.lang.Runnable;
                provides java.lang.Runnable with impl.First, impl.Factory;
                exports demo to java.base, java.sql;
                opens impl to java.base;
                requires static transitive java.sql;
            }""",
        },
        "example/demo.Run",
    )
    yield Case(
        "module-transitive",
        {
            "module-info.java": "open module example { requires java.sql; exports api; }",
            "api/Run.java": """package api;
                import java.util.logging.Level;
                public class Run {
                    public static void main(String[] args) {
                        System.out.println(Level.INFO.getName());
                        System.out.println(Run.class.getModule().getName());
                    }
                }
            """,
        },
        "example/api.Run",
    )
    yield Case(
        "module-sealed",
        {
            "module-info.java": "module example { requires java.base; exports api; }",
            "api/Base.java": "package api; public sealed interface Base permits impl.Child {}",
            "impl/Child.java": "package impl; public final class Child implements api.Base {}",
        },
        None,
    )
    for name, directives, code in [
        ("missing", "requires absent;", "module.not.found"),
        ("cycle", "requires example;", "cyclic.requires"),
        (
            "duplicate",
            "requires java.sql; requires java.sql;",
            "duplicate.requires",
        ),
        ("static-base", "requires static java.base;", "mod.not.allowed.here"),
        ("export", "exports absent;", "package.empty.or.not.found"),
        ("duplicate-export", "exports p; exports p;", "conflicting.exports"),
        (
            "duplicate-target",
            "exports p to a,a;",
            "conflicting.exports.to.module",
        ),
        ("duplicate-uses", "uses Runnable; uses Runnable;", "duplicate.uses"),
        (
            "provider-type",
            "provides Runnable with p.Bad;",
            "service.implementation.must.be.subtype.of.service.interface",
        ),
        (
            "provider-module",
            "provides Runnable with java.lang.Thread;",
            "service.implementation.not.in.right.module",
        ),
    ]:
        yield Case(
            f"module-{name}",
            {
                "module-info.java": f"module example {{ {directives} }}",
                "p/Bad.java": "package p; public class Bad {}",
            },
            None,
            code,
        )
    for name, source in [
        ("unreadable", "package p; import java.sql.Date; class C { Date d; }"),
        ("hidden", "package p; class C { jdk.internal.misc.Unsafe u; }"),
        ("unreadable-import", "package p; import java.sql.*; class C {}"),
    ]:
        yield Case(
            f"module-{name}",
            {"module-info.java": "module example {}", "p/C.java": source},
            None,
            "package.not.visible",
        )
    yield Case(
        "module-import",
        {
            "Main.java": """import module java.base;
                import module java.sql;
                import module java.base;
                class Main {
                    public static void main(String[] args) {
                        List<String> values = List.of("one", "two");
                        System.out.println(values);
                        System.out.println(Logger.class.getName());
                    }
                }"""
        },
    )
    yield Case(
        "module-import-shadow",
        {
            "Main.java": """import module java.base;
                import java.awt.*;
                class Main {
                    public static void main(String[] args) {
                        System.out.println(List.class.getName());
                    }
                }"""
        },
    )
    yield Case(
        "module-import-compact",
        {
            "Main.java": 'void main() { List<String> values = List.of("ok"); IO.println(values); }'
        },
    )
    yield Case(
        "module-import-compact-nested",
        {
            "Main.java": """enum Day { MON, TUE }
                record Entry(Day day, int n) {}
                List<Entry> entries = List.of(new Entry(Day.MON, 3));
                void main() { IO.println(new Group().pick()); }
                class Group { Entry pick() { return entries.getFirst(); } }
            """
        },
    )
    yield Case(
        "module-import-compact-package",
        {"Main.java": "package p; void main() {}"},
        None,
        "implicit.class.should.not.have.package.declaration",
    )
    yield Case(
        "module-import-ambiguous",
        {
            "C.java": "import module java.base; import module java.desktop; class C { List list; }"
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "module-import-missing",
        {"C.java": "import module bogus; class C {}"},
        None,
        "import.module.not.found",
    )
    yield Case(
        "module-import-unreadable",
        {
            "module-info.java": "module example {}",
            "p/C.java": "package p; import module java.sql; class C {}",
        },
        None,
        "import.module.does.not.read",
    )
