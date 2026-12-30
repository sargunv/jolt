package imports;

import static imports.Menu.Section.Item;
import static java.util.Map.Entry;

class Menu {
  static class Section<T extends Item> extends Parent {}
}

class Parent {
  static class Item {}
}

class Named {
  Entry<String, Item> item;
}
