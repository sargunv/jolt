import static java.lang.Math.abs;
import static support.Parent.twice;

import support.Parent;

class Child extends Parent {
  public int value() {
    return twice(abs(-2)) + super.value();
  }
}
