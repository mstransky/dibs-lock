package dev.dibs.spring;

import dev.dibs.Actor;
import dev.dibs.Dibs;
import dev.dibs.DibsApi;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import org.springframework.beans.factory.config.BeanDefinition;
import org.springframework.boot.autoconfigure.condition.ConditionalOnBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnMissingBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.boot.context.properties.ConfigurationProperties;
import org.springframework.boot.context.properties.EnableConfigurationProperties;
import org.springframework.boot.web.servlet.FilterRegistrationBean;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.context.annotation.Role;

/**
 * Switched on by {@code dibs.endpoint}. Everything else is optional:
 *
 * <pre>
 * dibs.endpoint=127.0.0.1:7878
 * dibs.actor=notes-api          # the service's own identity
 * dibs.queue=false              # true: wait in line instead of answering 423
 * dibs.window=30s
 * dibs.rules[0]=PUT /notes/{id} note/{id}
 * dibs.rules[1]=DELETE /notes/{id} note/{id}
 * dibs.expose=off               # read: serve status/queue/observe...; all: also hold, reprioritize, policy
 * dibs.path=/dibs               # where the exposed API lives
 * </pre>
 */
@Configuration(proxyBeanMethods = false)
@ConditionalOnProperty("dibs.endpoint")
@EnableConfigurationProperties(DibsAutoConfiguration.Properties.class)
public class DibsAutoConfiguration {

    @ConfigurationProperties("dibs")
    public static class Properties {
        private String endpoint;
        private String actor = "service";
        private String kind = "code";
        private boolean queue;
        private Duration window;
        private Duration waitTimeout;
        private List<String> rules = new ArrayList<>();
        private String expose = "off";
        private String path = "/dibs";
        private Duration leaseTtl = Duration.ofSeconds(30);

        public String getEndpoint() { return endpoint; }
        public void setEndpoint(String v) { endpoint = v; }
        public String getActor() { return actor; }
        public void setActor(String v) { actor = v; }
        public String getKind() { return kind; }
        public void setKind(String v) { kind = v; }
        public boolean isQueue() { return queue; }
        public void setQueue(boolean v) { queue = v; }
        public Duration getWindow() { return window; }
        public void setWindow(Duration v) { window = v; }
        public Duration getWaitTimeout() { return waitTimeout; }
        public void setWaitTimeout(Duration v) { waitTimeout = v; }
        public List<String> getRules() { return rules; }
        public void setRules(List<String> v) { rules = v; }
        public String getExpose() { return expose; }
        public void setExpose(String v) { expose = v; }
        public String getPath() { return path; }
        public void setPath(String v) { path = v; }
        public Duration getLeaseTtl() { return leaseTtl; }
        public void setLeaseTtl(Duration v) { leaseTtl = v; }
    }

    @Bean(destroyMethod = "close")
    @ConditionalOnMissingBean
    public Dibs dibs(Properties p) {
        return Dibs.connect(p.getEndpoint(), new Actor(p.getActor(), p.getKind()));
    }

    @Bean
    @ConditionalOnMissingBean(name = "dibsFilter")
    public FilterRegistrationBean<DibsFilter> dibsFilter(Dibs dibs, Properties p) {
        DibsFilter f = new DibsFilter(dibs, p.getRules()).queue(p.isQueue());
        if (p.getWindow() != null) f.window(p.getWindow());
        if (p.getWaitTimeout() != null) f.waitTimeout(p.getWaitTimeout());
        FilterRegistrationBean<DibsFilter> reg = new FilterRegistrationBean<>(f);
        reg.addUrlPatterns("/*");
        return reg;
    }

    /** Makes {@link Held} work on any Spring bean (the auto-proxy creator picks the advisor up). */
    @Bean
    @Role(BeanDefinition.ROLE_INFRASTRUCTURE)
    @ConditionalOnMissingBean
    public HeldAdvisor heldAdvisor(Dibs dibs) {
        return new HeldAdvisor(dibs);
    }

    @Bean(destroyMethod = "close")
    @ConditionalOnProperty(name = "dibs.expose", havingValue = "read")
    @ConditionalOnMissingBean
    public DibsApi dibsApiRead(Dibs dibs, Properties p) {
        return new DibsApi(dibs, DibsApi.Mode.READ, p.getLeaseTtl());
    }

    @Bean(destroyMethod = "close")
    @ConditionalOnProperty(name = "dibs.expose", havingValue = "all")
    @ConditionalOnMissingBean
    public DibsApi dibsApiAll(Dibs dibs, Properties p) {
        return new DibsApi(dibs, DibsApi.Mode.ALL, p.getLeaseTtl());
    }

    @Bean
    @ConditionalOnBean(DibsApi.class)
    public FilterRegistrationBean<DibsApiFilter> dibsApiFilter(DibsApi api, Properties p) {
        FilterRegistrationBean<DibsApiFilter> reg = new FilterRegistrationBean<>(new DibsApiFilter(api, p.getPath()));
        reg.addUrlPatterns("/*");
        return reg;
    }
}
