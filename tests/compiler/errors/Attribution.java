class Attribution {
  String value = (Integer).toString(0);

  <T extends Error> void run(int n) {
    try {} catch (IllegalArgumentException | T err) {}
    try {} catch (String err) {}

    switch (n) {
      case 1 -> {}
      default: break;
    }
  }
}
