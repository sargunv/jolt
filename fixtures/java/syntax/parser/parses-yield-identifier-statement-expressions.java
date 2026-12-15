class YieldIdentifierStatementExpressions {
    void method() {
        yield = 1;
        yield += 2;
        yield[0] = 3;
        yield++;
        yield.foo();
    }

    int nested(int n) {
        int yield = 0;
        return switch (n) {
            case 0 -> { yield++; yield ++n; }
            default -> {
                yield --;
                yield switch (yield) {
                    default -> { yield --n; }
                };
            }
        };
    }
}
