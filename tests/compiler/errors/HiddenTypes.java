class Service {
  private interface Job { void run(); }
  static void submit(Job job) {}
  private static class Hidden {}
  static class Visible extends Hidden {}
  static void take(Hidden value) {}
  static Hidden get() { return null; }
}

class HiddenTypes {
  static void task() {}
  void call(java.util.List<Service.Visible> values) {
    Service.submit(() -> {});
    Service.submit(HiddenTypes::task);
    Service.take(Service.get());
    Service.take(values.get(0));
  }
}
