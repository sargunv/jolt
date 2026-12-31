import java.util.List;

class ArrayCreation<T> {
  T[][] generic = {{}, {}};
  Object scalar = {1, missing};
  Object sized = new List<String>[false][2L];
  Object unknown = new Missing[other];
  List<?>[] lists = new List<?>[3];

  int length(T[] values) {
    return values.size;
  }
}
