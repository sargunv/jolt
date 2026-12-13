"""Small compile-only inputs for javac byte and diagnostic parity."""

from itertools import product

from cases import ROOT, Case, lower_bound_case, lowering
from flow_cases import projections, protected_switches
from generic_cases import nested_diamonds, supplier_exception_cases
from integration_cases import bounded_record_patterns
from serialization_cases import serialization_cases


def slots(name, body):
    source = f"""class Slots {{
    static int f(int n) {{
{body}
        return n;
    }}
}}
"""
    return Case(f"slots-{name}", {"Slots.java": source}, None)


def retype():
    yield Case(
        "retype-inferred-bound",
        {
            "Lower.java": """class Lower {
    interface Item {}
    static class Base {}
    static class A extends Base implements Item {}
    static class B extends Base implements Item {}
    static class Box<V> { V value; V get() { return value; } }
    static <T> T choose(T a, T b) { return b; }
    static <T, S extends T> T pick(S a, T b) { return b; }
    static <T, S extends T> T read(Box<S> a, T b) { return b; }
    static <T, S extends T, R extends S> T chain(R a, T b) { return b; }
    Item method(Box<A> a, B b) { return choose(a.get(), b); }
    Item explicit(Box<A> a, B b) { return Lower.<Item>choose(a.get(), b); }
    Item direct(A a, Box<B> b) { return pick(a, b.value); }
    Item equality(Box<A> a, Box<B> b) { return read(a, b.value); }
    Item transitive(A a, Box<B> b) { return chain(a, b.value); }
}
"""
        },
        None,
    )
    yield Case(
        "retype-secondary-bounds",
        {
            "Bounds.java": """class Bounds<T extends Object & AutoCloseable> {
    T field;
    T read() { return field; }
    static void take(AutoCloseable c) {}
    void pass(T t) { take(t); take(field); take(read()); }
    AutoCloseable ret(T t) { return t; }
    AutoCloseable cast(T t) { return (AutoCloseable) t; }
    AutoCloseable choose(T t, boolean b) { return b ? t : field; }
    void call(T t) throws Exception { t.close(); }
    AutoCloseable select(int n, T t) {
        return switch (n) { case 1 -> t; default -> read(); };
    }
    void argument(int n, T t) {
        take(switch (n) { case 1 -> t; default -> field; });
    }
}
"""
        },
        None,
    )
    yield Case(
        "retype-array-casts",
        {
            "Arrays.java": """class Arrays {
    Object[] widen(String[] x) { return (Object[]) x; }
    Object[] assign(String[] x) { return x; }
    Object[] identity(Object[] x) { return (Object[]) x; }
    CharSequence[] widen2(String[] x) { return (CharSequence[]) x; }
    Cloneable widen3(String[] x) { return (Cloneable) x; }
    Object[] narrow(Object x) { return (Object[]) x; }
    Object[][] dim(String[][] x) { return (Object[][]) x; }
    Object[] erased(java.util.List<String[]> x) { return (Object[]) x.get(0); }
}
"""
        },
        None,
    )
    yield Case(
        "qualifier-null-checks",
        {
            "Outer.java": """import java.util.function.Supplier;
class Outer {
    String name() { return "name"; }
    Supplier<String> self() { return this::name; }
    Supplier<String> parens() { return (this)::name; }
    Supplier<String> allocation() { return new Outer()::name; }
    Supplier<String> method(Outer o) { return o::name; }
    Inner one() { return this.new Inner(); }
    Inner two() { return new Outer().new Inner(); }
    Inner three(Outer o) { return o.new Inner(); }
    class Inner {
        Supplier<String> ref() { return Outer.this::name; }
        Inner make() { return Outer.this.new Inner(); }
    }
}
"""
        },
        None,
    )
    yield Case(
        "retype-explicit",
        {
            "Convert.java": """import java.util.List;
class Convert {
    interface Tag {}
    java.util.Date convert(List<java.util.Date> dates) {
        List<Tag> tags = (List<Tag>) (List<?>) dates;
        return (java.util.Date) tags.get(0);
    }
}
"""
        },
        None,
    )
    yield Case(
        "retype-stores",
        {
            "Store.java": """import java.util.List;
class Store<T> {
    T field;
    void set(Store<String> a, Store<String> b) { a.field = b.field; }
    Object assign(Store<String> a, List<String> xs) { return a.field = xs.get(0); }
    String narrow(Store<String> a, List<String> xs) { return a.field = xs.get(0); }
    Object select(int i, List<String> xs) {
        return switch (i) { case 0 -> xs.get(0); default -> "x"; };
    }
}
"""
        },
        None,
    )
    yield Case(
        "boolean-negation",
        {
            "Negate.java": """class Negate {
    boolean flag(boolean f) { return !f; }
    boolean boxed(Boolean b) { return !b; }
    boolean guard(boolean f, int n) { return !(f && n < 0); }
    boolean inverse(int n) { return !(n == 0); }
}
"""
        },
        None,
    )
    yield Case(
        "retype-consumers",
        {
            "Read.java": """import java.util.List;
class Read<T> {
    T field;
    Object get(List<String> xs) { return xs.get(0); }
    Object field(Read<String> r) { return r.field; }
    CharSequence widen(List<String> xs) { return xs.get(0); }
    CharSequence cast(Read<String> r) { return (CharSequence) r.field; }
    Object up(List<String> xs) { return (Object) xs.get(0); }
    Object choose(boolean b, List<String> xs, Read<String> r) {
        return b ? xs.get(0) : r.field;
    }
    boolean test(List<String> xs) { return xs.get(0) instanceof String; }
    boolean same(List<String> xs, Read<String> r) { return xs.get(0) == r.field; }
    boolean empty(List<String> xs) { return xs.get(0) == null; }
    Object copy(String[] a) { return a.clone(); }
    String[] copyTyped(String[] a) { return a.clone(); }
    void ignore(List<String> xs) { xs.get(0); }
}
"""
        },
        None,
    )
    yield Case(
        "retype-arguments",
        {
            "Args.java": """import java.util.List;
class Args<T> {
    T field;
    static <U> Object pass(U value) { return value; }
    static Object take(Object value) { return value; }
    static Object take(Object x, CharSequence y) { return y; }
    static Object first(Object... args) { return args[0]; }
    static <U> U id(U u) { return u; }
    Object plain(List<String> xs) { return take(xs.get(0)); }
    Object many(List<String> xs, Args<String> a) { return take(a.field, xs.get(0)); }
    Object generic(List<String> xs) { return pass(xs.get(0)); }
    Object spread(List<String> xs, Args<String> a) { return first(xs.get(0), a.field); }
    Object nested(String s) { return take(id(s)); }
    int receiver(List<String> xs) { return xs.get(0).length(); }
}
"""
        },
        None,
    )
    yield Case(
        "retype-operators",
        {
            "Ops.java": """import java.util.List;
class Ops {
    String text(List<String> xs) { return "s=" + xs.get(0); }
    String number(List<Integer> xs) { return "i=" + xs.get(0); }
    String reference(List<Runnable> xs) { return xs.get(0) + "!"; }
    long wide(List<Integer> xs) { return xs.get(0); }
    int sum(List<Integer> xs) { return xs.get(0) + xs.get(1); }
    boolean equals(List<Integer> xs) { return xs.get(0) == 1; }
}
"""
        },
        None,
    )


def bridges():
    yield Case(
        "bridge-contract-order",
        {
            "Derived.java": """interface Top<T> { T first(); T second(); }
interface Left<T> extends Top<T> { T left(); }
interface Right<T> extends Top<T> { T right(); }
abstract class Base<T> implements Left<T> { abstract T value(); }
abstract class Mid<T> extends Base<T> implements Right<T> { abstract T middle(); }
interface Extra<T> { T extra(); }
@Deprecated
final
class Derived extends Mid<String> implements Extra<String> {
    public String first() { return "a"; }
    public String second() { return "b"; }
    public String left() { return "c"; }
    public String right() { return "d"; }
    public String value() { return "e"; }
    public String middle() { return "f"; }
    public String extra() { return "g"; }
}
"""
        },
        None,
    )
    yield Case(
        "bridge-super-qualifier",
        {
            "Visible.java": """interface Text { CharSequence text(); }
class Grand {
    public String text() { return ""; }
    public int value() { return 1; }
}
interface Value { int value(); String text(); }
class Mid extends Grand implements Value {}
public class Visible extends Mid implements Text {}
"""
        },
        None,
    )
    yield Case(
        "bridge-attributes",
        {
            "Source.java": """import java.lang.annotation.*;
@Retention(RetentionPolicy.RUNTIME)
@Target({ElementType.METHOD, ElementType.PARAMETER, ElementType.TYPE_USE})
@interface Mark { int value(); }
interface Source<T> { T copy(T input) throws Exception; }
@Deprecated
interface Words extends Source<String> {
    @Deprecated @Mark(1)
    default String copy(@Mark(2) final String input) { return input; }
}
"""
        },
        None,
    )
    yield Case(
        "bridge-anonymous",
        {
            "Make.java": """interface Source<T> { T read(); }
class Make {
    Source<String> make() {
        return new Source<String>()
        {
            public String read() { return ""; }
        };
    }
}
"""
        },
        None,
    )
    yield Case(
        "bridge-enum-methods",
        {
            "Compare.java": """enum Compare implements java.util.Comparator<String> {
    INSTANCE;
    public int compare(String a, String b) { return a.compareTo(b); }
    Runnable task() { return () -> {}; }
}
"""
        },
        None,
    )
    yield Case(
        "bridge-exception-order",
        {
            "Child.java": """interface Left<T> { T value() throws java.io.IOException; }
interface Right<T> { T value() throws java.lang.ReflectiveOperationException; }
abstract class Grand<T> implements Left<T> {}
abstract class Mid<T> extends Grand<T> implements Right<T> {}
class Child extends Mid<String> {
    public String value() { return ""; }
}
"""
        },
        None,
    )


def loops():
    yield Case(
        "branch-resolution",
        {
            "Branch.java": """class Branch {
    static int loop(int i) {
        while (i > 0) {
            if (--i == 1) break;
        }
        return i;
    }
    static int step(int i) {
        for (; i > 0; i--) {
            int j = i;
            if (j == 1) continue;
        }
        return i;
    }
    static int shared(int i) {
        for (; i > 0; i--) {
            if (i == 1) continue;
        }
        return i;
    }
    static int switchEnd(int i) {
        switch (i) {
            case 1: i++; break;
            default: i--; break;
        }
        return i;
    }
    static int switchLocal(int i) {
        switch (i) {
            case 1: i++; break;
            default: { int j = i; i = j + 1; break; }
        }
        return i;
    }
    static int tryEnd(int i) {
        try {
            if (i < 0) return i;
        } catch (Exception e) {
            return -1;
        }
        return 0;
    }
    static int tryNext(int i) {
        if (i > 0) {
            try {
                i++;
            } catch (Exception e) {
                throw e;
            }
        } else {
            i--;
        }
        return i;
    }
    static int tryLoop(int i) {
        try {
            while (i > 0) {
                if (i-- < 2) return -1;
            }
            return i;
        } catch (Exception e) {
            return -2;
        }
    }
    static int switchScope(int i) {
        switch (i) {
            case 1: i++; break;
            default: int j = i; i = j + 1; break;
        }
        return i;
    }
    static int continueBack(Iterable<Integer> values) {
        int sum = 0;
        for (int i : values) {
            int x;
            if (i < 0) x = -i;
            else if (i > 0) {
                int y = i + 1;
                if (y > 2) x = y; else x = i;
            } else continue;
            sum += x;
        }
        return sum;
    }
    static int thenContinue(int n) {
        while (n > 0) {
            n--;
            if (n == 10) {
                n--;
            }
            continue;
        }
        return n;
    }
    static int thenBreak(int n) {
        while (n > 0) {
            if (n == 10) {
                n--;
            }
            break;
        }
        return n;
    }
}
"""
        },
        None,
    )
    yield Case(
        "branch-empty-try",
        {
            "Empty.java": """class Empty {
    static int plain(int n) {
        try { int x; } catch (Exception e) { return 1; }
        return n;
    }
    static int complete(int n) {
        try { int x; } finally { n++; }
        return n;
    }
    static int nested(int n) {
        try { try { int x; } catch (Exception e) { n++; } } catch (Exception e) { return 1; }
        return n;
    }
    static int constant(int n) {
        try { if (true) {} } catch (Exception e) { return 1; }
        return n;
    }
    static int constantFinally(int n) {
        try { if (true) {} } finally { n++; }
        return n;
    }
}
"""
        },
        None,
    )
    yield Case(
        "enhanced-for-lifetimes",
        {
            "Lifetimes.java": """import java.lang.annotation.*;
import java.util.List;
@Target(ElementType.TYPE_USE) @interface Mark {}
class Lifetimes {
    static int sum(List<Integer> list, int[] array) {
        int n = 0;
        for (@Mark int x : list) {
            n += x;
            if (n > 0) n--;
        }
        for (@Mark int x :
                array) {
            if (x < 0) continue;
            n += x;
            if (n > 0) n--;
        }
        return n;
    }
}
"""
        },
        None,
    )
    yield Case(
        "enhanced-for-erasure",
        {
            "Elements.java": """import java.util.List;
class Elements {
    static int sum(List<List<String>> groups, List<Integer> values) {
        int n = 0;
        for (Object value : groups
                .get(0)) n += value.hashCode();
        for (Number value : values) n += value.intValue();
        for (long value : values) n += value;
        return n;
    }
}
"""
        },
        None,
    )
    yield Case(
        "loop-header-frames",
        {
            "First.java": """import java.util.List;
class First {
    static int find(List<Integer> values, int[] defaults) {
        for (int x : values) return x;
        for (int x : defaults) return x;
        return -1;
    }
    static int read(int n) {
        while (n > 0) return n;
        return 0;
    }
}
"""
        },
        None,
    )
    yield Case(
        "loop-positions",
        {
            "Positions.java": """class Positions {
    static int f(int n) {
        int
            a = n,
            b = a;
        for (int i = 0;
                i
                < b;
                i++) n--;
        while (
                n > 0) {
            int before = n;
            n = before - 1;
        }
        do {
            n--;
        } while (
                n > 0);
        return n;
    }
}
"""
        },
        None,
    )
    yield Case(
        "loop-pending-branches",
        {
            "Jumps.java": """class Jumps {
    static int f(int n) {
        while (n > 0) {
            n--;
            if (n > 2) n--;
        }
        while (n < 0) {
            int before = n;
            if (before < 0) n++;
        }
        return n;
    }
}
"""
        },
        None,
    )


def warnings():
    yield Case(
        "warning-unchecked-generic-override",
        {
            "Migration.java": """abstract class Tree {
    abstract <T extends Tree> T copy();
}

class Migration extends Tree {
    @Override Migration copy() { return this; }
}
"""
        },
        None,
    )
    yield Case(
        "warning-unchecked-raw-override",
        {
            "RawResults.java": """import java.util.List;

interface Store {
    List<String> names();
    List<?> values();
}

class RawResults implements Store {
    public List names() { return null; }
    public List values() { return null; }
}
"""
        },
        None,
    )
    yield Case(
        "warning-unchecked-generic-throws",
        {
            "ThrowsOverride.java": """abstract class Base {
    abstract <T extends Exception> T make() throws T;
}

class ThrowsOverride extends Base {
    RuntimeException make() { return null; }
}
"""
        },
        None,
    )
    yield Case(
        "warning-override-suppressions",
        {
            "NoWarnings.java": """import java.util.*;

abstract class Parent {
    abstract <T> String text();
    abstract List<?> names();
    abstract List<String> strings();
    @Deprecated(forRemoval = true) abstract void use();
}

@SuppressWarnings("unchecked")
class NoWarnings extends Parent {
    String text() { return ""; }
    List names() { return null; }
    List strings() { return null; }
    @SuppressWarnings("removal") void use() {}
}
"""
        },
        None,
    )
    yield Case(
        "warning-deprecated-override",
        {
            "OldAPI.java": """abstract class API {
    @Deprecated abstract Object get();
    @Deprecated abstract void set(Object value);
}
class OldAPI extends API {
    Object get() { return null; }
    void set(Object value) {}
}
"""
        },
        None,
    )
    yield Case(
        "warning-removal-override",
        {
            "ImplicitOverride.java": """class ImplicitOverride {
    @Override protected void finalize() throws Throwable {
        super.finalize();
    }
}
class ChildOverride extends ImplicitOverride {
    @Override protected void finalize() {}
}
"""
        },
        None,
    )
    yield Case(
        "warning-removal-method-reference",
        {
            "MethodRef.java": """import java.util.function.Consumer;

interface Old {
    @Deprecated(forRemoval = true) void use();
}

class MethodRef implements Old {
    Consumer<Old> action = Old::use;
    public void use() {}
}
"""
        },
        None,
    )
    yield Case(
        "warning-removal-multiple-interfaces",
        {
            "Reversed.java": """interface A {
    @Deprecated(forRemoval=true) void x();
}
interface B {
    @Deprecated(forRemoval=true) void x();
}
class Multiple implements B,A {
    public void x() {}
}
"""
        },
        None,
    )
    yield Case(
        "warning-deprecated-constructor-reference",
        {
            "ConstructorRef.java": """import java.net.*;

interface Factory {
    URL create(String text) throws MalformedURLException;
}

class ConstructorRef {
    static Factory factory = URL::new;
}
"""
        },
        None,
    )
    yield Case(
        "warning-inexact-varargs",
        {
            "Varargs.java": """class Varargs {
    static void log(Object... values) {}
    static String[] lines() { return null; }

    @SuppressWarnings({"varargs", "unchecked"})
    void run(String[] a, String[][] grid) {
        log(a);
        log((lines()));
        log(lines());
        log(Varargs.lines());
        log(grid[0]);
        log(new String[1]);
        log(null);
        log((Object[]) a);
        log((Object) a);
        log(1, 2, 3);
    }
}
"""
        },
        None,
    )
    yield Case(
        "warning-imports",
        {
            "Imports.java": """import java.security.AccessController;
import java.lang.SecurityManager;
import java.security.AccessController.*;
import static java.security.AccessController.doPrivileged;
import static java.security.AccessController.*;
import sun.misc.Unsafe;
import static sun.misc.Unsafe.getUnsafe;
import sun.misc.Unsafe.*;
import static sun.misc.Unsafe.*;
import sun.reflect.ReflectionFactory;
class Imports {}
"""
        },
        None,
    )
    yield Case(
        "warning-internal-api",
        {
            "Warnings.java": """import java.security.AccessController;
import java.security.PrivilegedAction;
import sun.misc.Unsafe;

@SuppressWarnings({"removal", "all"})
class Warnings {
    Unsafe raw;
    Class<?> ref() { return Unsafe.class; }
    Unsafe use(Unsafe u) { return (Unsafe) u; }
}

class Client {
    Object privileged() {
        return AccessController.doPrivileged(
                (PrivilegedAction<Unsafe>) () -> Unsafe.getUnsafe());
    }

    int offset(sun.misc.Unsafe value) {
        return value.arrayBaseOffset(byte[].class);
    }
}
"""
        },
        None,
    )
    yield Case(
        "warning-generic-removal",
        {
            "Generic.java": """import java.util.Map;

class API<A> {
    @Deprecated(forRemoval = true)
    <T, U> void consume(Map<? extends T, U> values, A arg, T... rest) {}
}
class Generic {
    void consume(API<String> api, Map<Integer, String> map) {
        api.consume(map, "value", 1);
    }
}
"""
        },
        None,
    )
    yield Case(
        "warning-constructor-reference",
        {
            "Factory.java": """import java.util.LinkedHashMap;
import java.util.Map;
import java.util.function.Function;
import java.util.stream.Collector;
import java.util.stream.Collectors;

class Factory {
    static <T, K, V> Collector<T, ?, Map<K, V>> collect(
            Function<? super T, ? extends K> keys, Function<? super T, ? extends V> values) {
        return Collectors.collectingAndThen(
                Collectors.toMap(keys, values, (first, second) -> first, LinkedHashMap::new),
                Map::copyOf);
    }
}
"""
        },
        None,
    )
    yield Case(
        "warning-functional-bound",
        {
            "Binding.java": """import java.util.List;
class Binding {
    interface Handler<T> { void run(T value); }
    static <T extends List<String>> void submit(Handler<T> task) {}
    static void test() { submit((List values) -> {}); }
}
"""
        },
        None,
    )
    yield Case(
        "warning-reifiable-bound",
        {
            "Any.java": """import java.util.List;
class Any {
    interface Handler<T> { void run(T value); }
    static <T extends List<?>> void submit(Handler<T> task) {}
    static <T extends List<?>> void take(T value) {}
    static void test(List raw) {
        submit((List v) -> {});
        take(raw);
    }
}
"""
        },
        None,
    )
    yield Case(
        "warning-import-completion",
        {
            "First.java": """class First { Last field; }
""",
            "Middle.java": """import static java.security.AccessController.doPrivileged;
class Middle {}
""",
            "Last.java": """import sun.misc.Unsafe;
class Last {}
""",
        },
        None,
    )


def line_numbers():
    yield Case(
        "line-hoisted-bindings",
        {
            "Bindings.java": """class Bindings {
    Object value;
    Object get() { return value; }

    boolean test(Object key) {
        return (key instanceof String text &&
                text.length() > 1 &&
                text.length() < 100);
    }

    boolean conditional(Object key) {
        if (key != null &&
                key instanceof String name &&
                get()
                    instanceof String actual) {
            return name.equals(actual);
        }
        return false;
    }

    boolean nested(Object key) {
        return key != null
                && java.util.stream.Stream.of(key).anyMatch(x -> x instanceof String s);
    }
}
"""
        },
        None,
    )
    yield Case(
        "line-switch-joins",
        {
            "Joins.java": """class Joins {
    enum Color { RED, BLUE }
    int n;
    int choose(int i, String s, Color c) {
        switch (i) {
            case 0 -> {
                n++;
            }
            case 1 -> {
            }
            default -> n--;
        }
        int a = switch (i) {
            case 0 -> n;
            default -> 1;
        };
        int b = switch (s) {
            case "yes" -> 1;
            default -> 2;
        };
        int d = switch (c) {
            case RED -> 1;
            case BLUE -> 2;
        };
        return a + b + d;
    }
}
"""
        },
        None,
    )
    yield Case(
        "line-return-finally",
        {
            "Finish.java": """class Finish {
    int count;
    int read() { return count; }

    int choose(boolean ready) {
        try {
            return ready
                    ? 5
                    : read();
        } finally {
            count++;
        }
    }

    void skip(boolean done) {
        if (done) {
            ;
        } else {
            count++;
        }
    }
}
"""
        },
        None,
    )
    yield Case(
        "line-enhanced-for-receiver",
        {
            "Scan.java": """class Scan {
    int[] values() { return null; }
    Iterable<String> words() { return null; }

    int count() {
        int n = 0;
        for (int v : this
                .values()) {
            n += v;
        }
        for (String s : this
                .words()) {
            n += s.length();
        }
        return n;
    }
}
"""
        },
        None,
    )
    yield Case(
        "implicit-invocation-positions",
        {
            "Box.java": """class Box {
    int n;
    static Object[] all(Object... args) { return args; }
    static Object[] mixed(Box b, Integer[] values, int x) {
        return all(
            b
                .n,
            (x
                + 1),
            x
                + 3,
            7,
            values
                [0] + x);
    }
    static long sum(Integer left, Long right) {
        return
            left +
            right;
    }
    static Integer assign(int x) {
        Integer a =
            x;
        return
            a + 1;
    }
    static int cast(Object o) {
        return (int)
            o;
    }
    static int negate(Integer i) {
        return -
            i;
    }
    static boolean cmp(Integer a, Long b) {
        return
            a <
            b;
    }
}
"""
        },
        None,
    )
    yield Case(
        "null-check-positions",
        {
            "Checks.java": """import java.util.function.*;
class Checks {
    final int number = 5;
    class Member {}
    static int read(Checks c) {
        return
            c.number;
    }
    static Supplier<Integer> ref(String s) {
        return
            s::length;
    }
    static Object make(Checks c) {
        return
            c.new Member();
    }
}
"""
        },
        None,
    )
    yield Case(
        "switch-statement-positions",
        {
            "Dispatch.java": """class Dispatch {
    void call(int i) {}
    void run(int i) {
        switch (i) {
            case 0 -> call(2);
            case 1 -> call(
                3);
            default -> throw new IllegalArgumentException();
        }
    }
}
"""
        },
        None,
    )
    yield Case(
        "pending-branch-positions",
        {
            "Branches.java": """class Branches {
    static int run(int n) {
        int total = 0;
        for (int i = 0; i < n; i++) {
            if (i < 4) {
                if (i > 0) {
                    total++;
                }
                continue;
            }
            try {
                total += 50 / (i - 4);
            } catch (ArithmeticException ex) {
                total--;
            }
        }
        return total;
    }
    public static void main(String[] args) { System.out.println(run(10)); }
}
"""
        },
        "Branches",
    )
    yield Case(
        "invocation-positions",
        {
            "Calls.java": """class Parent {
    Parent(int n) {}
}
class Calls extends Parent {
    Calls(int n) {
        super(
            Math.abs(n));
    }
    static int f(int n) { return n; }
    static int nested(int n) {
        return f(
            f(
                f(n)
            )
        );
    }
    static int receivers(String s) {
        return s
            .trim()
            .substring(
                    f(2))
            .length();
    }
    static int varargs(int n) {
        return String.format("%s: %s", f(n),
                      Math.abs(n)).length();
    }
    static int clone(int[] ns) {
        return ns
             .clone()
             .length;
    }
    static int parens(int n) {
        return f
              (Math
              .abs
              (n));
    }
}
"""
        },
        None,
    )
    yield Case(
        "conditional-positions",
        {
            "Choice.java": """class Choice {
    static int select(int n) {
        return
            n
                > 5 ?
            n
                + 3 :
            n
                - 2;
    }
    static int select(boolean b, int n) {
        return
            b
                && n < 4 ?
            n :
            2;
    }
    static int pruned(int n) {
        int y =
            false ?
            n :
            n + 1;
        return
            true ?
            y + 3 :
            n;
    }
}
"""
        },
        None,
    )


def initializers():
    yield Case(
        "assertion-constructor-block",
        {
            "Guard.java": """// class declaration on line 2
class Guard {
    {
        touch();
    }
    void touch() {
        assert false;
    }
}
"""
        },
        None,
    )
    yield Case(
        "field-assignment-lines",
        {
            "Fields.java": """class Fields {
    @Deprecated
    static int
        a = 1,
        b =
            Math.abs(a);
    @Deprecated
    int
        x = 3,
        y =
            Math.abs(x);
    static int
        z =
            Math.abs(b);
    static final int UNUSED = 7;
}
"""
        },
        None,
    )
    yield Case(
        "nested-constructor-lines",
        {
            "Nested.java": """class Nested {
    @Deprecated
    class Member {
        int a = 1;
    }
    class Explicit {
        int a = 2;
        Explicit() {
        }
    }
    static class StaticMember {
        int a = 1;
    }
    Object make() {
        return new Object()
        {
            int a = 2;
        };
    }
    static Object local(int n) {
        class Local {
            int x = n;
        }
        return new Local();
    }
    static Object capture(int n) {
        return new Object()
        {
            int a = n;
        };
    }
    static Object omitted() {
        return new Object()
        {
            int a = 4;
            static int b = 5;
        };
    }
}
"""
        },
        None,
    )
    yield Case(
        "enum-initializer-lines",
        {
            "Choice.java": """@Deprecated
enum Choice {
    @Deprecated
    A
    {
        int a = 1;
    },
    B
    {
        int b = 2;
    };
    @Deprecated
    int c = 3;
    static int d = 4;
}
"""
        },
        None,
    )
    yield Case(
        "enum-block-lines",
        {
            "Extras.java": """// comment
@Deprecated
enum Extras {
    @Deprecated
    A
    {
        void test() { assert false; }
    };
    {
        touch();
    }
    void touch() {}
}
"""
        },
        None,
    )
    yield Case(
        "assertion-flag-lines",
        {
            "Flags.java": """@Deprecated
class Flags {
    static int i = 2;
    void test(boolean b) {
        assert b;
    }
    static class Inner {
        void check(boolean b) {
            assert b;
        }
    }
    Object nested() {
        return new Object()
        {
            void test() {
                assert false;
            }
        };
    }
}
interface Spec {
    default void run(boolean b) {
        assert b;
    }
}
"""
        },
        None,
    )
    yield Case(
        "block-initializer-lines",
        {
            "Blocks.java": """class Blocks {
    {
        touch();
    }
    static {
        touch();
    }
    static void touch() {}
}

class Plain {
    {
        touch();
    }
    void touch() {}
}

enum EnumBlocks {
    A,
    B;
    {
        touch();
    }
    void touch() {}
}
"""
        },
        None,
    )


def type_tests():
    yield Case(
        "pattern-local",
        {
            "Local.java": """class Local {
    int parameter(Object value) {
        if (value instanceof String text) return text.length();
        return 0;
    }
    boolean parens(Object value) {
        return (((value))) instanceof String text && text.isEmpty();
    }
    int local(Object input) {
        Object value = input;
        if (value instanceof int[] data) return data.length;
        return -1;
    }
    boolean unnamed(Object value) {
        if (value instanceof String _) return true;
        return false;
    }
    int widen(String value) {
        if (value instanceof CharSequence text) return text.length();
        return -1;
    }
}
"""
        },
        None,
    )
    yield Case(
        "pattern-effects",
        {
            "Effects.java": """class Effects {
    Object value;
    int field() {
        if (value instanceof String s) return s.length();
        return -1;
    }
    int call() {
        if (toString() instanceof String s) return s.length();
        return -1;
    }
    int assign(Object o) {
        Object p;
        if ((p = o) instanceof String s) return s.length();
        return p.hashCode();
    }
    int array(Object[] items, int i) {
        if (items[i++] instanceof String s) return s.length();
        return i;
    }
}
"""
        },
        None,
    )
    yield Case(
        "pattern-erased",
        {
            "Erased.java": """import java.util.List;
class Erased {
    int generic(List<String> values) {
        if (values.get(0) instanceof String s) return s.length();
        return -1;
    }
    int chained(Object value) {
        if (value instanceof CharSequence cs && cs instanceof String s) return s.length();
        return -1;
    }
}
"""
        },
        None,
    )
    yield Case(
        "pattern-binding-scope",
        {
            "Scope.java": """class Scope {
    int sequence(Object p) {
        if (p instanceof String s) return s.length();
        if (p instanceof Number n) return n.intValue();
        return 0;
    }
    int keep(Object p, Object q) {
        if (!(p instanceof String s)) return -1;
        if (q instanceof String n) return n.length();
        return s.length();
    }
}
"""
        },
        None,
    )


def trans_types_and_flow():
    yield Case(
        "conditional-standalone-boxing",
        {
            "Boxes.java": """class Boxes {
    Object mixed(boolean b) { return b ? true : 1; }
    Comparable<?> boxed(boolean b) { return b ? Boolean.TRUE : Integer.valueOf(1); }
    Comparable<?> nullable(boolean b) { return b ? null : 1; }
}
"""
        },
        None,
    )
    yield Case(
        "loop-back-edge-chains",
        {
            "Loops.java": """class Loops {
    int dead(int n) {
        while (n > 0 && false) { if (n-- > 0) break; }
        return n;
    }
    int pending(int n) {
        while (n > 0) { if (n-- > 0) continue; break; }
        return n;
    }
    void bindings(Object x) {
        while (x instanceof String s) { System.out.println(s); x = null; }
        for (int i = 0; !(x instanceof String s); i++) x = "after";
        System.out.println(s);
    }
}
"""
        },
        None,
    )
    yield Case(
        "reference-super-constructor",
        {
            "Outer.java": """import java.util.function.IntSupplier;
class Parent { int id() { return 42; } }
class Outer extends Parent {
    class Inner {
        Inner() {
            IntSupplier before = Outer.super::id;
            super();
            IntSupplier after = Outer.super::id;
            System.out.println(before.getAsInt() + after.getAsInt());
        }
    }
}
"""
        },
        None,
    )
    yield Case(
        "reference-secondary-inherited",
        {
            "Read.java": """import java.util.function.*;
class Read {
    interface Left {}
    interface Base<T> { T read(); }
    interface Right extends Base<String> { String join(String... args); }
    static <T extends Left & Right> Supplier<String> inherited(T t) { return t::read; }
    static <T extends Left & Right> BinaryOperator<String> adapted(T t) { return t::join; }
    static BinaryOperator<String> cast(Object t) { return ((Left & Right) t)::join; }
}
"""
        },
        None,
    )
    yield Case(
        "functional-throws-correlated-inputs",
        {
            "Entry.java": """import java.io.IOException;
class Entry {
    interface Task<E extends Exception> { void run() throws E; }
    interface Handler<E> { void accept(E e); }
    static void checked() throws IOException {}
    static void handle(Throwable e) {}
    static <E extends Exception> void both(Task<E> t, Handler<E> h) {}
    static <E extends Exception> void reverse(Handler<E> h, Task<E> t) {}
    static void test() {
        both(() -> { throw new IOException(); }, e -> System.out.println(e.getMessage()));
        both(Entry::checked, Entry::handle);
        reverse(e -> System.out.println(e.getMessage()), Entry::checked);
    }
}
"""
        },
        None,
    )
    for name, target, expression, error in (
        ("unchecked", "E", "Entry::get", None),
        (
            "override",
            "java.io.IOException",
            "() -> null",
            "override.meth.doesnt.throw",
        ),
    ):
        yield Case(
            f"functional-throws-{name}",
            {
                "Entry.java": f"""class Entry {{
    interface Wide {{ Integer get() throws Throwable; }}
    interface Narrow<E extends Throwable> {{ Object get() throws E; }}
    interface Both<E extends Throwable> extends Wide, Narrow<E> {{}}
    static Integer get() {{ return 1; }}
    <E extends Throwable> void f() {{ Both<{target}> callback = {expression}; }}
}}
"""
            },
            None,
            error,
        )


def capture_order():
    yield Case(
        "local-nested-arguments",
        {
            "Order.java": """class Order {
    static void run(int x, long y, double z) {
        class A { A(long n) { System.out.println(x + n); } }
        class B { B(double d) { System.out.println(y + d); } long k() { return y; } }
        Runnable r = () -> new A(new B(z).k());
        r.run();
    }
}
"""
        },
        None,
    )
    yield Case(
        "qualified-super-assignment",
        {
            "Outer.java": """class Parent {
    int n = 1, m = 2;
    short s = 3;
    long l = 5;
    byte b = 7;
    char c = 'a';
    boolean flag;
}
class Outer extends Parent {
    class Inner {
        void run() {
            Outer.super.l += 2L;
            System.out.println(Outer.super.l <<= 3L);
            System.out.println(Outer.super.b -= 4.2);
            System.out.println(Outer.super.s *= 3);
            System.out.println(Outer.super.c += 2L);
            System.out.println(Outer.super.n /= 1.5f);
            System.out.println(Outer.super.flag ^= true);
            System.out.println(Outer.super.n += Outer.super.m++);
            System.out.println(Outer.super.n += (Outer.super.n = 4));
        }
    }
}
"""
        },
        None,
    )


def deferred_inputs():
    # An implicit parameter must be solved before its own return is checked.
    # An independent result, a target or a sibling can supply the constraint.
    for name, expr in (
        ("implicit", "x -> src"),
        ("var", "(var x) -> src"),
        ("block", "x -> { return src; }"),
        ("paths", "x -> { if (x == null) return src; return src; }"),
        ("cast", "x -> (Supplier<String>) src"),
        ("conditional", "x -> flag ? src : any"),
        (
            "switch",
            "x -> switch (flag ? 1 : 0) { case 1 -> src; default -> any; }",
        ),
    ):
        yield deferred(
            name, f"var value = pick({expr})", error="prob.found.req"
        )
    for name, witness in (("witness", ""), ("varargs", "...")):
        yield deferred(
            name,
            "var value = Entry.<Object>pick(x -> src)",
            params=f"Function<T, Supplier<T>>{witness} f",
            error="cant.apply.symbol",
        )
    for name, expr in (
        ("target", "Supplier<String> value = pick(x -> src)"),
        ("explicit", "var value = pick((String x) -> src)"),
        ("reference", "var value = pick(Entry::make)"),
        ("nested", 'var value = pick(x -> () -> "ok")'),
    ):
        yield deferred(name, expr)
    for name, variables, params, args, error in (
        ("first-fixed", "T", "Supplier<T> g", "src", None),
        ("first-extends", "T", "Supplier<? extends T> g", "src", None),
        ("first-super", "T", "Supplier<? super T> g", "src", None),
        ("first-producer", "T", "Supplier<T> g", '() -> "ok"', None),
        ("first-independent", "T, U", "Function<U, T> g", 's -> "ok"', None),
        (
            "cycle-first",
            "T, U",
            "Function<T, U> g, Function<U, T> h",
            's -> s, s -> "ok"',
            "prob.found.req",
        ),
    ):
        yield deferred(
            name,
            f"var value = pick(x -> src, {args})",
            params=f"Function<T, Supplier<T>> f, {params}",
            variables=variables,
            error=error,
        )
        yield deferred(
            name.replace("first", "last"),
            f"var value = pick({args}, x -> src)",
            params=f"{params}, Function<T, Supplier<T>> f",
            variables=variables,
            error=error,
        )
    for name, arg, result in (("upper", "U", "T"), ("lower", "T", "U")):
        yield deferred(
            name,
            "var value = pick(x -> src)",
            params=f"Function<{arg}, Supplier<{result}>> f",
            variables="T, U extends T",
            result=result,
            error="prob.found.req",
        )
    for name, a, b in (
        ("forward", "src", "pick(x -> src)"),
        ("reverse", "pick(x -> src)", "src"),
    ):
        yield deferred(
            name,
            f"var value = wrap((String s) -> {{ if (flag) return {a}; return {b}; }})",
            extra="    static <U> U wrap(Function<String, Supplier<U>> fn) { return null; }\n",
        )
    yield Case(
        "intersection-boxing-annotations",
        {
            "Marked.java": """import java.io.Serializable;
class Marked {
    @java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE) @interface Use {}
    static Object box() { return (@Use Serializable & @Use Comparable<Integer>) 42; }
    static Object str() { return (@Use Serializable & @Use Comparable<String>) "text"; }
    static Object empty() { return (@Use Serializable & @Use Comparable<String>) null; }
}
"""
        },
        None,
    )
    yield Case(
        "intersection-bridge-order",
        {
            "Order.java": """class Order {
    interface A<T> { T f(T t); }
    interface B<T extends CharSequence> { T f(T t); }
    interface C { String f(String t); }
    interface S extends A<String> {}
    interface T extends B<String> {}
    interface L extends T, S, C {}
    interface R extends C, S, T {}
    L left = String::trim;
    R right = String::trim;
    Object both = (T & S & C) String::trim;
}
"""
        },
        None,
    )


def deferred(
    name,
    expression,
    *,
    params="Function<T, Supplier<T>> f",
    variables="T",
    result="T",
    extra="",
    error=None,
):
    source = f"""import java.util.function.*;
class Entry {{
    static Supplier<String> src = () -> "abc";
    static Supplier<Object> any = () -> "ok";
    static Supplier<String> make(Object x) {{ return src; }}
    static <{variables}> Supplier<{result}> pick({params}) {{ return null; }}
{extra}    static void test(boolean flag) {{
        {expression};
    }}
}}
"""
    return Case(f"deferred-input-{name}", {"Entry.java": source}, None, error)


def functional_results():
    yield Case(
        "lambda-order-fields",
        {
            "Mixed.java": """import java.util.function.*;
interface Mixed {
    Runnable A = () -> {};
    static Runnable one() { return () -> {}; }
    Runnable B = () -> {};
    default Supplier<Runnable> nested() { return () -> () -> {}; }
    Runnable C = () -> {};
}
""",
            "Repeat.java": """import java.util.function.*;
class Repeat {
    Runnable field = () -> {};
    Repeat() { }
    Repeat(int x) { }
    Repeat(String s) { this(); }
    static Runnable later() { return () -> {}; }
}
""",
        },
        None,
    )
    yield Case(
        "lambda-expression-end",
        {
            "End.java": """import java.util.function.*;
class End {
    static int f(int i) { return i; }
    static IntSupplier s(boolean b) {
        return () -> b
            ? f(1)
            : f(2);
    }
    static IntSupplier t(int i) {
        return () -> i +
            f(2);
    }
    static Runnable run() {
        return () -> System.out
            .println("text");
    }
}
"""
        },
        None,
    )
    yield Case(
        "method-reference-bounds",
        {
            "Adapters.java": """import java.util.function.*;
class Adapters {
    static <T> Consumer<T> ref(Consumer<T> sink) { return sink::accept; }
    static <N extends Number> ToIntFunction<N> toInt() { return Number::intValue; }
    static <N extends Number & Runnable> Consumer<N> run() { return Runnable::run; }
    static <N extends Number & Runnable> ToIntFunction<N> both() { return Number::intValue; }
    static <N extends Number & Runnable> Consumer<N> put() { return Adapters::consume; }
    static void consume(Runnable x) { x.run(); }
    static IntFunction<String[]> array() { return String[]::new; }
    static Function<Integer,String[]> boxed() { return String[]::new; }
    static Function<String[], String[]> cloneRef() { return String[]::clone; }
}
"""
        },
        None,
    )
    yield Case(
        "method-reference-arrays",
        {
            "ArraysOut.java": """import java.util.function.*;
class ArraysOut {
    static IntFunction<Object> plain() { return String[]::new; }
    static IntConsumer discard() { return String[]::new; }
    static Function<String[], Object> cloneRef() { return String[]::clone; }
    static Supplier<String[]> cloneBound(String[] a) { return a::clone; }
    static Consumer<String[]> ignore() { return String[]::clone; }
    static IntFunction<Object> multiline() { return String[]
        ::new; }
}
"""
        },
        None,
    )
    yield Case(
        "method-reference-varargs",
        {
            "AdapterShape.java": """import java.util.function.*;
class AdapterShape {
    static long sum(long... values) { return values.length; }
    static int f(Integer... values) { return values.length; }
    static IntFunction<Long> a() { return AdapterShape::sum; }
    static IntConsumer b() { return AdapterShape::sum; }
    static IntUnaryOperator c() { return AdapterShape::f; }
}
"""
        },
        None,
    )
    yield Case(
        "method-reference-nested",
        {
            "ConstructorRef.java": """import java.util.function.*;
class ConstructorRef {
    class Inner { Inner(int i) {} }
    IntFunction<Inner> a() { return Inner::new; }
    IntFunction<Object> b() { return Inner::new; }
    static Runnable local() {
        class Local { }
        return Local::new;
    }
}
""",
            "SuperRef.java": """import java.util.function.*;
class Base { int f(int n) { return n+1; } }
class SuperRef extends Base {
    IntUnaryOperator get() { return super::f; }
}
""",
        },
        None,
    )
    yield Case(
        "method-reference-protected",
        {
            "lib/Base.java": """package lib;
public class Base {
    protected int plus(int x) { return x+1; }
    protected static int minus(int x) { return x-1; }
}
""",
            "app/Child.java": """package app;
import java.util.function.*;
public class Child extends lib.Base {
    IntUnaryOperator add() { return this::plus; }
    IntUnaryOperator sub() { return Child::minus; }
    ToIntBiFunction<Child, Integer> plain() { return Child::plus; }
    public static void main(String[] args) {
        Child c = new Child();
        System.out.println(c.add().applyAsInt(1) + c.sub().applyAsInt(1) + c.plain().applyAsInt(c, 1));
    }
}
""",
        },
        "app.Child",
    )
    yield Case(
        "sam-mapping",
        {
            "Mapping.java": """import java.util.List;
import java.util.stream.Stream;
class Mapping {
    static int count(List<Integer> numbers) {
        return numbers.stream().map(n -> Integer.toHexString(n)).toList().size();
    }
    static List<Integer> lengths(List<String> words) {
        return words.stream().map(String::length).toList();
    }
    static List<Integer> add(List<Integer> numbers, int offset) {
        return numbers.stream().map(n -> n + offset).toList();
    }
    static Stream<Object> fixed(List<Integer> numbers) {
        return numbers.stream().map(n -> Integer.toHexString(n));
    }
    static Stream<Number> target(List<String> words) {
        return words.stream().map(String::length);
    }
}
"""
        },
        None,
    )
    yield Case(
        "sam-transform",
        {
            "Transform.java": """import java.util.List;
import java.util.function.Function;
class Transform {
    static <A, B> List<B> apply(List<A> values, Function<? super A, B> f) { return null; }
    static int first(List<Integer> values) { return apply(values, n -> n + 1).get(0); }
    static int length(List<String> words) { return apply(words, String::length).get(0); }
    static List<Object> fixed(List<Integer> values) { return apply(values, n -> n + 1); }
    static Number explicit(List<Integer> values) {
        return Transform.<Integer, Number>apply(values, n -> n + 1).get(0);
    }
}
"""
        },
        None,
    )
    yield Case(
        "sam-factories",
        {
            "Factories.java": """import java.util.ArrayList;
import java.util.function.Function;
import java.util.function.Supplier;
class Factories {
    static <T> T make(Supplier<T> supplier) { return supplier.get(); }
    static void consume(Function<String, ? extends Object> f) {}
    static void test() {
        consume(String::length);
        consume(s -> s.length());
        var number = make(() -> 4);
        var array = make(() -> new int[10]);
        var empty = make(() -> null);
        var ref = make(ArrayList::new);
    }
}
"""
        },
        None,
    )
    yield Case(
        "sam-lambdas",
        {
            "Lambdas.java": """import java.util.List;
import java.util.function.Function;
class Lambdas {
    static <R> R map(Function<Integer, ? extends R> f) { return f.apply(0); }
    static Object test(List<String> xs) { return map(i -> xs.get(i)); }
    static void unused(List<String> xs) { map(i -> xs.get(i)); }
    static int size(List<String> xs) { return map(i -> xs.get(i)).length(); }
    public static void main(String[] args) { System.out.println(size(List.of("a"))); }
}
"""
        },
        None,
    )


def resolution():
    yield Case(
        "warning-removal-dollar",
        {
            "Demo.java": """package graph;
class Old$Api {
    @Deprecated(forRemoval=true) static class Old$Type {}
    @Deprecated(forRemoval=true) static void old$Method() {}
}
class Demo {
    Old$Api.Old$Type field;
    void test() { Old$Api.old$Method(); }
}
"""
        },
        None,
    )
    yield Case(
        "ambiguity-method-super",
        {
            "Demo.java": """class Base {
    void f(Object a, String b) {}
}
abstract class Parent extends Base {
    abstract void f(String a, Object b);
}
class Demo extends Parent {
    void f(String a, Object b) {}
    void test() { super.f("", ""); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-method-recovery",
        {
            "Demo.java": """class Demo {
    int f(CharSequence x) { return 1; }
    int f(String x) { return 2; }
    int f(Integer x) { return 3; }
    void test() {
        String s = f(null);
        f(null);
    }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-method-import",
        {
            "Demo.java": """package demo;
import static demo.First.*;
import static demo.Second.*;
class First { static int f(int x) { return x; } }
class Second { static int f(int x) { return x; } }
class Demo { int run() { return f(2); } }
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-method-winner",
        {
            "Demo.java": """class Demo {
    static int f(String s) { return 1; }
    static int f(CharSequence s) { return 2; }
    static int f(java.io.Serializable s) { return 3; }
    public static void main(String[] args) { System.out.println(f(null)); }
}
"""
        },
        "Demo",
    )
    yield Case(
        "conversion-captures",
        {
            "Demo.java": """import java.util.Map;
class Demo {
    void test(Map<? extends Number, ? super Integer> values) {
        Map<String, Integer> map = values;
        Map<String, Integer> again = values;
    }
}
"""
        },
        None,
        "prob.found.req",
    )
    yield Case(
        "conversion-cast",
        {
            "Demo.java": """import java.util.List;
class Demo {
    static class Base {}
    static class Child extends Base {}
    void test(List<? super Base> values) {
        List<Child> list = (List<Child>) values;
        String name = (String) values.size();
    }
}
"""
        },
        None,
        "prob.found.req",
    )
    yield Case(
        "conversion-lambda-return",
        {
            "Demo.java": """import java.util.function.Supplier;
class Demo {
    Supplier<String> a = () -> 1 + 2;
    Supplier<String> b = () -> { return Integer.valueOf(3); };
}
"""
        },
        None,
        "prob.found.req",
    )
    yield Case(
        "ambiguity-symbol-anonymous",
        {
            "Demo.java": """package samples;

class Outer {
    void test() {
        new Object() {
            void f(String key) {}
            void f(Integer value) {}
        }.f(null);
    }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-ctor-generic-inner",
        {
            "Demo.java": """package samples;

class Outer<T> {
    class Pair {
        <X> Pair(T key, X x, String y) {}
        <Y> Pair(T key, Y x, Integer y) {}
    }
    void test(T t) { new Pair(t, 1, null); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-dollar",
        {
            "Demo.java": """package samples;

class Dollar$Class {
    static void pick$1(Dollar$Class d) {}
    static void pick$1(Integer i) {}
    void test() { pick$1(null); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-generic-map",
        {
            "Demo.java": """package samples;

import java.util.Map;

class Dispatch {
    static <K,V> void select(Map<K,? extends V> items, String key) {}
    static <K,V> void select(Map<K,? super V> items, Integer key) {}
    void test() { select(null, null); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-inner-ctor",
        {
            "Demo.java": """package samples;

class Shell {
    class Box {
        Box(String a) {}
        Box(Integer b) {}
    }
    void test() { new Box(null); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-local-class",
        {
            "Demo.java": """package samples;

class Outer {
    void test(int i) {
        class Local {
            Local(String text) { System.out.print(i); }
            Local(Integer number) { System.out.print(i); }
        }
        new Local(null);
    }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-local-member",
        {
            "Demo.java": """package samples;

class Outer {
    void test() {
        class Local {
            class Sub {
                void f(Local key) {}
                void f(Sub value) {}
            }
        }
        new Local().new Sub().f(null);
    }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-nested-ctor",
        {
            "Demo.java": """package samples;

class Shell {
    static class Box {
        Box(String a) {}
        Box(Integer b) {}
    }
    void test() { new Box(null); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-nested-generic",
        {
            "Demo.java": """package samples;

class Parent<T> {
    class Child<U> {}
}
class Dispatch {
    static class Over {
        static <X> void select(Parent<String>.Child<X> key) {}
        static void select(Integer key) {}
    }
    void test() { Over.select(null); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-static-outer",
        {
            "Demo.java": """package samples;

class Shell {
    static class Box {
        Box(Shell shell, String a) {}
        Box(Shell shell, Integer b) {}
    }
    void test() { new Box(this, null); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-varargs",
        {
            "Demo.java": """class Cases {
    static class Key {}
    static void choose(Key[]... names) {}
    static void choose(int[]... names) {}
    void test() { choose(); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-classpath",
        {
            "Demo.java": """class Uses {
    void test() { System.out.print(null); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-varargs-ctor",
        {
            "Demo.java": """class Factory {
    <T> Factory(T key, String... values) {}
    <U> Factory(U key, Integer... values) {}
    void test() { new Factory(1); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-qualified-inner-ctor",
        {
            "Demo.java": """package samples;

class Shell {
    class Box {
        Box(String a) {}
        Box(Integer b) {}
    }
}
class User {
    void test(Shell shell) { shell.new Box(null); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-symbol-qualified-inner-ctor-types",
        {
            "Demo.java": """package samples;

class Shell {
    class Box {
        <T> Box(String a, T b) {}
        <U> Box(Integer b, U c) {}
    }
}
class User {
    void test(Shell shell) { shell.new <Object> Box(null, null); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "warning-removal-inner-constructor",
        {
            "Demo.java": """package app;

class Api {
    class Legacy {
        @Deprecated(forRemoval = true)
        Legacy(String label) {}
    }
}
class Client {
    void create(Api api) { api.new Legacy("old"); }
}
"""
        },
        None,
    )
    yield Case(
        "ambiguity-functional-constructor",
        {
            "Constructor.java": """class Constructor {
    interface Left { void run(); }
    interface Right { void run(); }
    Constructor(Left l) {}
    Constructor(Right r) {}
    static Constructor make() { return new Constructor(() -> {}); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-functional-generic",
        {
            "Generic.java": """class Generic {
    interface Read<T> { int read(T value); }
    interface Map<T, R> { R map(T value); }
    <A> void take(Read<A> r) {}
    <A, B> void take(Map<A, B> m) {}
    void run() { take(x -> 4); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-functional-inherited",
        {
            "Inherited.java": """class Parent {
    interface Listener { void submit(int i); }
    void call(Listener l) {}
}
class Inherited extends Parent {
    interface Sink { void receive(String s); }
    void call(Sink s) {}
    void run() { call(x -> {}); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-functional-later",
        {
            "Later.java": """import java.util.ArrayList;
import java.util.List;

class Later {
    interface Mapper<T, R> { R apply(T x); }
    interface Filter<T, R> extends Mapper<T, R> {}
    interface Task { void execute(); }

    <T, R> void mix(Mapper<T, R> f, List<T> l, ArrayList<T> r, R result) {}
    <T, R> void mix(Filter<T, R> f, ArrayList<T> l, List<T> r, R result) {}

    void run(ArrayList<String> items, Task task, boolean test) {
        mix(s -> () -> {}, items, items, task);
        mix(test ? s -> () -> {} : s -> task, items, items, task);
    }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-functional-localtypes",
        {
            "LocalTypes.java": """class LocalTypes {
    interface Whole { int get(); }
    interface Decimal { double get(); }
    static String show(Whole whole) { return "whole"; }
    static String show(Decimal decimal) { return "decimal"; }

    public static void main(String[] args) {
        System.out.println(show(() -> {
            if (args.length > 0) {
                int x = 3;
                return x;
            }
            double x = 1.5;
            return x;
        }));
    }
}
"""
        },
        "LocalTypes",
    )
    yield Case(
        "ambiguity-functional-recovery",
        {
            "Recovery.java": """class Recovery {
    interface Text { void apply(String s); }
    interface Count { void apply(Integer n); }
    void apply(Text t) {}
    void apply(Count c) {}

    void run() {
        apply(x -> { Integer n = x; });
        apply(x -> {});
    }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-functional-reference",
        {
            "Reference.java": """class Reference {
    interface Parse { int parse(String s); }
    interface Size { int size(String s); }
    void accept(Parse p) {}
    void accept(Size s) {}
    void run() { this.accept(String::length); }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-functional-scope",
        {
            "Scope.java": """class Scope {
    interface Code { char value(); }
    interface Small { byte value(); }
    interface Whole { int value(); }
    void use(Code code) {}
    void use(Small small) {}
    void use(Whole whole) {}

    void run(boolean test) {
        use(() -> 42);
        use(() -> {
            if (test) {
                int x = 4;
                return x;
            }
            int x = 7;
            return x;
        });
    }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-functional-three",
        {
            "Three.java": """class Three {
    interface A { int read(int n); }
    interface B { int read(int n); }
    interface C { int read(int n); }

    void pick(A a) {}
    void pick(B b) {}
    void pick(C c) {}

    void run() {
        pick(x -> x);
        pick((int x) -> x);
    }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-functional-varargs",
        {
            "Varargs.java": """class Varargs {
    interface Narrow { int get(); }
    interface Wide { long get(); }

    void pick(Narrow first, Narrow... rest) {}
    void pick(Wide... all) {}
    void run() {
        pick(() -> 7);
        pick(() -> 7, () -> 8);
        pick(() -> 7, null, () -> 8);
    }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-field-interfaces",
        {
            "Demo.java": """package graph;
interface Side$North { int limit = 5; }
interface South { int limit = 9; }
interface West { int limit = 3; }
class Compass implements Side$North, South, West {
    int min() { return this.limit; }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-field-nested",
        {
            "Demo.java": """class Graph {
    interface Left { int value = 1; }
    interface Right { int value = 2; }
    interface Branch extends Right, Left {}
    static class Root { static int value = 0; }
    static class Leaf extends Root implements Branch {}
    int n = Leaf.value;
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-field-wildcard",
        {
            "Demo.java": """package scopes;
import static scopes.First.*;
import static scopes.Second.*;
import static scopes.First.*;
class First { static int code = 1; }
class Second { static int code = 2; }
class Client { int code() { return code; } }
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-field-named",
        {
            "Demo.java": """package scopes;
import static scopes.First.code;
import static scopes.Second.code;
class First { static int code = 1; }
class Second { static int code = 2; }
class Client { int code() { return code; } }
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-type-intersection",
        {
            "Demo.java": """package graph;
class Root { static class Element {} }
interface Branch { interface Element {} }
class Tree<U extends Root & Branch> {
    U.Element element;
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-type-wildcard",
        {
            "Demo.java": """package scopes;
import static scopes.First.*;
import scopes.Second.*;
class First { static record Key(int index) {} }
class Second { enum Key { NAME } }
class Client { Key key; }
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-type-qualified",
        {
            "Demo.java": """interface Side$Left { class Item {} }
interface Right { class Item {} }
class Pair<T> implements Side$Left, Right {}
class Client {
    Pair<String>.Item item;
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-type-package",
        {
            "Demo.java": """import java.awt.*;
import java.util.*;
class Client { List data; }
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "ambiguity-shared-positive",
        {
            "Demo.java": """package scopes;
import static scopes.Base.*;
import static scopes.Child.*;
class Base { static int code; static int value() { return code; } }
class Child extends Base {}
class Client { int run() { return code + value(); } }
"""
        },
        None,
    )
    yield Case(
        "ambiguity-diamond-positive",
        {
            "Demo.java": """interface Left { class Key {} int code = 2; }
interface One extends Left {}
interface Two extends Left {}
class Both implements One, Two {
    Key key;
    int get() { return code; }
}
"""
        },
        None,
    )
    yield Case(
        "ambiguity-hidden-positive",
        {
            "Demo.java": """interface A { class Key {} }
interface B { class Key {} }
interface Branch extends A, B {}
class Parent { static class Key {} }
class Child extends Parent implements Branch { Key key; }
"""
        },
        None,
    )


def applicability():
    yield Case(
        "apply-method-checks",
        {
            "Demo.java": """class Test<T> {
  static void n(byte x) {}
  void f(String a, int... b) {}
  void foo(int a) {}
  void foo(double a, String b) {}
  void foo(String... b) {}
  <X> void g(String a, X b) {}
  void test() {
    n(123);
    f(12, "foo");
    f("", "foo");
    f();
    g(1, null);
    g("");
    foo(true);
    foo(1, "ok");
  }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-type-argument-checks",
        {
            "Demo.java": """class TypeBounds {
    <X extends Number> void set(X input) {}
    <X> void f(X value, int b) {}
    <X extends Number> void f(X n) {}
    <X extends Number> TypeBounds(X val) {}
    void test() {
        this.<String>set("s");
        this.<String,Integer>set("s");
        this.<String>f("s");
        new <String> TypeBounds("s");
    }
}
"""
        },
        None,
        "cant.apply.symbol.noargs",
    )
    yield Case(
        "apply-overrides",
        {
            "Demo.java": """class Base {
    void f(String text) {}
    void f(Number number) {}
}
class Derived extends Base {
    @Override void f(Number n) {}
    void f(boolean b) {}
    void run() { f(new Object()); }
}
"""
        },
        None,
        "cant.apply.symbols",
    )
    yield Case(
        "apply-varargs-fixed-prefix",
        {
            "Demo.java": """class Demo {
    void check(String text, int size, int... rest) {}
    void run() {
        check(1);
        check("ok");
        check("ok", 1, false);
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-hidden-varargs",
        {
            "Demo.java": """class Parent { void set(int... a) {} }
class Child extends Parent {
    @Override void set(int[] a) {}
    void run() { set(1); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-recovery",
        {
            "Demo.java": """class Demo {
    void f(int x) {}
    void f(int x, String s) {}
    void g(long y) {}
    void run() {
        g(1.0);
        f(false);
        g();
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-varargs-empty",
        {
            "Demo.java": """class Ledger {
    @SafeVarargs final <V extends Number> int rank(V... keys) { return 1; }
    int rank(Object... keys) { return 2; }
    int test() { return this.<String>rank(); }
}
"""
        },
        None,
    )
    yield Case(
        "apply-explicit-varargs-type",
        {
            "Demo.java": """class Ledger {
    @SafeVarargs final <V extends Number> int rank(V... keys) { return keys.length; }
    int test() { return this.<Integer>rank(); }
}
"""
        },
        None,
    )
    yield Case(
        "apply-explicit-shadowing-bound",
        {
            "Demo.java": """class Ledger<V> {
    <V extends Comparable<V>> void put(V key) {}
    static void use(Ledger<Integer> e) { e.<String>put(3); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-enclosing",
        {
            "Demo.java": """class Ledger<X> {
    class Entry {
        <K> void put(X key, K value) {}
    }
}
class Client {
    void use(Ledger<Long>.Entry e) { e.<String>put(null, 3); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-shadowing",
        {
            "Demo.java": """class Ledger<X> {
    <X> void put(X key) {}
    static void use(Ledger<Integer> e) { e.<String>put(3); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-dependent",
        {
            "Demo.java": """class Ledger {
    <V extends Number, K extends V> void put(V key, K value) {}
    void test() { this.<Number, Long>put(1, 3); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-receiver",
        {
            "Demo.java": """class Ledger<X> {
    <K> void put(X key, K value) {}
    static void use(Ledger<Long> e) { e.<String>put(3, null); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-nongeneric",
        {
            "Demo.java": """class Ledger<X> {
    void put(X key) {}
    static void use(Ledger<String> e) { e.<Long>put("entry"); }
}
"""
        },
        None,
    )
    yield Case(
        "apply-explicit-method",
        {
            "Demo.java": """class Ledger<X> {
    <K> void put(K key) {}
    void test() { this.<Integer>put("entry"); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-nested",
        {
            "Demo.java": """class Ledger<X> {
    class Entry<N> { <V> Entry(V value) {} }
    void test() { new <Long>Entry<String>("entry"); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-inner",
        {
            "Demo.java": """class Ledger {
    class Entry<N> { <V> Entry(V value) {} }
    void test() { new Ledger().new <Long>Entry<String>("entry"); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-overload",
        {
            "Demo.java": """class Ledger<X> {
    <V> Ledger(V value) {}
    Ledger(long key) { <Integer>this("entry"); }
}
"""
        },
        None,
        "cant.apply.symbols",
    )
    yield Case(
        "apply-explicit-super",
        {
            "Demo.java": """class Parent<X> {
    <V> Parent(V value) {}
}
class Child extends Parent<String> {
    Child() { <Long>super("entry"); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-inherited",
        {
            "Demo.java": """class Parent<X> {
    <V extends X> void put(X key, V value) {}
}
class Child extends Parent<Number> {
    void run() { this.<Long>put(null, "entry"); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-nested-input",
        {
            "Demo.java": """import java.util.List;
class Ledger {
    <V> void put(List<V> value) {}
    void test(List<String> keys) { this.<Integer>put(keys); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-primitive",
        {
            "Demo.java": """class Ledger {
    <V> void put(V value) {}
    void test() { this.<String>put(3); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-varargs",
        {
            "Demo.java": """class Ledger {
    @SafeVarargs final <V> void put(int index, V... value) {}
    void test() { this.<String>put(1, "entry", 3); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-capture",
        {
            "Demo.java": """interface Ledger<V> {
    void put(V value);
    static void test(Ledger<?> x, Object value) { x.put(value); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-capture-array",
        {
            "Demo.java": """class Ledger<V> {
    void put(V[] values) {}
    static void test(Ledger<?> x, String[] values) { x.put(values); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-explicit-raw",
        {
            "Demo.java": """class Ledger<A> {
    <V extends Number> void add(V value) {}
    <V extends Number> void run(Runnable action) {}
    static void test(Ledger raw) {
        raw.<String, Integer>add(1);
        raw.<String>add(1);
        raw.<String, Integer>run(() -> {});
    }
}
"""
        },
        None,
    )
    yield Case(
        "apply-explicit-fallback",
        {
            "Demo.java": """class Ledger {
    <V extends CharSequence> int rank(V value) { return 1; }
    int rank(Object value) { return 2; }
    int test() { return this.<StringBuilder>rank("entry"); }
}
"""
        },
        None,
    )
    yield Case(
        "apply-explicit-arity-fallback",
        {
            "Demo.java": """class Ledger {
    <V extends CharSequence> int rank(V value) { return 1; }
    int rank(Object value) { return 2; }
    int test() { return this.<String, String>rank("entry"); }
}
"""
        },
        None,
    )
    yield Case(
        "apply-explicit-bound-fallback",
        {
            "Demo.java": """class Ledger {
    <V extends Number, K extends V> int rank(K value) { return 1; }
    int rank(Object value) { return 2; }
    int test() { return this.<Double, Integer>rank(4); }
}
"""
        },
        None,
    )
    yield Case(
        "apply-explicit-specificity",
        {
            "Demo.java": """class Ledger {
    <V> int rank(V value) { return 1; }
    int rank(CharSequence value) { return 2; }
    int test() { return this.<String>rank("entry"); }
}
"""
        },
        None,
    )
    yield Case(
        "apply-explicit-bound",
        {
            "Demo.java": """class Parent<X> {
    <V extends X> V put(X key, V value) { return value; }
}
class Child extends Parent<Number> {
    Long run() { return this.<Long>put(null, 3L); }
}
"""
        },
        None,
    )
    yield Case(
        "apply-lambda-arguments",
        {
            "Arguments.java": """class Arguments {
    interface Read { String read(int n); }
    void use(int count, Read read, String key) {}
    void run() {
        use(1, n -> n, "a");
        use(2, (int n) -> { return n; }, "b");
        use(3,
            (var n) -> false,
            "c");
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-lambda-arity",
        {
            "Mapper.java": """import java.util.function.*;
class Mapper {
    <T> void map(Function<String, T> f) {}
    <T> void map(Function<String, T> f, BinaryOperator<T> combine) {}
    <T> void map(Function<String, T> f, BinaryOperator<T> combine, int limit) {}
    void test() {
        map((s, i) -> s,
            (x, y) -> x.append(y));
    }
}
"""
        },
        None,
        "cant.apply.symbols",
    )
    yield Case(
        "apply-lambda-block",
        {
            "Block.java": """class Block {
    interface Fetch { int get(); }
    void send(Fetch getter) {}
    void run() {
        send(() -> {
            try { return "text"; }
            finally {}
        });
        send(() -> { while (true) return false; });
        send(() -> { switch (1) { default: return 1.5; } });
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-lambda-choice",
        {
            "Choice.java": """class Choice {
    interface Decode { String read(int x); }
    interface Verify { boolean read(int x); }
    void test(Decode read) {}
    void test(Verify read) {}
    void f() {
        test(x -> false);
        test(x -> "");
        test(x -> 3);
    }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "apply-lambda-exceptionrecovery",
        {
            "ExceptionRecovery.java": """class ExceptionRecovery {
    interface Left { String get(int index); }
    interface Right { Integer get(int index); }
    void take(Left left) {}
    void take(Right right) {}
    void test() {
        take(i -> { throw new Exception(); });
        take(i -> 0);
        take(i -> "");
    }
}
"""
        },
        None,
        "ref.ambiguous",
    )
    yield Case(
        "apply-lambda-generic",
        {
            "Generic.java": """class Generic {
    interface Read { String read(int n); }
    <A, B> void use(Read read) {}
    void run() {
        use(x -> 1);
        use((int x) -> 2);
    }
}
"""
        },
        None,
        "prob.found.req",
    )
    yield Case(
        "apply-lambda-inherited",
        {
            "Inherited.java": """class Base<T> {
    interface Read<A> { A next(int index); }
    void call(Read<T> read) {}
}
class Inherited extends Base<String> {
    void run() {
        call(i -> 1);
        call((int i) -> false);
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-lambda-nested",
        {
            "Nested.java": """class Nested<T> {
    interface Step<A> { A run(int i); }
    void step(Step<T> s) {}
    void run(Nested<String> text) {
        text.step(i -> { text.step(j -> 42); return ""; });
        text.step(i -> ((Step<String>)(j -> 42)).run(i));
        text.step(i -> { String s = 1; return s; });
        text.step(i -> (String) 2);
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-lambda-parameters",
        {
            "Parameters.java": """class Parameters {
    interface Text { String read(int n); }
    void check(Text text) {}
    void run() {
        check((long n) -> "x");
        check((a, b) -> "y");
        check(() -> "z");
        check(n -> {});
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-lambda-position",
        {
            "Position.java": """class Position {
    interface A { String get(int n); }
    interface B { int get(); }
    void use(A a, B b) {}
    void run() {
        use(n -> "", () -> false);
        use(((n -> 1)), () -> 3);
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-annotation",
        {
            "Demo.java": """package samples;

@interface Key { String value(); }
class Client {
    void test(Key k) { k.value(1); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-anon",
        {
            "Demo.java": """package samples;

class Outer<T> {
    void test() {
        new Runnable() {
            public void run() {}
            void send(String text) {}
        }.send();
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-anon-generic",
        {
            "Demo.java": """package samples;

class Outer<T> {
    void test() {
        new java.util.ArrayList<T>() {
            void send(String text) {}
        }.send();
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-anonymous-member",
        {
            "Demo.java": """package samples;

class Outer<T> {
    void test() {
        new Object() {
            class Member<W> { void send(String text) {} }
            void invoke() { new Member<T>().send(); }
        }.invoke();
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-arg-annotated",
        {
            "Demo.java": """package samples;

import java.lang.annotation.*;
@Target(ElementType.TYPE_USE)
@interface Arg {}

class Outer<T> {
    void send(@Arg String s) {}
    void test() { send(); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-capture",
        {
            "Demo.java": """package samples;

interface Sink<T> {
    void send(T count);
}
class Client {
    void test(Sink<? extends Integer> c) { c.send(1); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-capture-args",
        {
            "Demo.java": """package samples;

import java.util.List;

class Client<T> {
    void send() {}
    void test(List<? extends Number> input, List<? super String> output) {
        send(input, output);
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-capture-combination",
        {
            "Demo.java": """package samples;

import java.util.List;

interface Channel<T> {
    void send(T n, String s);
}
class Client {
    void test(Channel<? extends Number> c, List<? super String> b) {
        c.send(b);
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-captured-receiver",
        {
            "Demo.java": """package samples;

import java.util.List;

interface Channel<T> {
    void send(List<T> v);
}
class Client {
    void test(Channel<?> c, List<?> b) { c.send(b); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-ctor",
        {
            "Demo.java": """package samples;

class Envelope<T> {
    Envelope(String text) {}
    void test() { new Envelope<Integer>(); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-ctor-inner",
        {
            "Demo.java": """package samples;

class Outer<T> {
    class Envelope<V> { Envelope(String text) {} }
    void test() { new Envelope<Integer>(); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-deep",
        {
            "Demo.java": """package samples;

class Outer<T> {
    class Middle {
        class Leaf<U> {
            void send(U v) {}
            void test() { send(); }
        }
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-enum",
        {
            "Demo.java": """package samples;

enum Color {
    RED;
    void tint(int shade) {}
    void test() { tint(); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-interface",
        {
            "Demo.java": """package samples;

interface Channel<T> {
    void send(T item);
}
class Client {
    void test(Channel<Integer> channel) { channel.send("x"); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-intersection",
        {
            "Demo.java": """package samples;

class Client {
    void send() {}
    void test(Object o) { send((Runnable & java.io.Serializable) o); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-local",
        {
            "Demo.java": """package samples;

class Outer<T> {
    void test() {
        class Local<V> { void send(String text) {} }
        new Local<Integer>().send();
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-local-member",
        {
            "Demo.java": """package samples;

class Outer<T> {
    void test() {
        class Local<V> {
            class Member<W> { void send(String text) {} }
        }
        new Local<Integer>().new Member<T>().send();
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-null",
        {
            "Demo.java": """package samples;

class Client<T> {
    void send() {}
    void test() { send(null); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-record",
        {
            "Demo.java": """package samples;

record Pair<K,V>(K k, V v) {
    void move(K key) {}
    void test() { move(); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-binary",
        {
            "Demo.java": """package samples;

import java.util.Map;

class Client {
    void test(Map.Entry<String, Boolean> entry) { entry.setValue(); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-binary-multi",
        {
            "Demo.java": """package samples;

import java.util.List;

class Client {
    void test(List<String> values) { values.add(); }
}
"""
        },
        None,
        "cant.apply.symbols",
    )
    yield Case(
        "apply-owner-capture-multi",
        {
            "Demo.java": """package samples;

import java.util.List;

class Client {
    void test(List<?> from, List<?> into) { into.addAll(from); }
}
"""
        },
        None,
        "cant.apply.symbols",
    )
    yield Case(
        "apply-owner-class",
        {
            "Demo.java": """package samples;

class Table<K, V extends Number> {
    void store(K key, V value) {}
}
class Client {
    void test(Table<String, Long> table) { table.store(); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-generic-method",
        {
            "Demo.java": """package samples;

class Channel<T> {
    <U> void send(T t, U u) {}
}
class Client {
    void test(Channel<String> c) { c.send(); }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-nested",
        {
            "Demo.java": """package samples;

class Outer<T> {
    class Leaf<U> {
        void emit(T a, U b) {}
        void test() { emit(); }
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )
    yield Case(
        "apply-owner-nested-multi",
        {
            "Demo.java": """package samples;

class Outer<T> {
    class Leaf<U> {
        void emit(T a, U b) {}
        void emit(int a) {}
        void test() { emit(); }
    }
}
"""
        },
        None,
        "cant.apply.symbols",
    )
    yield Case(
        "apply-owner-nested-static",
        {
            "Demo.java": """package samples;

class Outer<T> {
    static class Middle<V> {
        class Leaf<U> {
            void emit(V a, U b) {}
            void test() { emit(); }
        }
    }
}
"""
        },
        None,
        "cant.apply.symbol",
    )


def annotation_errors():
    for name, source, key in [
        (
            "arguments",
            "@interface A { int x(); int y(); int z(); } @A(y=1, y=2) class Bad {}",
            "duplicate.annotation.member.value",
        ),
        (
            "nested",
            "class Bad { @interface A { int x(); int y(); } @Bad.A void f() {} }",
            "annotation.missing.default.value.1",
        ),
        (
            "receiver",
            """import java.lang.annotation.*;
@Target(ElementType.TYPE) @interface A {}
@Target(ElementType.PARAMETER) @interface B {}
class Bad {
    void f(@A Bad this) {}
    void g(@B Bad this) {}
}""",
            "annotation.type.not.applicable",
        ),
        (
            "initializers",
            """@interface A {}
class Bad {
    Object x = new @A int[1];
    Object y = new @A Object() {};
}""",
            "annotation.type.not.applicable.to.type",
        ),
        (
            "array",
            """import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface A {}
class Bad { String @A @A @A [] f; }""",
            "duplicate.annotation.missing.container",
        ),
    ]:
        yield Case(
            "annotation-error-" + name, {"Bad.java": source + "\n"}, None, key
        )
    for name, elements, use, key in [
        ("missing", "", "@A @A", "invalid.repeatable.annotation.no.value"),
        (
            "scalar",
            "A value();",
            "@A @A",
            "invalid.repeatable.annotation.value.return",
        ),
        (
            "default",
            "A[] value(); int x();",
            "@A @A",
            "duplicate.annotation.invalid.repeated",
        ),
        (
            "explicit",
            "A[] value();",
            "@A @A @Container({})",
            "invalid.repeatable.annotation.repeated.and.container.present",
        ),
    ]:
        source = f"""import java.lang.annotation.*;
@Repeatable(Container.class) @interface A {{}}
@interface Container {{ {elements} }}
{use} class Bad {{}}
"""
        yield Case("annotation-error-" + name, {"Bad.java": source}, None, key)
    for name, declaration in [
        ("package", "package p"),
        ("module", "module test {}"),
    ]:
        yield Case(
            "annotation-error-" + name,
            {
                name + "-info.java": '@Deprecated(since="a", since="b") '
                + declaration
                + (";" if name == "package" else "")
                + "\n"
            },
            None,
            "duplicate.annotation.member.value",
        )


def pattern_ladders():
    # Cross every polarity and completion of three consecutive guards
    # with both possible completions of the final else (128 methods).
    source = ["class GeneratedBindings {"]
    main = [
        "    public static void main(String[] args) {",
        "        long sum = 0;",
    ]
    choices = product(range(8), range(8), (False, True))
    for index, (negated, completes, fallback) in enumerate(choices):
        source.append(
            f"    static long run{index}(Object a, Object b, Object c) {{"
        )
        source.append("        long value = 0;")
        for i, name in enumerate("abc"):
            test = f"{name} instanceof String s{i}"
            if negated & (1 << i):
                test = f"!({test})"
                action = f"value += {i + 1};"
            else:
                action = f"value += s{i}.length();"
            if not completes & (1 << i):
                action = f"return value + {i};"
            branch = "if" if i == 0 else "} else if"
            source.append(f"        {branch} ({test}) {{")
            source.append("            " + action)
        source.append("        } else {")
        source.append(
            "            " + ("value += 5;" if fallback else "return -1L;")
        )
        source.append("        }")
        if completes or fallback:
            source.extend(
                ["        long extra = value + 1;", "        return extra;"]
            )
        source.append("    }")
        for args in (
            '"a", "b", "c"',
            "null, null, null",
            '"a", null, "c"',
            'null, "b", null',
        ):
            main.append(f"        sum += run{index}({args});")
    source.extend(main)
    source.extend(["        System.out.println(sum);", "    }", "}", ""])
    return Case(
        "pattern-generated",
        {"GeneratedBindings.java": "\n".join(source)},
        "GeneratedBindings",
    )


def static_types():
    # Resolve.findType checks the first name even in a qualified selection.
    # An inaccessible type variable still shadows a global type.
    for name, source in (
        ("global", "class T {} class A<T> { static T value; }"),
        (
            "literal",
            "class T {} class A<T> { static Class<?> value = T.class; }",
        ),
        ("bound", "class A<T> { static <U extends T> U f(U x) { return x; } }"),
        ("interface", "interface A<T> { T VALUE = null; }"),
        ("annotation", "class A<T> { @interface Marker { T value(); } }"),
        ("record", "class A { <T> void run() { record Item(T value) {} } }"),
        (
            "inherited",
            "class Base { static class T {} } class A<T> extends Base { static T value; }",
        ),
        (
            "local",
            "class A { void run() { class B<T> { class C {} static C c; } } }",
        ),
        (
            "prefix",
            """class A<T> {
    class Inner { static class Leaf {} }
    static Inner.Leaf value;
}""",
        ),
        (
            "inherited-inner",
            """class Base<T> { class Inner {} }
class A<U> extends Base<String> { static Inner value; }""",
        ),
    ):
        yield Case(
            "static-type-" + name,
            {"A.java": source + "\n"},
            None,
            "non-static.cant.be.ref",
        )
    # A fixed superclass supplies the enclosing arguments. A member type
    # declared directly on A also shadows the class's type parameter.
    yield Case(
        "static-type-legal",
        {
            "A.java": """class Base<T> { class Inner {} }
class Fixed extends Base<String> { static Inner value; }
class A<T> {
    static class T {}
    static T value;
    static Base<Integer>.Inner other;
    static void test() { class T {} T local; }
}
"""
        },
        None,
    )


def declaration_modifiers():
    # Enter adds public and static to member types of interfaces before
    # checking conflicts. MemberEnter checks every field declarator.
    for name, error, source in (
        (
            "member-types",
            "illegal.combination.of.modifiers",
            """interface Flags {
    protected class Member {}
    private record Entry(int n) {}
    private interface Nested {}
}""",
        ),
        (
            "disjoint",
            "illegal.combination.of.modifiers",
            """abstract class Flags {
    protected public private int a, b;
    volatile final int c = 0, d = 1;
    static private abstract void f();
    synchronized native abstract void g();
}""",
        ),
        (
            "forbidden",
            "mod.not.allowed.here",
            """class Flags {
    native volatile transient synchronized void f() {}
    transient strictfp abstract Flags() {}
    private static final synchronized abstract int x = 0;
}""",
        ),
        (
            "deferred-lint",
            "mod.not.allowed.here",
            """strictfp class Flags {
    @SuppressWarnings("strictfp") strictfp Flags() {}
    strictfp native double f();
    strictfp int x;
}""",
        ),
        (
            "repeat",
            "repeated.modifier",
            """abstract final class Flags {
    public @Deprecated public static static void f(final final int n) {}
    transient transient transient int x;
}""",
        ),
        (
            "repeat-sealed",
            "repeated.modifier",
            "non-sealed non-sealed class Flags {}",
        ),
        (
            "interface-methods",
            "illegal.combination.of.modifiers",
            """interface Flags {
    static default void first() {}
    abstract private void second() {}
    static void missing();
    int last() { return 1; }
}""",
        ),
        (
            "annotation-method",
            "mod.not.allowed.here",
            "@interface Flags { default int value() { return 1; } }",
        ),
        (
            "local-annotation",
            "annotation.decl.not.allowed.here",
            "class Flags { void f() { class L { @interface Tag {} } } }",
        ),
        (
            "inner-annotation",
            "mod.not.allowed.here",
            "class Flags { class Inner { static @interface Tag {} } }",
        ),
        (
            "record-method",
            "mod.not.allowed.here",
            "record Flags(int x) { public native int read(); }",
        ),
        (
            "concrete",
            "does.not.override.abstract",
            "class Flags { public abstract int read(); }",
        ),
        (
            "legal",
            None,
            """interface Flags {
    private static int value() { return 1; }
    default int get() { return value(); }
    abstract class Nested { private static class Detail {} }
    record Entry(int n) implements Flags {}
}""",
        ),
    ):
        yield Case(
            "modifiers-" + name, {"Flags.java": source + "\n"}, None, error
        )


def declaration_entry():
    # Check.checkUnique reports the first declaration, including its original
    # type parameter names. A method marked CLASH cannot hide that declaration.
    for name, error, source in (
        (
            "namespaces",
            None,
            """class Entry {
    int x;
    class x {}
    void x(int x) {}
    void x(String x) {}
    <T> T id(T x) { return x; }
    int id(int x) { return x; }
}""",
        ),
        (
            "members",
            "already.defined",
            """package p;
class Entry {
    int a, a;
    Entry(int i, Object i) {}
    Entry(int i, Object j) {}
    void test(String... args) {}
    void test(String[] args) {}
}""",
        ),
        (
            "erasure",
            "name.clash.same.erasure",
            """class Entry<X, Y, Z> {
    void f(X x) {}
    void f(Y y) {}
    void f(Z z) {}
    <T> void g(T x) {}
    <U> void g(U y) {}
    void g(Object z) {}
}""",
        ),
        (
            "parameters",
            "already.defined",
            """class Entry<T, T> {
    interface Nested<U, U> {}
    <V, V> void method(int a, int a) {}
    void test() { class Local<W, W> {} }
}""",
        ),
        (
            "nested",
            "already.defined",
            """package p;
class Entry {
    class A { class A {} }
    interface B {}
    record B(int i) {}
    class C { class Entry {} }
}""",
        ),
        (
            "local",
            "already.defined",
            """class Entry {
    void f(String... args) {
        Runnable body = () -> { int args = 0; };
    }
}""",
        ),
        (
            "self",
            "cant.infer.local.var.type",
            """class Entry {
    int x;
    void f() { var x = x; }
}""",
        ),
        (
            "fields",
            "illegal.forward.ref",
            """class Entry {
    int x = y;
    int y = y;
    static int a = b;
    static int b = b;
}""",
        ),
        (
            "constructor-bounds",
            "already.defined",
            """interface A {}
interface B {}
class Entry {
    <T extends A & B> Entry(T x) {}
    <U extends B & A> Entry(U y) {}
}""",
        ),
        (
            "override-raw",
            "name.clash.same.erasure.no.override",
            """import java.util.List;
class Parent { void f(List x) {} }
class Entry extends Parent { void f(List<String> y) {} }""",
        ),
        (
            "override-migration",
            None,
            """import java.util.List;
class Parent<T> { void f(List<T> x) {} }
class Entry extends Parent<String> { @Override void f(List y) {} }""",
        ),
        (
            "enum",
            "already.defined",
            """enum Entry {
    A, B;
    static int A;
    static Entry[] values() { return null; }
    static Entry valueOf(String s) { return A; }
}""",
        ),
        (
            "record",
            "already.defined",
            "record Entry(int x, String x) {}",
        ),
        (
            "update",
            "illegal.forward.ref",
            """class Entry {
    int x = (y)++;
    int y = 1;
    static int a = ++(a);
    static int b = (b) *= 2;
}""",
        ),
        (
            "qualified",
            None,
            """class Entry {
    int x = this.y;
    int y = 3;
    static int a = Entry.b;
    static int b = 4;
}""",
        ),
    ):
        yield Case("entry-" + name, {"Entry.java": source + "\n"}, None, error)


def parity(*, include_shared=True):
    yield Case(
        "type-annotation-traversal",
        {
            "Annotations.java": """import java.lang.annotation.*;
import java.util.function.*;
import java.util.List;
@Target(ElementType.TYPE_USE) @interface P {int value();}
class Annotations {
    <T> Annotations(T arg){}
    static <T> String make(){return "ok";}
    static Object newInstance(){
      return new <@P(1) String> @P(2) Annotations("ok");
    }
    static void refs(String s) {
       Supplier<String> unbound = @P(3) Annotations::<@P(4) String>make;
       Supplier<String> bound = s::<@P(5) String>toString;
       Function<String,Annotations> ctor = @P(6) Annotations::<@P(7) String>new;
    }
    static void locals(){
       @P(8) String @P(9) [] names = new String[1];
       @P(10) String names2 @P(11) [] = new String[2];
       @P(12) List<@P(13) Integer> nums = List.of(1);
       System.out.println(names.length+names2.length+nums.size());
    }
}
"""
        },
        None,
    )
    yield Case(
        "switch-spill-slots",
        {
            "Slots.java": """class Slots {
    static double call(int x, int y, int z) { return x + y + z; }
    static double arguments(int x, int y, int i) {
        return call(x, y, switch(i) {
            default -> {
                try { yield 7 / i; }
                catch (ArithmeticException e) { yield -1; }
            }
        });
    }
    static int string(String s, int i) {
        return 5 + switch(s) {
            case "a" -> 7;
            default -> {
                try { yield 9 / i; }
                catch (ArithmeticException e) { yield 0; }
            }
        };
    }
    static int pattern(Object o, int i) {
        return 5 + switch(o) {
            case null -> 7;
            default -> {
                try { yield 9 / i; }
                catch (ArithmeticException e) { yield 0; }
            }
        };
    }
    static double nested(int x, int y, int i) {
        return call(x, y, switch(i) {
            default -> {
                try { yield 5 + switch(i) {
                    default -> {
                        try { yield 9 / i; }
                        catch (ArithmeticException e) { yield 1; }
                    }
                }; } finally { i++; }
            }
        });
    }
}
"""
        },
        None,
    )
    yield from declaration_entry()
    yield from declaration_modifiers()
    yield from pattern_dispatch()
    yield from static_types()
    yield from receiver_lookup()
    yield from annotation_errors()
    yield from checked_exceptions()
    yield from access_errors()
    yield Case(
        "constructor-delegation-cycles",
        {
            "Cycles.java": """class Cycles {
    Cycles() { this(0); }
    Cycles(int n) { this(""); }
    Cycles(String s) { this(1); }
    Cycles(byte b) { this(b); }
}
"""
        },
        None,
        "recursive.ctor.invocation",
    )
    yield Case(
        "constructor-delegation-record",
        {
            "Point.java": """record Point(int x) {
    Point() { this(""); }
    Point(String s) { this(); }
}
"""
        },
        None,
        "recursive.ctor.invocation",
    )
    yield from applicability()
    yield from resolution()
    yield Case(
        "diamond-box",
        {
            "Box.java": """class Box<T> {
    Box(T value) {}
    <M> Box(T value, M metadata) {}

    static void run() {
        Box<? extends Number> upper = new Box<>(1, "x");
        Box<? super Integer> lower = new Box<>(1, "x");
        Box<?> unknown = new Box<>(1, "x");
        Box<Integer> exact = new Box<>(1, "x");
        Box<? extends Number> explicit = new Box<Integer>(1, "x");
    }
}
"""
        },
        None,
    )
    yield Case(
        "diamond-local",
        {
            "Local.java": """class Local {
    void run() {
        class Pair<T> {
            Pair(T value) {}
            <Z> Pair(T value, Z tag) {}
        }
        Pair<? extends Integer> p = new Pair<>(1, "x");
        Pair<? super Integer> q = new Pair<>(1, "x") {};
    }
}
"""
        },
        None,
    )
    yield Case(
        "diamond-nested",
        {
            "Nested.java": """class Nested<T> {
    class Pair<U> {
        Pair(U value) {}
        <M> Pair(U value, M metadata) {}
    }
    void run(Nested<T> other) {
        Pair<? extends Integer> pair = other.new Pair<>(1, "x");
        Pair<?> plain = new Nested<T>.Pair<>(1, "x");
        Pair<? extends Integer> anon = new Pair<>(1, "x") {};
    }
}
"""
        },
        None,
    )
    yield Case(
        "diamond-reference",
        {
            "Reference.java": """import java.util.function.BiFunction;
class Reference<T> {
    Reference(T value) {}
    <M> Reference(T value, M metadata) {}

    BiFunction<Integer, String, Reference<? extends Integer>> inferred = Reference::new;
    BiFunction<Integer, String, Reference<? extends Integer>> explicit = Reference<Integer>::new;
}
"""
        },
        None,
    )
    yield Case(
        "diamond-selection",
        {
            "Selection.java": """class Selection<T> {
    Selection(T value) {}
    Selection(Number value) {}
    static void run() {
        Selection<Integer> inferred = new Selection<>(1);
        Selection<Integer> explicit = new Selection<Integer>(1);
    }
}
"""
        },
        None,
    )
    yield Case(
        "assignment-captures",
        {
            "Captures.java": """class Captures {
    interface F { int get(); }
    void lambda(int x) { F f = () -> x+x; x++; }
    void assign() { int y; F f = () -> (y)=1; }
    void read(boolean b) { int y; if (b) y=1; F f = () -> y; }
    void inner(int x) { new Object() {{ int y=x+x; }}; x++; }
    void write() { int y; new Object() {{ y=1; }}; }
    void nested(int x) { new Object() { F f=()->x; int y=x; }; x++; }
    void parameter(final int x) { F f = () -> x=1; }
    void blank() { final int x; F f = () -> x=1; }
}
"""
        },
        None,
        "var.might.not.have.been.initialized",
    )
    yield Case(
        "assignment-guards-resources",
        {
            "Uses.java": """class Uses {
    int field;
    void resource(AutoCloseable x) throws Exception { try(x) {} x=null; }
    void read(Object o, int x) {
        x++;
        switch (o) { case Integer i when i>x -> {} default -> {} }
    }
    void write(Object o, int x) {
        switch (o) { case Integer i when (x=1)>0 && (field=1)>0 -> {} default -> {} }
    }
}
"""
        },
        None,
        "try.with.resources.expr.effectively.final.var",
    )
    yield Case(
        "assignment-blank",
        {
            "Blank.java": """class Blank {
    static final int f, g;
    final int a, b;
}
"""
        },
        None,
        "var.might.not.have.been.initialized",
    )
    yield Case(
        "assignment-delegates",
        {
            "Delegates.java": """class Delegates {
    final int x;
    Delegates() { this(x = 0); }
    Delegates(int x) { this.x = x; }
}
"""
        },
        None,
        "var.might.already.be.assigned",
    )
    yield Case(
        "assignment-explicit",
        {
            "Explicit.java": """class Explicit {
    static final int f, g;
    static { if (System.nanoTime() == 0) f = 0; }
    final int h, i;
    Explicit() { }
    Explicit(int j) { if (j == 0) return; }
    int a(final int x) { x = 1; int b; return x + b; }
}
"""
        },
        None,
        "var.might.not.have.been.initialized",
    )
    yield Case(
        "assignment-fields",
        {
            "Fields.java": """class Fields {
    static final int f, g;
    final int h, i;
    int foo() { final int c = 1; c = 2; return c; }
    void a(final int x) { x = 1; }
}
"""
        },
        None,
        "cant.assign.val.to.var",
    )
    yield Case(
        "assignment-locals",
        {
            "Locals.java": """class Locals {
    int f(boolean b) {
        int x;
        int y;
        if (b) x = 1;
        return x + y + x;
    }
    int g(boolean b) {
        int z;
        try { if (b) z = 3; }
        finally { synchronized (this) {} }
        return z;
    }
}
"""
        },
        None,
        "var.might.not.have.been.initialized",
    )
    yield Case(
        "assignment-loops",
        {
            "Loops.java": """class Loops {
    void loop(int limit) {
        final int x;
        final int y;
        for (int i = 0; i < limit; i++) {
            y = i;
            x = i;
        }
    }
}
"""
        },
        None,
        "var.might.be.assigned.in.loop",
    )
    yield Case(
        "assignment-order",
        {
            "Order.java": """class Order {
    int f() { int x; return x; }
    int g() { return missing; }
}
"""
        },
        None,
        "cant.resolve.location",
    )
    yield Case(
        "assignment-params",
        {
            "Params.java": """class Params {
    void f(final int value) {
        value = 2;
        try {} catch (final Exception cause) { cause = null; }
    }
}
"""
        },
        None,
        "final.parameter.may.not.be.assigned",
    )
    yield Case(
        "assignment-reads",
        {
            "Reads.java": """class Reads {
    final int x, y;
    int a = this.x;
    int b = (this).y;
    Reads() {
        x = 1;
        this.y = 2;
        this.x = 3;
    }
}
"""
        },
        None,
        "var.might.not.have.been.initialized",
    )
    yield Case(
        "string-switch-lowering",
        {
            "Words.java": """class Words {
    static int call(String s) {
        return switch (s) {
            case "z" -> 1;
            case "Ea", "x" -> 2;
            case "FB" -> 3;
            default -> -1;
        };
    }
    static int match(String s) {
        switch (s) {
            case "x": return 5;
            case null: return 6;
            default: return 7;
            case "z": return 8;
        }
    }
    static int both(String s) {
        return switch (s) {
            case "x" -> 1;
            case null, default -> 2;
        };
    }
    static void empty(String s) { switch(s) { } }
    static void fallback(String s) { switch(s) { default: return; } }
}
"""
        },
        None,
    )
    yield Case(
        "switch-primitive-dispatch",
        {
            "Boxed.java": """class Boxed {
    static int call(Integer s) {
        return switch (s) {
            case 5, 2 -> 1;
            case null -> 2;
            case 1 -> 3;
            default -> -1;
        };
    }
    static int simple(Integer s) {return switch(s){case 3->6;default->7;};}
    static void empty(int s) { switch(s) {} }
    static void boxed(Integer s) { switch(s) {} }
}
"""
        },
        None,
    )
    yield Case(
        "annotation-invocation-cast",
        {
            "Casts.java": """import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface Mark {}
class Casts {
    static <T> T use(T t) { return t; }
    static String cast(String s) { return Casts.<@Mark String>use(s); }
    static Object erased(String s) { return Casts.<@Mark String>use(s); }
}
"""
        },
        None,
    )
    yield Case(
        "annotation-nested-locals",
        {
            "Locals.java": """import java.lang.annotation.*;
@Target(ElementType.TYPE_USE) @interface Mark { int value(); }
class Locals {
    static Object nested(Object s) {
        @Mark(1) Object outer = s;
        {
            @Mark(2) Object inner = outer;
            outer = inner;
        }
        return outer;
    }
}
"""
        },
        None,
    )
    yield Case(
        "multiple-operands",
        {"Bad.java": "class Bad { int f() { return first + second; } }\n"},
        None,
        "cant.resolve.location",
    )
    yield Case(
        "lambda-ordinal-constructor",
        {
            "Ordinal.java": """class Ordinal {
    Ordinal() {
        Runnable a = () -> {};
    }
    Runnable field = () -> {};
    Ordinal(int x) {
        Runnable b = () -> {};
    }
}
"""
        },
        None,
    )
    yield Case(
        "protected-accessors",
        {
            "p/Base.java": """package p;
public class Base {
    protected int val;
    protected static long number;
    protected int method(int n) throws Exception { return n; }
    protected static int other() { return 10; }
}
""",
            "q/Test.java": """package q;
public class Test extends p.Base {
    static long init = 3;
    Runnable run = () -> System.out.println(10);
    int a() { return 1; }
    class Inner {
        int b() throws Exception { return method(5) + method(7) + other() + Test.super.method(1); }
        int c() { return val + val; }
        int d() { return val = 15; }
        long e() { return number = 16; }
        void f() { number = 8; }
    }
    int last() { return 2; }
}
""",
            "q/Steps.java": """package q;
class Steps extends p.Base {
    static long number = 2;
    int val = 3;
    class Inner {
        long a() { return Steps.super.number; }
        int b() { return Steps.super.val; }
        long c() { return Steps.super.number = 10; }
        int d() { return Steps.super.val = 20; }
        long e() { return ++Steps.super.number; }
        int f() { return Steps.super.val++; }
        long g() { return --Steps.super.number; }
        int h() { return Steps.super.val--; }
        void i() { Steps.super.number++; }
    }
}
""",
        },
        None,
    )
    yield Case(
        "lambda-ordinal-initializers",
        {
            "Composite.java": """import java.util.function.*;
class Composite {
    Composite() {
        Runnable a = () -> {};
    }
    Supplier<Runnable> field = () -> () -> {};
    Runnable direct = this::task;
    IntFunction<int[]> array = int[]::new;
    {
        Runnable b = () -> {};
    }
    Composite(int i) {
        Runnable c = () -> {};
    }
    void task() { }
}
"""
        },
        None,
    )
    yield Case(
        "lambda-ordinal-delegation",
        {
            "Delegating.java": """import java.util.function.*;
class Delegating {
    Delegating() {
        this(() -> {});
    }
    Delegating(Runnable task) {
        task.run();
    }
    Runnable field = () -> {};
    static Supplier<String> one() { return () -> "x"; }
    static Supplier<String> one(int i) { return () -> "y"; }
}
"""
        },
        None,
    )
    yield Case(
        "lambda-ordinal-for-step",
        {
            "Loop.java": """import java.util.function.*;
class Loop {
    static void run(Runnable r) { r.run(); }
    void task() {
        for (int i = 0; i < 3; run(() -> {})) {
            run(() -> {});
            i++;
        }
    }
}
"""
        },
        None,
    )
    yield Case(
        "lambda-ordinal-reference-owners",
        {
            "Targets.java": """import java.util.function.*;
class Targets {
    static IntFunction<String[]> first = String[]::new,
                                 second = String[]::new;
    IntFunction<String[]> third = String[]::new;
    void third() {
        Runnable normal = () -> {};
    }
    public static void main(String[] args) {
        System.out.println(first.apply(1).length + second.apply(2).length
            + new Targets().third.apply(3).length);
    }
}
"""
        },
        "Targets",
    )
    yield Case(
        "independent-binary-operands",
        {
            "Operands.java": """class Operands {
    int mixed(int scale) { return scale * a + (b - c) / 2 + d; }
    boolean compare(int limit) { return limit + low < high + delta; }
    String concat(String s) { return s + (name + "," + value) + suffix; }
    int chain() { int x = a << b; return x + c ^ d % e; }
}
"""
        },
        None,
        "cant.resolve.location",
    )
    yield Case(
        "independent-conditional-operands",
        {
            "Conditions.java": """class Conditions {
    int choose() { return condition ? left + one : right - two; }
    int branch() { if (low < high) return yes; else return no; }
    boolean test(Object input) {
        return missing && input instanceof String s && s.length() > limit || fallback;
    }
    boolean unresolved() { return false && x && y || !z; }
}
"""
        },
        None,
        "cant.resolve.location",
    )
    yield Case(
        "unresolved-operator-cascades",
        {
            "Cascade.java": """class Cascade {
    int value() { return first && last; }
    boolean logical() { return missing || 1 || later; }
    int nested() { return 1 + x * (2 + y) - z; }
}
"""
        },
        None,
        "cant.resolve.location",
    )
    yield Case(
        "nested-operator-errors",
        {
            "Independent.java": """class Independent {
    boolean nested() { return first || true && 1 || last; }
    boolean grouped() { return left && (true && 1) && right; }
    boolean direct() { return 1 || missing; }
    boolean other() { return (1 && 2) && unknown; }
}
"""
        },
        None,
        "cant.resolve.location",
    )
    yield Case(
        "annotation-retyped-operands",
        {
            "Calls.java": """import java.lang.annotation.*;
import java.util.*;
@Target(ElementType.TYPE_USE) @interface A {int value();}
class Calls {
    static <T> T id(T x) { return x; }
    static String take(String x) { return x; }
    static String nest(String s) { return Calls.<@A(1) String>id(Calls.<@A(2) String>id(s)); }
    static String parens(String s) { return (Calls.<@A(3) String>id(s)); }
    static int receiver(String s) { return Calls.<@A(4) String>id(s).length(); }
    static int sum(int n) { return Calls.<@A(5) Integer>id(n) + Calls.<@A(6) Integer>id(n); }
    static String arg(String s) { return take(Calls.<@A(7) String>id(s)); }
    static String concat(String s) { return Calls.<@A(8) String>id(s) + Calls.<@A(9) String>id(s); }
    static String explicit(String s) { return (String) Calls.<@A(10) String>id(s); }
    static List<String> list(List<String> x) { return Calls.<@A(11) List<@A(12) String>>id(x); }
    static String mixed(String s) {
        @A(13) String x = Calls.<@A(14) String>id(s);
        { @A(15) String y = x; x = Calls.<@A(16) String>id(y); }
        return Calls.<@A(17) String>id(x);
    }
}
"""
        },
        None,
    )
    yield Case(
        "signature-annotation-order",
        {
            "Order.java": """import java.lang.annotation.*;
import java.util.List;
@Target({ElementType.TYPE_USE,ElementType.TYPE_PARAMETER}) @interface A { int value(); }
abstract class Order<@A(1) T extends @A(2) Object> extends @A(3) Object implements @A(4) Runnable {
    @A(5) abstract <@A(6) M extends @A(7) Object> List<@A(8) String> f(
        @A(9) String @A(10) [] a,
        @A(11) List<@A(12) String> b,
        @A(13) Object c,
        String @A(14) [] d,
        @A(15) String @A(16) ... e) throws @A(17) Exception;
    @A(18) List<@A(19) String> field;
}
""",
            "More.java": """import java.util.List;
abstract class More<T> {
    abstract <M extends @A(1) Object> @A(2) List<@A(3) String> g(
        @A(4) More<@A(5) T> this,
        @A(6) String @A(7) [] b @A(8) [],
        @A(9) String @A(10) [] @A(11) ... e) throws @A(12) Exception;
    abstract @A(13) List<@A(14) String> @A(15) [] h() @A(16) [];
}
""",
        },
        None,
    )
    yield from initializers()
    yield from type_tests()
    yield from functional_results()
    yield from deferred_inputs()
    yield from capture_order()
    yield from trans_types_and_flow()
    yield from line_numbers()
    yield pattern_ladders()
    if include_shared:
        yield from lowering()
        yield from serialization_cases()
        yield from projections()
        yield from supplier_exception_cases()
        yield from nested_diamonds()
        yield from (case for case in protected_switches() if case.error is None)
        yield from bounded_record_patterns()
    yield from bridges()
    yield from loops()
    yield from warnings()
    yield from retype()
    yield from deprecations()
    yield Case(
        "deprecated-use",
        {
            "Old.java": "@Deprecated class Old {}\n",
            "Client.java": "class Client { Old value; }\n",
        },
        None,
    )
    yield Case(
        "removal-use",
        {
            "Old.java": "@Deprecated(forRemoval = true) class Old {}\n",
            "Client.java": "class Client { Old value; }\n",
        },
        None,
    )
    yield from finalizers()
    yield from resources()
    yield slots(
        "finally",
        """        try {
            int x = 42 / n;
            n += x;
        } finally {
            int y = n;
            n += y;
        }
        int z = n;
        n += z;""",
    )
    yield Case(
        "disconnected-handlers",
        {
            "T.java": """import java.io.*;
class T {
    static void f(Closeable c) throws IOException { try (c) { return; } }
    static void g(int i) { try { return; } finally {i++;} }
    static void h(int i) { try { return; } catch (RuntimeException e) {i++;} }
    static void k(int i) { try { } catch (RuntimeException e) {i++;} }
}
"""
        },
        None,
    )
    yield Case(
        "method-binary-qualifier",
        {
            "Calls.java": """interface Root { default int f() { return 1; } }
interface Child extends Root {}
class Mid implements Child {}
class Calls extends Mid {
    String message(java.util.ServiceConfigurationError e) { return e.getMessage(); }
    int sum(Mid m, Child c) { return f() + m.f() + c.f() + super.f(); }
    String parent() { return super.toString(); }
    String object(Child c) { return c.toString(); }
    <T extends Number & Child> int bound(T t) { return t.f(); }
}
"""
        },
        None,
    )
    yield Case(
        "method-inherited-static-import",
        {
            "p/Base.java": "package p; public class Base { public static int f() { return 1; } }\n",
            "p/Sub.java": "package p; public class Sub extends Base {}\n",
            "q/Calls.java": """package q;
import static p.Sub.f;
class Calls {
    int sum() { return f() + p.Sub.f(); }
}
""",
        },
        None,
    )
    yield Case(
        "enhanced-for-iterator",
        {
            "Loops.java": """import java.util.*;
class Loops {
    <T extends Number & List<Integer>> int sum(Set<Integer> s, LinkedList<Integer> l,
            T t, int[] values) {
        int n = 0;
        for (int i : s) {
            n += i;
        }
        for (int i : l) n += i;
        for (int i : t) n += i;
        for (int i : values) {
            n += i;
        }
        return n;
    }
}
"""
        },
        None,
    )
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

    # JavaCompiler's BY_TODO policy generates complete top-level classes,
    # including their nests, until the first error. Keep source order distinct
    # from filename order and vary the phase in which the error is found.
    missing = "class Bad { int f() { return missing; } }\n"
    yield Case(
        "batch-files",
        {
            "Zed.java": "class Zed {}\n",
            "Bad.java": missing,
            "After.java": "class After {}\n",
        },
        None,
        "cant.resolve.location",
    )
    yield Case(
        "batch-siblings",
        {"All.java": "class Zed {}\n" + missing + "class After {}\n"},
        None,
        "cant.resolve.location",
    )
    yield Case(
        "batch-nests",
        {
            "Outer.java": "class Outer { class Member {} }\n",
            "Host.java": """class Host {
    class Good {}
    class Broken { int f() { return missing; } }
}
""",
        },
        None,
        "cant.resolve.location",
    )

    # Completing a signature can enqueue another top-level class before
    # the next input. A body-only reference is resolved after that queue
    # has been built. The back edge must never enqueue First twice.
    for kind, member in (
        ("signature", "Last value;"),
        ("body", "void f() { new Last(); }"),
    ):
        yield Case(
            "batch-cycle-" + kind,
            {
                "First.java": f"class First {{ {member} }}\n",
                "Bad.java": missing,
                "Last.java": "class Last { First value; }\n",
            },
            None,
            "cant.resolve.location",
        )
    yield Case(
        "batch-superclass",
        {
            "Child.java": "class Child extends Base { int f() { return true; } }\n",
            "Other.java": "class Other { int g() { return false; } }\n",
            "Base.java": "class Base { int h() { return missing; } }\n",
        },
        None,
        "cant.resolve.location",
    )
    yield Case(
        "batch-cyclic-inheritance",
        {
            "First.java": "class First {}\n",
            "Left.java": "class Left extends Right {}\n",
            "Right.java": "class Right extends Left {}\n",
            "Bad.java": missing,
        },
        None,
        "cyclic.inheritance",
    )

    # Parse errors halt member entry. Errors in member signatures prevent
    # generation but allow attribution of the bodies. A flow error prevents
    # later flow checks while leaving attribution active.
    yield Case(
        "batch-parse-recovery",
        {
            "First.java": "class First {}\n",
            "Broken.java": "class Broken { int x = 1\n int y = 2\n }\n",
            "Bad.java": missing,
        },
        None,
        "expected",
    )
    yield Case(
        "batch-member-entry",
        {
            "First.java": "class First { int f() { return true; } }\n",
            "Second.java": "class Second { Missing field; }\n",
            "Bad.java": missing,
        },
        None,
        "cant.resolve.location",
    )
    yield Case(
        "batch-flow",
        {
            "First.java": "class First { int f() {} }\n",
            "Second.java": "class Second { int g() {} }\n",
            "Bad.java": missing,
        },
        None,
        "missing.ret.stmt",
    )
    yield Case(
        "batch-branch-recovery",
        {
            "Branches.java": """class Branches {
    int f(boolean b) {
        int x = missing;
        if (b) {
            return absent;
        } else {
            return false;
        }
    }
    int g() { return true; }
}
"""
        },
        None,
        "cant.resolve.location",
    )

    # Warnings can appear between errors. Mandatory unchecked notes appear
    # at the end, before the counts, even when compilation fails.
    yield Case(
        "batch-mixed-diagnostics",
        {
            "Zed.java": """class Zed {
    strictfp void f(java.util.List xs) { xs.add(1); }
}
""",
            "Broken.java": """class Broken {
    int g() { return false; }
    strictfp void f() {}
}
""",
            "After.java": """class After {
    strictfp void f() {}
    int g() { return missing; }
}
""",
        },
        None,
        "prob.found.req",
    )
    raw = "void add(java.util.List xs) { xs.add(1); xs.add(2); }"
    yield Case(
        "batch-notes-one-file",
        {"Both.java": f"class A {{ {raw} }}\nclass B {{ {raw} }}\n"},
        None,
    )
    yield Case(
        "batch-notes-two-files",
        {
            "A.java": f"class A {{ {raw} }}\n",
            "B.java": f"class B {{ {raw} }}\n",
        },
        None,
    )
    yield Case(
        "batch-notes-after-error",
        {
            "Zed.java": f"class Zed {{ {raw} }}\n",
            "Bad.java": missing,
            "After.java": f"class After {{ {raw} }}\n",
        },
        None,
        "cant.resolve.location",
    )
    yield Case(
        "batch-suppression",
        {
            "Quiet.java": f"""@SuppressWarnings({{"unchecked", "strictfp"}})
class Quiet {{
    strictfp {raw}
}}
""",
            "Scoped.java": f"""class Scoped {{
    @SuppressWarnings("unchecked") {raw}
    @SuppressWarnings("strictfp") strictfp void f() {{}}
}}
""",
        },
        None,
    )
    yield Case(
        "batch-suppression-scope",
        {
            "Quiet.java": f'@SuppressWarnings("unchecked") class Quiet {{ {raw} }}\n',
            "Loud.java": f"class Loud {{ {raw} }}\n",
        },
        None,
    )

    # Suppression counts include diagnostics past the display limit.
    methods = "".join(
        f"    int m{i}() {{ return missing; }}\n" for i in range(103)
    )
    yield Case(
        "batch-error-limit",
        {"Many.java": "class Many {\n" + methods + "}\n"},
        None,
        "cant.resolve.location",
    )
    yield Case(
        "batch-member-cycles",
        {
            "All.java": """class First extends First {}
class Second implements Second.Inner { interface Inner {} }
class Later { int f() { return missing; } }
"""
        },
        None,
        "cyclic.inheritance",
    )

    yield Case(
        "unchecked-varargs",
        {"Args.java": "class Args { static <T> void call(T... args) {} }\n"},
        None,
    )
    yield Case(
        "safe-varargs",
        {
            "Trust.java": """class Trust {
    @SafeVarargs private <T> void direct(T... args) {}
    @SafeVarargs static void take(String... args) {}
    @SafeVarargs <T> Trust(T... args) {}
    @SuppressWarnings("unchecked") <T> void use(T... args) {}
}
"""
        },
        None,
    )
    yield Case(
        "invalid-safe-varargs",
        {
            "Trust.java": """class Prefix {}
class Trust {
    @SafeVarargs <T> void virtual(T... args) {}
    @SafeVarargs static void fixed(int arg) {}
    @SafeVarargs Trust(int value) {}
}
"""
        },
        None,
        "varargs.invalid.trustme.anno",
    )

    for missing, first_error in (
        ("class BadType { Missing field; }", "cant.resolve.location"),
        ("", "does.not.override.abstract"),
    ):
        yield Case(
            "batch-bound-" + ("entry" if missing else "attribution"),
            {
                "All.java": f"""class OK {{}}
class NoMethod implements Required<Integer> {{}}
class BadBound {{ Required<String> field; }}
{missing}
interface Required<T extends Number> {{ T get(); }}
"""
            },
            None,
            first_error,
        )

    yield Case(
        "anonymous-generic-override",
        {
            "Factory.java": """abstract class Factory<T> {
    abstract <K extends T> K copy(K key);
    static <E> Factory<E> make() {
        return new Factory<E>() {
            @Override <U extends E> U copy(U key) { return key; }
        };
    }
}
"""
        },
        None,
    )

    for kind, member in (("inherited", ""), ("declared", "interface Tag {}")):
        yield Case(
            "qualified-cycle-" + kind,
            {
                "All.java": f"""class Root {{ interface Tag {{}} }}
class First extends Root implements Second.Tag {{}}
class Second extends Root implements First.Tag {{ {member} }}
"""
            },
            None,
            "cyclic.inheritance",
        )

    yield Case(
        "batch-nested-order",
        {
            "Outer.java": """class Outer {
    int before() { return first; }
    class Inner { int inside() { return second; } }
    int after() { return third; }
}
"""
        },
        None,
        "cant.resolve.location",
    )
    yield Case(
        "batch-inner-types",
        {
            "Outer.java": """class Outer<T> { static class Static<T> {} class Inner<T> {} }
class StaticUse { Outer<String>.Static<String> bad; }
class RawMember { Outer<String>.Inner bad; }
class RawOuter { Outer.Inner<String> bad; }
"""
        },
        None,
        "cant.select.static.class.from.param.type",
    )
    yield Case(
        "batch-annotation-cycle",
        {
            "All.java": """import java.lang.annotation.Repeatable;
class Before {}
@Repeatable(Tag.class)
@interface Tag { Tag[] value() default {}; }
@Tag @Tag class Tagged {}
"""
        },
        None,
        "cyclic.annotation.element",
    )

    yield Case(
        "wildcard-array-containment",
        {
            "Rules.java": """class Rules {
    interface Rule<T> {}
    @SafeVarargs static <T> Rule<T> combine(Rule<? super T>... rules) {
        return null;
    }
    static void check(Rule<? super Number>[] inputs) {
        combine(inputs);
    }
}
"""
        },
        None,
    )
    yield raw_bound("functional-raw-bound", "")
    yield raw_bound(
        "functional-raw-bound-suppressed", '@SuppressWarnings("unchecked") '
    )

    yield Case(
        "anonymous-constructor-annotations",
        {
            "Build.java": """import java.lang.annotation.*;
@Target(ElementType.TYPE_USE)
@Retention(RetentionPolicy.RUNTIME)
@interface Tag {}
class Build {
    <T> Build() {}
    static Build direct() { return new <@Tag String> Build(); }
    static Build subclass() { return new <@Tag String> Build() {}; }
}
"""
        },
        None,
    )

    # Keep each lifetime pattern in a separate classfile. A branch inside
    # a scope makes the verifier type of the live local visible at its join.
    yield slots(
        "siblings",
        """        {
            int x = n;
            if (n > 0) n++;
            n += x;
        }
        {
            String x = "abc";
            if (n < 0) n--;
            n += x.length();
        }""",
    )
    yield slots(
        "nested",
        """        {
            int outer = n;
            { int a = n; n += a; }
            { int b = n; n += b; }
            n += outer;
        }
        int last = n;
        n += last;""",
    )
    yield slots(
        "wide",
        """        {
            long x = n;
            if (n > 0) n++;
            n += (int) x;
        }
        {
            int x = n, y = n + 1;
            if (n < 0) n--;
            n += x + y;
        }
        double x = n;
        if (n == 0) n++;
        n += (int) x;""",
    )
    yield slots(
        "branches",
        """        if (n > 0) { long x = n; n += (int) x; }
        else { String x = "abc"; n += x.length(); }
        int y = n;
        n += y;""",
    )
    yield slots(
        "loop",
        """        for (int i = 0; i < n; i++) {
            int x = i;
            n -= x;
        }
        long y = n;
        if (n > 0) n += (int) y;""",
    )
    yield slots(
        "catches",
        """        try {
            int x = 42 / n;
            n += x;
        } catch (ArithmeticException e) {
            if (n < 0) throw e;
            n++;
        } catch (RuntimeException e) {
            if (n > 0) throw e;
            n--;
        }
        int y = n;
        n += y;""",
    )
    yield slots(
        "nested-catch",
        """        try {
            try {
                n = 1 / n;
            } catch (ArithmeticException e) {
                n++;
            }
            n = 2 / n;
        } catch (RuntimeException e) {
            n--;
        }""",
    )
    yield Case(
        "slots-annotations",
        {
            "Slots.java": """import java.lang.annotation.*;

@Target(ElementType.TYPE_USE)
@Retention(RetentionPolicy.RUNTIME)
@interface Mark { int value(); }

class Slots {
    static int f(int n) {
        { @Mark(1) int x = n; n += x; }
        { @Mark(2) int unused; }
        { @Mark(3) String x = "abc"; n += x.length(); }
        return n;
    }
}
"""
        },
        None,
    )
    # Even without a store, the long sets max_locals to three. The int
    # that follows the block reuses its first slot.
    yield slots(
        "unused",
        """        { long unused; }
        int x = n;
        n += x;""",
    )


def raw_bound(name, suppression):
    return Case(
        name,
        {
            "Tasks.java": """class Tasks {
    static class Node<T> {}
    static class Child<T> extends Node<T> {}
    interface Task<T extends Node<T>> { void run(T value); }
    static <T extends Node<T>> void submit(Task<T> task) {}
    %sstatic void test() { submit((Child raw) -> {}); }
}
"""
            % suppression
        },
        None,
        "prob.found.req",
    )


def deprecations():
    yield Case(
        "deprecation-javadoc-tags",
        {
            "Tags.java": """/** @deprecated */ class Tags {
    /** @deprecated */ int first, second;
    /** @deprecated */ @Deprecated int annotated;
    /** @deprecated */ @SuppressWarnings("dep-ann") void quiet() {}
    /** @deprecated */ Tags() {}
    /** @deprecated */ strictfp void method() {}
    /** @deprecated */ static class Nested {
        /** @deprecated */ int field;
    }
    /** @deprecated */ enum Kind { /** @deprecated */ VALUE }
}
"""
        },
        None,
    )
    yield Case(
        "deprecation-source-and-binary",
        {
            "Dep.java": """@Deprecated(forRemoval=true) class X {
    @Deprecated(forRemoval=true) static long field;
    @Deprecated(forRemoval=true) static void f(String a){}
    @Deprecated(forRemoval=true) X(){}
}
@Deprecated class Y {}
class Use {
   X a;
   Y b;
   void m() {
     java.lang.SecurityManager mgr = System.getSecurityManager();
     long v = X.field;
     X.f("");
     new X();
     java.lang.System.getSecurityManager();
   }
}
"""
        },
        None,
    )
    yield Case(
        "deprecation-mixed-notes",
        {
            "Legacy.java": """class Legacy {
 static void f(java.util.List list) {
    list.add(1);
    new java.util.Date().getYear();
 }
}
"""
        },
        None,
    )
    yield Case(
        "deprecation-suppression",
        {
            "Lints.java": """class OldApi {
    @Deprecated static void old() {}
    @Deprecated(forRemoval=true) static int removing() {return 1;}
    @Deprecated(forRemoval=true) static int removing(int i) {return i;}
}
@Deprecated class OldClient {
  @Deprecated void use() { OldApi.old(); OldApi.removing(); }
}
class QuietClient {
  @SuppressWarnings({"dep-ann","deprecation","removal"})
  /** @deprecated */ void use() { OldApi.old(); OldApi.removing(); }
}
class NoisyClient {
  int f = OldApi.removing();
  NoisyClient(){}
  NoisyClient(int x){}
  void noisy() { OldApi.removing(OldApi.removing()); }
}
"""
        },
        None,
    )
    yield Case(
        "deprecation-anonymous",
        {
            "Anon.java": """class Anon {
  Object o = /** @deprecated */ new Object() {
      /** @deprecated */ void test(){}
  };
  /** @deprecated */ void f(){
     Object a = /** @deprecated */ new Object(){};
  }
}
"""
        },
        None,
    )
    yield Case(
        "deprecation-compact",
        {
            "Compact.java": """/** @deprecated */
void main() {}
"""
        },
        None,
    )


def finalizers():
    yield Case(
        "gen-finally-replaces-fallthrough",
        {
            "Cleanup.java": """class Cleanup {
    static void check() throws java.io.IOException {}
    void run() {
        try {
            check();
        } catch (java.io.IOException ex) {
            check();
        } finally {
            return;
        }
    }
}
"""
        },
        None,
    )
    # Keep each transfer separate so exception ranges, return temporaries
    # and line numbers can be compared independently.
    for name, method in (
        (
            "normal",
            """int f(int n) {
        try {
            n = 42 / n;
        } finally {
            n++;
        }
        return n;
    }""",
        ),
        (
            "empty",
            """int f(int n) {
        try {
        } finally {
            n++;
        }
        return n;
    }""",
        ),
        (
            "return",
            """int f(int n) {
        try {
            return 42 / n;
        } finally {
            n++;
        }
    }""",
        ),
        (
            "wide-return",
            """long f(long n) {
        try {
            return n + 1;
        } finally {
            n++;
        }
    }""",
        ),
        (
            "void-return",
            """void f(int n) {
        try {
            if (n == 0) return;
            n++;
        } finally {
            n--;
        }
    }""",
        ),
        (
            "throw",
            """void f(RuntimeException ex, int n) {
        try {
            throw ex;
        } finally {
            n++;
        }
    }""",
        ),
        (
            "override",
            """int f(int n) {
        try {
            return 42 / n;
        } finally {
            return n;
        }
    }""",
        ),
        (
            "catch",
            """int f(int n) {
        try {
            n = 42 / n;
        } catch (ArithmeticException ex) {
            n = -1;
        } finally {
            n++;
        }
        return n;
    }""",
        ),
        (
            "catch-return",
            """int f(int n) {
        try {
            if (n < 0) return -n;
            return 42 / n;
        } catch (ArithmeticException ex) {
            return 0;
        } finally {
            n++;
        }
    }""",
        ),
        (
            "nested",
            """int f(int n) {
        try {
            try {
                return 42 / n;
            } finally {
                n++;
            }
        } finally {
            n--;
        }
    }""",
        ),
        (
            "loop",
            """int f(int n) {
        while (n > 0) {
            try {
                if (n == 1) break;
                if (n == 2) continue;
                n--;
            } finally {
                n--;
            }
        }
        return n;
    }""",
        ),
        (
            "monitor",
            """int f(Object lock, int n) {
        synchronized (lock) {
            n = 42 / n;
        }
        return n;
    }""",
        ),
        (
            "monitor-return",
            """int f(Object lock, int n) {
        synchronized (lock) {
            return 42 / n;
        }
    }""",
        ),
        (
            "monitor-nested",
            """int f(Object lock, int n) {
        try {
            synchronized (lock) {
                return 42 / n;
            }
        } finally {
            n++;
        }
    }""",
        ),
    ):
        yield Case(
            f"gen-finally-{name}",
            {"Cleanup.java": f"class Cleanup {{\n    static {method}\n}}\n"},
            None,
        )


def resources():
    for name, body in (
        (
            "new",
            """        try (var r = (new StringReader("a"))) {
            n = r.read();
        }
        return n;""",
        ),
        (
            "nullable",
            """        try (Closeable r = input) {
            n++;
        }
        return n;""",
        ),
        (
            "access",
            """        try (input) {
            return 42 / n;
        }""",
        ),
        (
            "empty",
            """        try (input) {
        }
        return n;""",
        ),
        (
            "throw",
            """        try (input) {
            throw new IOException();
        }""",
        ),
        (
            "multiple",
            """        try (Closeable a = input;
             StringReader b = new StringReader("b")) {
            if (n == 0) return b.read();
            n++;
        }
        return n;""",
        ),
        (
            "catch",
            """        try (input) {
            n++;
        } catch (IOException ex) {
            n = -1;
        }
        return n;""",
        ),
        (
            "finally",
            """        try (input) {
            return 42 / n;
        } finally {
            n++;
        }""",
        ),
    ):
        yield Case(
            f"lower-resources-{name}",
            {
                "Resources.java": f"""import java.io.*;
class Resources {{
    static int f(Closeable input, int n) throws IOException {{
{body}
    }}
}}
"""
            },
            None,
        )
    yield Case(
        "resources-secondary-bound",
        {
            "Resources.java": """import java.io.*;
class Resources {
    static <T extends CharSequence & Closeable> void f(T input) throws IOException {
        try (input) { input.length(); }
        try (T r = input) { r.length(); }
    }
}
"""
        },
        None,
    )


def access_errors():
    # Resolve checks applicability before access. Keep the inaccessible
    # candidate in a failed overload set and exclude it from a winning one.
    for name, key, members, body in (
        (
            "applicable",
            "report.access",
            "private <T> void accept(T value, int... rest) {}",
            'a.accept("text", 1);',
        ),
        (
            "wrong-argument",
            "cant.apply.symbol",
            "private void accept(String value) {}",
            "a.accept(3);",
        ),
        (
            "overloads",
            "cant.apply.symbols",
            """private void accept(String value) {}
    public void accept(Boolean value) {}""",
            'a.accept("text");',
        ),
        (
            "constructor",
            "cant.apply.symbols",
            """private Api(int value) {}
    public Api(String value) {}""",
            "new Api(7);",
        ),
        (
            "visible-wins",
            None,
            """private void accept(String value) {}
    public void accept(Object value) {}""",
            'a.accept("text");',
        ),
        (
            "private-site",
            "not.def.access.class.intf.cant.access",
            """private static class Inner { public int value; }
    Inner inner;""",
            """int n = a.inner.value;
        a.inner.hashCode();""",
        ),
        (
            "varargs",
            "cant.apply.symbol",
            """private static class Hidden {}
    Hidden get() { return null; }
    void accept(Hidden... values) {}""",
            """a.accept();
        a.accept(a.get());""",
        ),
        (
            "overloaded-varargs",
            "prob.found.req",
            """private static class Hidden {}
    Hidden get() { return null; }
    <T> void accept(Hidden... values) {}
    <T> void accept(Object... values) {}""",
            """a.accept(a.get());
        a.<String>accept(a.get());""",
        ),
    ):
        source = f"""class Api {{
    {members}
}}
class Caller {{
    void call(Api a) {{
        {body}
    }}
}}
"""
        yield Case("access-" + name, {"Caller.java": source}, None, key)
    yield Case(
        "access-protected-qualifier",
        {
            "api/Base.java": """package api;
public class Base<T> {
    protected T value;
    protected T accept(T arg) { return arg; }
}
""",
            "Caller.java": """class Caller extends api.Base<String> {
    void call(api.Base<String> other) {
        String s = other.value;
        other.accept("text");
    }
}
""",
        },
        None,
        "report.access",
    )
    yield Case(
        "access-permits",
        {
            "Base.java": """sealed class Base permits Scope.Child {}
class Scope {
    private static final class Child extends Base {}
}
"""
        },
        None,
        "report.access",
    )


def checked_exceptions():
    # FlowAnalyzer queues uncaught exceptions by site until the end of
    # each method or lambda. Catch errors and warnings are issued during
    # the scan, so the full stderr comparison checks more than source order.
    unreported = "unreported.exception.need.to.catch.or.throw"
    for name, key, members in (
        (
            "generic-reference",
            None,
            """    interface A { <E extends Exception> void call(E e) throws E; }
    interface B { <F extends Exception> void call(F f) throws F; }
    interface Both extends A, B {}
    static <X extends Exception> void relay(X x) throws X { throw x; }
    Both callback = Flow::relay;
    void run(IOException e) throws IOException { callback.call(e); }""",
        ),
        (
            "generic-reference-wide",
            "incompatible.thrown.types.in.mref",
            """    interface A { <E extends Exception> void call(E e) throws E; }
    static void wide(Exception x) throws Exception {}
    A callback = Flow::wide;""",
        ),
        (
            "reference-list",
            "incompatible.thrown.types.in.mref",
            """    interface Task { void run() throws IOException; }
    static void bad() throws IOException, InterruptedException {}
    Task callback = Flow::bad;""",
        ),
        (
            "throw-sites",
            unreported,
            """    void run(boolean first) {
        if (first) throw new IOException();
        throw new IOException();
    }""",
        ),
        (
            "call-order",
            unreported,
            """    int read() throws IOException { return 0; }
    void use(int a, int b) throws InterruptedException, IOException {}
    void run() {
        use(read(), read());
    }""",
        ),
        (
            "repeated-sites",
            unreported,
            """    void read() throws IOException {}
    void run() {
        try {
            read(); read();
        } catch (RuntimeException ignored) {
            read();
        }
    }""",
        ),
        (
            "never-thrown",
            "except.never.thrown.in.try",
            """    void run() {
        try {} catch (IOException ignored) {}
        try {} catch (java.io.EOFException | InterruptedException ignored) {}
    }""",
        ),
        (
            "already-caught",
            "except.already.caught",
            """    void run() {
        try { throw new IOException(); }
        catch (Exception first) {}
        catch (IOException second) {}
    }""",
        ),
        (
            "related-alternatives",
            "multicatch.types.must.be.disjoint",
            """    void run() {
        try { throw new IOException(); }
        catch (IOException | Exception related) {}
    }""",
        ),
        (
            "unreachable-catch",
            None,
            """    void read() throws EOFException {}
    void run() {
        try { read(); }
        catch (EOFException first) {}
        catch (IOException rest) {}
    }""",
        ),
        (
            "unreachable-catch-pair",
            unreported,
            """    void read() throws EOFException, FileNotFoundException {}
    void specific() {
        try { read(); }
        catch (EOFException | FileNotFoundException both) { throw both; }
        catch (IOException rest) {}
    }
    void broad() {
        try { read(); }
        catch (Exception both) { throw both; }
    }""",
        ),
        (
            "precise-rethrow",
            unreported,
            """    void read() throws IOException, InterruptedException {}
    void run() throws IOException {
        try { read(); }
        catch (Exception failure) { throw failure; }
    }""",
        ),
        (
            "reassigned-rethrow",
            unreported,
            """    void run(boolean fail) throws IOException {
        try { throw new IOException(); }
        catch (Exception failure) {
            if (fail) throw failure;
            failure = new IOException();
        }
    }""",
        ),
        (
            "default-constructor",
            "unreported.exception.default.constructor",
            """    static class Base {
        Base() throws IOException {}
    }
    static class Child extends Base {}""",
        ),
        (
            "constructor-sites",
            unreported,
            """    static class Base {
        Base() throws IOException {}
    }
    static class Child extends Base {
        Child() { super(); }
    }
    Base build() { return new Base(); }""",
        ),
        (
            "implicit-close",
            "unreported.exception.implicit.close",
            """    void run(InputStream input) {
        try (InputStream first = input; InputStream second = input) {
            first.read();
            second.read();
        }
    }""",
        ),
        (
            "resource-order",
            unreported,
            """    InputStream open() throws InterruptedException { return null; }
    void run() {
        try (InputStream first = open(); InputStream second = open()) {}
    }""",
        ),
        (
            "resource-reference",
            unreported,
            """    final InputStream other = null;
    void run(InputStream input) {
        try (input; this.other) {}
    }""",
        ),
        (
            "lambda-body",
            unreported,
            """    void read() throws IOException {}
    void run() throws IOException {
        Runnable first = () -> read();
        Runnable second = () -> { read(); throw new IOException(); };
    }""",
        ),
        (
            "pending-order",
            unreported,
            """    void read() throws IOException {}
    void run() {
        read();
        Runnable callback = () -> read();
        try {} catch (IOException ignored) {}
        read();
    }""",
        ),
        (
            "finally-order",
            unreported,
            """    void read() throws IOException {}
    void run() {
        try { read(); }
        finally { read(); }
        try { read(); }
        finally { throw new InterruptedException(); }
    }""",
        ),
        (
            "class-order",
            unreported,
            """    static int read() throws IOException { return 0; }
    void run() { read(); }
    int value = read();
    static int initial = read();
    static class Nested {
        void run() { read(); }
    }""",
        ),
    ):
        source = f"""import java.io.*;

class Flow {{
{members}
}}
"""
        yield Case("checked-" + name, {"Flow.java": source}, None, key)


def receiver_lookup():
    static = "non-static.cant.be.ref"
    early = "cant.ref.before.ctor.called"
    for name, key, source in (
        # A local record cannot capture its enclosing method's parameter.
        # The inaccessible parameter still shadows the enclosing field.
        (
            "capture-record-shadow",
            static,
            """class Receiver {
    static final int value = 7;
    void test(int value) {
        record Local() {
            int read() { return value; }
            int again() { return value; }
        }
    }
}""",
        ),
        (
            "capture-static-write",
            static,
            """class Receiver {
    void test(int value) {
        class Local { static void write() { value = 3; } }
    }
}""",
        ),
        (
            "capture-static-nested",
            static,
            """class Receiver {
    void test(int value) {
        class Local {
            static int run() {
                class Nested { int read() { return value; } }
                return new Nested().read();
            }
        }
    }
}""",
        ),
        (
            "capture-record-component",
            None,
            """class Receiver {
    void test(int value) {
        record Local(int value) { int read() { return value; } }
    }
}""",
        ),
        (
            "capture-static-parameter",
            None,
            """class Receiver {
    void test(int value) {
        class Local {
            static int run(int value) {
                class Nested { int read() { return value; } }
                return new Nested().read();
            }
        }
    }
}""",
        ),
        (
            "static-explicit",
            static,
            """class Receiver {
    static Object self() { return this; }
    static String text() { return super.toString(); }
}""",
        ),
        (
            "static-implicit",
            static,
            """class Receiver {
    int value;
    int read() { return value; }
    static int copy = value;
    static int sum() { return value + read(); }
}""",
        ),
        (
            "type-qualified",
            static,
            """class Receiver {
    int value;
    int add(int n) { return value + n; }
    void update() {
        Receiver.value = 2;
        int copy = Receiver.value;
        Receiver.add(copy);
    }
}""",
        ),
        # Applicability and specificity precede the static context check.
        (
            "static-overload",
            static,
            """class Receiver {
    int pick(String value) { return 1; }
    static int pick(Object value) { return 2; }
    static int first() { return pick("text"); }
    static int second() { return Receiver.pick("text"); }
}""",
        ),
        (
            "static-generic",
            static,
            """class Receiver {
    @SafeVarargs final <T extends Number> T first(T... values) { return values[0]; }
    static Long explicit() { return Receiver.<Long>first(1L); }
    static Integer inferred() { return first(2); }
}""",
        ),
        (
            "static-type-parameter",
            static,
            """class Receiver<T> {
    static T value;
    static T copy(T source) { return source; }
    static class Nested { T item; }
}""",
        ),
        (
            "static-enclosing",
            static,
            """class Receiver {
    int value;
    class Inner {
        static Receiver outer() { return Receiver.this; }
    }
    static class Nested {
        int read() { return value; }
        Inner create() { return new Inner(); }
    }
}""",
        ),
        (
            "static-lambda",
            static,
            """import java.util.function.IntSupplier;
class Receiver {
    int read() { return 1; }
    static IntSupplier implicit() { return () -> read(); }
    static IntSupplier explicit() { return this::read; }
}""",
        ),
        (
            "static-recovery",
            static,
            """class Receiver {
    int value;
    void read() {}
    static void run() {
        read();
        missing();
        Receiver.value = 1;
        this.read();
    }
}""",
        ),
        (
            "early-explicit",
            early,
            """class Receiver {
    int value;
    Receiver() {
        Object self = this;
        int copy = this.value;
        super.hashCode();
        super();
    }
}""",
        ),
        (
            "early-implicit",
            early,
            """class Receiver {
    int value;
    int add(int n) { return value + n; }
    Receiver() {
        int copy = value;
        add(1);
        super();
    }
}""",
        ),
        (
            "early-delegation",
            early,
            """class Receiver {
    int value;
    int read() { return value; }
    Receiver() { this(value); }
    Receiver(int n) { this(n, read()); }
    Receiver(int a, int b) {}
}""",
        ),
        (
            "early-updates",
            "cant.assign.initialized.before.ctor.called",
            """class Receiver {
    static class Parent { int inherited; }
    static class Child extends Parent {
        int initialized = 1;
        int value;
        Child() {
            this.initialized = 2;
            inherited = 3;
            value++;
            this.value += 4;
            super();
        }
    }
}""",
        ),
        (
            "early-lambda",
            early,
            """class Receiver {
    int value;
    void run() {}
    Receiver() {
        Runnable write = () -> value = 1;
        Runnable call = () -> run();
        super();
    }
}""",
        ),
        (
            "early-inner",
            early,
            """class Receiver {
    class Inner {}
    Receiver() {
        Inner nested = new Inner();
        class Local {
            Receiver owner() { return Receiver.this; }
        }
        super();
    }
}""",
        ),
        (
            "early-qualified-invocation",
            early,
            """class Receiver {
    class Parent {}
    class Child extends Parent {
        Child() { this.super(); }
    }
}""",
        ),
        (
            "early-inherited-writes",
            early,
            """class Parent { int x; }
class Receiver extends Parent {
    final int y = 0;
    Receiver() {
        this.x = 1;
        super.x = 2;
        Receiver.this.x = 3;
        y = 4;
        super();
    }
}""",
        ),
        (
            "static-lambda-block",
            static,
            """class Receiver {
    int x;
    static Runnable f() {
        return () -> {
            Object self = this;
            x++;
        };
    }
}""",
        ),
        (
            "interface-field",
            "not.encl.class",
            """interface Parent { int x = 1; }
class Receiver implements Parent {
    int y = Parent.super.x;
}""",
        ),
        # A constructor prologue may initialize fields declared by this
        # class, read its enclosing instance, or use a different receiver.
        (
            "early-assignments",
            None,
            """class Receiver {
    final int value;
    long total;
    Receiver(int n) {
        this.value = n;
        total = n + 1L;
        super();
    }
}""",
        ),
        (
            "early-enclosing",
            None,
            """class Receiver {
    int value;
    int read() { return value; }
    class Inner {
        final int copy;
        Inner(Receiver other) {
            this.copy = Receiver.this.read() + other.value;
            super();
        }
    }
}""",
        ),
        (
            "static-shadow",
            None,
            """class Receiver<T> {
    T value;
    int pick(String text) { return 1; }
    static int pick(Object item) { return 2; }
    static <T> int run(Receiver<T> other, T value) {
        other.value = value;
        return pick(value) + other.pick("text");
    }
}""",
        ),
    ):
        yield Case(
            "receiver-" + name, {"Receiver.java": source + "\n"}, None, key
        )


def pattern_dispatch():
    for name, params, arms in (
        (
            "bindings",
            "Object value",
            """case String s -> {
                int size = s.length();
                yield size;
            }
            case Number n -> n.intValue();
            default -> 0;""",
        ),
        (
            "restart",
            "Object value, int limit",
            """case null -> -1;
            case String s when s.length() > limit -> 1;
            case String s when s.isEmpty() -> 2;
            case String s -> s.length();
            default -> 0;""",
        ),
        (
            "guard-scope",
            "Object value, Object other",
            """case CharSequence s when other instanceof String t
                    && t.startsWith(s.toString()) -> t.length();
            case String t -> t.length();
            default -> 0;""",
        ),
        (
            "alternatives",
            "Object value, boolean enabled",
            """case String _, Integer _ when enabled -> 1;
            case Number _ -> 2;
            default -> 0;""",
        ),
        (
            "unconditional",
            "Number value",
            """case Integer i -> i;
            case Number n -> n.intValue();""",
        ),
        (
            "null",
            "Object value",
            """case Object o -> o.hashCode();
            case null -> 0;""",
        ),
        (
            "arrays",
            "Object value",
            """case long[] a -> a.length;
            case String[][] a -> a[0].length;
            case null, default -> 0;""",
        ),
        (
            "enum",
            "java.time.DayOfWeek value",
            """case SATURDAY, SUNDAY -> 0;
            case java.time.DayOfWeek day -> day.getValue();""",
        ),
        (
            "qualified-enum",
            "Object value",
            """case java.time.DayOfWeek.MONDAY -> 1;
            case java.time.DayOfWeek day -> day.getValue();
            default -> 0;""",
        ),
        (
            "alternatives-default",
            "Object value",
            """case Integer i -> i;
            case String _, Object _ -> 1;""",
        ),
    ):
        source = f"""class Dispatch {{
    static int pick({params}) {{
        return switch (value) {{
            {arms}
        }};
    }}
}}
"""
        yield Case("pattern-dispatch-" + name, {"Dispatch.java": source}, None)
    yield Case(
        "pattern-dispatch-fallthrough",
        {
            "Dispatch.java": """class Dispatch {
    static int pick(Object value) {
        int n = 0;
        switch (value) {
            case String s:
                n = s.length();
                break;
            case Number s:
                n = s.intValue();
            default:
                n++;
        }
        return n;
    }
}
"""
        },
        None,
    )
    for name, components, arms in (
        (
            "shared",
            "Object value",
            """case Box(String s) -> s.length();
            case Box(Integer i) -> i;""",
        ),
        (
            "guard",
            "Object value",
            """case Box(String s) when s.isEmpty() -> 0;
            case Box(String s) -> s.length();
            case Box(var x) -> 1;""",
        ),
        (
            "tail",
            "Object key, Object value",
            """case Box(String s, Integer i) -> i;
            case Box(String s, Long n) -> n.intValue();""",
        ),
    ):
        source = f"""class Dispatch {{
    static int pick(Object value) {{
        return switch (value) {{
            {arms}
            default -> -1;
        }};
    }}
}}
record Box({components}) {{}}
"""
        yield Case("pattern-record-" + name, {"Dispatch.java": source}, None)
    yield Case(
        "pattern-dispatch-record",
        {
            "Dispatch.java": """class Dispatch {
    static int pick(Object value) {
        return switch (value) {
            case Pair(int a, int b) -> a + b;
            default -> 0;
        };
    }
}
record Pair(int x, int y) {}
"""
        },
        None,
    )


def extended(*, include_shared=True):
    yield from parity(include_shared=include_shared)
    yield lower_bound_case(
        "invariant",
        """
        List<String> texts = new ArrayList<>();
        Object bad = locked(texts, String::new, 2);
        """,
        "cant.apply.symbol",
    )
    yield lower_bound_case(
        "explicit",
        "Object bad = Main.<String>choose(String::new, 2);",
        "cant.apply.symbol",
    )
    yield lower_bound_case(
        "upper",
        "Number bad = choose(String::new, 2);",
        "prob.found.req",
    )
    yield lower_bound_case(
        "fixed-input",
        """
        Supplier<String> factory = String::new;
        Object bad = choose(factory, 2);
        """,
        "cant.apply.symbol",
    )
    # The CLI test verifies the same fixture independently. The pinned
    # javac accepts this source but the JVM rejects its output.
    pattern = (
        ROOT / "crates/jolt_cli/tests/java/pattern-constant-local/Main.java"
    )
    yield Case(
        "pattern-constant-local",
        {"Main.java": pattern.read_text(encoding="utf-8")},
        None,
    )
