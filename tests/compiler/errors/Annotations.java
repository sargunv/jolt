@interface Header {
  String key();
  String value();
}

@Header(key = "a", key = "b")
class Annotations {}
