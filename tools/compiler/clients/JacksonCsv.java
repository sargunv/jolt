import com.fasterxml.jackson.databind.MappingIterator;
import com.fasterxml.jackson.dataformat.csv.CsvMapper;
import com.fasterxml.jackson.dataformat.csv.CsvSchema;

class JacksonCsv {
    public static class Row {
        public int id;
        public String name;
    }

    public static void main(String[] args) throws Exception {
        CsvMapper mapper = new CsvMapper();
        CsvSchema schema = mapper.schemaFor(Row.class).withHeader();
        String text = "id,name\r\n1,\"one, two\"\r\n2,\"say \"\"hi\"\"\"\r\n";
        try (MappingIterator<Row> rows = mapper.readerFor(Row.class).with(schema).readValues(text)) {
            while (rows.hasNextValue()) {
                Row row = rows.nextValue();
                System.out.println(row.id + " " + row.name);
                System.out.print(mapper.writer(schema).writeValueAsString(row));
            }
        }
    }
}
