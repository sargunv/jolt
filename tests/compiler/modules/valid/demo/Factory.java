package demo;

import java.util.logging.Level;

public final class Factory {
  private Factory() {}

  public static Runnable provider() {
    return () -> System.out.println(Level.INFO);
  }
}
