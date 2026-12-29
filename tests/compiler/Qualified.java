class Qualified {
    private int value = 20;
    class Inner {
        private int value;
        Inner(int v) { this.value = v; }
        int total() { return Qualified.this.value + value; }
    }
    static class Factory {
        static Qualified.Inner create(Qualified obj) {
            return obj.new Inner(22);
        }
    }
}
class Next {
    static int read() { return Qualified.Factory.create(new Qualified()).total(); }
}
