import java.io.Serializable;
import java.util.List;
import java.util.function.Function;
import java.util.function.Supplier;

@java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE)
@interface At {
  int value();
}

abstract class SignatureCases<@At(1) X extends @At(2) Runnable> extends @At(3) Object {
  @At(4) List<@At(5) ? extends @At(6) String @At(7) []> items @At(8) [];

  abstract <@At(9) T extends @At(10) Number> @At(11) List<@At(12) T> convert(
      @At(13) SignatureCases<@At(14) X> this, @At(15) String @At(16) [] @At(17) ... names)
      throws @At(18) Exception;
}

record Samples(List<@At(19) String> ids, int @At(20) ... numbers) {}

class Uses {
  @java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE)
  @interface Checked {}

  class Nested {
    Nested(@Checked Uses Uses.this) {}
  }

  int length(@Checked Uses this, String input) {
    return input.length();
  }

  static <T> T apply(Function<String, T> function, String s) {
    return function.apply(s);
  }

  static String read(List<String> strings) {
    Supplier<String> first = () -> strings.get(0);
    return Uses.<String>apply(s -> s.trim(), first.get());
  }

  static int run() {
    Generics<Integer> value = new Generics<>(42);
    return read(List.of(" example ")).length() + value.get();
  }
}

class CodeSites {
  <T> CodeSites(T value) {}

  static <T> T id(T value) {
    return value;
  }

  static String call(String value) {
    @At(21) String copy = CodeSites.<@At(22) String>id(CodeSites.<@At(23) String>id(value));
    return (String) CodeSites.<@At(24) String>id(copy);
  }

  static Object build(String value) {
    Function<String, CodeSites> make = @At(25) CodeSites::<@At(26) String>new;
    if (value == null) return new <@At(27) String> @At(28) CodeSites(value);
    return new <@At(29) String> CodeSites(value) {};
  }

  static Object cast() {
    return (@At(30) Serializable & @At(31) Comparable<Integer>) 42;
  }
}

class Enclosing<T> {
  class Middle {
    class Inner<U> {
      @At(32) Inner() {}
    }
  }

  static class Member<V> {}

  Enclosing<String>.@At(33) Middle.@At(34) Inner<@At(35) Integer> item;
  Enclosing<String>.@At(36) Member<@At(37) Integer> member;
}

class LocalTypeUses {
  List<String> choose(boolean flag, List<String> source) {
    @At(43) List<@At(44) String> first, second = source;
    if (flag) first = List.of();
    else first = second;
    return first;
  }

  long delayed(boolean flag) {
    @At(38) long value;
    if (flag) value = 10L;
    else value = 11L;
    return value;
  }

  int caught(int index) throws java.io.IOException {
    try (java.io.@At(39) ByteArrayInputStream in = new java.io.ByteArrayInputStream(new byte[1])) {
      return in.read() / index;
    } catch (@At(40) ArithmeticException | @At(41) NullPointerException ex) {
      @At(42) int value = index;
      return value;
    }
  }
}

class NestedPaths<T extends Enclosing<String>.Middle.@At(45) Inner<@At(46) Integer>> {
  static Object invoke() {
    return CodeSites.<Enclosing<String>.Middle.@At(47) Inner<@At(48) Integer>>id(null);
  }
}
