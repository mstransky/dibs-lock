package dev.dibs.spring;

import dev.dibs.Actor;
import dev.dibs.Dibs;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import org.springframework.boot.autoconfigure.condition.ConditionalOnMissingBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty;
import org.springframework.boot.context.properties.ConfigurationProperties;
import org.springframework.boot.context.properties.EnableConfigurationProperties;
import org.springframework.boot.web.servlet.FilterRegistrationBean;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;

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
}
