class CaseLabels {
  enum Choice {
    ONE, TWO;
    static final Choice FIRST = ONE;
  }

  void constants(Choice choice, byte b, String word) {
    switch (choice) {
      case ONE:
      case Choice.ONE:
      case Choice.FIRST:
        break;
    }
    switch (b) {
      case 128:
      case 'a', 97:
        break;
    }
    switch (word) {
      case "a", null -> {}
      case word -> {}
      default -> {}
    }
  }

  void bindings(Object item, boolean enabled) {
    switch (item) {
      case String s:
      case Integer n:
        break;
      default:
        break;
    }
    switch (item) {
      case null:
      case String _ when item instanceof String s:
        break;
      default:
        break;
    }
    switch (item) {
      case Number _, Integer _ when enabled -> {}
      default -> {}
    }
    switch (item) {
      case Object a -> {}
      case Object b -> {}
    }
  }
}
