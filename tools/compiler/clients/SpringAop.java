import org.aopalliance.intercept.MethodInterceptor;
import org.springframework.aop.framework.ProxyFactory;

class SpringAop {
    public interface Prices {
        int quote(int quantity);
    }

    public static class Catalog implements Prices {
        public int quote(int quantity) {
            if (quantity < 0) throw new IllegalArgumentException("negative quantity");
            return quantity * 10;
        }
    }

    public static void main(String[] args) {
        for (boolean subclass : new boolean[] {false, true}) {
            var factory = new ProxyFactory(new Catalog());
            factory.setProxyTargetClass(subclass);
            factory.addAdvice((MethodInterceptor) call -> {
                System.out.println(call.getMethod().getName() + " " + call.getArguments()[0]);
                try {
                    return (Integer) call.proceed() - 2;
                } finally {
                    System.out.println("finished");
                }
            });
            Prices prices = (Prices) factory.getProxy();
            System.out.println(prices instanceof Catalog);
            System.out.println(prices.quote(3));
            try {
                prices.quote(-1);
            } catch (IllegalArgumentException e) {
                System.out.println(e.getMessage());
            }
        }
    }
}
