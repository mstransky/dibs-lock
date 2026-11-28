package dev.dibs.spring;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNotNull;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertTrue;

import dev.dibs.Actor;
import dev.dibs.Dibs;
import dev.dibs.DibsApi;
import dev.dibs.DibsTestServer;
import dev.dibs.Json;
import dev.dibs.Lease;
import java.time.Duration;
import java.util.List;
import java.util.Map;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import org.junit.jupiter.api.AfterAll;
import org.junit.jupiter.api.BeforeAll;
import org.junit.jupiter.api.Test;
import org.springframework.mock.web.MockFilterChain;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;

/** The exposed HTTP API against a real dibsd. */
class DibsApiFilterTest {
    static DibsTestServer server;
    static Dibs service;
    static DibsApi readApi;
    static DibsApi allApi;
    static DibsApiFilter read;
    static DibsApiFilter all;

    @BeforeAll
    static void start() {
        server = DibsTestServer.start();
        service = server.connect("web", "code");
        readApi = new DibsApi(service, DibsApi.Mode.READ);
        allApi = new DibsApi(service, DibsApi.Mode.ALL, Duration.ofSeconds(30));
        read = new DibsApiFilter(readApi);
        all = new DibsApiFilter(allApi);
    }

    @AfterAll
    static void stop() {
        readApi.close();
        allApi.close();
        service.close();
        server.close();
    }

    private static MockHttpServletResponse call(DibsApiFilter f, String method, String path, String key, String actor, String body)
            throws Exception {
        MockHttpServletRequest r = new MockHttpServletRequest(method, path);
        if (key != null) r.setParameter("key", key);
        r.addHeader("X-Dibs-Actor", actor);
        if (body != null) r.setContent(body.getBytes());
        MockHttpServletResponse res = new MockHttpServletResponse();
        f.doFilter(r, res, new MockFilterChain());
        return res;
    }

    private static Map<String, Object> json(MockHttpServletResponse r) throws Exception {
        return Json.parseObject(r.getContentAsString());
    }

    @Test
    void ping_and_status_are_served_in_read_mode() throws Exception {
        MockHttpServletResponse p = call(read, "GET", "/dibs/ping", null, "alice", null);
        assertEquals(200, p.getStatus());
        assertNotNull(json(p).get("now"));
        try (Dibs bob = server.connect("bob", "human"); Lease l = bob.hold("api/1")) {
            Map<String, Object> s = json(call(read, "GET", "/dibs/status", "api/1", "alice", null));
            assertNotNull(s.get("record"));
            assertTrue(Json.write(s).contains("\"bob\""), Json.write(s));
        }
        assertNull(json(call(read, "GET", "/dibs/status", "api/1", "alice", null)).get("record"));
    }

    @Test
    void read_mode_refuses_writes_and_other_paths_pass_through() throws Exception {
        assertEquals(403, call(read, "POST", "/dibs/hold", null, "alice", "{\"key\":\"api/2\"}").getStatus());
        assertNull(service.status("api/2"));
        MockHttpServletResponse other = call(read, "GET", "/notes/1", null, "alice", null);
        assertEquals(200, other.getStatus());
        assertEquals("", other.getContentAsString(), "not ours: the chain runs");
    }

    @Test
    void hold_heartbeat_and_release_over_http() throws Exception {
        MockHttpServletResponse h = call(all, "POST", "/dibs/hold", null, "alice", "{\"key\":\"api/3\"}");
        assertEquals(200, h.getStatus(), h.getContentAsString());
        String id = (String) json(h).get("lease");
        assertTrue(Json.write(service.status("api/3")).contains("\"alice\""));

        assertEquals(403, call(all, "POST", "/dibs/leases/" + id + "/heartbeat", null, "mallory", "{}").getStatus());
        MockHttpServletResponse beat = call(all, "POST", "/dibs/leases/" + id + "/heartbeat", null, "alice", "{}");
        assertEquals(Boolean.TRUE, json(beat).get("ok"));

        assertEquals(200, call(all, "DELETE", "/dibs/leases/" + id, null, "alice", null).getStatus());
        assertNull(service.status("api/3"), "released");
        assertEquals(404, call(all, "POST", "/dibs/leases/" + id + "/heartbeat", null, "alice", "{}").getStatus());
    }

    @Test
    void a_busy_record_answers_423_with_the_owner() throws Exception {
        try (Dibs bob = server.connect("bob", "human"); Lease l = bob.hold("api/4")) {
            MockHttpServletResponse h = call(all, "POST", "/dibs/hold", null, "alice", "{\"key\":\"api/4\"}");
            assertEquals(423, h.getStatus());
            assertTrue(h.getContentAsString().contains("\"owner\":{\"id\":\"bob\""), h.getContentAsString());
            assertNotNull(h.getHeader("Retry-After"));
        }
    }

    @Test
    void a_lease_nobody_heartbeats_is_released() throws Exception {
        try (DibsApi quick = new DibsApi(service, DibsApi.Mode.ALL, Duration.ofMillis(400))) {
            DibsApiFilter f = new DibsApiFilter(quick);
            assertEquals(200, call(f, "POST", "/dibs/hold", null, "alice", "{\"key\":\"api/5\"}").getStatus());
            assertNotNull(service.status("api/5"));
            long until = System.currentTimeMillis() + 5000;
            while (service.status("api/5") != null && System.currentTimeMillis() < until) Thread.sleep(50);
            assertNull(service.status("api/5"), "the abandoned lease was released");
        }
    }

    @Test
    void bad_input_is_a_400() throws Exception {
        assertEquals(400, call(read, "GET", "/dibs/status", null, "alice", null).getStatus());
        MockHttpServletRequest r = new MockHttpServletRequest("GET", "/dibs/ping");
        r.addHeader("X-Dibs-Actor-Kind", "wizard");
        MockHttpServletResponse res = new MockHttpServletResponse();
        read.doFilter(r, res, new MockFilterChain());
        assertEquals(400, res.getStatus());
    }

    @Test
    void poll_returns_what_changed() throws Exception {
        String body = "{\"keys\":[\"api/6\"],\"last\":{}}";
        Map<String, Object> first = json(call(read, "POST", "/dibs/poll", null, "alice", body));
        try (Dibs bob = server.connect("bob", "human"); Lease l = bob.hold("api/6")) {
            Map<String, Object> second = json(call(read, "POST", "/dibs/poll", null, "alice", body));
            assertTrue(Json.write(second.get("changed")).contains("api/6"), Json.write(second));
        }
        assertNotNull(first.get("state"));
    }

    @Test
    void observe_streams_hello_then_the_queue() throws Exception {
        DibsApi.Reply r = readApi.handle("GET", "/observe", Map.of("key", List.of("api/7")), null, new Actor("alice", "human"));
        assertNotNull(r.stream);
        BlockingQueue<String> events = new LinkedBlockingQueue<>();
        AtomicBoolean open = new AtomicBoolean(true);
        Thread t = new Thread(() -> r.stream.accept(new DibsApi.Sink() {
            public boolean emit(String event, Object data) { events.add(event); return open.get(); }
            public boolean isOpen() { return open.get(); }
        }));
        t.setDaemon(true);
        t.start();
        boolean hello = false;
        long limit = System.currentTimeMillis() + 5000;
        String first;
        while (!hello && System.currentTimeMillis() < limit) {
            first = events.poll(500, TimeUnit.MILLISECONDS);
            hello = "hello".equals(first);
        }
        assertTrue(hello, "the stream opens with hello");
        try (Dibs bob = server.connect("bob", "human"); Lease l = bob.hold("api/7")) {
            String ev;
            boolean owner = false;
            long until = System.currentTimeMillis() + 5000;
            while (!owner && System.currentTimeMillis() < until) {
                ev = events.poll(500, TimeUnit.MILLISECONDS);
                owner = "owner".equals(ev);
            }
            assertTrue(owner, "the grant reaches the watcher");
        }
        open.set(false);
        t.join(5000);
        assertTrue(!t.isAlive(), "closing the sink ends the stream");
    }
}
