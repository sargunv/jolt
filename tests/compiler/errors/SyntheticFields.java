class SyntheticFields {
  void check(int value) {
    class Local {
      int val$value = value;
    }
  }

  static class Parent {
    boolean $assertionsDisabled;
  }

  static class Child extends Parent {
    void verify(boolean condition) {
      assert condition;
    }
  }
}
