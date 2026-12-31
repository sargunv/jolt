@Deprecated(since = "2")
@Label(KEY + "api")
package api;

import static api.Label.KEY;

import java.lang.annotation.ElementType;
import java.lang.annotation.Target;

@Target(ElementType.PACKAGE)
@interface Label {
  String KEY = "pkg-";

  String value();
}
