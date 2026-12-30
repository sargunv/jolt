import api.Container;

class RawMembers {
  int inaccessible(Container<String> owner) {
    return owner.reader().count + owner.reader().read();
  }

  void read(Container.Item item) {
    String a = item.value;
    String b = item.strings.get(0);
    String c = item.echo("hello");
    String d = item.inherited;
  }
}
