package dev.dibs.spring;

import dev.dibs.Dibs;
import org.springframework.boot.autoconfigure.AutoConfigureAfter;
import org.springframework.boot.autoconfigure.condition.ConditionalOnBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnClass;
import org.springframework.boot.autoconfigure.condition.ConditionalOnMissingBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnWebApplication;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import org.springframework.web.server.WebFilter;

/** The WebFlux filter for the governed routes ({@code dibs.rules}); it is a {@code WebFilter} bean, so Spring installs it. */
@Configuration(proxyBeanMethods = false)
@AutoConfigureAfter(DibsAutoConfiguration.class)
@ConditionalOnBean(Dibs.class)
@ConditionalOnWebApplication(type = ConditionalOnWebApplication.Type.REACTIVE)
@ConditionalOnClass(WebFilter.class)
public class DibsReactiveAutoConfiguration {

    @Bean
    @ConditionalOnMissingBean(DibsWebFilter.class)
    public DibsWebFilter dibsWebFilter(Dibs dibs, DibsAutoConfiguration.Properties p) {
        DibsWebFilter f = new DibsWebFilter(dibs, p.getRules()).queue(p.isQueue());
        if (p.getWindow() != null) f.window(p.getWindow());
        if (p.getWaitTimeout() != null) f.waitTimeout(p.getWaitTimeout());
        return f;
    }
}
