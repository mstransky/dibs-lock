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
import org.springframework.mock.web.MockFilterChain;
import org.springframework.mock.web.MockHttpServletRequest;
import org.springframework.mock.web.MockHttpServletResponse;

/** The filter against a real dibsd (needs target/debug/dibsd or DIBSD, like the other SDK tests). */
class DibsFilterTest {
    static DibsTestServer server;
    static Dibs service;
    static DibsFilter filter;

    @BeforeAll
    static void start() {
        server = DibsTestServer.start();
        service = server.connect("notes-api", "code");
        filter = new DibsFilter(service, "PUT /notes/{id} note/{id}", "DELETE /notes/{id} note/{id}");
    }

    @AfterAll
    static void stop() {
        service.close();
        server.close();
    }

    private static MockHttpServletRequest request(String method, String path) {
        MockHttpServletRequest r = new MockHttpServletRequest(method, path);
        r.addHeader("X-Dibs-Actor", "alice");
        return r;
    }

    @Test
    void a_governed_write_holds_the_record_while_it_runs() throws Exception {
        MockHttpServletResponse res = new MockHttpServletResponse();
        AtomicReference<Object> seenOwner = new AtomicReference<>();
        AtomicReference<Object> lease = new AtomicReference<>();
        filter.doFilter(request("PUT", "/notes/7"), res, (rq, rs) -> {
            lease.set(rq.getAttribute(DibsFilter.LEASE_ATTRIBUTE));
            seenOwner.set(server.connect("watcher", "human").status("note/7"));
        });
        assertEquals(200, res.getStatus());
        assertNotNull(lease.get());
        assertNotNull(seenOwner.get(), "the record is held during the request");
        assertNull(server.connect("watcher", "human").status("note/7"), "and released after it");
    }

    @Test
    void another_owner_gets_423_with_the_owner_and_retry_after() throws Exception {
        try (Dibs bob = server.connect("bob", "human"); Lease l = bob.hold("note/8")) {
            MockHttpServletResponse res = new MockHttpServletResponse();
            boolean[] ran = {false};
            filter.doFilter(request("PUT", "/notes/8"), res, (rq, rs) -> ran[0] = true);
            assertEquals(423, res.getStatus());
            assertTrue(!ran[0], "the handler must not run");
            assertTrue(res.getContentAsString().contains("\"owner\":{\"id\":\"bob\""), res.getContentAsString());
            assertNotNull(res.getHeader("Retry-After"));
        }
    }

    @Test
    void routes_that_are_not_governed_pass_straight_through() throws Exception {
        MockHttpServletResponse res = new MockHttpServletResponse();
        boolean[] ran = {false};
        filter.doFilter(request("GET", "/notes/7"), res, (rq, rs) -> ran[0] = true);
        assertTrue(ran[0]);
        assertEquals(200, res.getStatus());
    }

    @Test
    void an_unknown_actor_kind_is_a_400_that_names_the_kinds() throws Exception {
        MockHttpServletRequest req = request("DELETE", "/notes/9");
        req.addHeader("X-Dibs-Actor-Kind", "robot");
        MockHttpServletResponse res = new MockHttpServletResponse();
        filter.doFilter(req, res, new MockFilterChain());
        assertEquals(400, res.getStatus());
        assertTrue(res.getContentAsString().contains("autonomous"));
    }

    @Test
    void the_key_is_percent_encoded_so_a_path_cannot_reach_another_record() {
        assertEquals("note/a%2Fb", filter.keyFor("PUT", "/notes/a%2Fb"));
        assertEquals("note/a%20b", filter.keyFor("PUT", "/notes/a%20b"));
        assertNull(filter.keyFor("PUT", "/notes/a/b"));
    }

    @Test
    void with_dibs_down_the_write_is_refused_503_and_reads_still_work() throws Exception {
        DibsTestServer dead = DibsTestServer.start();
        Dibs client = dead.connect("notes-api", "code");
        DibsFilter f = new DibsFilter(client, "PUT /notes/{id} note/{id}");
        dead.close();
        MockHttpServletResponse res = new MockHttpServletResponse();
        boolean[] ran = {false};
        f.doFilter(request("PUT", "/notes/1"), res, (rq, rs) -> ran[0] = true);
        assertEquals(503, res.getStatus());
        assertTrue(!ran[0]);
        MockHttpServletResponse read = new MockHttpServletResponse();
        f.doFilter(request("GET", "/notes/1"), read, (rq, rs) -> ran[0] = true);
        assertTrue(ran[0]);
        client.close();
    }
}
