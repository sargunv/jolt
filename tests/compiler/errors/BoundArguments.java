class BoxedNumber<E extends Number> {}
class Dependent<T, U extends T> {}

class BoundArguments<X, Y extends Number> {
  BoxedNumber<? super X> lower;
  BoxedNumber<? extends X> upper;
  BoxedNumber<? extends Y> subtype;
  Dependent<Number, ? super X> possible;
  Dependent<X, ? super Integer> flexible;
  Dependent<? extends Number, ? extends Integer> unrelated;
  Dependent<? super Number, ? extends Integer> compatible;
  Dependent<?, ? extends String> unknown;
  Dependent<X, ? extends Integer> twoClasses;

  <U extends BoxedNumber<Boolean>> BoxedNumber<String> invalid(BoxedNumber<Character> param) {
    BoxedNumber<Byte[]> local;
    return null;
  }

  BoxedNumber<BoxedNumber<String>> nested;
  BoxedNumber<? extends BoxedNumber<Boolean>> wildcard;
}

class GenericOwner<T extends Number> {
  static class Nested<U extends Number> {}
  class Inner<U extends Number> {}
}

class MemberBounds {
  GenericOwner<String>.Nested<BoxedNumber<String>> first;
  GenericOwner<Boolean>.Inner<BoxedNumber<Boolean>> second;
  GenericOwner.Inner<BoxedNumber<Character>> third;
  GenericOwner<String>.Inner raw;
}

class UnresolvedBound {
  BoxedNumber<? extends Missing> field;
}
