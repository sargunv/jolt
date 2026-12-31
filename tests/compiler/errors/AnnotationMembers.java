@interface AnnotationMembers {
  int invalid(int input);
  Object element();
  int[][] dimensions();
  String clone();
  Class<? extends Number> numeric() default String.class;
}

@interface RecursiveElement {
  MoreElements nested();
  int self(RecursiveElement this);
  int getClass();
}

@interface MoreElements {
  RecursiveElement[] root();
  MoreElements[] entries();
}
