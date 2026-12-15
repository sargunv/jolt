package calculator;

public sealed interface Expr {
    record Literal(int value) implements Expr {}

    record Add(Expr left, Expr right) implements Expr {}

    record Scale(int factor, Expr operand) implements Expr {}
}
