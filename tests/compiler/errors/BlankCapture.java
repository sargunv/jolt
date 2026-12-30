class BlankCapture {
  final int x;
  int f() { return x; }
  class M { int read() { return x; } }
  Runnable r = () -> System.out.println(x);
  Object a = new Object() { int read() { return x; } };
  Object b = new Object() { int read() { return BlankCapture.this.x; } };
  Object c = new Object() { int y = BlankCapture.this.x; };
  Object d = new Object() { Runnable r = () -> System.out.println(x); };
  Object e = new Object() { int y = new Object() { int z=x; }.z; };
  { class N { int g(){ return x; } } x=1; }
}

class ConstructorPaths {
  final int value;
  Object instance = new Object() { int read = value; };

  ConstructorPaths() { value = 1; super(); }
  ConstructorPaths(int n) { value = n; }
}
