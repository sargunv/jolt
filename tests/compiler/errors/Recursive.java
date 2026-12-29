class Recursive {
  interface Box<U> {}

  <T extends Box<Box<? super T>>> void convert(T value) {
    Box<? super T> box = value;
  }
}
