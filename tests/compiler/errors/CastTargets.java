class CastTargets<T, U extends T> {
  int unbox(U u) { return (int) u; }
  int array(T[] values) { return (int) values; }
  String invalid(Integer i) { return (String) (i); }
  Object intersection = (Number & Runnable) 1;

  boolean safe(String s) { return s instanceof Comparable<String>; }
  boolean raw(java.util.List list) { return list instanceof java.util.List<String>; }
  boolean empty() { return null instanceof java.util.List<String>; }
}
