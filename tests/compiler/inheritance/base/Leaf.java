package base;

public class Leaf extends ext.Middle {
  Local inherited;
  Leaf.Local qualified;
  Root.Local explicit;
  void check(Leaf other) {
    other.pick("text");
    hidden();
    other.hidden();
  }
}
