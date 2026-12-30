package client;
import static api.Child.*;
class Witness<T extends Nested> extends Nested.Leaf {
  static <K extends Nested> K id(K k) {return k;}
}
