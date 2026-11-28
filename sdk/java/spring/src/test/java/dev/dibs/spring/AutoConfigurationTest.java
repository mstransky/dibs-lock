package dev.dibs.spring;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertTrue;

import dev.dibs.DibsTestServer;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.springframework.boot.autoconfigure.AutoConfigurations;
import org.springframework.boot.test.context.runner.ReactiveWebApplicationContextRunner;
import org.springframework.boot.test.context.runner.WebApplicationContextRunner;

/** The right filter is installed for the kind of web application, and none without {@code dibs.endpoint}. */
class AutoConfigurationTest {
    static DibsTestServer server;
    static final AutoConfigurations CONFIG = AutoConfigurations.of(
            DibsAutoConfiguration.class, DibsServletAutoConfiguration.class, DibsReactiveAutoConfiguration.class);

    @BeforeAll
    static void start() { server = DibsTestServer.start(); }

    @AfterAll
    static void stop() { server.close(); }

    @Test
    void a_servlet_app_gets_the_servlet_filter_and_a_held_advisor() {
        new WebApplicationContextRunner().withConfiguration(CONFIG)
                .withPropertyValues("dibs.endpoint=" + server.endpoint(), "dibs.rules[0]=PUT /notes/{id} note/{id}")
                .run(c -> {
                    assertTrue(c.containsBean("dibsFilter"));
                    assertEquals(0, c.getBeansOfType(DibsWebFilter.class).size());
                    assertEquals(1, c.getBeansOfType(HeldAdvisor.class).size());
                });
    }

    @Test
    void a_reactive_app_gets_the_webflux_filter() {
        new ReactiveWebApplicationContextRunner().withConfiguration(CONFIG)
                .withPropertyValues("dibs.endpoint=" + server.endpoint(), "dibs.rules[0]=PUT /notes/{id} note/{id}")
                .run(c -> {
                    assertEquals("note/5", c.getBean(DibsWebFilter.class).keyFor("PUT", "/notes/5"));
                    assertTrue(!c.containsBean("dibsFilter"));
                });
    }

    @Test
    void nothing_is_installed_without_an_endpoint() {
        new WebApplicationContextRunner().withConfiguration(CONFIG)
                .run(c -> assertEquals(0, c.getBeansOfType(HeldAdvisor.class).size()));
    }
}
