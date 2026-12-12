import java.time.LocalDateTime;
import org.springframework.context.ApplicationEventPublisher;
import org.springframework.context.annotation.AnnotationConfigApplicationContext;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.context.event.EventListener;
import org.springframework.scheduling.support.CronExpression;

class SpringContext {
    public record Price(int cents) {}

    public record Sale(int amount) {}

    public record Checkout(Price price, ApplicationEventPublisher events) {
        void sell(int quantity) {
            events.publishEvent(new Sale(quantity * price.cents()));
        }
    }

    public static class Ledger {
        int total;

        @EventListener(condition = "#a0.amount() > 0")
        public void recordSale(Sale sale) {
            total += sale.amount();
            System.out.println(total);
        }
    }

    @Configuration(proxyBeanMethods = false)
    public static class Shop {
        @Bean
        Price price() {
            return new Price(125);
        }

        @Bean
        Checkout checkout(Price price, ApplicationEventPublisher events) {
            return new Checkout(price, events);
        }

        @Bean
        Ledger ledger() {
            return new Ledger();
        }
    }

    public static void main(String[] args) {
        var leapDay = CronExpression.parse("0 0 0 29 2 *");
        System.out.println(leapDay.next(LocalDateTime.of(2028, 2, 28, 11, 59)));
        try (var context = new AnnotationConfigApplicationContext(Shop.class)) {
            var checkout = context.getBean(Checkout.class);
            if (checkout.price() != context.getBean(Price.class)) throw new AssertionError();
            checkout.sell(3);
            checkout.sell(-1);
            checkout.sell(2);
            if (context.getBean(Ledger.class).total != 625) throw new AssertionError();
        }
    }
}
