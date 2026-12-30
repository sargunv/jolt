@interface AnnotationMembers {
  int invalid(int input);
  Object element();
  int[][] dimensions();
  String clone();
  Class<? extends Number> numeric() default String.class;
}
