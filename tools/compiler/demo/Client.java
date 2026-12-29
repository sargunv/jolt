import calculator.Expr;
import calculator.Expr.Add;
import calculator.Expr.Literal;
import calculator.Expr.Scale;

public class Client {
    static int evaluate(Expr expr) {
        return switch (expr) {
            case Literal(int n) -> n;
            case Add(var left, var right) -> evaluate(left) + evaluate(right);
            case Scale(int factor, _) when factor == 0 -> 0;
            case Scale(int factor, var operand) -> factor * evaluate(operand);
        };
    }

    public static void main(String[] args) {
        Expr sum = new Add(new Literal(5), new Literal(2));
        System.out.println(evaluate(new Scale(6, sum)));
        System.out.println(evaluate(new Scale(0, null)));
    }
}
