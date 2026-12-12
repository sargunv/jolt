import com.sangupta.murmur.Murmur1;
import com.sangupta.murmur.Murmur2;
import com.sangupta.murmur.Murmur3;
import java.util.Arrays;

class Murmur {
    public static void main(String[] args) {
        byte[] bytes = new byte[33];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = (byte) (i * 37 + 129);
        }
        // Exercise every tail length before and after full 16-byte blocks.
        for (int n = 0; n <= bytes.length; n++) {
            byte[] key = Arrays.copyOf(bytes, n);
            System.out.println(Murmur1.hash(key, n, 7));
            System.out.println(Murmur2.hash(key, n, 7));
            System.out.println(Murmur2.hash64(key, n, 7));
            System.out.println(Murmur3.hash_x86_32(key, n, 7));
            System.out.println(Arrays.toString(Murmur3.hash_x64_128(key, n, 7)));
        }
    }
}
