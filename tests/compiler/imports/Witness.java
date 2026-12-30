package client;
import static api.Child.*;
import static api.Parent.Nested.count;
import static api.Parent.Nested.size;
class Witness<T extends Nested> extends Nested.Leaf {
  static <K extends Nested> K id(K k) {return k;}
  int total() { return count + count() + size + size(); }
}
