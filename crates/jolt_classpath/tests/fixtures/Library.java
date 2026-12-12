package sample;

public class Library implements Runnable {
    public static final int VERSION = 8;
    public static final long LIMIT = -9876543210L;
    public static final float RATIO = 1.25f;
    public static final double SCALE = -3.5;
    public static final String LABEL = "Hello\0🌎";
    public static final String UNPAIRED = "x\ud800\0\udc00y";

    public void run() {}

    public String[] convert(int[][] values, long n) {
        return new String[0];
    }

    private static class Hidden {}
}
