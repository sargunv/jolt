sealed interface Choice permits Pick {}

final class Pick implements Choice {
  Runnable cast(Choice value) {
    return (Runnable) value;
  }
}
