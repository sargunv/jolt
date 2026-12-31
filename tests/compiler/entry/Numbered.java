package entry;

class Numbered {
    Object first = new Object() {};
    Object second = new Object() {};

    static class Member {
        Object choose(boolean left) {
            if (left) {
                class Local {}
                return new Local();
            } else {
                class Local {}
                return new Local();
            }
        }
    }

    class Member$2Local {}
}
