class AnnotatedLiterals {
  Object first = @A String.class;
  Object second = @A int.class;
  Object third = String @A [] [].class;
  Object fourth = long [] @A [].class;
}
