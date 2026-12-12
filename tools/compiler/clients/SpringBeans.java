import org.springframework.beans.factory.support.BeanDefinitionBuilder;
import org.springframework.beans.factory.support.DefaultListableBeanFactory;

class SpringBeans {
    public static class Settings {
        private int limit;

        public void setLimit(int limit) {
            this.limit = limit;
        }
    }

    public record Job(Settings settings) {}

    public static void main(String[] args) {
        var factory = new DefaultListableBeanFactory();
        factory.registerBeanDefinition("settings", BeanDefinitionBuilder
                .rootBeanDefinition(Settings.class)
                .addPropertyValue("limit", "42")
                .getBeanDefinition());
        factory.registerAlias("settings", "shared");
        factory.registerBeanDefinition("job", BeanDefinitionBuilder
                .rootBeanDefinition(Job.class)
                .setScope("prototype")
                .addConstructorArgReference("shared")
                .getBeanDefinition());
        Job first = factory.getBean("job", Job.class);
        Job second = factory.getBean(Job.class);
        System.out.println(first.settings().limit);
        System.out.println(first != second);
        System.out.println(first.settings() == second.settings());
        factory.destroySingletons();
        System.out.println(factory.containsSingleton("settings"));
    }
}
