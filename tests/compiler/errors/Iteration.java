class Iteration {
  void run(Object object, int number, String[] words) {
    for (String word : object) {}
    for (int digit : number) {}
    for (int count : words) {}
  }
}

class LoopScope {
  void run(Object obj, java.util.List<? extends Number> values) {
    do {
      body();
    } while (condition());
    for (int i = 0; test(i); step(i)) { body(i); }
    for (String s : obj) {
      s.length();
      missing();
    }
    for (Integer n : values) {}
    for (var x : System.gc()) {}
    for (int obj : new int[0]) { obj.toString(); }
    obj.toString();
  }
}
