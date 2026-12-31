class SwitchCompletion {
  int colon(int i) {
    return switch (i) {
      case 1: yield i;
      default: i++;
    };
  }

  int rule(int i) {
    return switch (i) {
      case 1 -> i;
      default -> { i++; }
    };
  }
}
