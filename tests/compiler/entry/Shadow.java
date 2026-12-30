class Shadow {
    Object run() {
        class Key {}
        class Holder {
            Object nested() {
                class Key {}
                return new Key();
            }
        }
        return new Object[] { new Key(), new Holder().nested() };
    }
    Object choose(int x) {
        switch (x) {
            case 1:
                class A {}
                return new A();
            default:
                class A {}
                return new A();
        }
    }
}
