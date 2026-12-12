@interface Tags { int[] value() default {,}; }
@Tags({,})
class Empty {
  int[] xs = {,};
  int[][] rows = { { /* empty */ , }, new int[] {,} };
  enum NoValues {,}
  enum WithMethod {,; int n() { return 0; }}
}
