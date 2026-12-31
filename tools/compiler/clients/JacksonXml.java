import com.fasterxml.jackson.dataformat.xml.XmlMapper;
import com.fasterxml.jackson.dataformat.xml.annotation.JacksonXmlProperty;
import com.fasterxml.jackson.dataformat.xml.annotation.JacksonXmlRootElement;

class JacksonXml {
    @JacksonXmlRootElement(localName = "book")
    public static class Book {
        @JacksonXmlProperty(isAttribute = true)
        public int id;
        public String title;
    }

    public static void main(String[] args) throws Exception {
        XmlMapper mapper = new XmlMapper();
        Book book = mapper.readValue("<book id=\"42\"><title>A &amp; B</title></book>", Book.class);
        System.out.println(book.id + " " + book.title);
        book.title += " <second edition>";
        String encoded = mapper.writeValueAsString(book);
        System.out.println(encoded);
        System.out.println(mapper.readValue(encoded, Book.class).title);
    }
}
