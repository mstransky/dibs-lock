package dev.dibs.spring;

import dev.dibs.Dibs;
import dev.dibs.DibsApi;
import org.springframework.boot.autoconfigure.AutoConfigureAfter;
import org.springframework.boot.autoconfigure.condition.ConditionalOnBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnClass;
import org.springframework.boot.autoconfigure.condition.ConditionalOnMissingBean;
import org.springframework.boot.autoconfigure.condition.ConditionalOnWebApplication;
import org.springframework.boot.web.servlet.FilterRegistrationBean;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;

/** The servlet filters: the governed routes and, when {@code dibs.expose} is on, the HTTP API. */
@Configuration(proxyBeanMethods = false)
@AutoConfigureAfter(DibsAutoConfiguration.class)
@ConditionalOnBean(Dibs.class)
@ConditionalOnWebApplication(type = ConditionalOnWebApplication.Type.SERVLET)
@ConditionalOnClass(FilterRegistrationBean.class)
public class DibsServletAutoConfiguration {

    @Bean
    @ConditionalOnMissingBean(name = "dibsFilter")
    public FilterRegistrationBean<DibsFilter> dibsFilter(Dibs dibs, DibsAutoConfiguration.Properties p) {
        DibsFilter f = new DibsFilter(dibs, p.getRules()).queue(p.isQueue());
        if (p.getWindow() != null) f.window(p.getWindow());
        if (p.getWaitTimeout() != null) f.waitTimeout(p.getWaitTimeout());
        FilterRegistrationBean<DibsFilter> reg = new FilterRegistrationBean<>(f);
        reg.addUrlPatterns("/*");
        return reg;
    }

    @Bean
    @ConditionalOnBean(DibsApi.class)
    public FilterRegistrationBean<DibsApiFilter> dibsApiFilter(DibsApi api, DibsAutoConfiguration.Properties p) {
        FilterRegistrationBean<DibsApiFilter> reg = new FilterRegistrationBean<>(new DibsApiFilter(api, p.getPath()));
        reg.addUrlPatterns("/*");
        return reg;
    }
}
