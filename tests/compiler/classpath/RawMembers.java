import api.Container;

class RawMembers {
  int inaccessible(Container<String> owner) {
    return owner.reader().count + owner.reader().read();
  }

  Object invalid() {
    Container.Forward<Integer, Long> pair = null;
    return Container.<String, Integer>bounded("bad");
  }

  void read(Container.Item item) {
    String a = item.value;
    String b = item.strings.get(0);
    String c = item.echo("hello");
    String d = item.inherited;
  }
}
