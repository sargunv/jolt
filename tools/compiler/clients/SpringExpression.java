import java.util.List;
import org.springframework.expression.Expression;
import org.springframework.expression.spel.standard.SpelCompiler;
import org.springframework.expression.spel.standard.SpelExpressionParser;
import org.springframework.expression.spel.support.StandardEvaluationContext;

class SpringExpression {
    public static void main(String[] args) {
        var parser = new SpelExpressionParser();
        var context = new StandardEvaluationContext();
        context.setVariable("scores", List.of(3, 5, 8, 13));
        Expression selected = parser.parseExpression("#scores.?[#this >= #min].![#this * 2]");
        context.setVariable("min", 5);
        System.out.println(selected.getValue(context));
        context.setVariable("min", 10);
        System.out.println(selected.getValue(context));

        Expression total = parser.parseExpression("#scores[0] + #scores[1] * 2");
        System.out.println(total.getValue(context, Integer.class));
        if (!SpelCompiler.compile(total)) throw new AssertionError("expected compiled expression");
        context.setVariable("scores", List.of(2, 20));
        System.out.println(total.getValue(context, Integer.class));
        SpelCompiler.revertToInterpreted(total);
        System.out.println(total.getValue(context, Integer.class));
    }
}
