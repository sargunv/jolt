class LocalInference {
  int shadowed;

  void capture() {
    var shadowed = (Runnable) () -> System.out.println(shadowed);
  }

  void run(boolean pick, int n) throws Exception {
    var target = (Runnable) () -> {};
    var thread = new Thread(() -> {});
    var array = new Runnable[] { () -> {} };
    var lambda = () -> 1;
    var reference = String::length;
    var either = pick ? () -> 1 : String::length;
    var result = switch (n) {
      case 1 -> (Runnable) () -> {};
      default -> () -> {};
    };
    var elements = {1, 2};
    var self = self;
    try (var resource = () -> {}) {}
  }
}
