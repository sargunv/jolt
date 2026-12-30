package base;

public class Leaf extends ext.Middle {
  void check(Leaf other) {
    other.pick("text");
    hidden();
    other.hidden();
  }
}
