import api.Container;
import java.util.List;

class TypedMembers {
  static class Strings extends Container<String> {}

  Container<String>.Item current, history[];

  String previous() {
    return current.value + history[0].value;
  }

  String key(Strings.Item.View view) {
    return view.key;
  }

  String read(Strings.Item item) {
    return item.value + item.inherited + item.echo(item.strings.get(0));
  }

  String write(Container raw, Container.Item item) {
    item.strings = List.of(1);
    item.value = 2;
    return raw.identity("ok");
  }
}
