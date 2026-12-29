class SuperConditional {
    void run(boolean flag, Object value, java.util.List<java.util.List<? super String>> lists) {
        for (int i = flag ? super.hashCode() : 0; i > 0; --i) {}
        for (java.util.function.Supplier<String> f = flag ? super::toString : this::toString; flag;) {}
        for (java.util.List<? super String> list : lists) {}
        switch (value) {
            case String s when flag ? super.equals(s) : false -> {}
            default -> {}
        }
    }
}
