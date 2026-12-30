package client;

import static api.Parent.Nested.count;

class AfterImports {
  void update() {
    count = "bad";
  }
}
