package dev.dibs.spring;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import dev.dibs.Dibs;
import dev.dibs.DibsTestServer;
import dev.dibs.Lease;
import java.util.concurrent.atomic.AtomicReference;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.springframework.mock.http.server.reactive.MockServerHttpRequest;
import org.springframework.mock.web.server.MockServerWebExchange;
import reactor.core.publisher.Mono;

/** The WebFlux filter against a real dibsd, with mock exchanges. */
class DibsWebFilterTest {
    static DibsTestServer server;
    static Dibs service;
    static DibsWebFilter filter;

    @BeforeAll
    static void start() {
        server = DibsTestServer.start();
        service = server.connect("notes-api", "code");
        filter = new DibsWebFilter(service, "PUT /notes/{id} note/{id}");
    }

    @AfterAll
    static void stop() {
        service.close();
        server.close();
    }

    private static MockServerWebExchange put(String path, String... headers) {
        MockServerHttpRequest.BaseBuilder<?> b = MockServerHttpRequest.put(path).header("X-Dibs-Actor", "alice");
        for (int i = 0; i < headers.length; i += 2) b.header(headers[i], headers[i + 1]);
        return MockServerWebExchange.from(b);
    }

    @Test
    void a_governed_write_holds_the_record_while_it_runs_and_frees_it_after() throws Exception {
        MockServerWebExchange ex = put("/notes/7");
        AtomicReference<Object> during = new AtomicReference<>();
        filter.filter(ex, e -> {
            assertNotNull(e.getAttribute(DibsWebFilter.LEASE_ATTRIBUTE));
            return Mono.fromRunnable(() -> during.set(server.connect("watcher", "human").status("note/7")));
        }).block();
        assertNotNull(during.get(), "held during the request");
        long t0 = System.currentTimeMillis();
        while (server.connect("watcher", "human").status("note/7") != null && System.currentTimeMillis() - t0 < 3000) {
            Thread.sleep(25);
        }
        assertNull(server.connect("watcher", "human").status("note/7"), "released after it");
    }

    @Test
    void another_owner_gets_423_with_the_owner_and_retry_after() {
        try (Dibs bob = server.connect("bob", "human"); Lease l = bob.hold("note/8")) {
            MockServerWebExchange ex = put("/notes/8");
            boolean[] ran = {false};
            filter.filter(ex, e -> Mono.fromRunnable(() -> ran[0] = true)).block();
            assertEquals(423, ex.getResponse().getStatusCode().value());
            assertTrue(!ran[0]);
            assertTrue(ex.getResponse().getBodyAsString().block().contains("\"owner\":{\"id\":\"bob\""));
            assertNotNull(ex.getResponse().getHeaders().getFirst("Retry-After"));
        }
    }

    @Test
    void an_unknown_actor_kind_is_400_and_other_routes_pass_through() {
        MockServerWebExchange bad = put("/notes/9", "X-Dibs-Actor-Kind", "wizard");
        filter.filter(bad, e -> Mono.empty()).block();
        assertEquals(400, bad.getResponse().getStatusCode().value());
        boolean[] ran = {false};
        MockServerWebExchange other = MockServerWebExchange.from(MockServerHttpRequest.get("/notes/9"));
        filter.filter(other, e -> Mono.fromRunnable(() -> ran[0] = true)).block();
        assertTrue(ran[0]);
    }
}
