import java.time.Instant;
import java.util.Optional;

class Monitors {
  void lock(Integer count, Instant instant, Optional<String> text) {
    synchronized (count) {}
    synchronized (instant) {}
    synchronized (text) {}
    synchronized ((Object) count) {}
  }

  @SuppressWarnings("identity")
  void quiet(Integer value) {
    synchronized (value) {}
  }

  @SuppressWarnings("synchronization")
  void alias(Instant value) {
    synchronized (value) {}
  }

  <T extends Integer> void lockVariable(T t) {
    synchronized (t) {}
  }
}
