import module java.sql;

record Row(String value) {}

List<Row> rows = List.of(new Row("hello"));

void main() {
  IO.println(rows.getFirst().value());
  IO.println(Logger.class.getName());
}
