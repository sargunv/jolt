import java.io.IOException;
import org.apache.commons.csv.CSVFormat;
import org.apache.commons.csv.CSVParser;
import org.apache.commons.csv.CSVPrinter;
import org.apache.commons.csv.CSVRecord;

class CommonsCsv {
    public static void main(String[] args) throws IOException {
        CSVFormat format = CSVFormat.RFC4180.builder()
                .setHeader().setSkipHeaderRecord(true).setNullString("NULL").build();
        String input = "id,text\r\n1,\"a,b\"\r\n2,\"two\n\"\"lines\"\"\"\r\n3,NULL\r\n";
        StringBuilder out = new StringBuilder();
        try (CSVParser parser = CSVParser.parse(input, format);
                CSVPrinter printer = new CSVPrinter(out, format)) {
            System.out.println(parser.getHeaderNames());
            for (CSVRecord record : parser) {
                System.out.println(record.getRecordNumber() + " " + record.isConsistent());
                printer.printRecord(record.get("text"), record.get("id"));
            }
        }
        System.out.print(out);
    }
}
