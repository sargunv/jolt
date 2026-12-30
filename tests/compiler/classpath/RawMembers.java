import api.Container;

class RawMembers {
  void read(Container.Item item) {
    String a = item.value;
    String b = item.strings.get(0);
    String c = item.echo("hello");
    String d = item.inherited;
  }
}
