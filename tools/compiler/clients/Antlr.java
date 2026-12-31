import java.util.List;
import org.antlr.v4.runtime.CommonToken;
import org.antlr.v4.runtime.CommonTokenStream;
import org.antlr.v4.runtime.ListTokenSource;
import org.antlr.v4.runtime.ParserRuleContext;
import org.antlr.v4.runtime.Token;
import org.antlr.v4.runtime.TokenStreamRewriter;
import org.antlr.v4.runtime.tree.TerminalNodeImpl;
import org.antlr.v4.runtime.tree.Trees;

class Antlr {
    static class Sum extends ParserRuleContext {
        @Override
        public int getRuleIndex() {
            return 0;
        }
    }

    public static void main(String[] args) {
        CommonToken space = new CommonToken(3, " ");
        space.setChannel(Token.HIDDEN_CHANNEL);
        List<Token> input = List.of(new CommonToken(1, "12"), space,
                new CommonToken(2, "+"), new CommonToken(1, "34"));
        CommonTokenStream stream = new CommonTokenStream(new ListTokenSource(input));
        stream.fill();
        Sum tree = new Sum();
        while (stream.LA(1) != Token.EOF) {
            tree.addChild(new TerminalNodeImpl(stream.LT(1)));
            stream.consume();
        }
        System.out.println(stream.getText());
        System.out.println(Trees.toStringTree(tree, List.of("sum")));
        System.out.println(Trees.findAllTokenNodes(tree, 1).size());
        TokenStreamRewriter rewrite = new TokenStreamRewriter(stream);
        rewrite.insertBefore(0, "(");
        rewrite.replace(3, "56");
        rewrite.insertAfter(3, ")");
        System.out.println(rewrite.getText());
        System.out.println(stream.getText());
    }
}
