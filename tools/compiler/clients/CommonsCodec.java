import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import org.apache.commons.codec.DecoderException;
import org.apache.commons.codec.binary.Base64;
import org.apache.commons.codec.binary.Hex;
import org.apache.commons.codec.digest.DigestUtils;
import org.apache.commons.codec.net.URLCodec;

class CommonsCodec {
    public static void main(String[] args) throws Exception {
        String text = "Jolt / café + λ?";
        byte[] bytes = text.getBytes(StandardCharsets.UTF_8);
        String encoded = Base64.encodeBase64String(bytes);
        System.out.println(encoded);
        System.out.println(Arrays.equals(bytes, Base64.decodeBase64(encoded)));
        System.out.println(DigestUtils.sha256Hex(bytes));
        URLCodec codec = new URLCodec();
        System.out.println(codec.encode(text));
        System.out.println(codec.decode(codec.encode(text)));
        System.out.println(Hex.encodeHexString(Hex.decodeHex("fF0012ab")));
        try {
            Hex.decodeHex("0z");
            throw new AssertionError("accepted invalid hex");
        } catch (DecoderException expected) {
            System.out.println(expected.getMessage());
        }
    }
}
