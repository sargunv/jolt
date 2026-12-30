import java.lang.ref.Cleaner;
import java.lang.ref.WeakReference;
import java.util.Collections;
import java.util.List;
import java.util.WeakHashMap;

class Identity<T extends WeakReference<Integer>> {
  List<? extends WeakReference<Integer>> references;
  WeakHashMap<String, Integer> values;
  WeakHashMap<Integer[], String> arrays;

  T first(T value) { return value; }

  void watch(Integer key) {
    var ref = new WeakReference<>(key);
    Cleaner.create().register(key, () -> {});
    Cleaner.create().register(1, () -> {});
    Collections.<WeakReference<Integer>>emptyList();
  }

  @SuppressWarnings("identity")
  void quiet(Integer key) {
    WeakHashMap<Integer, String> map = new WeakHashMap<>();
    map.put(key, "value");
  }
}
