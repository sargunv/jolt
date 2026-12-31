class Service {
  private interface Job { void run(); }
  static void submit(Job job) {}
  static void submit(java.util.List<Job> jobs) {}
  private static class Hidden {}
  static class Visible extends Hidden {}
  static void take(Hidden value) {}
  static Hidden get() { return null; }
}

class HiddenTypes {
  static class Box<T> {
    Box(T value) {}
  }
  Object field = new Box<>(Service.get()) {};

  static void task() {}
  void call(java.util.List<Service.Visible> values) {
    Service.submit(() -> {});
    Service.submit(HiddenTypes::task);
    Service.submit(new java.util.ArrayList<>() {});
    Service.submit(new java.util.ArrayList<>());
    var local = new Box<>(Service.get()) {};
    Service.take(Service.get());
    Service.take(values.get(0));
  }
}
