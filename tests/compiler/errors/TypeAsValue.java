class TypeAsValue {
  static class Nested {}
  Object first = Nested;
  Object second = TypeAsValue.Nested;
}
