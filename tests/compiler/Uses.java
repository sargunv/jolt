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
