class Separators {
  void test(int x) {
    test(x /* next argument */ 1);
    if (x > 0 { test(x); }
    switch (x) {
      case 1 break;
      default break;
    }
    try { test(x); }
  }

  void missing(int x {}
}
