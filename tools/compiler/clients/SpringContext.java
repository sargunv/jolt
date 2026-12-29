import java.time.LocalDateTime;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import org.springframework.cache.annotation.Cacheable;
import org.springframework.cache.annotation.EnableCaching;
import org.springframework.cache.concurrent.ConcurrentMapCacheManager;
import org.springframework.context.ApplicationEventPublisher;
import org.springframework.context.annotation.AnnotationConfigApplicationContext;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.context.event.EventListener;
import org.springframework.scheduling.support.CronExpression;
import reactor.core.publisher.Flux;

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

    public static class Catalog {
        private int priceLoads;
        private int offerLoads;

        @Cacheable("prices")
        public CompletableFuture<Integer> price(int item) {
            if (++priceLoads == 1) {
                return CompletableFuture.failedFuture(new IllegalStateException("price unavailable"));
            }
            return CompletableFuture.completedFuture(item * 100);
        }

        @Cacheable(cacheNames = "offers", sync = true)
        public Flux<Integer> offers(int item) {
            if (++offerLoads == 1) return Flux.error(new IllegalStateException("offers unavailable"));
            return Flux.just(item * 90, item * 80);
        }

        public void checkLoads() {
            if (priceLoads != 2 || offerLoads != 2) throw new AssertionError("unexpected cache loads");
        }
    }

    @EnableCaching
    @Configuration(proxyBeanMethods = false)
    public static class Shop {
        @Bean
        ConcurrentMapCacheManager cacheManager() {
            return new ConcurrentMapCacheManager();
        }

        @Bean
        Catalog catalog() {
            return new Catalog();
        }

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

    static void checkCaching(Catalog catalog) {
        try {
            catalog.price(3).join();
            throw new AssertionError("expected failed future");
        } catch (CompletionException e) {
            System.out.println(e.getCause());
        }
        try {
            catalog.offers(3).collectList().block();
            throw new AssertionError("expected failed publisher");
        } catch (IllegalStateException e) {
            System.out.println(e.getMessage());
        }
        // Retry each failed load, then read the same key from the cache.
        for (int i = 0; i < 2; i++) {
            System.out.println(catalog.price(3).join());
            System.out.println(catalog.offers(3).collectList().block());
        }
        catalog.checkLoads();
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
            checkCaching(context.getBean(Catalog.class));
        }
    }
}
