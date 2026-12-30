import jdk.internal.misc.Extra;
import jdk.internal.misc.VM;
import jdk.internal.misc.*;

class Hidden {
  Extra visible;
  jdk.internal.misc.Extra alsoVisible;
  VM hidden;
  jdk.internal.misc.VM alsoHidden;

  boolean booted() {
    return jdk.internal.misc.VM.isBooted();
  }
}
