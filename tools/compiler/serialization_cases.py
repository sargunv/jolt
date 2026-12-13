"""SerializedLambda round trips and invalid inputs under JVM verification."""

from textwrap import dedent, indent

from cases import Case, invalid


def round_trip(name, body, members=""):
    return Case(
        "serialization-" + name,
        {
            "Main.java": f"""import java.io.*;
import java.util.function.*;
public class Main {{
    static <T> T copy(T value) throws IOException, ClassNotFoundException {{
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (ObjectOutputStream out = new ObjectOutputStream(bytes)) {{
            out.writeObject(value);
        }}
        try (ObjectInputStream in = new ObjectInputStream(
                new ByteArrayInputStream(bytes.toByteArray()))) {{
            return (T) in.readObject();
        }}
    }}
{indent(dedent(members).strip(), "    ")}
    public static void main(String[] args) throws Exception {{
{indent(dedent(body).strip(), "        ")}
    }}
}}
"""
        },
    )


def serialization_cases():
    yield round_trip(
        "captures",
        """
        boolean flag = true;
        byte b = 2;
        char c = 'C';
        short s = 300;
        int n = 12345;
        long l = 4294967297L;
        float f = -1.5f;
        double d = Math.PI;
        String[][] text = {{"value"}};
        Object missing = null;
        Message message = suffix -> "" + flag + b + c + s + n + l + f + d
            + text[0][0] + missing + suffix;
        Message restored = copy(message);
        text[0][0] = "changed";
        System.out.println(restored.apply("!"));
        System.out.println(copy(restored).apply("?"));
        """,
        """
        interface Parent extends Serializable {}
        interface Message extends Parent, UnaryOperator<String> {}
        """,
    )
    yield round_trip(
        "generic-captures",
        """
        System.out.println(copy(read("hello")).get());
        System.out.println(copy(first(java.util.List.of("world"))).get());
        """,
        """
        interface Read extends Serializable, Supplier<Object> {}
        static <T> Read read(T value) {
            return () -> value;
        }
        static <T> Read first(java.util.List<T> values) {
            return () -> values.get(0);
        }
        """,
    )
    yield round_trip(
        "receiver",
        """
        Counter counter = new Counter();
        Add add = counter.adder(7);
        Add multiply = counter::multiply;
        System.out.println(copy(add).applyAsInt(12));
        System.out.println(copy(multiply).applyAsInt(3));
        System.out.println(copy(counter.defaultAdd()).applyAsInt(1));
        """,
        """
        interface Add extends Serializable, IntUnaryOperator {}
        interface Value extends Serializable {
            int value();
            default Add defaultAdd() { return n -> n + value(); }
        }
        static class Counter implements Value {
            int base = 23;
            public int value() { return base; }
            private int multiply(int n) { return base * n; }
            Add adder(int amount) { return n -> base + amount + n; }
        }
        """,
    )
    yield round_trip(
        "nested",
        """
        int base = 10;
        Make factory = n -> () -> base + n;
        Read first = copy(factory).apply(32);
        System.out.println(copy(first).getAsInt());
        System.out.println(copy(new Owner().factory()).get());
        System.out.println(copy(new Owner().staticCall()).get());
        """,
        """
        interface Make extends IntFunction<Read>, Serializable {}
        interface Read extends IntSupplier, Serializable {}
        interface Text extends Supplier<String>, Serializable {}
        static class Owner {
            static String label() { return "static"; }
            Text factory() { return () -> new String("fresh"); }
            Text staticCall() { return () -> label(); }
        }
        """,
    )
    yield round_trip(
        "local",
        """
        System.out.println(copy(local(40)).applyAsInt(2));
        System.out.println(copy(anonymous(41)).applyAsInt(1));
        """,
        """
        interface Add extends Serializable, IntUnaryOperator {}
        static Add local(int base) {
            class Local {
                Add make() { return n -> n + base; }
            }
            return new Local().make();
        }
        static Add anonymous(int base) {
            Supplier<Add> supplier = new Supplier<Add>() {
                public Add get() { return n -> n + base; }
            };
            return supplier.get();
        }
        """,
    )
    yield round_trip(
        "locals-and-bridges",
        """
        Object result = copy(new Main().formatter(7L));
        System.out.println(((Wide) result).apply("short"));
        System.out.println(((Specific) result).apply("longer"));
        """,
        """
        @java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE)
        @interface Mark {}
        interface Wide { Object apply(String value); }
        interface Specific { String apply(String value); }
        Object formatter(long offset) {
            return (Serializable & Wide & Specific) value -> {
                @Mark String text = value;
                int count = 0;
                for (int i = 0; i < text.length(); i++) count++;
                return text + (offset + count);
            };
        }
        """,
    )
    yield round_trip(
        "references",
        """
        Read unbound = String::length;
        Get<Integer> bound = "abc"::length;
        Get<String> construct = String::new;
        Get<String> repeated = String::new;
        Make<String[]> array = String[]::new;
        Get<int[]> clone = new int[] {42}::clone;
        Get<Integer> adapted = Main::count;
        System.out.println(copy(unbound).applyAsInt("java"));
        System.out.println(copy(bound).get());
        System.out.println(copy(construct).get().equals(copy(repeated).get()));
        System.out.println(copy(array).apply(12).length);
        System.out.println(copy(clone).get()[0]);
        System.out.println(copy(adapted).get());
        """,
        """
        interface Read extends Serializable, ToIntFunction<String> {}
        interface Get<T> extends Serializable, Supplier<T> {}
        interface Make<T> extends Serializable, IntFunction<T> {}
        static int count(Object... values) { return values.length; }
        """,
    )
    yield round_trip(
        "object-methods",
        """
        Hash<Marked> inherited = Marked::hashCode;
        Hash<Derived> declared = Derived::hashCode;
        System.out.println(copy(inherited).applyAsInt(new Value()));
        System.out.println(copy(declared).applyAsInt(new Value()));
        """,
        """
        interface Marked extends Serializable {}
        interface Derived extends Marked { int hashCode(); }
        static class Value implements Derived { public int hashCode() { return 42; } }
        interface Hash<T> extends ToIntFunction<T>, Serializable {}
        """,
    )
    yield round_trip(
        "dispatch",
        """
        Op aa = Main::Aa;
        Op bb = Main::BB;
        Op onlyInt = Main::convert;
        LongOp onlyLong = Main::convert;
        Op a = n -> n + 1;
        Op b = n -> n + 1;
        System.out.println(copy(aa).applyAsInt(2));
        System.out.println(copy(bb).applyAsInt(3));
        System.out.println(copy(onlyInt).applyAsInt(4));
        System.out.println(copy(onlyLong).applyAsLong(5));
        System.out.println(copy(a).applyAsInt(6) + copy(b).applyAsInt(7));
        """,
        """
        interface Op extends IntUnaryOperator, Serializable {}
        interface LongOp extends LongUnaryOperator, Serializable {}
        static int Aa(int n) { return n + 10; }
        static int BB(int n) { return n + 20; }
        static int convert(int n) { return n + 30; }
        static long convert(long n) { return n + 40; }
        """,
    )
    yield round_trip(
        "markers",
        """
        String prefix = "prefix";
        Object action = (Serializable & Marker & UnaryOperator<String>) s -> prefix + s;
        Object result = copy(action);
        System.out.println(result instanceof Marker);
        System.out.println(((UnaryOperator<String>) result).apply("!"));
        Object reference = (Supplier<String> & Serializable & Marker) " hello "::trim;
        Object second = copy(reference);
        System.out.println(second instanceof Marker);
        System.out.println(((Supplier<?>) second).get());
        """,
        "interface Marker {}",
    )
    yield round_trip(
        "bad-capture",
        """
        Object obj = new Object();
        Get nonserial = () -> obj;
        try { copy(nonserial); }
        catch (NotSerializableException expected) { System.out.println("capture"); }
        Supplier<Integer> ordinary = () -> 1;
        try { copy(ordinary); }
        catch (NotSerializableException expected) { System.out.println("target"); }
        """,
        "interface Get extends Serializable, Supplier<Object> {}",
    )
    yield round_trip(
        "invalid-linkage",
        """
        Apply actual = Main::twice;
        System.out.println(copy(actual).apply(21));
        for (int i = 0; i < 7; i++) {
            java.lang.invoke.SerializedLambda bad = new java.lang.invoke.SerializedLambda(
                Main.class, i == 0 ? "Wrong" : "Main$Apply", i == 1 ? "other" : "apply",
                i == 2 ? "()I" : "(I)I", i == 3 ? 5 : 6,
                i == 4 ? "Wrong" : "Main", i == 5 ? "other" : "twice",
                i == 6 ? "()I" : "(I)I", "(I)I", new Object[0]);
            try { copy(bad); }
            catch (InvalidObjectException e) { System.out.println("rejected " + i); }
        }
        """,
        """
        interface Apply extends Serializable { int apply(int n); }
        static int twice(int n) { return n + n; }
        """,
    )
    yield invalid(
        "serialization-nonfinal",
        "cant.ref.non.effectively.final.var",
        """
        interface Get extends java.io.Serializable { int get(); }
        void bad() { int n = 1; n++; Get value = () -> n; }
        """,
    )
    yield invalid(
        "serialization-incompatible",
        "prob.found.req",
        """
        interface Get extends java.io.Serializable { int get(); }
        Get bad = String::new;
        """,
    )
